//! Runtime configuration shared with the background I/O stream.

use std::{
    os::unix::net::UnixListener,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
};

use crate::{i18n::Lang, quick::QuickHandle, screen::ScreenPref};

/// Action performed after the panel surface has completely closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PostCloseAction {
    VirtualKeyboard,
    Screenshot,
    ToggleSteamFps,
}

impl PostCloseAction {
    /// Short settle time so the compositor finishes unmapping the panel.
    pub fn settle(self) -> std::time::Duration {
        match self {
            Self::VirtualKeyboard => std::time::Duration::from_millis(50),
            Self::Screenshot | Self::ToggleSteamFps => std::time::Duration::from_millis(150),
        }
    }
}

pub struct RunConfig {
    pub lang: Lang,
    pub use_session_bus: bool,
    pub sysfs_root: PathBuf,
    /// Monitors connected at launch.
    pub connectors: Vec<String>,
    pub screen: ScreenPref,
    pub listener: Mutex<Option<UnixListener>>,
    pub quick: Mutex<Option<QuickHandle>>,
}

pub const DEFAULT_SYSFS_ROOT: &str = "/sys";

/// The UI never sends power actions to a daemon when a fake sysfs root is
/// selected without `--session-bus`; that combination could reach real logind.
pub fn power_actions_allowed(use_session_bus: bool, sysfs_root: &Path) -> bool {
    use_session_bus || sysfs_root == Path::new(DEFAULT_SYSFS_ROOT)
}

/// Stops the quick worker and waits for it so no `pactl` helper is left behind.
pub fn shutdown_quick() {
    if let Some(config) = try_get()
        && let Ok(mut slot) = config.quick.lock()
        && let Some(quick) = slot.take()
    {
        quick.shutdown();
    }
}

pub fn try_get() -> Option<&'static RunConfig> {
    CONFIG.get()
}

static CONFIG: OnceLock<RunConfig> = OnceLock::new();

static POST_CLOSE: Mutex<Option<PostCloseAction>> = Mutex::new(None);

pub fn set_post_close_action(action: PostCloseAction) {
    if let Ok(mut slot) = POST_CLOSE.lock() {
        *slot = Some(action);
    }
}

pub fn take_post_close_action() -> Option<PostCloseAction> {
    POST_CLOSE.lock().ok().and_then(|mut slot| slot.take())
}

pub fn install(config: RunConfig) -> Result<(), RunConfig> {
    CONFIG.set(config)
}

pub fn get() -> &'static RunConfig {
    CONFIG
        .get()
        .expect("runtime config must be installed before the UI starts")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn power_actions_are_blocked_for_fake_sysfs_without_session_bus() {
        assert!(power_actions_allowed(false, Path::new("/sys")));
        assert!(power_actions_allowed(true, Path::new("/sys")));
        assert!(power_actions_allowed(true, Path::new("/tmp/fake-sys")));
        assert!(!power_actions_allowed(false, Path::new("/tmp/fake-sys")));
    }
}
