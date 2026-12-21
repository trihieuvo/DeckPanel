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
    AcPolicyConfig, BatteryLevels, CHARGE_LIMIT_RANGE, Config, FanConfig, FanMode, FirmwareOption,
    Preset, Profile, RGB_DEFAULT_BRIGHTNESS, RgbConfig, RgbEffect, Sysfs, Watts, battery_color,
    enforce_fan_safety,
};
use deckpanel_ipc::{
    AcPolicyDto, FanStateDto, FirmwareStateDto, InhibitorDto, InputMode, InputModeDto, LimitDto,
    POLKIT_POWER_ACTION, PowerAction, PresetDto, RgbStateDto, State, TuningStateDto,
    is_update_inhibitor,
};
use futures_util::lock::Mutex;

use crate::{
    input_mode::{
        CUSTOM_PROFILE_FILENAME, DECK_TARGETS, DEFAULT_PROFILE, GAMEPAD_PROFILE_FILENAME,
        GAMEPAD_TARGETS, MOUSE_TARGETS, classify_mode, ensure_custom_profile,
        ensure_gamepad_profile,
    },
    signals::sleep,
    traits::{
        Authorizer, InputModeBackend, InterceptBackend, KeySender, PowerBackend, ProfileBackend,
    },
    uinput::parse_allowed_key,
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

#[derive(Debug, Clone)]
struct SavedInputMode {
    /// Target device ids (`gamepad`, ...) of the previous state.
    target_ids: Vec<String>,
    /// Exact profile path before entering mouse mode.
    profile_path: String,
}

struct Inner {
    config: Config,
    /// Last power source handled by the AC policy.
    last_on_ac: Option<bool>,
    /// Saved previous InputPlumber state while mouse mode is active.
    input_mode: Option<SavedInputMode>,
    /// Color last sent by the battery effect.
    rgb_battery_color: u32,
}

pub struct Service {
    sysfs: Sysfs,
    config_path: PathBuf,
    authorizer: Box<dyn Authorizer>,
    profile: Box<dyn ProfileBackend>,
    intercept: Box<dyn InterceptBackend>,
    input_mode: Box<dyn InputModeBackend>,
    power: Box<dyn PowerBackend>,
    key_sender: Box<dyn KeySender>,
    custom_profile_path: PathBuf,
    gamepad_profile_path: PathBuf,
    default_profile_path: PathBuf,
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
    #[allow(clippy::too_many_arguments)]
    pub fn load(
        sysfs: Sysfs,
        config_path: PathBuf,
        authorizer: Box<dyn Authorizer>,
        profile: Box<dyn ProfileBackend>,
        intercept: Box<dyn InterceptBackend>,
        input_mode: Box<dyn InputModeBackend>,
        power: Box<dyn PowerBackend>,
        key_sender: Box<dyn KeySender>,
    ) -> io::Result<Self> {
        let config = Config::load(&config_path)?;
        let state_dir = config_path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| std::path::Path::new("."));
        let custom_profile_path = state_dir.join(CUSTOM_PROFILE_FILENAME);
        let gamepad_profile_path = state_dir.join(GAMEPAD_PROFILE_FILENAME);
        let default_profile_path = PathBuf::from(DEFAULT_PROFILE);
        Ok(Self {
            sysfs,
            config_path,
            authorizer,
            profile,
            intercept,
            input_mode,
            power,
            key_sender,
            custom_profile_path,
            gamepad_profile_path,
            default_profile_path,
            update_lock: PathBuf::from("/var/lib/pacman/db.lck"),
            profile_settle: PROFILE_SETTLE,
            hardware: Mutex::new(()),
            owners: Mutex::new(Owners::default()),
            inner: Mutex::new(Inner {
                config,
                last_on_ac: None,
                input_mode: None,
                rgb_battery_color: 0,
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

    #[cfg(test)]
    pub fn with_default_profile(mut self, default_profile: PathBuf) -> Self {
        self.default_profile_path = default_profile;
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
            return Err(ServiceError::InvalidInput("Fan curve not supported".into()));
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
        let points: [(u8, u8); 8] = points.try_into().map_err(|_| {
            ServiceError::InvalidInput("exactly 8 fan curve points are required".into())
        })?;
        let safe = enforce_fan_safety(points);
        let _hardware = self.hardware.lock().await;
        let mut inner = self.inner.lock().await;
        if !self.sysfs.has_fan_curve() {
            return Err(ServiceError::InvalidInput("Fan curve not supported".into()));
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
        {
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
        }
        // Apply the selected preset to the current source right away instead of
        // waiting for the next plug/unplug event.
        if enabled && let Some(on_ac) = self.on_ac() {
            if let Err(err) = self.on_power_source_changed(on_ac).await {
                eprintln!("deckpaneld: applying AC policy preset failed: {err}");
            }
        }
        Ok(())
    }

    pub fn on_ac(&self) -> Option<bool> {
        self.sysfs.on_ac()
    }

    /// Reconciles the live power source with the AC policy. Safe to call
    /// periodically as a fallback when a UPower signal was missed.
    pub async fn reconcile_power_source(&self) -> Result<(), ServiceError> {
        if self.is_resuming() {
            return Ok(());
        }
        let Some(on_ac) = self.on_ac() else {
            return Ok(());
        };
        self.on_power_source_changed(on_ac).await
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
            return Err(ServiceError::InvalidInput("CPU Boost not supported".into()));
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
                "GPU clock lock not supported".into(),
            ));
        }
        let applied = self.sysfs.set_gpu_clock(mhz).map_err(io_error)?;
        let mut config = inner.config.clone();
        config.gpu_clock_mhz = (applied > 0).then_some(applied);
        config.save(&self.config_path).map_err(io_error)?;
        inner.config = config;
        Ok(applied)
    }

    /// The controller cannot be read back, so the state is the saved choice.
    pub async fn get_rgb_state(&self) -> Result<RgbStateDto, ServiceError> {
        let _hardware = self.hardware.lock().await;
        let inner = self.inner.lock().await;
        let configured = inner.config.rgb.clone().map(|rgb| rgb.sanitize());
        let levels = configured
            .as_ref()
            .map_or_else(BatteryLevels::default, |rgb| rgb.battery_levels);
        let available = self.sysfs.rgb_supported();
        Ok(RgbStateDto {
            available,
            enabled: available && configured.as_ref().is_some_and(|rgb| rgb.enabled),
            brightness: configured
                .as_ref()
                .map_or(RGB_DEFAULT_BRIGHTNESS, |rgb| rgb.brightness),
            color: configured.as_ref().map_or(0xFF_FF_FF, |rgb| rgb.color),
            effect: configured.as_ref().map_or(0, |rgb| rgb.effect.to_u8()),
            battery_green_at: levels.green_at,
            battery_blue_at: levels.blue_at,
            battery_yellow_at: levels.yellow_at,
        })
    }

    pub async fn set_rgb(
        &self,
        sender: &str,
        enabled: bool,
        color: u32,
        brightness: u8,
        effect: u8,
    ) -> Result<(), ServiceError> {
        self.authorize(sender).await?;
        let effect = RgbEffect::from_u8(effect)
            .ok_or_else(|| ServiceError::InvalidInput(format!("invalid RGB effect: {effect}")))?;
        if !(1..=100).contains(&brightness) {
            return Err(ServiceError::InvalidInput(
                "RGB brightness must be in 1..=100".into(),
            ));
        }
        let _hardware = self.hardware.lock().await;
        if !self.sysfs.rgb_supported() {
            return Err(ServiceError::InvalidInput("RGB LED not supported".into()));
        }
        let mut inner = self.inner.lock().await;
        let levels = inner
            .config
            .rgb
            .as_ref()
            .map_or_else(BatteryLevels::default, |rgb| rgb.battery_levels);
        let rgb = RgbConfig {
            enabled,
            color: color & 0x00FF_FFFF,
            brightness,
            effect,
            battery_levels: levels,
        }
        .sanitize();
        self.sysfs.set_rgb(&rgb).map_err(io_error)?;
        inner.rgb_battery_color =
            battery_color(self.sysfs.telemetry().battery_percent, &rgb.battery_levels);
        let mut config = inner.config.clone();
        config.rgb = Some(rgb);
        config.save(&self.config_path).map_err(io_error)?;
        inner.config = config;
        Ok(())
    }

    pub async fn set_rgb_battery_levels(
        &self,
        sender: &str,
        green_at: u8,
        blue_at: u8,
        yellow_at: u8,
    ) -> Result<(u8, u8, u8), ServiceError> {
        self.authorize(sender).await?;
        let levels = BatteryLevels {
            green_at,
            blue_at,
            yellow_at,
        }
        .sanitize();
        let _hardware = self.hardware.lock().await;
        if !self.sysfs.rgb_supported() {
            return Err(ServiceError::InvalidInput("RGB LED not supported".into()));
        }
        let mut inner = self.inner.lock().await;
        let mut config = inner.config.clone();
        let rgb = config.rgb.get_or_insert_with(|| RgbConfig {
            enabled: false,
            ..RgbConfig::default()
        });
        rgb.battery_levels = levels;
        let sanitized = rgb.clone().sanitize();
        *rgb = sanitized.clone();
        let send = sanitized.enabled && sanitized.effect == RgbEffect::Battery;
        if send {
            self.sysfs.set_rgb(&sanitized).map_err(io_error)?;
            inner.rgb_battery_color = battery_color(
                self.sysfs.telemetry().battery_percent,
                &sanitized.battery_levels,
            );
        }
        config.save(&self.config_path).map_err(io_error)?;
        inner.config = config;
        Ok((levels.green_at, levels.blue_at, levels.yellow_at))
    }

    /// Called periodically: recolors the rings when the battery effect is on and
    /// the charge moved into another band.
    pub async fn refresh_battery_rgb(&self) -> io::Result<()> {
        let _hardware = self.hardware.lock().await;
        let mut inner = self.inner.lock().await;
        let Some(rgb) = inner.config.rgb.clone() else {
            return Ok(());
        };
        if !rgb.enabled || rgb.effect != RgbEffect::Battery || !self.sysfs.rgb_supported() {
            return Ok(());
        }
        let color = battery_color(self.sysfs.telemetry().battery_percent, &rgb.battery_levels);
        if inner.rgb_battery_color != color {
            self.sysfs.set_rgb(&rgb)?;
            inner.rgb_battery_color = color;
        }
        Ok(())
    }

    pub async fn get_firmware_state(&self) -> Result<FirmwareStateDto, ServiceError> {
        let read = |option: FirmwareOption| -> (bool, bool) {
            let supported = self.sysfs.firmware_supported(option);
            let enabled = supported && self.sysfs.firmware_value(option).unwrap_or(false);
            (supported, enabled)
        };
        let (boot_sound_supported, boot_sound) = read(FirmwareOption::BootSound);
        let (mcu_powersave_supported, mcu_powersave) = read(FirmwareOption::McuPowersave);
        Ok(FirmwareStateDto {
            boot_sound_supported,
            boot_sound,
            mcu_powersave_supported,
            mcu_powersave,
        })
    }

    /// Writes one firmware switch. Deliberately not saved in config.toml: the
    /// firmware itself remembers the choice.
    pub async fn set_firmware_option(
        &self,
        sender: &str,
        option: &str,
        enabled: bool,
    ) -> Result<(), ServiceError> {
        self.authorize(sender).await?;
        let option: FirmwareOption = option.parse().map_err(io_error)?;
        let _hardware = self.hardware.lock().await;
        if !self.sysfs.firmware_supported(option) {
            return Err(ServiceError::InvalidInput(format!(
                "Firmware option {} is not supported",
                option.as_str()
            )));
        }
        self.sysfs
            .set_firmware_value(option, enabled)
            .map_err(io_error)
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
        let name = if on_ac {
            inner.config.ac_policy.ac_preset.clone()
        } else {
            inner.config.ac_policy.battery_preset.clone()
        };
        let Some(name) = name else {
            inner.last_on_ac = Some(on_ac);
            return Ok(());
        };
        let Some(preset) = inner.config.preset(&name).cloned() else {
            inner.last_on_ac = Some(on_ac);
            return Ok(());
        };
        // Keep `last_on_ac` unchanged until the preset was actually applied so
        // a transient PPD/sysfs failure is retried on the next event or reconcile.
        let applied = self.apply_preset_locked(&preset, &inner).await?;
        inner.config.active = Some(preset.name.clone());
        inner.config.last_watts = Some(applied);
        inner.config.last_profile = Some(preset.profile);
        inner.config.save(&self.config_path).map_err(io_error)?;
        inner.last_on_ac = Some(on_ac);
        eprintln!(
            "deckpaneld: AC policy applied preset '{}' ({})",
            preset.name,
            if on_ac { "AC" } else { "battery" }
        );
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
        let saved_name = preset.name.trim().to_owned();
        let saved_watts = preset.watts;
        let saved_profile = preset.profile;
        config.upsert(preset).map_err(io_error)?;
        let current_watts = self
            .sysfs
            .power_limits()
            .ok()
            .map(|limits| Watts {
                spl: limits[0].current,
                sppt: limits[1].current,
                fppt: limits[2].current,
            })
            .or(config.last_watts);
        let current_profile = self.sysfs.profile().ok().or(config.last_profile);
        if current_watts == Some(saved_watts) && current_profile == Some(saved_profile) {
            config.active = Some(saved_name);
        }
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

    pub async fn reset_default_presets(&self, sender: &str) -> Result<(), ServiceError> {
        self.authorize(sender).await?;
        let _hardware = self.hardware.lock().await;
        let mut inner = self.inner.lock().await;
        let mut config = inner.config.clone();
        config.reset_default_presets();
        let active_to_reapply = config.active.as_deref().and_then(|name| {
            if deckpanel_core::is_builtin_preset(name) || name == "Custom" {
                config.preset(name).cloned()
            } else {
                None
            }
        });
        if let Some(preset) = active_to_reapply {
            let applied = self.apply_preset_locked(&preset, &inner).await?;
            config.last_watts = Some(applied);
            config.last_profile = Some(preset.profile);
        }
        config.save(&self.config_path).map_err(io_error)?;
        inner.config = config;
        Ok(())
    }

    pub async fn get_input_mode(&self) -> Result<InputModeDto, ServiceError> {
        let _hardware = self.hardware.lock().await;
        let custom_path = self.custom_profile_string();
        match self.input_mode.read_state().await {
            Ok(live) => Ok(InputModeDto {
                available: true,
                mode: classify_mode(&live, &custom_path).as_str().to_owned(),
            }),
            Err(err) => {
                eprintln!("deckpaneld: cannot read InputPlumber state: {err}");
                Ok(InputModeDto {
                    available: false,
                    mode: InputMode::Gamepad.as_str().to_owned(),
                })
            }
        }
    }

    fn custom_profile_string(&self) -> String {
        self.custom_profile_path.to_string_lossy().into_owned()
    }

    fn gamepad_profile_string(&self) -> String {
        self.gamepad_profile_path.to_string_lossy().into_owned()
    }

    fn default_profile_string(&self) -> String {
        self.default_profile_path.to_string_lossy().into_owned()
    }

    fn preferred_gamepad_profile(&self, has_hotkey: bool) -> String {
        if has_hotkey
            && ensure_gamepad_profile(&self.gamepad_profile_path, &self.default_profile_path)
                .is_ok()
        {
            self.gamepad_profile_string()
        } else {
            self.default_profile_string()
        }
    }

    /// Loads DeckPanel's derived gamepad profile (which remaps `QuickAccess2` ->
    /// `dbus: ui_osk`) when the active profile is the stock default, without
    /// changing the user's emulated target device (`xb360` / `deck-uhid`).
    async fn ensure_gamepad_profile_loaded(&self) -> io::Result<()> {
        let _hardware = self.hardware.lock().await;
        let custom_path = self.custom_profile_string();
        let gamepad_path = self.gamepad_profile_string();
        let default_path = self.default_profile_string();
        let live = self.input_mode.read_state().await?;
        if live.profile_path == custom_path || live.profile_path == gamepad_path {
            return Ok(());
        }
        if live.profile_path != default_path && !live.profile_path.trim().is_empty() {
            return Ok(());
        }
        ensure_gamepad_profile(&self.gamepad_profile_path, &self.default_profile_path)?;
        self.input_mode.load_profile_path(&gamepad_path).await
    }

    fn saved_state_path(&self) -> std::path::PathBuf {
        self.custom_profile_path.with_extension("saved")
    }

    fn mouse_targets() -> Vec<String> {
        MOUSE_TARGETS
            .iter()
            .map(|name| (*name).to_owned())
            .collect()
    }

    fn gamepad_targets() -> Vec<String> {
        GAMEPAD_TARGETS
            .iter()
            .map(|name| (*name).to_owned())
            .collect()
    }

    fn deck_targets() -> Vec<String> {
        DECK_TARGETS.iter().map(|name| (*name).to_owned()).collect()
    }

    /// Applies the custom mouse profile and mouse+keyboard targets. On any
    /// failure the previous profile and targets are restored (best effort).
    async fn enter_mouse_mode_locked(&self) -> Result<SavedInputMode, String> {
        ensure_custom_profile(&self.custom_profile_path).map_err(|e| e.to_string())?;
        let original = self
            .input_mode
            .read_state()
            .await
            .map_err(|e| format!("failed to read InputPlumber: {e}"))?;
        let saved = SavedInputMode {
            target_ids: if original.target_ids.is_empty() {
                Self::gamepad_targets()
            } else {
                original.target_ids.clone()
            },
            profile_path: if original.profile_path.trim().is_empty() {
                self.default_profile_string()
            } else {
                original.profile_path.clone()
            },
        };
        let custom_path = self.custom_profile_string();
        let mouse_targets = Self::mouse_targets();
        // Survives a daemon crash, so the next start restores the same gamepad.
        std::fs::write(
            self.saved_state_path(),
            format!("{}\n{}\n", saved.profile_path, saved.target_ids.join(",")),
        )
        .map_err(|e| format!("failed to save previous mode: {e}"))?;

        let mut failure: Option<String> = None;
        if let Err(err) = self.input_mode.load_profile_path(&custom_path).await {
            failure = Some(format!("failed to load mouse + keyboard profile: {err}"));
        } else if let Err(err) = self.input_mode.set_target_devices(&mouse_targets).await {
            failure = Some(format!("failed to set mouse + keyboard targets: {err}"));
        }
        if let Some(error) = failure {
            let _ = std::fs::remove_file(self.saved_state_path());
            // Roll back anything that may have changed.
            let mut rollback_errors = Vec::new();
            if let Err(err) = self.input_mode.load_profile_path(&saved.profile_path).await {
                rollback_errors.push(format!("previous profile: {err}"));
            }
            if let Err(err) = self.input_mode.set_target_devices(&saved.target_ids).await {
                rollback_errors.push(format!("previous targets: {err}"));
            }
            return Err(if rollback_errors.is_empty() {
                error
            } else {
                format!("{error}; rollback failed: {}", rollback_errors.join(", "))
            });
        }
        Ok(saved)
    }

    /// Switches InputPlumber to an explicit non-mouse mode (`xb360` or `deck-uhid`)
    /// with `target_profile`. On failure, rolls back to the previous live state.
    async fn apply_explicit_gamepad_mode_locked(
        &self,
        inner: &mut Inner,
        targets: &[String],
        target_profile: &str,
    ) -> Result<(), String> {
        let previous = self
            .input_mode
            .read_state()
            .await
            .map_err(|e| format!("failed to read InputPlumber: {e}"))?;
        if previous.profile_path == target_profile
            && previous.target_ids == targets
            && inner.input_mode.is_none()
        {
            return Ok(());
        }

        let mut failure: Option<String> = None;
        if let Err(err) = self.input_mode.load_profile_path(target_profile).await {
            failure = Some(format!("failed to load gamepad profile: {err}"));
        } else if let Err(err) = self.input_mode.set_target_devices(targets).await {
            failure = Some(format!("failed to set controller targets: {err}"));
        }
        if let Some(error) = failure {
            let mut rollback_errors = Vec::new();
            if !previous.profile_path.is_empty()
                && let Err(err) = self
                    .input_mode
                    .load_profile_path(&previous.profile_path)
                    .await
            {
                rollback_errors.push(format!("previous profile: {err}"));
            }
            if !previous.target_ids.is_empty()
                && let Err(err) = self
                    .input_mode
                    .set_target_devices(&previous.target_ids)
                    .await
            {
                rollback_errors.push(format!("previous targets: {err}"));
            }
            return Err(if rollback_errors.is_empty() {
                error
            } else {
                format!("{error}; rollback failed: {}", rollback_errors.join(", "))
            });
        }
        let _ = std::fs::remove_file(self.saved_state_path());
        inner.input_mode = None;
        Ok(())
    }

    /// Restores the remembered previous InputPlumber target/profile. If the
    /// restore fails halfway, mouse mode is reapplied and the error returned.
    async fn restore_saved_input_mode_locked(&self, inner: &mut Inner) -> Result<(), String> {
        let Some(saved) = inner.input_mode.clone() else {
            return Ok(());
        };
        let gamepad_path = self.gamepad_profile_string();
        let default_path = self.default_profile_string();
        let restore_profile = if saved.profile_path == gamepad_path {
            default_path.as_str()
        } else {
            saved.profile_path.as_str()
        };
        let mut errors = Vec::new();
        if let Err(err) = self.input_mode.load_profile_path(restore_profile).await {
            errors.push(format!("previous profile: {err}"));
        }
        if let Err(err) = self.input_mode.set_target_devices(&saved.target_ids).await {
            errors.push(format!("previous targets: {err}"));
        }
        if errors.is_empty() {
            let _ = std::fs::remove_file(self.saved_state_path());
            inner.input_mode = None;
            Ok(())
        } else {
            let custom_path = self.custom_profile_string();
            let _ = ensure_custom_profile(&self.custom_profile_path);
            let _ = self.input_mode.load_profile_path(&custom_path).await;
            let _ = self
                .input_mode
                .set_target_devices(&Self::mouse_targets())
                .await;
            Err(errors.join("; "))
        }
    }

    async fn restore_defaults_if_custom_locked(&self, inner: &mut Inner) -> Result<(), String> {
        if inner.input_mode.is_some() {
            return self.restore_saved_input_mode_locked(inner).await;
        }
        let custom_path = self.custom_profile_string();
        let gamepad_path = self.gamepad_profile_string();
        let default_path = self.default_profile_string();
        let Ok(live) = self.input_mode.read_state().await else {
            // InputPlumber may be absent; nothing useful to reset.
            return Ok(());
        };
        if live.profile_path == gamepad_path {
            return self
                .input_mode
                .load_profile_path(&default_path)
                .await
                .map_err(|err| format!("default profile: {err}"));
        }
        if live.profile_path != custom_path {
            return Ok(());
        }
        let stored = std::fs::read_to_string(self.saved_state_path()).unwrap_or_default();
        let mut lines = stored.lines();
        let raw_profile = lines
            .next()
            .filter(|p| !p.is_empty())
            .unwrap_or(default_path.as_str());
        let profile = if raw_profile == gamepad_path {
            default_path.as_str()
        } else {
            raw_profile
        };
        let targets: Vec<String> = match lines.next().filter(|ids| !ids.is_empty()) {
            Some(ids) => ids.split(',').map(str::to_owned).collect(),
            None => Self::gamepad_targets(),
        };
        let mut errors = Vec::new();
        if let Err(err) = self.input_mode.load_profile_path(profile).await {
            errors.push(format!("default profile: {err}"));
        }
        if let Err(err) = self.input_mode.set_target_devices(&targets).await {
            errors.push(format!("default targets: {err}"));
        }
        if errors.is_empty() {
            let _ = std::fs::remove_file(self.saved_state_path());
            Ok(())
        } else {
            Err(errors.join("; "))
        }
    }

    pub async fn set_input_mode(&self, sender: &str, mode: &str) -> Result<(), ServiceError> {
        self.authorize(sender).await?;
        let target_mode = InputMode::parse(mode)
            .ok_or_else(|| ServiceError::InvalidInput(format!("invalid input mode: {mode}")))?;
        let has_agent = !self.owners.lock().await.hotkey.is_empty();
        if target_mode == InputMode::Mouse && !has_agent {
            return Err(ServiceError::Failed(
                "deckpanel-agent is not connected; cannot switch to mouse + keyboard".into(),
            ));
        }
        let result = {
            let _hardware = self.hardware.lock().await;
            let mut inner = self.inner.lock().await;
            match target_mode {
                InputMode::Mouse => {
                    if inner.input_mode.is_some() {
                        Ok(())
                    } else {
                        match self.enter_mouse_mode_locked().await {
                            Ok(saved) => {
                                inner.input_mode = Some(saved);
                                Ok(())
                            }
                            Err(err) => Err(ServiceError::Failed(err)),
                        }
                    }
                }
                InputMode::Gamepad => {
                    let target_profile = self.preferred_gamepad_profile(has_agent);
                    self.apply_explicit_gamepad_mode_locked(
                        &mut inner,
                        &Self::gamepad_targets(),
                        &target_profile,
                    )
                    .await
                    .map_err(ServiceError::Failed)
                }
                InputMode::Deck => {
                    let target_profile = self.preferred_gamepad_profile(has_agent);
                    self.apply_explicit_gamepad_mode_locked(
                        &mut inner,
                        &Self::deck_targets(),
                        &target_profile,
                    )
                    .await
                    .map_err(ServiceError::Failed)
                }
            }
        };
        if result.is_ok() {
            let _ = self.rearm_intercept().await;
        }
        result
    }

    /// Taps an allowlisted key (currently `f10`) through the virtual keyboard.
    pub async fn send_key(&self, sender: &str, key: &str) -> Result<(), ServiceError> {
        self.authorize(sender).await?;
        let code = parse_allowed_key(key)
            .ok_or_else(|| ServiceError::InvalidInput(format!("unsupported key: {key}")))?;
        self.key_sender.tap_key(code).map_err(io_error)
    }

    /// Returns to the gamepad mode (restoring the remembered target/profile,
    /// or clearing a leftover mouse profile to defaults). Used on startup,
    /// shutdown, resume and when the user agent disconnects.
    pub async fn reset_input_mode(&self) -> io::Result<()> {
        let _hardware = self.hardware.lock().await;
        let mut inner = self.inner.lock().await;
        self.restore_defaults_if_custom_locked(&mut inner)
            .await
            .map_err(io::Error::other)
    }

    pub async fn reset_input_mode_on_startup(&self) -> io::Result<()> {
        self.reset_input_mode().await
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
        let has_hotkey = {
            let mut owners = self.owners.lock().await;
            if enabled {
                owners.hotkey.insert(sender.to_owned());
                if !self.intercept.client_alive(sender).await {
                    owners.hotkey.remove(sender);
                }
            } else if !owners.hotkey.remove(sender) {
                return Ok(());
            }
            !owners.hotkey.is_empty()
        };
        if has_hotkey && let Err(err) = self.ensure_gamepad_profile_loaded().await {
            eprintln!("deckpaneld: loading gamepad OSK profile failed: {err}");
        }
        let (reset_mode, settle_result) = {
            let owners = self.owners.lock().await;
            (
                owners.hotkey.is_empty(),
                self.settle(&owners).await.map_err(io_error),
            )
        };
        if reset_mode && let Err(err) = self.reset_input_mode().await {
            eprintln!("deckpaneld: resetting input mode after agent disconnect failed: {err}");
        }
        settle_result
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

    /// Returns true when the last hotkey agent left and mouse mode must reset.
    async fn release(&self, owners: &mut Owners, name: &str) -> io::Result<bool> {
        let panel = owners.panel.remove(name);
        let hotkey = owners.hotkey.remove(name);
        if (panel || hotkey) && owners.panel.is_empty() {
            self.settle(owners).await?;
        }
        Ok(hotkey && owners.hotkey.is_empty())
    }

    /// Applies the state again after InputPlumber restarted or the system resumed.
    pub async fn rearm_intercept(&self) -> io::Result<()> {
        let has_hotkey = {
            let owners = self.owners.lock().await;
            if owners.panel.is_empty() && owners.hotkey.is_empty() {
                return Ok(());
            }
            !owners.hotkey.is_empty()
        };
        if has_hotkey && let Err(err) = self.ensure_gamepad_profile_loaded().await {
            eprintln!("deckpaneld: loading gamepad OSK profile failed: {err}");
        }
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
        let reset_mode = {
            let mut owners = self.owners.lock().await;
            self.release(&mut owners, name).await?
        };
        if reset_mode {
            self.reset_input_mode().await?;
        }
        Ok(())
    }

    /// Releases owners that left while nobody was watching the bus.
    pub async fn sweep_intercept_owners(&self) -> io::Result<()> {
        let reset_mode = {
            let mut owners = self.owners.lock().await;
            let names: Vec<String> = owners.panel.union(&owners.hotkey).cloned().collect();
            let mut reset = false;
            for name in names {
                if !self.intercept.client_alive(&name).await {
                    reset |= self.release(&mut owners, &name).await?;
                }
            }
            reset
        };
        if reset_mode {
            self.reset_input_mode().await?;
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
                    "Cannot reboot or power off while an update is in progress".into(),
                ));
            }
        }

        // Hand the gamepad back before logind puts the machine to sleep.
        {
            let mut owners = self.owners.lock().await;
            if let Err(err) = self.release(&mut owners, sender).await {
                eprintln!(
                    "deckpaneld: releasing input intercept before power action failed: {err}"
                );
            }
        }
        if let Err(err) = self.reset_input_mode().await {
            eprintln!("deckpaneld: resetting input mode before power action failed: {err}");
        }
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
            rgb,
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
                inner.config.rgb.clone(),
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
        // 9. RGB joystick rings, but only if the user ever configured them.
        if let Some(rgb) = rgb {
            let rgb = rgb.sanitize();
            if self.sysfs.rgb_supported()
                && let Err(err) = self.sysfs.set_rgb(&rgb)
            {
                eprintln!("deckpaneld: restoring RGB LED after startup/resume failed: {err}");
            }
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
        let input_result = {
            let mut inner = self.inner.lock().await;
            let fan_mode = inner.config.fan.mode;
            let fan_result = if fan_mode != FanMode::Auto {
                self.sysfs.disable_fan_curve()
            } else {
                Ok(())
            };
            let input_result = self
                .restore_defaults_if_custom_locked(&mut inner)
                .await
                .map_err(io::Error::other);
            (fan_result, input_result)
        };
        let (fan_result, input_result) = input_result;
        // Only reset the OD table when the GPU is actually in manual mode;
        // writing r/c while "auto" returns EINVAL on real amdgpu.
        let gpu_result = if self.sysfs.gpu_supported() && self.sysfs.gpu_manual().unwrap_or(false) {
            self.sysfs.gpu_set_auto()
        } else {
            Ok(())
        };
        intercept_result
            .and(fan_result)
            .and(gpu_result)
            .and(input_result)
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
    use crate::traits::{BoxFuture, InputModeSnapshot};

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
        for name in ["boot_sound", "mcu_powersave"] {
            let dir = format!("{base}/{name}");
            write_file(root, &format!("{dir}/current_value"), "1\n");
        }
        let hid = "class/hidraw/hidraw2/device";
        write_file(
            root,
            &format!("{hid}/uevent"),
            "HID_ID=0003:00000B05:00001ABE\n",
        );
        fs::create_dir_all(root.join(hid)).unwrap();
        fs::write(root.join(hid).join("report_descriptor"), [0x85, 0x5A]).unwrap();
        write_file(root, "dev/hidraw2", "");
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

    struct MockInputMode {
        state: Arc<StdMutex<InputModeSnapshot>>,
        calls: Arc<StdMutex<Vec<String>>>,
        fail_load: Arc<StdMutex<Option<String>>>,
        fail_target: Arc<StdMutex<Option<String>>>,
    }

    impl InputModeBackend for MockInputMode {
        fn read_state<'a>(&'a self) -> BoxFuture<'a, io::Result<InputModeSnapshot>> {
            let state = self.state.clone();
            Box::pin(async move { Ok(state.lock().unwrap().clone()) })
        }

        fn load_profile_path<'a>(&'a self, path: &'a str) -> BoxFuture<'a, io::Result<()>> {
            let calls = self.calls.clone();
            let state = self.state.clone();
            let fail_load = self.fail_load.clone();
            let path = path.to_owned();
            Box::pin(async move {
                calls.lock().unwrap().push(format!("load:{path}"));
                if fail_load.lock().unwrap().as_deref() == Some(path.as_str()) {
                    return Err(io::Error::other("load profile failed"));
                }
                state.lock().unwrap().profile_path = path;
                Ok(())
            })
        }

        fn set_target_devices<'a>(
            &'a self,
            devices: &'a [String],
        ) -> BoxFuture<'a, io::Result<()>> {
            let calls = self.calls.clone();
            let state = self.state.clone();
            let fail_target = self.fail_target.clone();
            let devices = devices.to_vec();
            Box::pin(async move {
                let joined = devices.join(",");
                calls.lock().unwrap().push(format!("target:{joined}"));
                if fail_target.lock().unwrap().as_deref() == Some(joined.as_str()) {
                    return Err(io::Error::other("set targets failed"));
                }
                state.lock().unwrap().target_ids = devices;
                Ok(())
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

    struct MockKeySender {
        tapped: Arc<StdMutex<Vec<u16>>>,
        fail: Arc<StdMutex<bool>>,
    }

    impl KeySender for MockKeySender {
        fn tap_key(&self, key_code: u16) -> io::Result<()> {
            if *self.fail.lock().unwrap() {
                return Err(io::Error::other("uinput failed"));
            }
            self.tapped.lock().unwrap().push(key_code);
            Ok(())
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
        input_mode_state: Arc<StdMutex<InputModeSnapshot>>,
        input_mode_calls: Arc<StdMutex<Vec<String>>>,
        input_mode_fail_load: Arc<StdMutex<Option<String>>>,
        input_mode_fail_target: Arc<StdMutex<Option<String>>>,
        key_taps: Arc<StdMutex<Vec<u16>>>,
        key_fail: Arc<StdMutex<bool>>,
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
                input_mode_state: Arc::new(StdMutex::new(InputModeSnapshot {
                    target_ids: vec!["xb360".into()],
                    profile_path: "/usr/share/inputplumber/profiles/default.yaml".into(),
                })),
                input_mode_calls: Arc::new(StdMutex::new(Vec::new())),
                input_mode_fail_load: Arc::new(StdMutex::new(None)),
                input_mode_fail_target: Arc::new(StdMutex::new(None)),
                key_taps: Arc::new(StdMutex::new(Vec::new())),
                key_fail: Arc::new(StdMutex::new(false)),
            }
        }

        fn custom_profile_path(&self) -> PathBuf {
            self.config_path
                .parent()
                .unwrap()
                .join(CUSTOM_PROFILE_FILENAME)
        }

        fn gamepad_profile_path(&self) -> PathBuf {
            self.config_path
                .parent()
                .unwrap()
                .join(GAMEPAD_PROFILE_FILENAME)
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
            let input_mode = MockInputMode {
                state: self.input_mode_state.clone(),
                calls: self.input_mode_calls.clone(),
                fail_load: self.input_mode_fail_load.clone(),
                fail_target: self.input_mode_fail_target.clone(),
            };
            let power = MockPower {
                inhibitors: self.inhibitors.clone(),
                calls: self.power_calls.clone(),
            };
            let key_sender = MockKeySender {
                tapped: self.key_taps.clone(),
                fail: self.key_fail.clone(),
            };
            Service::load(
                self.sysfs.clone(),
                self.config_path.clone(),
                Box::new(auth),
                Box::new(profile),
                Box::new(intercept),
                Box::new(input_mode),
                Box::new(power),
                Box::new(key_sender),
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
    fn builtin_presets_are_locked_and_reset_restores_defaults() {
        let env = Env::new();
        let service = env.service();
        let overwrite_silent = PresetDto {
            name: "Silent".into(),
            spl: 30,
            sppt: 30,
            fppt: 30,
            profile: "performance".into(),
        };
        assert!(matches!(
            zbus::block_on(service.save_preset(":1.1", overwrite_silent)).unwrap_err(),
            ServiceError::InvalidInput(_)
        ));
        assert!(matches!(
            zbus::block_on(service.delete_preset(":1.1", "Turbo")).unwrap_err(),
            ServiceError::InvalidInput(_)
        ));

        // Modify Custom and add an extra custom preset, then reset defaults.
        let edited_custom = PresetDto {
            name: "Custom".into(),
            spl: 22,
            sppt: 22,
            fppt: 22,
            profile: "performance".into(),
        };
        zbus::block_on(service.save_preset(":1.1", edited_custom)).unwrap();
        zbus::block_on(service.apply_preset(":1.1", "Custom")).unwrap();
        zbus::block_on(service.save_preset(":1.1", test_preset())).unwrap();
        zbus::block_on(service.reset_default_presets(":1.1")).unwrap();

        let state = zbus::block_on(service.get_state()).unwrap();
        let custom = state.presets.iter().find(|p| p.name == "Custom").unwrap();
        assert_eq!(custom.spl, 18);
        assert_eq!(custom.profile, "balanced");
        assert!(state.presets.iter().any(|p| p.name == "Test"));
        assert_eq!(state.active_preset, "Custom");
        assert_eq!(state.limits[0].current, 18);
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
        write_file(env._dir.path(), "class/power_supply/AC0/online", "1\n");
        zbus::block_on(service.set_ac_policy(":1.1", true, "Test", "OnBattery")).unwrap();
        assert_eq!(
            env.profile_calls.lock().unwrap().as_slice(),
            [Profile::Balanced]
        );
        env.profile_calls.lock().unwrap().clear();
        zbus::block_on(service.on_power_source_changed(true)).unwrap();
        assert!(env.profile_calls.lock().unwrap().is_empty());

        // Disable then re-enable with a changed preset; the live source must
        // apply immediately because the old last_on_ac was cleared.
        zbus::block_on(service.set_ac_policy(":1.1", false, "Test", "OnBattery")).unwrap();
        env.profile_calls.lock().unwrap().clear();
        zbus::block_on(service.set_ac_policy(":1.1", true, "OnBattery", "Test")).unwrap();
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

    /// Level and RGB bytes of the last packets sent to the fake controller.
    fn sent_color(env: &Env) -> (u8, [u8; 3]) {
        let sent = fs::read(env._dir.path().join("dev/hidraw2")).unwrap();
        (sent[68], [sent[132], sent[133], sent[134]])
    }

    #[test]
    fn set_rgb_sends_packets_saves_config_and_restores_on_resume() {
        let env = Env::new();
        let service = env.service();
        let initial = zbus::block_on(service.get_rgb_state()).unwrap();
        assert!(initial.available);
        assert!(!initial.enabled);
        assert_eq!(initial.color, 0xFF_FF_FF);
        assert_eq!(initial.brightness, 50);

        zbus::block_on(service.set_rgb(":1.1", true, 0xFF_00_00, 100, 0)).unwrap();
        assert_eq!(sent_color(&env), (3, [255, 0, 0]));
        let state = zbus::block_on(service.get_rgb_state()).unwrap();
        assert!(state.enabled);
        assert_eq!(state.color, 0xFF_00_00);
        let saved = Config::load(&env.config_path).unwrap();
        assert_eq!(
            saved.rgb,
            Some(RgbConfig {
                enabled: true,
                color: 0xFF_00_00,
                brightness: 100,
                effect: RgbEffect::Static,
                ..RgbConfig::default()
            })
        );

        // Resume: the controller lost the color, the daemon sends it again.
        fs::write(env._dir.path().join("dev/hidraw2"), "").unwrap();
        zbus::block_on(env.service().restore_all()).unwrap();
        assert_eq!(sent_color(&env), (3, [255, 0, 0]));

        zbus::block_on(service.set_rgb(":1.1", false, 0x00_00_FF, 40, 0)).unwrap();
        assert_eq!(sent_color(&env), (0, [0, 0, 0]));
        let state = zbus::block_on(service.get_rgb_state()).unwrap();
        assert!(!state.enabled);
        assert_eq!(state.brightness, 40);
        assert_eq!(state.color, 0x00_00_FF);
    }

    #[test]
    fn battery_effect_recolors_only_when_the_band_changes() {
        let env = Env::new();
        let capacity = env._dir.path().join("class/power_supply/BAT0/capacity");
        fs::create_dir_all(capacity.parent().unwrap()).unwrap();
        fs::write(&capacity, "80\n").unwrap();
        let service = env.service();
        let device = env._dir.path().join("dev/hidraw2");

        // Not the battery effect: the poll sends nothing.
        zbus::block_on(service.set_rgb(":1.1", true, 0x00_00_FF, 100, 0)).unwrap();
        fs::write(&device, "").unwrap();
        zbus::block_on(service.refresh_battery_rgb()).unwrap();
        assert!(fs::read(&device).unwrap().is_empty());

        zbus::block_on(service.set_rgb(":1.1", true, 0x00_00_FF, 100, 3)).unwrap();
        assert_eq!(sent_color(&env), (3, [0, 255, 0]));
        fs::write(&device, "").unwrap();
        // Still in the green band (default green >= 75).
        fs::write(&capacity, "76\n").unwrap();
        zbus::block_on(service.refresh_battery_rgb()).unwrap();
        assert!(fs::read(&device).unwrap().is_empty());

        // Blue band (default blue >= 50).
        fs::write(&capacity, "60\n").unwrap();
        zbus::block_on(service.refresh_battery_rgb()).unwrap();
        assert_eq!(sent_color(&env), (3, [0, 0, 255]));
        fs::write(&device, "").unwrap();

        fs::write(&capacity, "15\n").unwrap();
        zbus::block_on(service.refresh_battery_rgb()).unwrap();
        assert_eq!(sent_color(&env), (3, [255, 0, 0]));
        assert_eq!(zbus::block_on(service.get_rgb_state()).unwrap().effect, 3);
        assert!(zbus::block_on(service.set_rgb(":1.1", true, 0, 50, 4)).is_err());
    }

    #[test]
    fn rgb_battery_levels_are_saved_sanitized_and_applied() {
        let env = Env::new();
        let capacity = env._dir.path().join("class/power_supply/BAT0/capacity");
        fs::create_dir_all(capacity.parent().unwrap()).unwrap();
        fs::write(&capacity, "80\n").unwrap();
        let service = env.service();
        let device = env._dir.path().join("dev/hidraw2");

        zbus::block_on(service.set_rgb(":1.1", true, 0x00_00_FF, 100, 3)).unwrap();
        assert_eq!(sent_color(&env), (3, [0, 255, 0]));
        let state = zbus::block_on(service.get_rgb_state()).unwrap();
        assert_eq!(
            (
                state.battery_green_at,
                state.battery_blue_at,
                state.battery_yellow_at
            ),
            (75, 50, 25)
        );

        // Custom thresholds recolor immediately when the effect is active.
        fs::write(&device, "").unwrap();
        let applied = zbus::block_on(service.set_rgb_battery_levels(":1.1", 90, 70, 40)).unwrap();
        assert_eq!(applied, (90, 70, 40));
        assert_eq!(sent_color(&env), (3, [0, 0, 255]));

        // Invalid ordering is sanitized to a valid strict descending order.
        let applied = zbus::block_on(service.set_rgb_battery_levels(":1.1", 10, 200, 0)).unwrap();
        assert_eq!(applied, (100, 99, 1));
        let saved = Config::load(&env.config_path).unwrap().rgb.unwrap();
        assert_eq!(
            saved.battery_levels,
            BatteryLevels {
                green_at: 100,
                blue_at: 99,
                yellow_at: 1,
            }
        );

        // Changing color/effect keeps the saved thresholds.
        zbus::block_on(service.set_rgb(":1.1", true, 0xFF_00_00, 50, 0)).unwrap();
        assert_eq!(
            Config::load(&env.config_path)
                .unwrap()
                .rgb
                .unwrap()
                .battery_levels,
            BatteryLevels {
                green_at: 100,
                blue_at: 99,
                yellow_at: 1,
            }
        );

        let mut env2 = Env::new();
        env2.allow = false;
        assert_eq!(
            zbus::block_on(env2.service().set_rgb_battery_levels(":1.9", 75, 50, 25)).unwrap_err(),
            ServiceError::Denied
        );
    }

    #[test]
    fn restore_all_never_touches_rgb_when_never_configured() {
        let env = Env::new();
        zbus::block_on(env.service().restore_all()).unwrap();
        assert!(
            fs::read(env._dir.path().join("dev/hidraw2"))
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn set_rgb_rejects_bad_input_and_missing_controller() {
        let env = Env::new();
        let service = env.service();
        for brightness in [0, 101] {
            assert!(matches!(
                zbus::block_on(service.set_rgb(":1.1", true, 0xFF_00_00, brightness, 0)),
                Err(ServiceError::InvalidInput(_))
            ));
        }
        fs::remove_dir_all(env._dir.path().join("class/hidraw")).unwrap();
        let state = zbus::block_on(service.get_rgb_state()).unwrap();
        assert!(!state.available);
        assert!(matches!(
            zbus::block_on(service.set_rgb(":1.1", true, 0xFF_00_00, 50, 0)),
            Err(ServiceError::InvalidInput(_))
        ));

        let mut env = Env::new();
        env.allow = false;
        assert_eq!(
            zbus::block_on(env.service().set_rgb(":1.9", true, 0xFF_00_00, 50, 0)).unwrap_err(),
            ServiceError::Denied
        );
    }

    #[test]
    fn firmware_switches_write_hardware_only_and_are_not_persisted() {
        let env = Env::new();
        let service = env.service();
        let initial = zbus::block_on(service.get_firmware_state()).unwrap();
        assert!(initial.boot_sound_supported);
        assert!(initial.boot_sound);
        assert!(initial.mcu_powersave_supported);
        assert!(initial.mcu_powersave);

        zbus::block_on(service.set_firmware_option(":1.1", "boot_sound", false)).unwrap();
        zbus::block_on(service.set_firmware_option(":1.1", "mcu_powersave", false)).unwrap();
        let state = zbus::block_on(service.get_firmware_state()).unwrap();
        assert!(!state.boot_sound);
        assert!(!state.mcu_powersave);
        let base = env
            ._dir
            .path()
            .join("class/firmware-attributes/asus-armoury/attributes");
        assert_eq!(
            fs::read_to_string(base.join("boot_sound/current_value"))
                .unwrap()
                .trim(),
            "0"
        );
        assert_eq!(
            fs::read_to_string(base.join("mcu_powersave/current_value"))
                .unwrap()
                .trim(),
            "0"
        );
        assert!(
            !env.config_path.exists(),
            "firmware choices must not be saved"
        );

        // restore_all must not touch firmware options either.
        fs::write(base.join("boot_sound/current_value"), "1\n").unwrap();
        fs::write(base.join("mcu_powersave/current_value"), "1\n").unwrap();
        let restored = env.service();
        zbus::block_on(restored.restore_all()).unwrap();
        assert_eq!(
            fs::read_to_string(base.join("boot_sound/current_value"))
                .unwrap()
                .trim(),
            "1"
        );
        assert_eq!(
            fs::read_to_string(base.join("mcu_powersave/current_value"))
                .unwrap()
                .trim(),
            "1"
        );
    }

    #[test]
    fn firmware_rejects_unknown_or_missing_option_and_denied_callers() {
        let env = Env::new();
        let service = env.service();
        assert!(matches!(
            zbus::block_on(service.set_firmware_option(":1.1", "nope", true)),
            Err(ServiceError::InvalidInput(_))
        ));
        fs::remove_dir_all(
            env._dir
                .path()
                .join("class/firmware-attributes/asus-armoury/attributes/boot_sound"),
        )
        .unwrap();
        let state = zbus::block_on(service.get_firmware_state()).unwrap();
        assert!(!state.boot_sound_supported);
        assert!(matches!(
            zbus::block_on(service.set_firmware_option(":1.1", "boot_sound", true)),
            Err(ServiceError::InvalidInput(_))
        ));

        let mut env = Env::new();
        env.allow = false;
        let service = env.service();
        assert_eq!(
            zbus::block_on(service.set_firmware_option(":1.9", "boot_sound", false)).unwrap_err(),
            ServiceError::Denied
        );
    }

    #[test]
    fn input_mode_switches_between_xbox_mouse_and_steam_deck() {
        let env = Env::new();
        // Start in Steam Deck mode (like steamos-manager at boot).
        *env.input_mode_state.lock().unwrap() = InputModeSnapshot {
            target_ids: vec!["deck-uhid".into()],
            profile_path: DEFAULT_PROFILE.into(),
        };
        let service = env.service();
        zbus::block_on(service.set_hotkey(":agent", true)).unwrap();
        assert_eq!(
            zbus::block_on(service.get_input_mode()).unwrap(),
            InputModeDto {
                available: true,
                mode: "deck".into(),
            }
        );

        // Selecting gamepad switches away from deck-uhid to real xb360.
        zbus::block_on(service.set_input_mode(":1.1", "gamepad")).unwrap();
        assert_eq!(
            env.input_mode_state.lock().unwrap().target_ids,
            vec!["xb360".to_owned()]
        );
        assert_eq!(
            zbus::block_on(service.get_input_mode()).unwrap().mode,
            "gamepad"
        );

        // Mouse mode writes the custom profile with ui_* events.
        env.input_mode_calls.lock().unwrap().clear();
        zbus::block_on(service.set_input_mode(":1.1", "mouse")).unwrap();
        let custom_path = env.custom_profile_path().to_string_lossy().into_owned();
        assert!(env.custom_profile_path().exists());
        let profile = fs::read_to_string(env.custom_profile_path()).unwrap();
        assert!(profile.contains("- dbus: ui_quick"));
        assert_eq!(
            env.input_mode_calls.lock().unwrap().as_slice(),
            [
                format!("load:{custom_path}"),
                "target:mouse,keyboard".to_owned()
            ]
        );
        assert_eq!(
            zbus::block_on(service.get_input_mode()).unwrap().mode,
            "mouse"
        );
        assert!(
            !env.config_path.exists(),
            "input mode must not be persisted"
        );

        // Switching to deck explicitly loads DeckPanel's gamepad profile and deck-uhid.
        let gamepad_path = env.gamepad_profile_path().to_string_lossy().into_owned();
        env.input_mode_calls.lock().unwrap().clear();
        zbus::block_on(service.set_input_mode(":1.1", "deck")).unwrap();
        assert_eq!(
            env.input_mode_calls.lock().unwrap().as_slice(),
            [
                format!("load:{gamepad_path}"),
                "target:deck-uhid".to_owned()
            ]
        );
        assert_eq!(
            zbus::block_on(service.get_input_mode()).unwrap().mode,
            "deck"
        );
    }

    #[test]
    fn gamepad_profile_preserves_target_and_restores_default_without_agent() {
        let env = Env::new();
        *env.input_mode_state.lock().unwrap() = InputModeSnapshot {
            target_ids: vec!["deck-uhid".into()],
            profile_path: DEFAULT_PROFILE.into(),
        };
        let service = env.service();
        let gamepad_path = env.gamepad_profile_path().to_string_lossy().into_owned();

        // Arming hotkey loads the derived gamepad profile without touching target_ids.
        zbus::block_on(service.set_hotkey(":agent", true)).unwrap();
        assert_eq!(
            env.input_mode_state.lock().unwrap().profile_path,
            gamepad_path
        );
        assert_eq!(
            env.input_mode_state.lock().unwrap().target_ids,
            vec!["deck-uhid".to_owned()]
        );
        assert_eq!(
            env.input_mode_calls.lock().unwrap().as_slice(),
            [format!("load:{gamepad_path}")]
        );
        let derived = fs::read_to_string(env.gamepad_profile_path()).unwrap();
        assert!(derived.contains("- dbus: ui_osk"));

        // Re-arming is idempotent when the derived profile is already loaded.
        env.input_mode_calls.lock().unwrap().clear();
        zbus::block_on(service.rearm_intercept()).unwrap();
        assert!(env.input_mode_calls.lock().unwrap().is_empty());

        // Agent disconnect restores default.yaml without changing deck-uhid.
        zbus::block_on(service.on_name_owner_changed(":agent", "")).unwrap();
        assert_eq!(
            env.input_mode_state.lock().unwrap().profile_path,
            DEFAULT_PROFILE
        );
        assert_eq!(
            env.input_mode_state.lock().unwrap().target_ids,
            vec!["deck-uhid".to_owned()]
        );
        assert_eq!(
            env.input_mode_calls.lock().unwrap().as_slice(),
            [format!("load:{DEFAULT_PROFILE}")]
        );

        // Startup cleanup also restores default.yaml if a previous run crashed in gamepad profile.
        env.input_mode_state.lock().unwrap().profile_path = gamepad_path;
        env.input_mode_calls.lock().unwrap().clear();
        zbus::block_on(service.reset_input_mode_on_startup()).unwrap();
        assert_eq!(
            env.input_mode_state.lock().unwrap().profile_path,
            DEFAULT_PROFILE
        );
        assert_eq!(
            env.input_mode_state.lock().unwrap().target_ids,
            vec!["deck-uhid".to_owned()]
        );
    }

    #[test]
    fn hotkey_leaves_third_party_profile_untouched() {
        let env = Env::new();
        *env.input_mode_state.lock().unwrap() = InputModeSnapshot {
            target_ids: vec!["xb360".into()],
            profile_path: "/home/user/custom.yaml".into(),
        };
        let service = env.service();
        zbus::block_on(service.set_hotkey(":agent", true)).unwrap();
        assert_eq!(
            env.input_mode_state.lock().unwrap().profile_path,
            "/home/user/custom.yaml"
        );
        assert!(env.input_mode_calls.lock().unwrap().is_empty());
    }

    #[test]
    fn hotkey_still_arms_when_default_profile_is_missing() {
        let env = Env::new();
        let missing = env._dir.path().join("does-not-exist.yaml");
        let service = env.service().with_default_profile(missing);
        zbus::block_on(service.set_hotkey(":agent", true)).unwrap();
        assert_eq!(*env.armed.lock().unwrap(), 1);
    }

    #[test]
    fn restart_in_mouse_mode_restores_the_saved_gamepad_type() {
        let env = Env::new();
        env.input_mode_state.lock().unwrap().target_ids = vec!["deck-uhid".into()];
        let first = env.service();
        zbus::block_on(first.set_hotkey(":agent", true)).unwrap();
        zbus::block_on(first.set_input_mode(":1.1", "mouse")).unwrap();
        drop(first); // crash: no shutdown

        zbus::block_on(env.service().reset_input_mode_on_startup()).unwrap();
        assert_eq!(
            env.input_mode_state.lock().unwrap().target_ids,
            ["deck-uhid"]
        );
        assert!(!env.custom_profile_path().with_extension("saved").exists());
    }

    #[test]
    fn mouse_mode_without_agent_is_refused() {
        let env = Env::new();
        let service = env.service();
        let err = zbus::block_on(service.set_input_mode(":1.1", "mouse")).unwrap_err();
        assert!(matches!(err, ServiceError::Failed(_)));
        assert!(env.input_mode_calls.lock().unwrap().is_empty());

        // Invalid mode names are rejected too.
        assert!(matches!(
            zbus::block_on(service.set_input_mode(":1.1", "nope")),
            Err(ServiceError::InvalidInput(_))
        ));
    }

    #[test]
    fn mouse_mode_rolls_back_on_partial_failure() {
        let env = Env::new();
        let service = env.service();
        zbus::block_on(service.set_hotkey(":agent", true)).unwrap();
        *env.input_mode_fail_target.lock().unwrap() = Some("mouse,keyboard".into());
        let err = zbus::block_on(service.set_input_mode(":1.1", "mouse")).unwrap_err();
        assert!(matches!(err, ServiceError::Failed(_)));
        let gamepad_path = env.gamepad_profile_path().to_string_lossy().into_owned();
        assert_eq!(
            env.input_mode_state.lock().unwrap().profile_path,
            gamepad_path
        );
        assert_eq!(
            env.input_mode_state.lock().unwrap().target_ids,
            vec!["xb360".to_owned()]
        );
        let calls = env.input_mode_calls.lock().unwrap();
        let custom_path = env.custom_profile_path().to_string_lossy().into_owned();
        assert_eq!(
            calls.as_slice(),
            [
                format!("load:{gamepad_path}"),
                format!("load:{custom_path}"),
                "target:mouse,keyboard".to_owned(),
                format!("load:{gamepad_path}"),
                "target:xb360".to_owned(),
            ]
        );
        drop(calls);
        assert_eq!(
            zbus::block_on(service.get_input_mode()).unwrap().mode,
            "gamepad"
        );
        // Failure loading the custom profile also leaves the old state intact.
        *env.input_mode_fail_target.lock().unwrap() = None;
        *env.input_mode_fail_load.lock().unwrap() = Some(custom_path);
        env.input_mode_calls.lock().unwrap().clear();
        assert!(zbus::block_on(service.set_input_mode(":1.1", "mouse")).is_err());
        assert_eq!(
            env.input_mode_state.lock().unwrap().profile_path,
            gamepad_path
        );
        assert_eq!(
            zbus::block_on(service.get_input_mode()).unwrap().mode,
            "gamepad"
        );
    }

    #[test]
    fn mouse_mode_resets_on_agent_loss_shutdown_startup_and_resume() {
        // Agent loss resets mouse mode.
        let env = Env::new();
        let service = env.service();
        zbus::block_on(service.set_hotkey(":agent", true)).unwrap();
        zbus::block_on(service.set_input_mode(":1.1", "mouse")).unwrap();
        zbus::block_on(service.on_name_owner_changed(":agent", "")).unwrap();
        assert_eq!(
            zbus::block_on(service.get_input_mode()).unwrap().mode,
            "gamepad"
        );
        assert_eq!(
            env.input_mode_state.lock().unwrap().profile_path,
            "/usr/share/inputplumber/profiles/default.yaml"
        );

        // Shutdown also restores the original profile/targets.
        let env = Env::new();
        let service = env.service();
        zbus::block_on(service.set_hotkey(":agent", true)).unwrap();
        zbus::block_on(service.set_input_mode(":1.1", "mouse")).unwrap();
        zbus::block_on(service.shutdown()).unwrap();
        assert_eq!(
            env.input_mode_state.lock().unwrap().profile_path,
            "/usr/share/inputplumber/profiles/default.yaml"
        );
        assert_eq!(
            env.input_mode_state.lock().unwrap().target_ids,
            vec!["xb360".to_owned()]
        );

        // Resume/reset returns to the saved original state.
        let env = Env::new();
        let service = env.service();
        zbus::block_on(service.set_hotkey(":agent", true)).unwrap();
        zbus::block_on(service.set_input_mode(":1.1", "mouse")).unwrap();
        zbus::block_on(service.reset_input_mode()).unwrap();
        assert_eq!(
            zbus::block_on(service.get_input_mode()).unwrap().mode,
            "gamepad"
        );

        // Startup cleans a leftover custom profile to xb360 without a saved state.
        let env = Env::new();
        let custom_path = env.custom_profile_path().to_string_lossy().into_owned();
        *env.input_mode_state.lock().unwrap() = InputModeSnapshot {
            target_ids: vec!["mouse".into(), "keyboard".into()],
            profile_path: custom_path,
        };
        let service = env.service();
        zbus::block_on(service.reset_input_mode_on_startup()).unwrap();
        assert_eq!(
            env.input_mode_state.lock().unwrap().profile_path,
            "/usr/share/inputplumber/profiles/default.yaml"
        );
        assert_eq!(
            env.input_mode_state.lock().unwrap().target_ids,
            vec!["xb360".to_owned()]
        );
    }

    #[test]
    fn returning_to_gamepad_rolls_back_to_mouse_on_failure() {
        let env = Env::new();
        let service = env.service();
        zbus::block_on(service.set_hotkey(":agent", true)).unwrap();
        zbus::block_on(service.set_input_mode(":1.1", "mouse")).unwrap();
        let custom_path = env.custom_profile_path().to_string_lossy().into_owned();
        let gamepad_path = env.gamepad_profile_path().to_string_lossy().into_owned();
        *env.input_mode_fail_load.lock().unwrap() = Some(gamepad_path);
        let err = zbus::block_on(service.set_input_mode(":1.1", "gamepad")).unwrap_err();
        assert!(matches!(err, ServiceError::Failed(_)));
        // Rolled back to the mouse profile/targets and stayed in mouse mode.
        assert_eq!(
            env.input_mode_state.lock().unwrap().profile_path,
            custom_path
        );
        assert_eq!(
            env.input_mode_state.lock().unwrap().target_ids,
            vec!["mouse".to_owned(), "keyboard".to_owned(),]
        );
        assert_eq!(
            zbus::block_on(service.get_input_mode()).unwrap().mode,
            "mouse"
        );

        let mut env = Env::new();
        env.allow = false;
        let service = env.service();
        assert_eq!(
            zbus::block_on(service.set_input_mode(":1.9", "mouse")).unwrap_err(),
            ServiceError::Denied
        );
        assert!(env.input_mode_calls.lock().unwrap().is_empty());
    }

    #[test]
    fn send_key_authorizes_and_whitelists_f10() {
        let env = Env::new();
        let service = env.service();
        zbus::block_on(service.send_key(":1.1", "f10")).unwrap();
        assert_eq!(
            env.key_taps.lock().unwrap().as_slice(),
            [crate::uinput::KEY_F10]
        );

        assert!(matches!(
            zbus::block_on(service.send_key(":1.1", "enter")),
            Err(ServiceError::InvalidInput(_))
        ));

        *env.key_fail.lock().unwrap() = true;
        assert!(matches!(
            zbus::block_on(service.send_key(":1.1", "f10")),
            Err(ServiceError::Failed(_))
        ));

        let mut env = Env::new();
        env.allow = false;
        let service = env.service();
        assert_eq!(
            zbus::block_on(service.send_key(":1.9", "f10")).unwrap_err(),
            ServiceError::Denied
        );
        assert!(env.key_taps.lock().unwrap().is_empty());
    }
}
