use std::{collections::HashSet, io, path::PathBuf, time::Duration};

use deckpanel_core::{CHARGE_LIMIT_RANGE, Config, Preset, Profile, Sysfs, Watts};
use deckpanel_ipc::{
    InhibitorDto, LimitDto, POLKIT_POWER_ACTION, PowerAction, PresetDto, State,
    is_update_inhibitor,
};
use futures_util::lock::Mutex;

use crate::{
    signals::sleep,
    traits::{Authorizer, InterceptBackend, PowerBackend, ProfileBackend},
};

/// How long to wait after changing the platform profile before writing power limits again.
const PROFILE_SETTLE: Duration = Duration::from_millis(250);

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
    inner: Mutex<Inner>,
    /// Bus names using the gamepad; locked apart from hardware state.
    owners: Mutex<Owners>,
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
            owners: Mutex::new(Owners::default()),
            inner: Mutex::new(Inner { config }),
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
        let mut inner = self.inner.lock().await;
        // The firmware may reset limits on a profile change: remember what is set now.
        let limits = self.sysfs.power_limits().ok().map(|limits| Watts {
            spl: limits[0].current,
            sppt: limits[1].current,
            fppt: limits[2].current,
        });
        self.profile.set_profile(profile).await.map_err(io_error)?;
        sleep(self.profile_settle).await;
        if let Some(limits) = limits {
            self.sysfs.set_power_limits(limits).map_err(io_error)?;
        }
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
        let mut inner = self.inner.lock().await;
        self.sysfs.set_charge_limit(percent).map_err(io_error)?;
        inner.config.charge_limit = Some(percent);
        inner.config.save(&self.config_path).map_err(io_error)?;
        Ok(())
    }

    pub async fn apply_preset(&self, sender: &str, name: &str) -> Result<(), ServiceError> {
        self.authorize(sender).await?;
        let mut inner = self.inner.lock().await;
        let preset = inner
            .config
            .preset(name)
            .cloned()
            .ok_or_else(|| ServiceError::InvalidInput(format!("unknown preset: {name}")))?;
        let applied = self.apply_preset_locked(&preset).await?;
        inner.config.active = Some(preset.name);
        inner.config.last_watts = Some(applied);
        inner.config.last_profile = Some(preset.profile);
        inner.config.save(&self.config_path).map_err(io_error)?;
        Ok(())
    }

    async fn apply_preset_locked(&self, preset: &Preset) -> Result<Watts, ServiceError> {
        // Profile first: the firmware may reset limits when the profile changes.
        self.profile
            .set_profile(preset.profile)
            .await
            .map_err(io_error)?;
        sleep(self.profile_settle).await;
        self.sysfs
            .set_power_limits(preset.watts)
            .map_err(io_error)
    }

    pub async fn save_preset(&self, sender: &str, preset: PresetDto) -> Result<(), ServiceError> {
        self.authorize(sender).await?;
        let preset = Preset::try_from(preset).map_err(io_error)?;
        let mut inner = self.inner.lock().await;
        let mut config = inner.config.clone();
        config.upsert(preset).map_err(io_error)?;
        config.save(&self.config_path).map_err(io_error)?;
        inner.config = config;
        Ok(())
    }

    pub async fn delete_preset(&self, sender: &str, name: &str) -> Result<(), ServiceError> {
        self.authorize(sender).await?;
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
    pub async fn power_action(
        &self,
        sender: &str,
        action: &str,
    ) -> Result<(), ServiceError> {
        self.authorize_power(sender).await?;
        let action = PowerAction::parse(action).ok_or_else(|| {
            ServiceError::InvalidInput(format!("unknown power action: {action}"))
        })?;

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
        let (preset, last_profile, last_watts, charge_limit) = {
            let inner = self.inner.lock().await;
            let preset = inner
                .config
                .active
                .as_deref()
                .and_then(|name| inner.config.preset(name).cloned());
            (
                preset,
                inner.config.last_profile,
                inner.config.last_watts,
                inner.config.charge_limit,
            )
        };

        let target_profile = preset
            .as_ref()
            .map(|preset| preset.profile)
            .or(last_profile);
        let target_watts = preset.as_ref().map(|preset| preset.watts).or(last_watts);

        if let Some(profile) = target_profile {
            match self.profile.set_profile(profile).await {
                Ok(()) => sleep(self.profile_settle).await,
                Err(err) => {
                    eprintln!("deckpaneld: restoring profile after startup/resume failed: {err}");
                }
            }
        }
        if let Some(watts) = target_watts
            && let Err(err) = self.sysfs.set_power_limits(watts)
        {
            eprintln!("deckpaneld: restoring power limits after startup/resume failed: {err}");
        }
        if let Some(percent) = charge_limit
            && let Err(err) = self.sysfs.set_charge_limit(percent)
        {
            eprintln!("deckpaneld: restoring charge limit after startup/resume failed: {err}");
        }
        Ok(())
    }

    /// Releases InputPlumber intercept mode on daemon shutdown.
    pub async fn shutdown(&self) -> io::Result<()> {
        let mut owners = self.owners.lock().await;
        if owners.panel.is_empty() && owners.hotkey.is_empty() {
            return Ok(());
        }
        *owners = Owners::default();
        self.intercept.set_intercept(false).await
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

        fn authorize_action<'a>(
            &'a self,
            sender: &'a str,
            action: &'a str,
        ) -> BoxFuture<'a, bool> {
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
            assert!(matches!(err, ServiceError::InvalidInput(_)), "{bad:?}: {err:?}");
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
}
