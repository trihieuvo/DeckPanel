//! Runtime configuration shared with the background I/O stream.

use std::{
    os::unix::net::UnixListener,
    path::PathBuf,
    sync::{Mutex, OnceLock},
};

pub struct RunConfig {
    pub use_session_bus: bool,
    pub sysfs_root: PathBuf,
    pub listener: Mutex<Option<UnixListener>>,
    pub socket_path: PathBuf,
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
