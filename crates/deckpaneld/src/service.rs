use std::{
    collections::HashSet,
    io,
    path::PathBuf,
    sync::{
        Mutex as StdMutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use deckpanel_core::{
    AcPolicyConfig, CHARGE_LIMIT_RANGE, Config, FanConfig, FanMode, Preset, Profile, Sysfs, Watts,
    enforce_fan_safety,
};
use deckpanel_ipc::{
    AcPolicyDto, FanStateDto, InhibitorDto, LimitDto, POLKIT_POWER_ACTION, PowerAction, PresetDto,
    State, TuningStateDto, is_update_inhibitor,
};
use futures_util::lock::Mutex;

use crate::{
    signals::sleep,
    traits::{Authorizer, InterceptBackend, PowerBackend, ProfileBackend},
};

/// How long to wait after changing the platform profile before writing power limits again.
const PROFILE_SETTLE: Duration = Duration::from_millis(250);
/// PPD broadcasts `ActiveProfile` after our own profile change; ignore that echo.
const PROFILE_SIGNAL_WINDOW: Duration = Duration::from_millis(1500);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServiceError {
    Denied,
    InvalidInput(String),
    Failed(String),
}

impl std::fmt::Display for ServiceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ServiceError::Denied => f.write_str("authorization denied"),
            ServiceError::InvalidInput(msg) | ServiceError::Failed(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for ServiceError {}

impl From<ServiceError> for zbus::fdo::Error {
    fn from(err: ServiceError) -> Self {
        match err {
            ServiceError::Denied => {
                zbus::fdo::Error::AccessDenied("polkit authorization denied".into())
            }
            ServiceError::InvalidInput(msg) => zbus::fdo::Error::InvalidArgs(msg),
            ServiceError::Failed(msg) => zbus::fdo::Error::Failed(msg),
        }
    }
}

fn io_error(err: io::Error) -> ServiceError {
    if err.kind() == io::ErrorKind::InvalidInput {
        ServiceError::InvalidInput(err.to_string())
    } else {
        ServiceError::Failed(err.to_string())
    }
}

#[derive(Default)]
struct Owners {
    /// Panels that have the whole gamepad.
    panel: HashSet<String>,
    /// Agents waiting for the panel button.
    hotkey: HashSet<String>,
}

struct Inner {
    config: Config,
    /// Last power source handled by the AC policy.
    last_on_ac: Option<bool>,
}

pub struct Service {
    sysfs: Sysfs,
    config_path: PathBuf,
    authorizer: Box<dyn Authorizer>,
    profile: Box<dyn ProfileBackend>,
    intercept: Box<dyn InterceptBackend>,
    power: Box<dyn PowerBackend>,
    update_lock: PathBuf,
    profile_settle: Duration,
    /// Serializes every hardware-writing path (always acquired before `inner`).
    hardware: Mutex<()>,
    inner: Mutex<Inner>,
    /// Bus names using the gamepad; locked apart from hardware state.
    owners: Mutex<Owners>,
    /// When the daemon itself last changed the platform profile.
    last_self_profile: StdMutex<Option<Instant>>,
    profile_signal_window: Duration,
    /// True from `PrepareForSleep(false)` until resume restoration finishes.
    resuming: AtomicBool,
}

impl Service {
    pub fn load(
        sysfs: Sysfs,
        config_path: PathBuf,
        authorizer: Box<dyn Authorizer>,
        profile: Box<dyn ProfileBackend>,
        intercept: Box<dyn InterceptBackend>,
        power: Box<dyn PowerBackend>,
    ) -> io::Result<Self> {
        let config = Config::load(&config_path)?;
        Ok(Self {
            sysfs,
            config_path,
            authorizer,
            profile,
            intercept,
            power,
            update_lock: PathBuf::from("/var/lib/pacman/db.lck"),
            profile_settle: PROFILE_SETTLE,
            hardware: Mutex::new(()),
            owners: Mutex::new(Owners::default()),
            inner: Mutex::new(Inner {
                config,
                last_on_ac: None,
            }),
            last_self_profile: StdMutex::new(None),
            profile_signal_window: PROFILE_SIGNAL_WINDOW,
            resuming: AtomicBool::new(false),
        })
    }

    #[cfg(test)]
    pub fn with_profile_settle(mut self, settle: Duration) -> Self {
        self.profile_settle = settle;
        self
    }

    #[cfg(test)]
    pub fn with_update_lock(mut self, update_lock: PathBuf) -> Self {
        self.update_lock = update_lock;
        self
    }

    #[cfg(test)]
    pub fn with_profile_signal_window(mut self, window: Duration) -> Self {
        self.profile_signal_window = window;
        self
    }

    fn mark_self_profile_change(&self) {
        if let Ok(mut slot) = self.last_self_profile.lock() {
            *slot = Some(Instant::now());
        }
    }

    fn profile_change_was_self(&self) -> bool {
        self.last_self_profile
            .lock()
            .ok()
            .and_then(|slot| *slot)
            .is_some_and(|at| at.elapsed() < self.profile_signal_window)
    }

    pub(crate) fn set_resuming(&self, resuming: bool) {
        self.resuming.store(resuming, Ordering::SeqCst);
    }

    pub(crate) fn is_resuming(&self) -> bool {
        self.resuming.load(Ordering::SeqCst)
    }

    async fn authorize(&self, sender: &str) -> Result<(), ServiceError> {
        if sender.is_empty() || !self.authorizer.authorize(sender).await {
            return Err(ServiceError::Denied);
        }
        Ok(())
    }

    async fn authorize_power(&self, sender: &str) -> Result<(), ServiceError> {
        if sender.is_empty()
            || !self
                .authorizer
                .authorize_action(sender, POLKIT_POWER_ACTION)
                .await
        {
            return Err(ServiceError::Denied);
        }
        Ok(())
    }

    pub async fn get_state(&self) -> Result<State, ServiceError> {
        let limits = self.sysfs.power_limits().map_err(io_error)?;
        let profile = self
            .sysfs
            .profile()
            .map(|p| p.as_str().to_owned())
            .unwrap_or_default();
        let charge_limit = self.sysfs.charge_limit().unwrap_or(0);
        let inner = self.inner.lock().await;
        let active_preset = inner
            .config
            .active
            .as_deref()
            .filter(|name| inner.config.preset(name).is_some())
            .unwrap_or("")
            .to_owned();
        Ok(State {
            limits: limits.iter().map(|l| LimitDto::from(*l)).collect(),
            profile,
            charge_limit,
            presets: inner.config.presets.iter().map(PresetDto::from).collect(),
            active_preset,
        })
    }

    pub async fn get_fan_state(&self) -> Result<FanStateDto, ServiceError> {
        let _hardware = self.hardware.lock().await;
        let inner = self.inner.lock().await;
        let available = self.sysfs.has_fan_curve();
        let configured_mode = inner.config.fan.mode;
        let enabled = available && self.sysfs.fan_curve_enabled().unwrap_or(false);
        let mode = if configured_mode != FanMode::Auto && !enabled {
            FanMode::Auto
        } else {
            configured_mode
        };
        let custom = enforce_fan_safety(inner.config.fan.custom);
        let active_points = if available {
            match mode.points(custom) {
                Some(points) => points.to_vec(),
                None => self
                    .sysfs
                    .fan_points()
                    .map(|points| points.to_vec())
                    .unwrap_or_default(),
            }
        } else {
            Vec::new()
        };
        Ok(FanStateDto {
            available,
            mode: mode.as_str().to_owned(),
            active_points,
            custom_points: custom.to_vec(),
        })
    }

    pub async fn set_fan_mode(&self, sender: &str, mode: &str) -> Result<(), ServiceError> {
        self.authorize(sender).await?;
        let mode: FanMode = mode.parse().map_err(io_error)?;
        let _hardware = self.hardware.lock().await;
        let mut inner = self.inner.lock().await;
        if !self.sysfs.has_fan_curve() {
            return Err(ServiceError::InvalidInput(
                "Không hỗ trợ đường cong quạt".into(),
            ));
        }
        let mut config = inner.config.clone();
        match mode.points(config.fan.custom) {
            Some(points) => {
                let applied = self.sysfs.set_fan_curve(points).map_err(io_error)?;
                if mode == FanMode::Custom {
                    config.fan.custom = applied;
                }
            }
            None => self.sysfs.disable_fan_curve().map_err(io_error)?,
        }
        config.fan.mode = mode;
        config.fan.sanitize();
        if let Err(err) = config.save(&self.config_path) {
            if mode != FanMode::Auto {
                let _ = self.sysfs.disable_fan_curve();
            }
            return Err(io_error(err));
        }
        inner.config = config;
        Ok(())
    }

    pub async fn set_custom_fan_curve(
        &self,
        sender: &str,
        points: Vec<(u8, u8)>,
    ) -> Result<Vec<(u8, u8)>, ServiceError> {
        self.authorize(sender).await?;
        let points: [(u8, u8); 8] = points
            .try_into()
            .map_err(|_| ServiceError::InvalidInput("cần đúng 8 điểm đường cong quạt".into()))?;
        let safe = enforce_fan_safety(points);
        let _hardware = self.hardware.lock().await;
        let mut inner = self.inner.lock().await;
        if !self.sysfs.has_fan_curve() {
            return Err(ServiceError::InvalidInput(
                "Không hỗ trợ đường cong quạt".into(),
            ));
        }
        self.sysfs.set_fan_curve(safe).map_err(io_error)?;
        let mut config = inner.config.clone();
        config.fan.mode = FanMode::Custom;
        config.fan.custom = safe;
        if let Err(err) = config.save(&self.config_path) {
            let _ = self.sysfs.disable_fan_curve();
            return Err(io_error(err));
        }
        inner.config = config;
        Ok(safe.to_vec())
    }

    fn apply_fan_config(&self, fan: &FanConfig) -> io::Result<()> {
        match fan.points() {
            Some(points) => self.sysfs.set_fan_curve(points).map(|_| ()),
            None => Ok(()),
        }
    }

    /// Re-applies a non-Auto curve after firmware or power-profiles-daemon
    /// reset it when the platform profile changed.
    pub async fn on_external_profile_changed(&self) {
        if self.profile_change_was_self() {
            return;
        }
        if self.inner.lock().await.config.fan.mode == FanMode::Auto {
            return;
        }
        sleep(self.profile_settle).await;
        if self.profile_change_was_self() || self.is_resuming() {
            return;
        }
        let _hardware = self.hardware.lock().await;
        let fan = {
            let inner = self.inner.lock().await;
            if inner.config.fan.mode == FanMode::Auto {
                return;
            }
            inner.config.fan.clone()
        };
        if let Err(err) = self.apply_fan_config(&fan) {
            eprintln!("deckpaneld: reapplying fan curve after profile change failed: {err}");
        }
    }

    pub async fn get_ac_policy(&self) -> Result<AcPolicyDto, ServiceError> {
        let inner = self.inner.lock().await;
        let on_ac = match self.sysfs.on_ac() {
            Some(true) => 1,
            Some(false) => 0,
            None => -1,
        };
        Ok(AcPolicyDto {
            enabled: inner.config.ac_policy.enabled,
            ac_preset: inner.config.ac_policy.ac_preset.clone().unwrap_or_default(),
            battery_preset: inner
                .config
                .ac_policy
                .battery_preset
                .clone()
                .unwrap_or_default(),
            on_ac,
        })
    }

    pub async fn set_ac_policy(
        &self,
        sender: &str,
        enabled: bool,
        ac_preset: &str,
        battery_preset: &str,
    ) -> Result<(), ServiceError> {
        self.authorize(sender).await?;
        let _hardware = self.hardware.lock().await;
        let mut inner = self.inner.lock().await;
        let mut config = inner.config.clone();
        let parse = |name: &str| -> Result<Option<String>, ServiceError> {
            let name = name.trim();
            if name.is_empty() {
                Ok(None)
            } else if config.preset(name).is_some() {
                Ok(Some(name.to_owned()))
            } else {
                Err(ServiceError::InvalidInput(format!(
                    "unknown preset: {name}"
                )))
            }
        };
        let ac = parse(ac_preset)?;
        let battery = parse(battery_preset)?;
        config.ac_policy = AcPolicyConfig {
            enabled,
            ac_preset: ac,
            battery_preset: battery,
        };
        config.save(&self.config_path).map_err(io_error)?;
        inner.config = config;
        // Turning the policy off/on or changing its presets must not reuse a
        // source state handled by an earlier configuration.
        inner.last_on_ac = None;
        Ok(())
    }

    pub fn on_ac(&self) -> Option<bool> {
        self.sysfs.on_ac()
    }

    pub async fn get_tuning_state(&self) -> Result<TuningStateDto, ServiceError> {
        let (configured_boost, configured_gpu) = {
            let inner = self.inner.lock().await;
            (inner.config.cpu_boost, inner.config.gpu_clock_mhz)
        };
        let cpu_boost_supported = self.sysfs.cpu_boost_supported();
        let cpu_boost = if cpu_boost_supported {
            self.sysfs
                .cpu_boost()
                .unwrap_or_else(|_| configured_boost.unwrap_or(false))
        } else {
            false
        };

        let gpu_supported = self.sysfs.gpu_supported();
        let range = if gpu_supported {
            self.sysfs.gpu_clock_range().ok()
        } else {
            None
        };
        let gpu_manual = if gpu_supported {
            self.sysfs.gpu_manual().unwrap_or(false)
        } else {
            false
        };
        let live_clock = if gpu_supported {
            self.sysfs.gpu_clock_mhz().ok()
        } else {
            None
        };
        let gpu_clock_mhz = live_clock
            .or(if gpu_manual { configured_gpu } else { None })
            .unwrap_or(0);
        let (gpu_min_mhz, gpu_max_mhz) = range.unwrap_or((0, 0));
        Ok(TuningStateDto {
            cpu_boost_supported,
            cpu_boost,
            gpu_supported,
            gpu_manual,
            gpu_clock_mhz,
            gpu_min_mhz,
            gpu_max_mhz,
        })
    }

    pub async fn set_cpu_boost(&self, sender: &str, enabled: bool) -> Result<(), ServiceError> {
        self.authorize(sender).await?;
        let _hardware = self.hardware.lock().await;
        let mut inner = self.inner.lock().await;
        if !self.sysfs.cpu_boost_supported() {
            return Err(ServiceError::InvalidInput("Không hỗ trợ CPU Boost".into()));
        }
        self.sysfs.set_cpu_boost(enabled).map_err(io_error)?;
        let mut config = inner.config.clone();
        config.cpu_boost = Some(enabled);
        config.save(&self.config_path).map_err(io_error)?;
        inner.config = config;
        Ok(())
    }

    pub async fn set_gpu_clock(&self, sender: &str, mhz: u32) -> Result<u32, ServiceError> {
        self.authorize(sender).await?;
        let _hardware = self.hardware.lock().await;
        let mut inner = self.inner.lock().await;
        if !self.sysfs.gpu_supported() {
            return Err(ServiceError::InvalidInput(
                "Không hỗ trợ khoá xung GPU".into(),
            ));
        }
        let applied = self.sysfs.set_gpu_clock(mhz).map_err(io_error)?;
        let mut config = inner.config.clone();
        config.gpu_clock_mhz = (applied > 0).then_some(applied);
        config.save(&self.config_path).map_err(io_error)?;
        inner.config = config;
        Ok(applied)
    }

    /// Applies the AC or battery preset when the confirmed power source flips.
    pub async fn on_power_source_changed(&self, on_ac: bool) -> Result<(), ServiceError> {
        if self.is_resuming() {
            return Ok(());
        }
        let _hardware = self.hardware.lock().await;
        let mut inner = self.inner.lock().await;
        if !inner.config.ac_policy.enabled || inner.last_on_ac == Some(on_ac) {
            return Ok(());
        }
        inner.last_on_ac = Some(on_ac);
        let name = if on_ac {
            inner.config.ac_policy.ac_preset.clone()
        } else {
            inner.config.ac_policy.battery_preset.clone()
        };
        let Some(name) = name else {
            return Ok(());
        };
        let Some(preset) = inner.config.preset(&name).cloned() else {
            return Ok(());
        };
        let applied = self.apply_preset_locked(&preset, &inner).await?;
        inner.config.active = Some(preset.name);
        inner.config.last_watts = Some(applied);
        inner.config.last_profile = Some(preset.profile);
        inner.config.save(&self.config_path).map_err(io_error)?;
        Ok(())
    }

    pub async fn set_tdp(&self, sender: &str, watts: u32) -> Result<(u32, u32, u32), ServiceError> {
        self.set_limits(sender, Watts::flat(watts)).await
    }

    pub async fn set_power_limits(
        &self,
        sender: &str,
        spl: u32,
        sppt: u32,
        fppt: u32,
    ) -> Result<(u32, u32, u32), ServiceError> {
        self.set_limits(sender, Watts { spl, sppt, fppt }).await
    }

    async fn set_limits(
        &self,
        sender: &str,
        watts: Watts,
    ) -> Result<(u32, u32, u32), ServiceError> {
        self.authorize(sender).await?;
        let _hardware = self.hardware.lock().await;
        let mut inner = self.inner.lock().await;
        let applied = self.sysfs.set_power_limits(watts).map_err(io_error)?;
        inner.config.active = None;
        inner.config.last_watts = Some(applied);
        inner.config.save(&self.config_path).map_err(io_error)?;
        Ok((applied.spl, applied.sppt, applied.fppt))
    }

    pub async fn set_profile(&self, sender: &str, profile: &str) -> Result<(), ServiceError> {
        self.authorize(sender).await?;
        let profile: Profile = profile.parse().map_err(io_error)?;
        let _hardware = self.hardware.lock().await;
        let mut inner = self.inner.lock().await;
        // The firmware may reset limits on a profile change: remember what is set now.
        let limits = self.sysfs.power_limits().ok().map(|limits| Watts {
            spl: limits[0].current,
            sppt: limits[1].current,
            fppt: limits[2].current,
        });
        self.mark_self_profile_change();
        self.profile.set_profile(profile).await.map_err(io_error)?;
        sleep(self.profile_settle).await;
        let mut result = Ok(());
        if let Some(limits) = limits
            && let Err(err) = self.sysfs.set_power_limits(limits)
        {
            result = Err(io_error(err));
        }
        // Re-read the config while still under the hardware lock so a curve
        // edited during the settle delay is never replaced by a stale clone.
        let fan = inner.config.fan.clone();
        // Changing profile disables the custom curve in the EC; put it back.
        if let Err(err) = self.apply_fan_config(&fan) {
            eprintln!("deckpaneld: reapplying fan curve after profile change failed: {err}");
        }
        result?;
        inner.config.active = None;
        inner.config.last_profile = Some(profile);
        inner.config.save(&self.config_path).map_err(io_error)?;
        Ok(())
    }

    pub async fn set_charge_limit(&self, sender: &str, percent: u8) -> Result<(), ServiceError> {
        self.authorize(sender).await?;
        if !CHARGE_LIMIT_RANGE.contains(&percent) {
            return Err(ServiceError::InvalidInput(format!(
                "charge limit must be {}..={}",
                CHARGE_LIMIT_RANGE.start(),
                CHARGE_LIMIT_RANGE.end()
            )));
        }
        let _hardware = self.hardware.lock().await;
        let mut inner = self.inner.lock().await;
        self.sysfs.set_charge_limit(percent).map_err(io_error)?;
        inner.config.charge_limit = Some(percent);
        inner.config.save(&self.config_path).map_err(io_error)?;
        Ok(())
    }

    pub async fn apply_preset(&self, sender: &str, name: &str) -> Result<(), ServiceError> {
        self.authorize(sender).await?;
        let _hardware = self.hardware.lock().await;
        let mut inner = self.inner.lock().await;
        let preset = inner
            .config
            .preset(name)
            .cloned()
            .ok_or_else(|| ServiceError::InvalidInput(format!("unknown preset: {name}")))?;
        let applied = self.apply_preset_locked(&preset, &inner).await?;
        inner.config.active = Some(preset.name);
        inner.config.last_watts = Some(applied);
        inner.config.last_profile = Some(preset.profile);
        inner.config.save(&self.config_path).map_err(io_error)?;
        Ok(())
    }

    async fn apply_preset_locked(
        &self,
        preset: &Preset,
        inner: &Inner,
    ) -> Result<Watts, ServiceError> {
        // Profile first: the firmware may reset limits and the fan curve.
        self.mark_self_profile_change();
        self.profile
            .set_profile(preset.profile)
            .await
            .map_err(io_error)?;
        sleep(self.profile_settle).await;
        let mut result = Ok(());
        let mut applied = Watts::flat(0);
        match self.sysfs.set_power_limits(preset.watts) {
            Ok(watts) => applied = watts,
            Err(err) => result = Err(io_error(err)),
        }
        // Read the latest stored fan config while the hardware lock is held.
        if let Err(err) = self.apply_fan_config(&inner.config.fan) {
            eprintln!("deckpaneld: reapplying fan curve after preset failed: {err}");
        }
        result.map(|()| applied)
    }

    pub async fn save_preset(&self, sender: &str, preset: PresetDto) -> Result<(), ServiceError> {
        self.authorize(sender).await?;
        let preset = Preset::try_from(preset).map_err(io_error)?;
        let _hardware = self.hardware.lock().await;
        let mut inner = self.inner.lock().await;
        let mut config = inner.config.clone();
        config.upsert(preset).map_err(io_error)?;
        config.save(&self.config_path).map_err(io_error)?;
        inner.config = config;
        Ok(())
    }

    pub async fn delete_preset(&self, sender: &str, name: &str) -> Result<(), ServiceError> {
        self.authorize(sender).await?;
        let _hardware = self.hardware.lock().await;
        let mut inner = self.inner.lock().await;
        let mut config = inner.config.clone();
        config.remove(name).map_err(io_error)?;
        config.save(&self.config_path).map_err(io_error)?;
        inner.config = config;
        Ok(())
    }

    pub async fn set_input_intercept(
        &self,
        sender: &str,
        enabled: bool,
    ) -> Result<(), ServiceError> {
        self.authorize(sender).await?;
        let mut owners = self.owners.lock().await;
        if !enabled {
            if !owners.panel.remove(sender) || !owners.panel.is_empty() {
                return Ok(());
            }
            return self.settle(&owners).await.map_err(io_error);
        }
        self.intercept.set_intercept(true).await.map_err(io_error)?;
        owners.panel.insert(sender.to_owned());
        // The caller may have left while we were working.
        if !self.intercept.client_alive(sender).await {
            self.release(&mut owners, sender).await.map_err(io_error)?;
        }
        Ok(())
    }

    /// Keeps the panel button working while the caller stays connected. Calling
    /// again re-applies the current state.
    pub async fn set_hotkey(&self, sender: &str, enabled: bool) -> Result<(), ServiceError> {
        self.authorize(sender).await?;
        let mut owners = self.owners.lock().await;
        if enabled {
            owners.hotkey.insert(sender.to_owned());
            if !self.intercept.client_alive(sender).await {
                owners.hotkey.remove(sender);
            }
        } else if !owners.hotkey.remove(sender) {
            return Ok(());
        }
        self.settle(&owners).await.map_err(io_error)
    }

    /// Puts InputPlumber in the mode the remaining owners need.
    async fn settle(&self, owners: &Owners) -> io::Result<()> {
        if !owners.panel.is_empty() {
            self.intercept.set_intercept(true).await
        } else if !owners.hotkey.is_empty() {
            self.intercept.watch_hotkey().await
        } else {
            self.intercept.set_intercept(false).await
        }
    }

    async fn release(&self, owners: &mut Owners, name: &str) -> io::Result<()> {
        let panel = owners.panel.remove(name);
        let hotkey = owners.hotkey.remove(name);
        if (panel || hotkey) && owners.panel.is_empty() {
            self.settle(owners).await
        } else {
            Ok(())
        }
    }

    /// Applies the state again after InputPlumber restarted or the system resumed.
    pub async fn rearm_intercept(&self) -> io::Result<()> {
        let owners = self.owners.lock().await;
        if owners.panel.is_empty() && owners.hotkey.is_empty() {
            return Ok(());
        }
        self.settle(&owners).await
    }

    /// Called when a bus name loses its owner.
    pub async fn on_name_owner_changed(&self, name: &str, new_owner: &str) -> io::Result<()> {
        if !new_owner.is_empty() {
            return Ok(());
        }
        let mut owners = self.owners.lock().await;
        self.release(&mut owners, name).await
    }

    /// Releases owners that left while nobody was watching the bus.
    pub async fn sweep_intercept_owners(&self) -> io::Result<()> {
        let mut owners = self.owners.lock().await;
        let names: Vec<String> = owners.panel.union(&owners.hotkey).cloned().collect();
        for name in names {
            if !self.intercept.client_alive(&name).await {
                self.release(&mut owners, &name).await?;
            }
        }
        Ok(())
    }

    /// Clears interception left behind by a previous daemon that did not exit cleanly.
    pub async fn reset_intercept(&self) -> io::Result<()> {
        self.intercept.set_intercept(false).await
    }

    /// Reads logind's inhibitor list for the UI (no authorization needed).
    pub async fn list_inhibitors(&self) -> Result<Vec<InhibitorDto>, ServiceError> {
        self.power.list_inhibitors().await.map_err(io_error)
    }

    /// Sleeps, reboots or powers off through logind with `SD_LOGIND_SKIP_INHIBITORS`.
    pub async fn power_action(&self, sender: &str, action: &str) -> Result<(), ServiceError> {
        self.authorize_power(sender).await?;
        let action = PowerAction::parse(action)
            .ok_or_else(|| ServiceError::InvalidInput(format!("unknown power action: {action}")))?;

        if action != PowerAction::Suspend {
            let update_inhibitor = self
                .power
                .list_inhibitors()
                .await
                .unwrap_or_default()
                .iter()
                .any(is_update_inhibitor);
            if self.update_lock.exists() || update_inhibitor {
                return Err(ServiceError::Failed(
                    "Không thể khởi động lại hoặc tắt máy khi đang cập nhật".into(),
                ));
            }
        }

        // Hand the gamepad back before logind puts the machine to sleep.
        let mut owners = self.owners.lock().await;
        if let Err(err) = self.release(&mut owners, sender).await {
            eprintln!("deckpaneld: releasing input intercept before power action failed: {err}");
        }
        drop(owners);
        self.power.power(action).await.map_err(io_error)
    }

    /// Re-applies the active preset or the last manual settings after boot or
    /// resume, without asking polkit. Each step is best-effort so one failure
    /// does not skip the later ones.
    pub async fn restore_all(&self) -> Result<(), ServiceError> {
        let _hardware = self.hardware.lock().await;
        let (
            ac_preset,
            preset,
            last_profile,
            last_watts,
            charge_limit,
            fan,
            cpu_boost,
            gpu_clock_mhz,
            on_ac,
            ac_enabled,
        ) = {
            let inner = self.inner.lock().await;
            let on_ac = self.sysfs.on_ac();
            let ac_enabled = inner.config.ac_policy.enabled;
            let ac_preset = if ac_enabled && on_ac.is_some() {
                let name = match on_ac {
                    Some(true) => inner.config.ac_policy.ac_preset.as_deref(),
                    Some(false) => inner.config.ac_policy.battery_preset.as_deref(),
                    None => None,
                };
                name.and_then(|name| inner.config.preset(name).cloned())
            } else {
                None
            };
            let preset = inner
                .config
                .active
                .as_deref()
                .and_then(|name| inner.config.preset(name).cloned());
            (
                ac_preset,
                preset,
                inner.config.last_profile,
                inner.config.last_watts,
                inner.config.charge_limit,
                inner.config.fan.clone(),
                inner.config.cpu_boost,
                inner.config.gpu_clock_mhz,
                on_ac,
                ac_enabled,
            )
        };

        // 1. The AC policy may pick a different preset for the current source.
        let target_preset = ac_preset.as_ref().or(preset.as_ref());

        // 2. Platform profile.
        let target_profile = target_preset.map(|preset| preset.profile).or(last_profile);
        let mut profile_settled = false;
        if let Some(profile) = target_profile {
            self.mark_self_profile_change();
            match self.profile.set_profile(profile).await {
                Ok(()) => profile_settled = true,
                Err(err) => {
                    eprintln!("deckpaneld: restoring profile after startup/resume failed: {err}");
                }
            }
        }
        // 3. Give firmware and EC time to settle after the profile change.
        if profile_settled {
            sleep(self.profile_settle).await;
        }
        // 4. Power limits.
        let target_watts = target_preset.map(|preset| preset.watts).or(last_watts);
        let mut applied_watts = None;
        if let Some(watts) = target_watts {
            match self.sysfs.set_power_limits(watts) {
                Ok(applied) => applied_watts = Some(applied),
                Err(err) => {
                    eprintln!(
                        "deckpaneld: restoring power limits after startup/resume failed: {err}"
                    );
                }
            }
        }
        // 5. Fan curve (after the profile settle).
        if let Err(err) = self.apply_fan_config(&fan) {
            eprintln!("deckpaneld: restoring fan curve after startup/resume failed: {err}");
        }
        // 6. Charge limit.
        if let Some(percent) = charge_limit
            && let Err(err) = self.sysfs.set_charge_limit(percent)
        {
            eprintln!("deckpaneld: restoring charge limit after startup/resume failed: {err}");
        }
        // 7. CPU boost.
        if let Some(enabled) = cpu_boost
            && let Err(err) = self.sysfs.set_cpu_boost(enabled)
        {
            eprintln!("deckpaneld: restoring CPU boost after startup/resume failed: {err}");
        }
        // 8. GPU clock lock (the core clamps live and rolls back to auto on error).
        if let Some(mhz) = gpu_clock_mhz
            && let Err(err) = self.sysfs.set_gpu_clock(mhz)
        {
            eprintln!("deckpaneld: restoring GPU clock after startup/resume failed: {err}");
        }

        if ac_enabled && let Some(on_ac) = on_ac {
            let mut inner = self.inner.lock().await;
            inner.last_on_ac = Some(on_ac);
            if let Some(preset) = &ac_preset {
                inner.config.active = Some(preset.name.clone());
                inner.config.last_watts = Some(applied_watts.unwrap_or(preset.watts));
                inner.config.last_profile = Some(preset.profile);
                if let Err(err) = inner.config.save(&self.config_path) {
                    eprintln!("deckpaneld: saving AC policy preset failed: {err}");
                }
            }
        }
        Ok(())
    }

    /// Releases InputPlumber intercept mode and returns the fan to firmware
    /// automatic on daemon shutdown.
    pub async fn shutdown(&self) -> io::Result<()> {
        let intercept_result = {
            let mut owners = self.owners.lock().await;
            if owners.panel.is_empty() && owners.hotkey.is_empty() {
                Ok(())
            } else {
                *owners = Owners::default();
                self.intercept.set_intercept(false).await
            }
        };
        let _hardware = self.hardware.lock().await;
        let fan_mode = {
            let inner = self.inner.lock().await;
            inner.config.fan.mode
        };
        let fan_result = if fan_mode != FanMode::Auto {
            self.sysfs.disable_fan_curve()
        } else {
            Ok(())
        };
        // Only reset the OD table when the GPU is actually in manual mode;
        // writing r/c while "auto" returns EINVAL on real amdgpu.
        let gpu_result = if self.sysfs.gpu_supported()
            && self.sysfs.gpu_manual().unwrap_or(false)
        {
            self.sysfs.gpu_set_auto()
        } else {
            Ok(())
        };
        intercept_result.and(fan_result).and(gpu_result)
    }
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        path::{Path, PathBuf},
        sync::{
            Arc, Mutex as StdMutex,
            atomic::{AtomicU64, Ordering},
        },
    };

    use deckpanel_core::{LIMITS, PowerLimit};

    use super::*;
    use crate::traits::BoxFuture;

    static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "deckpaneld-test-{}-{}",
                std::process::id(),
                NEXT_DIR.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&path).unwrap();
            Self { path }
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn write_file(root: &Path, rel: &str, contents: &str) {
        let path = root.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, contents).unwrap();
    }

    fn fake_sysfs(root: &Path) {
        let base = "class/firmware-attributes/asus-armoury/attributes";
        for name in LIMITS {
            let dir = format!("{base}/{name}");
            write_file(root, &format!("{dir}/current_value"), "12\n");
            write_file(root, &format!("{dir}/min_value"), "5\n");
            write_file(root, &format!("{dir}/max_value"), "30\n");
        }
        write_file(root, "firmware/acpi/platform_profile", "balanced\n");
        write_file(
            root,
            "class/power_supply/BAT0/charge_control_end_threshold",
            "80\n",
        );
        write_file(root, "class/power_supply/AC0/online", "0\n");
        let fan = "class/hwmon/hwmon7";
        write_file(root, &format!("{fan}/name"), "asus_custom_fan_curve\n");
        for ch in ["pwm1", "pwm2"] {
            write_file(root, &format!("{fan}/{ch}_enable"), "2\n");
            for n in 1..=8 {
                write_file(root, &format!("{fan}/{ch}_auto_point{n}_temp"), "40\n");
                write_file(root, &format!("{fan}/{ch}_auto_point{n}_pwm"), "0\n");
            }
        }
        write_file(root, "devices/system/cpu/cpufreq/boost", "1\n");
        let gpu = "class/drm/card1/device";
        write_file(
            root,
            &format!("{gpu}/power_dpm_force_performance_level"),
            "auto\n",
        );
        write_file(
            root,
            &format!("{gpu}/pp_od_clk_voltage"),
            "OD_SCLK:\n0: 800Mhz\n1: 2700Mhz\nOD_RANGE:\nSCLK: 800Mhz 2700Mhz\n",
        );
    }

    fn gpu_level(root: &Path) -> String {
        fs::read_to_string(root.join("class/drm/card1/device/power_dpm_force_performance_level"))
            .unwrap()
            .trim()
            .to_owned()
    }

    const REAL_OD: &str = "OD_SCLK:\n0: 800Mhz\n1: 2700Mhz\nOD_RANGE:\nSCLK: 800Mhz 2700Mhz\n";

    fn fan_enable(root: &Path, ch: &str) -> String {
        fs::read_to_string(root.join(format!("class/hwmon/hwmon7/{ch}_enable")))
            .unwrap()
            .trim()
            .to_owned()
    }

    fn fan_pwm(root: &Path, ch: &str, n: usize) -> u8 {
        fs::read_to_string(root.join(format!("class/hwmon/hwmon7/{ch}_auto_point{n}_pwm")))
            .unwrap()
            .trim()
            .parse()
            .unwrap()
    }

    struct MockAuth {
        allow: bool,
        calls: Arc<StdMutex<Vec<String>>>,
        power_calls: Arc<StdMutex<Vec<String>>>,
    }

    impl Authorizer for MockAuth {
        fn authorize<'a>(&'a self, sender: &'a str) -> BoxFuture<'a, bool> {
            let sender = sender.to_owned();
            let calls = self.calls.clone();
            let allow = self.allow;
            Box::pin(async move {
                calls.lock().unwrap().push(sender);
                allow
            })
        }

        fn authorize_action<'a>(&'a self, sender: &'a str, action: &'a str) -> BoxFuture<'a, bool> {
            let entry = format!("{action}:{sender}");
            let calls = self.power_calls.clone();
            let allow = self.allow;
            Box::pin(async move {
                calls.lock().unwrap().push(entry);
                allow
            })
        }
    }

    struct MockProfile {
        calls: Arc<StdMutex<Vec<Profile>>>,
        sysfs: Sysfs,
        /// Simulates firmware wiping limits when the profile changes.
        reset_to: Option<Watts>,
    }

    impl ProfileBackend for MockProfile {
        fn set_profile<'a>(&'a self, profile: Profile) -> BoxFuture<'a, io::Result<()>> {
            let calls = self.calls.clone();
            let sysfs = self.sysfs.clone();
            let reset_to = self.reset_to;
            Box::pin(async move {
                calls.lock().unwrap().push(profile);
                if let Some(watts) = reset_to {
                    sysfs.set_power_limits(watts)?;
                }
                Ok(())
            })
        }
    }

    struct MockIntercept {
        calls: Arc<StdMutex<Vec<bool>>>,
        armed: Arc<StdMutex<u32>>,
        fail: bool,
    }

    impl InterceptBackend for MockIntercept {
        fn watch_hotkey<'a>(&'a self) -> BoxFuture<'a, io::Result<()>> {
            *self.armed.lock().unwrap() += 1;
            Box::pin(std::future::ready(Ok(())))
        }

        fn set_intercept<'a>(&'a self, enabled: bool) -> BoxFuture<'a, io::Result<()>> {
            let calls = self.calls.clone();
            let fail = self.fail;
            Box::pin(async move {
                calls.lock().unwrap().push(enabled);
                if fail {
                    Err(io::Error::other("InputPlumber unavailable"))
                } else {
                    Ok(())
                }
            })
        }
    }

    struct MockPower {
        inhibitors: Arc<StdMutex<Vec<InhibitorDto>>>,
        calls: Arc<StdMutex<Vec<PowerAction>>>,
    }

    impl PowerBackend for MockPower {
        fn list_inhibitors(&self) -> BoxFuture<'_, io::Result<Vec<InhibitorDto>>> {
            Box::pin(async { Ok(self.inhibitors.lock().unwrap().clone()) })
        }

        fn power<'a>(&'a self, action: PowerAction) -> BoxFuture<'a, io::Result<()>> {
            let calls = self.calls.clone();
            Box::pin(async move {
                calls.lock().unwrap().push(action);
                Ok(())
            })
        }
    }

    struct Env {
        _dir: TempDir,
        sysfs: Sysfs,
        config_path: PathBuf,
        update_lock: PathBuf,
        allow: bool,
        reset_to: Option<Watts>,
        intercept_fail: bool,
        inhibitors: Arc<StdMutex<Vec<InhibitorDto>>>,
        auth_calls: Arc<StdMutex<Vec<String>>>,
        power_auth_calls: Arc<StdMutex<Vec<String>>>,
        profile_calls: Arc<StdMutex<Vec<Profile>>>,
        intercept_calls: Arc<StdMutex<Vec<bool>>>,
        power_calls: Arc<StdMutex<Vec<PowerAction>>>,
        armed: Arc<StdMutex<u32>>,
    }

    impl Env {
        fn new() -> Self {
            let dir = TempDir::new();
            fake_sysfs(dir.path());
            Self {
                sysfs: Sysfs::new(dir.path()),
                config_path: dir.path().join("var/lib/deckpanel/config.toml"),
                update_lock: dir.path().join("var/lib/pacman/db.lck"),
                _dir: dir,
                allow: true,
                reset_to: None,
                intercept_fail: false,
                inhibitors: Arc::new(StdMutex::new(Vec::new())),
                auth_calls: Arc::new(StdMutex::new(Vec::new())),
                power_auth_calls: Arc::new(StdMutex::new(Vec::new())),
                profile_calls: Arc::new(StdMutex::new(Vec::new())),
                intercept_calls: Arc::new(StdMutex::new(Vec::new())),
                power_calls: Arc::new(StdMutex::new(Vec::new())),
                armed: Arc::new(StdMutex::new(0)),
            }
        }

        fn service(&self) -> Service {
            let auth = MockAuth {
                allow: self.allow,
                calls: self.auth_calls.clone(),
                power_calls: self.power_auth_calls.clone(),
            };
            let profile = MockProfile {
                calls: self.profile_calls.clone(),
                sysfs: self.sysfs.clone(),
                reset_to: self.reset_to,
            };
            let intercept = MockIntercept {
                calls: self.intercept_calls.clone(),
                armed: self.armed.clone(),
                fail: self.intercept_fail,
            };
            let power = MockPower {
                inhibitors: self.inhibitors.clone(),
                calls: self.power_calls.clone(),
            };
            Service::load(
                self.sysfs.clone(),
                self.config_path.clone(),
                Box::new(auth),
                Box::new(profile),
                Box::new(intercept),
                Box::new(power),
            )
            .unwrap()
            .with_profile_settle(Duration::ZERO)
            .with_update_lock(self.update_lock.clone())
        }
    }

    fn test_preset() -> PresetDto {
        PresetDto {
            name: "Test".into(),
            spl: 11,
            sppt: 12,
            fppt: 13,
            profile: "balanced".into(),
        }
    }

    fn current_limits(sysfs: &Sysfs) -> [PowerLimit; 3] {
        sysfs.power_limits().unwrap()
    }

    #[test]
    fn unauthorized_changes_are_denied_before_touching_hardware() {
        let mut env = Env::new();
        env.allow = false;
        let service = env.service();
        let err = zbus::block_on(service.set_tdp(":1.9", 20)).unwrap_err();
        assert_eq!(err, ServiceError::Denied);
        assert_eq!(current_limits(&env.sysfs)[0].current, 12);
        assert_eq!(env.auth_calls.lock().unwrap().as_slice(), [":1.9"]);

        // Invalid input is still denied first when authorization fails.
        let err = zbus::block_on(service.set_profile(":1.9", "nonsense")).unwrap_err();
        assert_eq!(err, ServiceError::Denied);
    }

    #[test]
    fn set_tdp_writes_clamped_limits_and_clears_active() {
        let env = Env::new();
        let service = env.service();
        zbus::block_on(service.save_preset(":1.1", test_preset())).unwrap();
        zbus::block_on(service.apply_preset(":1.1", "Test")).unwrap();
        assert_eq!(
            zbus::block_on(service.get_state()).unwrap().active_preset,
            "Test"
        );

        let applied = zbus::block_on(service.set_tdp(":1.1", 100)).unwrap();
        assert_eq!(applied, (30, 30, 30));
        let state = zbus::block_on(service.get_state()).unwrap();
        assert_eq!(state.active_preset, "");
        assert_eq!(state.limits[0].current, 30);

        let applied = zbus::block_on(service.set_power_limits(":1.1", 20, 21, 22)).unwrap();
        assert_eq!(applied, (20, 21, 22));
        assert_eq!(current_limits(&env.sysfs)[2].current, 22);
    }

    #[test]
    fn set_profile_reapplies_last_limits_and_clears_active() {
        let mut env = Env::new();
        env.reset_to = Some(Watts::flat(5));
        let service = env.service();
        zbus::block_on(service.save_preset(":1.1", test_preset())).unwrap();
        zbus::block_on(service.apply_preset(":1.1", "Test")).unwrap();

        zbus::block_on(service.set_profile(":1.1", "performance")).unwrap();
        let calls = env.profile_calls.lock().unwrap().clone();
        assert_eq!(*calls.last().unwrap(), Profile::Performance);
        // The mock wiped limits on profile change; the daemon restored the last ones.
        let limits = current_limits(&env.sysfs);
        assert_eq!(
            (limits[0].current, limits[1].current, limits[2].current),
            (11, 12, 13)
        );
        let state = zbus::block_on(service.get_state()).unwrap();
        assert_eq!(state.active_preset, "");
        assert_eq!(state.profile, "balanced");

        assert_eq!(
            zbus::block_on(service.set_profile(":1.1", "bogus")).unwrap_err(),
            ServiceError::InvalidInput("unknown profile: bogus".into())
        );
    }

    #[test]
    fn apply_preset_sets_profile_before_limits() {
        let mut env = Env::new();
        // Every profile change resets limits, so only limits written after the profile survive.
        env.reset_to = Some(Watts::flat(5));
        let service = env.service();
        zbus::block_on(service.save_preset(":1.1", test_preset())).unwrap();
        zbus::block_on(service.apply_preset(":1.1", "Test")).unwrap();

        assert_eq!(
            env.profile_calls.lock().unwrap().as_slice(),
            [Profile::Balanced]
        );
        let limits = current_limits(&env.sysfs);
        assert_eq!(
            (limits[0].current, limits[1].current, limits[2].current),
            (11, 12, 13)
        );
        let state = zbus::block_on(service.get_state()).unwrap();
        assert_eq!(state.active_preset, "Test");
        assert_eq!(
            zbus::block_on(service.apply_preset(":1.1", "Missing")).unwrap_err(),
            ServiceError::InvalidInput("unknown preset: Missing".into())
        );
    }

    #[test]
    fn save_and_delete_presets_update_config() {
        let env = Env::new();
        let service = env.service();
        zbus::block_on(service.save_preset(":1.1", test_preset())).unwrap();
        let state = zbus::block_on(service.get_state()).unwrap();
        assert!(state.presets.iter().any(|p| p.name == "Test"));

        let bad = PresetDto {
            name: "Bad".into(),
            spl: 10,
            sppt: 10,
            fppt: 10,
            profile: "nope".into(),
        };
        assert_eq!(
            zbus::block_on(service.save_preset(":1.1", bad)).unwrap_err(),
            ServiceError::InvalidInput("unknown profile: nope".into())
        );

        zbus::block_on(service.apply_preset(":1.1", "Test")).unwrap();
        zbus::block_on(service.delete_preset(":1.1", "Test")).unwrap();
        let state = zbus::block_on(service.get_state()).unwrap();
        assert!(!state.presets.iter().any(|p| p.name == "Test"));
        assert_eq!(state.active_preset, "");
    }

    #[test]
    fn charge_limit_is_validated_and_keeps_active_preset() {
        let env = Env::new();
        let service = env.service();
        zbus::block_on(service.save_preset(":1.1", test_preset())).unwrap();
        zbus::block_on(service.apply_preset(":1.1", "Test")).unwrap();

        zbus::block_on(service.set_charge_limit(":1.1", 70)).unwrap();
        assert_eq!(env.sysfs.charge_limit().unwrap(), 70);
        assert_eq!(
            zbus::block_on(service.get_state()).unwrap().active_preset,
            "Test"
        );

        let err = zbus::block_on(service.set_charge_limit(":1.1", 30)).unwrap_err();
        assert!(matches!(err, ServiceError::InvalidInput(_)));
        assert_eq!(env.sysfs.charge_limit().unwrap(), 70);
    }

    #[test]
    fn intercept_releases_when_owner_leaves_or_daemon_shuts_down() {
        let env = Env::new();
        let service = env.service();
        zbus::block_on(service.set_input_intercept(":1.5", true)).unwrap();
        assert_eq!(env.intercept_calls.lock().unwrap().as_slice(), [true]);

        // A different name leaving does not touch intercept.
        zbus::block_on(service.on_name_owner_changed(":1.6", "")).unwrap();
        assert_eq!(env.intercept_calls.lock().unwrap().as_slice(), [true]);

        // Our caller leaving releases it once.
        zbus::block_on(service.on_name_owner_changed(":1.5", "")).unwrap();
        assert_eq!(
            env.intercept_calls.lock().unwrap().as_slice(),
            [true, false]
        );
        zbus::block_on(service.on_name_owner_changed(":1.5", "")).unwrap();
        assert_eq!(
            env.intercept_calls.lock().unwrap().as_slice(),
            [true, false]
        );

        // Re-enable, then daemon shutdown releases it.
        zbus::block_on(service.set_input_intercept(":1.5", true)).unwrap();
        zbus::block_on(service.shutdown()).unwrap();
        assert_eq!(
            env.intercept_calls.lock().unwrap().as_slice(),
            [true, false, true, false]
        );
        zbus::block_on(service.shutdown()).unwrap();
        assert_eq!(
            env.intercept_calls.lock().unwrap().as_slice(),
            [true, false, true, false]
        );
    }

    #[test]
    fn intercept_stays_on_until_the_last_owner_releases_it() {
        let env = Env::new();
        let service = env.service();
        zbus::block_on(service.set_input_intercept(":1.5", true)).unwrap();
        zbus::block_on(service.set_input_intercept(":1.6", true)).unwrap();
        // Neither a stranger nor one of two owners can switch it off.
        zbus::block_on(service.set_input_intercept(":1.9", false)).unwrap();
        zbus::block_on(service.set_input_intercept(":1.5", false)).unwrap();
        assert_eq!(env.intercept_calls.lock().unwrap().as_slice(), [true, true]);
        zbus::block_on(service.set_input_intercept(":1.6", false)).unwrap();
        assert_eq!(
            env.intercept_calls.lock().unwrap().as_slice(),
            [true, true, false]
        );
    }

    #[test]
    fn panel_button_is_watched_whenever_no_panel_is_open() {
        let env = Env::new();
        let service = env.service();
        let armed = || *env.armed.lock().unwrap();
        zbus::block_on(service.set_hotkey(":1.2", true)).unwrap();
        assert_eq!(armed(), 1);
        // An open panel takes the gamepad; closing it goes back to watching.
        zbus::block_on(service.set_input_intercept(":1.5", true)).unwrap();
        zbus::block_on(service.set_hotkey(":1.2", true)).unwrap();
        assert_eq!(armed(), 1);
        zbus::block_on(service.on_name_owner_changed(":1.5", "")).unwrap();
        assert_eq!(armed(), 2);
        // The agent leaving hands the button back.
        zbus::block_on(service.on_name_owner_changed(":1.2", "")).unwrap();
        assert_eq!(env.intercept_calls.lock().unwrap().last(), Some(&false));
        zbus::block_on(service.rearm_intercept()).unwrap();
        assert_eq!(armed(), 2);
    }

    #[test]
    fn intercept_failure_is_reported_and_not_owned() {
        let mut env = Env::new();
        env.intercept_fail = true;
        let service = env.service();
        let err = zbus::block_on(service.set_input_intercept(":1.5", true)).unwrap_err();
        assert!(matches!(err, ServiceError::Failed(_)));
        zbus::block_on(service.shutdown()).unwrap();
        assert_eq!(env.intercept_calls.lock().unwrap().as_slice(), [true]);
    }

    #[test]
    fn restore_all_reapplies_preset_after_startup_or_resume() {
        let env = Env::new();
        {
            let service = env.service();
            zbus::block_on(service.save_preset(":1.1", test_preset())).unwrap();
            zbus::block_on(service.apply_preset(":1.1", "Test")).unwrap();
            let config = Config::load(&env.config_path).unwrap();
            assert_eq!(
                config.last_watts,
                Some(Watts {
                    spl: 11,
                    sppt: 12,
                    fppt: 13
                })
            );
            assert_eq!(config.last_profile, Some(Profile::Balanced));
        }
        // Simulate firmware resetting limits across a reboot/resume.
        env.sysfs.set_power_limits(Watts::flat(5)).unwrap();

        // A fresh daemon instance loads the persisted config and restores the active preset.
        env.profile_calls.lock().unwrap().clear();
        let restored = env.service();
        zbus::block_on(restored.restore_all()).unwrap();
        let state = zbus::block_on(restored.get_state()).unwrap();
        assert_eq!(state.active_preset, "Test");
        assert_eq!(
            env.profile_calls.lock().unwrap().as_slice(),
            [Profile::Balanced]
        );
        let limits = current_limits(&env.sysfs);
        assert_eq!(
            (limits[0].current, limits[1].current, limits[2].current),
            (11, 12, 13)
        );
    }

    #[test]
    fn restore_all_restores_manual_tdp_profile_and_charge_limit() {
        let env = Env::new();
        {
            let service = env.service();
            zbus::block_on(service.set_tdp(":1.1", 18)).unwrap();
            zbus::block_on(service.set_profile(":1.1", "performance")).unwrap();
            zbus::block_on(service.set_charge_limit(":1.1", 70)).unwrap();
        }
        let config = Config::load(&env.config_path).unwrap();
        assert_eq!(config.active, None);
        assert_eq!(config.last_watts, Some(Watts::flat(18)));
        assert_eq!(config.last_profile, Some(Profile::Performance));
        assert_eq!(config.charge_limit, Some(70));

        env.sysfs.set_profile(Profile::LowPower).unwrap();
        env.sysfs.set_power_limits(Watts::flat(5)).unwrap();
        env.sysfs.set_charge_limit(100).unwrap();
        env.profile_calls.lock().unwrap().clear();

        let restored = env.service();
        zbus::block_on(restored.restore_all()).unwrap();
        assert_eq!(
            env.profile_calls.lock().unwrap().as_slice(),
            [Profile::Performance]
        );
        let limits = current_limits(&env.sysfs);
        assert_eq!(
            (limits[0].current, limits[1].current, limits[2].current),
            (18, 18, 18)
        );
        assert_eq!(env.sysfs.charge_limit().unwrap(), 70);
    }

    #[test]
    fn restore_all_continues_after_one_step_fails() {
        let env = Env::new();
        let config = Config {
            last_watts: Some(Watts::flat(18)),
            last_profile: Some(Profile::Performance),
            charge_limit: Some(70),
            ..Default::default()
        };
        config.save(&env.config_path).unwrap();
        // Make power-limit writes fail while the charge threshold stays writable.
        fs::remove_file(
            env._dir
                .path()
                .join("class/firmware-attributes/asus-armoury/attributes/ppt_pl1_spl/max_value"),
        )
        .unwrap();

        let service = env.service();
        zbus::block_on(service.restore_all()).unwrap();
        assert_eq!(
            env.profile_calls.lock().unwrap().as_slice(),
            [Profile::Performance]
        );
        assert_eq!(env.sysfs.charge_limit().unwrap(), 70);
    }

    #[test]
    fn power_denied_does_not_call_backend() {
        let mut env = Env::new();
        env.allow = false;
        let service = env.service();
        let err = zbus::block_on(service.power_action(":1.7", "suspend")).unwrap_err();
        assert_eq!(err, ServiceError::Denied);
        assert!(env.power_calls.lock().unwrap().is_empty());
        assert_eq!(
            env.power_auth_calls.lock().unwrap().as_slice(),
            ["io.github.deckpanel.power::1.7"]
        );
    }

    #[test]
    fn invalid_power_action_is_rejected_before_backend() {
        let env = Env::new();
        let service = env.service();
        for bad in ["", "hibernate", "SUSPEND", " suspend", "suspend ", " rebot"] {
            let err = zbus::block_on(service.power_action(":1.7", bad)).unwrap_err();
            assert!(
                matches!(err, ServiceError::InvalidInput(_)),
                "{bad:?}: {err:?}"
            );
        }
        assert!(env.power_calls.lock().unwrap().is_empty());
        zbus::block_on(service.power_action(":1.7", "power-off")).unwrap();
        assert_eq!(
            env.power_calls.lock().unwrap().as_slice(),
            [PowerAction::PowerOff]
        );
    }

    #[test]
    fn update_lock_blocks_reboot_and_power_off_but_not_suspend() {
        let env = Env::new();
        fs::create_dir_all(env.update_lock.parent().unwrap()).unwrap();
        fs::write(&env.update_lock, "").unwrap();
        let service = env.service();

        for action in ["reboot", "power-off"] {
            let err = zbus::block_on(service.power_action(":1.7", action)).unwrap_err();
            assert!(matches!(err, ServiceError::Failed(_)), "{action}: {err:?}");
        }
        assert!(env.power_calls.lock().unwrap().is_empty());

        zbus::block_on(service.power_action(":1.7", "suspend")).unwrap();
        assert_eq!(
            env.power_calls.lock().unwrap().as_slice(),
            [PowerAction::Suspend]
        );
    }

    #[test]
    fn update_inhibitor_blocks_reboot_but_is_returned_by_list() {
        let env = Env::new();
        *env.inhibitors.lock().unwrap() = vec![InhibitorDto {
            what: "shutdown".into(),
            who: "PackageKit".into(),
            why: "updating packages".into(),
            mode: "block".into(),
            uid: 0,
            pid: 42,
        }];
        let service = env.service();
        let list = zbus::block_on(service.list_inhibitors()).unwrap();
        assert_eq!(list.len(), 1);
        let err = zbus::block_on(service.power_action(":1.7", "reboot")).unwrap_err();
        assert!(matches!(err, ServiceError::Failed(_)));
        assert!(env.power_calls.lock().unwrap().is_empty());
    }

    #[test]
    fn power_releases_the_callers_intercept_before_calling_logind() {
        let env = Env::new();
        let service = env.service();
        zbus::block_on(service.set_input_intercept(":1.7", true)).unwrap();
        zbus::block_on(service.power_action(":1.7", "suspend")).unwrap();
        assert_eq!(
            env.intercept_calls.lock().unwrap().as_slice(),
            [true, false]
        );
        assert_eq!(
            env.power_calls.lock().unwrap().as_slice(),
            [PowerAction::Suspend]
        );
    }

    #[test]
    fn restore_without_active_preset_does_nothing() {
        let env = Env::new();
        let service = env.service();
        zbus::block_on(service.restore_all()).unwrap();
        assert!(env.profile_calls.lock().unwrap().is_empty());
        assert_eq!(current_limits(&env.sysfs)[0].current, 12);
    }

    #[test]
    fn fan_modes_write_both_channels_with_safety_and_auto_returns_firmware() {
        let env = Env::new();
        let service = env.service();
        zbus::block_on(service.set_fan_mode(":1.1", "quiet")).unwrap();
        let state = zbus::block_on(service.get_fan_state()).unwrap();
        assert!(state.available);
        assert_eq!(state.mode, "quiet");
        assert_eq!(state.active_points.len(), 8);
        assert_eq!(fan_enable(env._dir.path(), "pwm1"), "1");
        assert_eq!(fan_enable(env._dir.path(), "pwm2"), "1");
        assert_eq!(
            fan_pwm(env._dir.path(), "pwm2", 8),
            deckpanel_core::fan_pct_to_pwm(100)
        );

        let requested = vec![
            (20, 0),
            (70, 0),
            (75, 0),
            (80, 0),
            (85, 0),
            (90, 0),
            (96, 0),
            (99, 0),
        ];
        let applied = zbus::block_on(service.set_custom_fan_curve(":1.1", requested)).unwrap();
        let expected = deckpanel_core::enforce_fan_safety([
            (20, 0),
            (70, 0),
            (75, 0),
            (80, 0),
            (85, 0),
            (90, 0),
            (96, 0),
            (99, 0),
        ]);
        assert_eq!(applied, expected.to_vec());
        assert_eq!(
            fan_pwm(env._dir.path(), "pwm1", 8),
            deckpanel_core::fan_pct_to_pwm(100)
        );
        let config = Config::load(&env.config_path).unwrap();
        assert_eq!(config.fan.mode, FanMode::Custom);
        assert_eq!(config.fan.custom, expected);

        zbus::block_on(service.set_fan_mode(":1.1", "auto")).unwrap();
        assert_eq!(fan_enable(env._dir.path(), "pwm1"), "3");
        assert_eq!(fan_enable(env._dir.path(), "pwm2"), "3");
        assert_eq!(
            Config::load(&env.config_path).unwrap().fan.mode,
            FanMode::Auto
        );
    }

    #[test]
    fn fan_write_failure_falls_back_auto_and_reports_error() {
        let env = Env::new();
        let bad = env
            ._dir
            .path()
            .join("class/hwmon/hwmon7/pwm2_auto_point8_pwm");
        fs::remove_file(&bad).unwrap();
        fs::create_dir(&bad).unwrap();
        let service = env.service();
        let err = zbus::block_on(service.set_fan_mode(":1.1", "cool")).unwrap_err();
        assert!(matches!(err, ServiceError::Failed(_)));
        assert_eq!(fan_enable(env._dir.path(), "pwm1"), "3");
        assert_eq!(fan_enable(env._dir.path(), "pwm2"), "3");
        assert_eq!(
            Config::load(&env.config_path).unwrap().fan.mode,
            FanMode::Auto
        );
    }

    #[test]
    fn fan_unavailable_returns_clear_error() {
        let env = Env::new();
        fs::remove_dir_all(env._dir.path().join("class/hwmon/hwmon7")).unwrap();
        let service = env.service();
        let state = zbus::block_on(service.get_fan_state()).unwrap();
        assert!(!state.available);
        let err = zbus::block_on(service.set_fan_mode(":1.1", "quiet")).unwrap_err();
        assert!(matches!(err, ServiceError::InvalidInput(_)));
        let err =
            zbus::block_on(service.set_custom_fan_curve(":1.1", vec![(40, 50); 8])).unwrap_err();
        assert!(matches!(err, ServiceError::InvalidInput(_)));
    }

    #[test]
    fn profile_and_preset_changes_reapply_custom_fan_curve() {
        let env = Env::new();
        let service = env.service();
        zbus::block_on(service.save_preset(":1.1", test_preset())).unwrap();
        zbus::block_on(service.set_fan_mode(":1.1", "quiet")).unwrap();
        assert_eq!(fan_enable(env._dir.path(), "pwm1"), "1");

        // Simulate firmware disabling the custom curve on a profile change.
        write_file(env._dir.path(), "class/hwmon/hwmon7/pwm1_enable", "2\n");
        write_file(env._dir.path(), "class/hwmon/hwmon7/pwm2_enable", "2\n");
        zbus::block_on(service.set_profile(":1.1", "performance")).unwrap();
        assert_eq!(fan_enable(env._dir.path(), "pwm1"), "1");

        write_file(env._dir.path(), "class/hwmon/hwmon7/pwm1_enable", "2\n");
        zbus::block_on(service.apply_preset(":1.1", "Test")).unwrap();
        assert_eq!(fan_enable(env._dir.path(), "pwm1"), "1");

        // PPD ActiveProfile signal path re-applies after its settle delay.
        write_file(env._dir.path(), "class/hwmon/hwmon7/pwm1_enable", "2\n");
        let external = env.service();
        zbus::block_on(external.on_external_profile_changed());
        assert_eq!(fan_enable(env._dir.path(), "pwm1"), "1");
    }

    #[test]
    fn own_profile_change_echo_is_ignored_but_external_signal_still_reapplies() {
        let env = Env::new();
        let service = env.service();
        zbus::block_on(service.set_fan_mode(":1.1", "quiet")).unwrap();
        zbus::block_on(service.set_profile(":1.1", "performance")).unwrap();
        assert_eq!(fan_enable(env._dir.path(), "pwm1"), "1");

        // PPD broadcasts ActiveProfile for our own set_profile call; ignore it.
        write_file(env._dir.path(), "class/hwmon/hwmon7/pwm1_enable", "2\n");
        zbus::block_on(service.on_external_profile_changed());
        assert_eq!(fan_enable(env._dir.path(), "pwm1"), "2");

        // A fresh daemon (no own profile write) treats it as external.
        let external = env.service();
        zbus::block_on(external.on_external_profile_changed());
        assert_eq!(fan_enable(env._dir.path(), "pwm1"), "1");

        // With the ignore window disabled, even the same instance re-applies.
        let no_window = env.service().with_profile_signal_window(Duration::ZERO);
        zbus::block_on(no_window.set_fan_mode(":1.1", "cool")).unwrap();
        zbus::block_on(no_window.set_profile(":1.1", "balanced")).unwrap();
        write_file(env._dir.path(), "class/hwmon/hwmon7/pwm1_enable", "2\n");
        zbus::block_on(no_window.on_external_profile_changed());
        assert_eq!(fan_enable(env._dir.path(), "pwm1"), "1");
    }

    #[test]
    fn shutdown_returns_fan_to_auto_even_without_intercept_owners() {
        let env = Env::new();
        let service = env.service();
        zbus::block_on(service.set_fan_mode(":1.1", "cool")).unwrap();
        assert_eq!(fan_enable(env._dir.path(), "pwm1"), "1");
        zbus::block_on(service.shutdown()).unwrap();
        assert_eq!(fan_enable(env._dir.path(), "pwm1"), "3");
        assert_eq!(fan_enable(env._dir.path(), "pwm2"), "3");

        // With intercept owners both are released.
        zbus::block_on(service.set_fan_mode(":1.1", "quiet")).unwrap();
        zbus::block_on(service.set_input_intercept(":1.5", true)).unwrap();
        zbus::block_on(service.shutdown()).unwrap();
        assert_eq!(fan_enable(env._dir.path(), "pwm1"), "3");
        assert_eq!(
            env.intercept_calls.lock().unwrap().as_slice(),
            [true, false]
        );
    }

    #[test]
    fn restore_all_applies_fan_after_profile_and_restores_ac_preset() {
        let env = Env::new();
        {
            let service = env.service();
            zbus::block_on(service.save_preset(":1.1", test_preset())).unwrap();
            zbus::block_on(service.save_preset(
                ":1.1",
                PresetDto {
                    name: "OnBattery".into(),
                    spl: 8,
                    sppt: 8,
                    fppt: 8,
                    profile: "low-power".into(),
                },
            ))
            .unwrap();
            zbus::block_on(service.set_fan_mode(":1.1", "quiet")).unwrap();
            zbus::block_on(service.set_ac_policy(":1.1", true, "Test", "OnBattery")).unwrap();
        }
        write_file(env._dir.path(), "class/power_supply/AC0/online", "1\n");
        write_file(env._dir.path(), "class/hwmon/hwmon7/pwm1_enable", "2\n");
        write_file(env._dir.path(), "class/hwmon/hwmon7/pwm2_enable", "2\n");
        env.profile_calls.lock().unwrap().clear();

        let restored = env.service();
        zbus::block_on(restored.restore_all()).unwrap();
        assert_eq!(
            env.profile_calls.lock().unwrap().as_slice(),
            [Profile::Balanced]
        );
        let limits = current_limits(&env.sysfs);
        assert_eq!(
            (limits[0].current, limits[1].current, limits[2].current),
            (11, 12, 13)
        );
        assert_eq!(fan_enable(env._dir.path(), "pwm1"), "1");
        assert_eq!(fan_enable(env._dir.path(), "pwm2"), "1");
        let state = zbus::block_on(restored.get_state()).unwrap();
        assert_eq!(state.active_preset, "Test");

        // Resume on battery picks the battery preset.
        write_file(env._dir.path(), "class/power_supply/AC0/online", "0\n");
        env.profile_calls.lock().unwrap().clear();
        zbus::block_on(restored.restore_all()).unwrap();
        assert_eq!(
            env.profile_calls.lock().unwrap().as_slice(),
            [Profile::LowPower]
        );
        let state = zbus::block_on(restored.get_state()).unwrap();
        assert_eq!(state.active_preset, "OnBattery");
        assert_eq!((current_limits(&env.sysfs)[0].current,), (8,));
    }

    #[test]
    fn power_source_change_applies_presets_fan_and_saves_active() {
        let env = Env::new();
        let service = env.service();
        zbus::block_on(service.save_preset(":1.1", test_preset())).unwrap();
        zbus::block_on(service.save_preset(
            ":1.1",
            PresetDto {
                name: "OnBattery".into(),
                spl: 8,
                sppt: 8,
                fppt: 8,
                profile: "low-power".into(),
            },
        ))
        .unwrap();
        zbus::block_on(service.set_fan_mode(":1.1", "cool")).unwrap();
        zbus::block_on(service.set_ac_policy(":1.1", true, "Test", "OnBattery")).unwrap();

        write_file(env._dir.path(), "class/power_supply/AC0/online", "1\n");
        write_file(env._dir.path(), "class/hwmon/hwmon7/pwm1_enable", "2\n");
        env.profile_calls.lock().unwrap().clear();
        zbus::block_on(service.on_power_source_changed(true)).unwrap();
        assert_eq!(
            env.profile_calls.lock().unwrap().as_slice(),
            [Profile::Balanced]
        );
        assert_eq!(fan_enable(env._dir.path(), "pwm1"), "1");
        assert_eq!(
            zbus::block_on(service.get_state()).unwrap().active_preset,
            "Test"
        );
        assert_eq!(
            Config::load(&env.config_path).unwrap().active.as_deref(),
            Some("Test")
        );

        // Same source again is ignored (no extra profile write).
        zbus::block_on(service.on_power_source_changed(true)).unwrap();
        assert_eq!(env.profile_calls.lock().unwrap().len(), 1);

        write_file(env._dir.path(), "class/power_supply/AC0/online", "0\n");
        env.profile_calls.lock().unwrap().clear();
        zbus::block_on(service.on_power_source_changed(false)).unwrap();
        assert_eq!(
            env.profile_calls.lock().unwrap().as_slice(),
            [Profile::LowPower]
        );
        assert_eq!(
            zbus::block_on(service.get_state()).unwrap().active_preset,
            "OnBattery"
        );

        // Deleting a referenced preset clears it and a later event does nothing.
        zbus::block_on(service.delete_preset(":1.1", "OnBattery")).unwrap();
        assert_eq!(
            Config::load(&env.config_path)
                .unwrap()
                .ac_policy
                .battery_preset,
            None
        );
        env.profile_calls.lock().unwrap().clear();
        zbus::block_on(service.on_power_source_changed(true)).unwrap();
        assert_eq!(
            env.profile_calls.lock().unwrap().as_slice(),
            [Profile::Balanced]
        );
    }

    #[test]
    fn ac_policy_validates_presets_and_reports_live_source() {
        let env = Env::new();
        let service = env.service();
        write_file(env._dir.path(), "class/power_supply/AC0/online", "1\n");
        let err = zbus::block_on(service.set_ac_policy(":1.1", true, "Missing", "")).unwrap_err();
        assert!(matches!(err, ServiceError::InvalidInput(_)));
        let initial = zbus::block_on(service.get_ac_policy()).unwrap();
        assert!(!initial.enabled);
        assert_eq!(initial.on_ac, 1);
        assert_eq!(initial.ac_preset, "");

        zbus::block_on(service.set_ac_policy(":1.1", true, "Silent", "")).unwrap();
        let policy = zbus::block_on(service.get_ac_policy()).unwrap();
        assert!(policy.enabled);
        assert_eq!(policy.ac_preset, "Silent");
        assert_eq!(policy.battery_preset, "");
        write_file(env._dir.path(), "class/power_supply/AC0/online", "0\n");
        assert_eq!(zbus::block_on(service.get_ac_policy()).unwrap().on_ac, 0);
    }

    #[test]
    fn tuning_state_reads_live_hardware_and_applies_settings() {
        let env = Env::new();
        let service = env.service();
        let state = zbus::block_on(service.get_tuning_state()).unwrap();
        assert!(state.cpu_boost_supported);
        assert!(state.cpu_boost);
        assert!(state.gpu_supported);
        assert!(!state.gpu_manual);
        assert_eq!(state.gpu_clock_mhz, 2700);
        assert_eq!((state.gpu_min_mhz, state.gpu_max_mhz), (800, 2700));

        zbus::block_on(service.set_cpu_boost(":1.1", false)).unwrap();
        assert_eq!(
            fs::read_to_string(env._dir.path().join("devices/system/cpu/cpufreq/boost")).unwrap(),
            "0\n"
        );
        assert_eq!(
            Config::load(&env.config_path).unwrap().cpu_boost,
            Some(false)
        );
        assert!(
            !zbus::block_on(service.get_tuning_state())
                .unwrap()
                .cpu_boost
        );

        let applied = zbus::block_on(service.set_gpu_clock(":1.1", 99_000)).unwrap();
        assert_eq!(applied, 2700);
        assert_eq!(gpu_level(env._dir.path()), "manual");
        let config = Config::load(&env.config_path).unwrap();
        assert_eq!(config.gpu_clock_mhz, Some(2700));
        let state = zbus::block_on(service.get_tuning_state()).unwrap();
        assert!(state.gpu_manual);
        assert_eq!(state.gpu_clock_mhz, 2700);

        write_file(
            env._dir.path(),
            "class/drm/card1/device/pp_od_clk_voltage",
            REAL_OD,
        );
        let applied = zbus::block_on(service.set_gpu_clock(":1.1", 0)).unwrap();
        assert_eq!(applied, 0);
        assert_eq!(gpu_level(env._dir.path()), "auto");
        assert_eq!(Config::load(&env.config_path).unwrap().gpu_clock_mhz, None);
    }

    #[test]
    fn tuning_changes_require_authorization_and_supported_hardware() {
        let mut env = Env::new();
        env.allow = false;
        let service = env.service();
        assert_eq!(
            zbus::block_on(service.set_cpu_boost(":1.9", false)).unwrap_err(),
            ServiceError::Denied
        );
        assert_eq!(
            zbus::block_on(service.set_gpu_clock(":1.9", 1500)).unwrap_err(),
            ServiceError::Denied
        );
        assert_eq!(
            fs::read_to_string(env._dir.path().join("devices/system/cpu/cpufreq/boost")).unwrap(),
            "1\n"
        );
        assert_eq!(gpu_level(env._dir.path()), "auto");

        let env = Env::new();
        fs::remove_dir_all(env._dir.path().join("class/drm")).unwrap();
        fs::remove_dir_all(env._dir.path().join("devices/system/cpu/cpufreq")).unwrap();
        let service = env.service();
        let state = zbus::block_on(service.get_tuning_state()).unwrap();
        assert!(!state.cpu_boost_supported);
        assert!(!state.gpu_supported);
        assert!(matches!(
            zbus::block_on(service.set_cpu_boost(":1.1", false)).unwrap_err(),
            ServiceError::InvalidInput(_)
        ));
        assert!(matches!(
            zbus::block_on(service.set_gpu_clock(":1.1", 1500)).unwrap_err(),
            ServiceError::InvalidInput(_)
        ));
    }

    #[test]
    fn restore_all_applies_cpu_boost_and_hand_edited_gpu_clock_after_fan_and_charge() {
        let env = Env::new();
        {
            let service = env.service();
            zbus::block_on(service.set_fan_mode(":1.1", "quiet")).unwrap();
            zbus::block_on(service.set_charge_limit(":1.1", 70)).unwrap();
            zbus::block_on(service.set_cpu_boost(":1.1", false)).unwrap();
        }
        let mut config = Config::load(&env.config_path).unwrap();
        // A hand-edited out-of-range value must still be clamped to OD_RANGE.
        config.gpu_clock_mhz = Some(99_000);
        config.save(&env.config_path).unwrap();

        write_file(env._dir.path(), "class/hwmon/hwmon7/pwm1_enable", "2\n");
        write_file(env._dir.path(), "class/hwmon/hwmon7/pwm2_enable", "2\n");
        write_file(env._dir.path(), "devices/system/cpu/cpufreq/boost", "1\n");
        write_file(
            env._dir.path(),
            "class/drm/card1/device/power_dpm_force_performance_level",
            "auto\n",
        );
        fs::write(
            env._dir
                .path()
                .join("class/drm/card1/device/pp_od_clk_voltage"),
            REAL_OD,
        )
        .unwrap();
        write_file(
            env._dir.path(),
            "class/power_supply/BAT0/charge_control_end_threshold",
            "100\n",
        );

        let restored = env.service();
        zbus::block_on(restored.restore_all()).unwrap();
        assert_eq!(fan_enable(env._dir.path(), "pwm1"), "1");
        assert_eq!(fan_enable(env._dir.path(), "pwm2"), "1");
        assert_eq!(env.sysfs.charge_limit().unwrap(), 70);
        assert_eq!(
            fs::read_to_string(env._dir.path().join("devices/system/cpu/cpufreq/boost")).unwrap(),
            "0\n"
        );
        assert_eq!(gpu_level(env._dir.path()), "manual");
        // The value written is the clamped 2700 MHz, not 99000.
        assert_eq!(
            fs::read_to_string(
                env._dir
                    .path()
                    .join("class/drm/card1/device/pp_od_clk_voltage")
            )
            .unwrap(),
            "c\n"
        );
    }

    #[test]
    fn shutdown_returns_gpu_to_auto() {
        let env = Env::new();
        let service = env.service();
        zbus::block_on(service.set_gpu_clock(":1.1", 1500)).unwrap();
        assert_eq!(gpu_level(env._dir.path()), "manual");
        zbus::block_on(service.shutdown()).unwrap();
        assert_eq!(gpu_level(env._dir.path()), "auto");
        let od = fs::read_to_string(
            env._dir
                .path()
                .join("class/drm/card1/device/pp_od_clk_voltage"),
        )
        .unwrap();
        assert_eq!(od, "c\n");
    }

    #[test]
    fn get_fan_state_reports_auto_when_real_enable_is_not_one() {
        let env = Env::new();
        let service = env.service();
        zbus::block_on(service.set_fan_mode(":1.1", "custom")).unwrap();
        assert_eq!(
            zbus::block_on(service.get_fan_state()).unwrap().mode,
            "custom"
        );
        // Firmware / EC reset the curve behind the daemon's back.
        write_file(env._dir.path(), "class/hwmon/hwmon7/pwm1_enable", "2\n");
        let state = zbus::block_on(service.get_fan_state()).unwrap();
        assert_eq!(state.mode, "auto");
        // Both channels must report 1 to be active.
        write_file(env._dir.path(), "class/hwmon/hwmon7/pwm1_enable", "1\n");
        write_file(env._dir.path(), "class/hwmon/hwmon7/pwm2_enable", "3\n");
        assert_eq!(
            zbus::block_on(service.get_fan_state()).unwrap().mode,
            "auto"
        );
    }

    #[test]
    fn toggling_ac_policy_resets_last_source_and_resume_blocks_ac_watcher() {
        let env = Env::new();
        let service = env.service();
        zbus::block_on(service.save_preset(":1.1", test_preset())).unwrap();
        zbus::block_on(service.save_preset(
            ":1.1",
            PresetDto {
                name: "OnBattery".into(),
                spl: 8,
                sppt: 8,
                fppt: 8,
                profile: "low-power".into(),
            },
        ))
        .unwrap();
        zbus::block_on(service.set_ac_policy(":1.1", true, "Test", "OnBattery")).unwrap();
        write_file(env._dir.path(), "class/power_supply/AC0/online", "1\n");
        zbus::block_on(service.on_power_source_changed(true)).unwrap();
        assert_eq!(env.profile_calls.lock().unwrap().len(), 1);

        // Disable then re-enable with a changed preset; same live source must
        // apply again because the old last_on_ac was cleared.
        zbus::block_on(service.set_ac_policy(":1.1", false, "Test", "OnBattery")).unwrap();
        zbus::block_on(service.set_ac_policy(":1.1", true, "OnBattery", "Test")).unwrap();
        env.profile_calls.lock().unwrap().clear();
        zbus::block_on(service.on_power_source_changed(true)).unwrap();
        assert_eq!(
            env.profile_calls.lock().unwrap().as_slice(),
            [Profile::LowPower]
        );

        // While resuming/settling, an AC watcher event must not write hardware.
        env.profile_calls.lock().unwrap().clear();
        write_file(env._dir.path(), "class/power_supply/AC0/online", "0\n");
        service.set_resuming(true);
        zbus::block_on(service.on_power_source_changed(false)).unwrap();
        assert!(env.profile_calls.lock().unwrap().is_empty());
        assert_eq!(
            Config::load(&env.config_path).unwrap().active.as_deref(),
            Some("OnBattery")
        );
        service.set_resuming(false);
        zbus::block_on(service.on_power_source_changed(false)).unwrap();
        assert_eq!(
            env.profile_calls.lock().unwrap().as_slice(),
            [Profile::Balanced]
        );
    }

    #[test]
    fn restore_all_is_serialized_with_fan_mode_writes() {
        let env = Env::new();
        {
            let service = env.service();
            zbus::block_on(service.set_profile(":1.1", "performance")).unwrap();
            zbus::block_on(service.set_fan_mode(":1.1", "custom")).unwrap();
            zbus::block_on(service.set_power_limits(":1.1", 12, 14, 16)).unwrap();
        }
        write_file(env._dir.path(), "class/hwmon/hwmon7/pwm1_enable", "2\n");
        write_file(env._dir.path(), "class/hwmon/hwmon7/pwm2_enable", "2\n");
        let service = Arc::new(
            env.service()
                .with_profile_settle(Duration::from_millis(200)),
        );
        let restorer = Arc::clone(&service);
        let restore = std::thread::spawn(move || zbus::block_on(restorer.restore_all()).unwrap());
        // Let restore_all enter its profile settle sleep while holding the
        // hardware lock, then race a mode change that must wait for it.
        std::thread::sleep(Duration::from_millis(50));
        let writer = Arc::clone(&service);
        let started = std::time::Instant::now();
        zbus::block_on(writer.set_fan_mode(":1.1", "auto")).unwrap();
        restore.join().unwrap();
        assert!(
            started.elapsed() >= Duration::from_millis(100),
            "fan mode write did not wait for restore_all"
        );
        assert_eq!(fan_enable(env._dir.path(), "pwm1"), "3");
        assert_eq!(fan_enable(env._dir.path(), "pwm2"), "3");
        assert_eq!(
            Config::load(&env.config_path).unwrap().fan.mode,
            FanMode::Auto
        );
    }

    #[test]
    fn shutdown_does_not_touch_gpu_od_when_already_auto() {
        let env = Env::new();
        let od = env
            ._dir
            .path()
            .join("class/drm/card1/device/pp_od_clk_voltage");
        let service = env.service();
        assert_eq!(gpu_level(env._dir.path()), "auto");
        zbus::block_on(service.shutdown()).unwrap();
        assert_eq!(gpu_level(env._dir.path()), "auto");
        assert_eq!(fs::read_to_string(&od).unwrap(), REAL_OD);
    }

    #[test]
    fn gpu_auto_clears_stale_config_even_when_hardware_is_already_auto() {
        let env = Env::new();
        let config = Config {
            gpu_clock_mhz: Some(1500),
            ..Default::default()
        };
        config.save(&env.config_path).unwrap();
        let od = env
            ._dir
            .path()
            .join("class/drm/card1/device/pp_od_clk_voltage");
        let service = env.service();
        // Simulate https://... amdgpu: level is "auto", OD files untouched.
        assert_eq!(zbus::block_on(service.set_gpu_clock(":1.1", 0)).unwrap(), 0);
        assert_eq!(gpu_level(env._dir.path()), "auto");
        assert_eq!(fs::read_to_string(&od).unwrap(), REAL_OD);
        assert_eq!(Config::load(&env.config_path).unwrap().gpu_clock_mhz, None);
    }

    #[test]
    fn failed_gpu_restore_rolls_back_to_auto_without_retrying() {
        use std::os::unix::fs::PermissionsExt;

        let env = Env::new();
        let config = Config {
            gpu_clock_mhz: Some(1500),
            ..Default::default()
        };
        config.save(&env.config_path).unwrap();
        let od = env
            ._dir
            .path()
            .join("class/drm/card1/device/pp_od_clk_voltage");
        let mut perms = fs::metadata(&od).unwrap().permissions();
        perms.set_mode(0o444);
        fs::set_permissions(&od, perms).unwrap();

        let restored = env.service();
        // Restore stays best-effort and reports Ok even when the GPU step fails.
        zbus::block_on(restored.restore_all()).unwrap();
        assert_eq!(gpu_level(env._dir.path()), "auto");
        assert_eq!(fs::read_to_string(&od).unwrap().trim(), REAL_OD.trim());
    }
}
