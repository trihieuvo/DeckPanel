//! Runtime configuration shared with the background I/O stream.

use std::{
    os::unix::net::UnixListener,
    path::PathBuf,
    sync::{Mutex, OnceLock},
};

use crate::{quick::QuickHandle, screen::ScreenPref};

pub struct RunConfig {
    pub use_session_bus: bool,
    pub sysfs_root: PathBuf,
    /// Monitors connected at launch.
    pub connectors: Vec<String>,
    pub screen: ScreenPref,
    pub listener: Mutex<Option<UnixListener>>,
    pub quick: Mutex<Option<QuickHandle>>,
}

pub fn try_get() -> Option<&'static RunConfig> {
    CONFIG.get()
}

static CONFIG: OnceLock<RunConfig> = OnceLock::new();

pub fn install(config: RunConfig) -> Result<(), RunConfig> {
    CONFIG.set(config)
}

pub fn get() -> &'static RunConfig {
    CONFIG
        .get()
        .expect("runtime config must be installed before the UI starts")
}
