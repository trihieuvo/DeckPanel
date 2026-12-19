//! logind power actions. The real backend only runs on the system bus; tests,
//! `--session-bus` and alternate `--sysfs-root` use the in-memory fake.

use std::{
    io,
    path::Path,
    sync::{Arc, Mutex},
};

use deckpanel_ipc::{InhibitorDto, PowerAction};
use zbus::Connection;

use crate::traits::{BoxFuture, PowerBackend};

const DEFAULT_SYSFS: &str = "/sys";
/// `SD_LOGIND_SKIP_INHIBITORS`; since systemd 257 a `block` inhibitor stops root too.
pub const SKIP_INHIBITORS: u64 = 1 << 4;

/// The UI and daemon must never reach real logind when either test flag is present.
pub fn use_fake_backend(session_bus: bool, sysfs_root: &Path) -> bool {
    session_bus || sysfs_root != Path::new(DEFAULT_SYSFS)
}

#[derive(Clone, Default)]
pub struct FakePowerBackend {
    inhibitors: Arc<Mutex<Vec<InhibitorDto>>>,
    calls: Arc<Mutex<Vec<PowerAction>>>,
}

impl FakePowerBackend {
    pub fn new() -> Self {
        Self::default()
    }

    #[cfg(test)]
    pub fn calls(&self) -> Vec<PowerAction> {
        self.calls.lock().expect("fake calls poisoned").clone()
    }
}

impl PowerBackend for FakePowerBackend {
    fn list_inhibitors(&self) -> BoxFuture<'_, io::Result<Vec<InhibitorDto>>> {
        Box::pin(async {
            Ok(self
                .inhibitors
                .lock()
                .expect("fake inhibitors poisoned")
                .clone())
        })
    }

    fn power<'a>(&'a self, action: PowerAction) -> BoxFuture<'a, io::Result<()>> {
        Box::pin(async move {
            self.calls
                .lock()
                .expect("fake calls poisoned")
                .push(action);
            Ok(())
        })
    }
}

pub struct LogindPowerBackend {
    conn: Connection,
}

impl LogindPowerBackend {
    pub fn new(conn: Connection) -> Self {
        Self { conn }
    }
}

async fn logind_proxy(conn: &Connection) -> zbus::Result<Login1ManagerProxy<'static>> {
    Login1ManagerProxy::builder(conn)
        .destination("org.freedesktop.login1")
        .path("/org/freedesktop/login1")
        .build()
        .await
}

impl PowerBackend for LogindPowerBackend {
    fn list_inhibitors(&self) -> BoxFuture<'_, io::Result<Vec<InhibitorDto>>> {
        let conn = self.conn.clone();
        Box::pin(async move {
            let proxy = logind_proxy(&conn)
                .await
                .map_err(|e| io::Error::other(e.to_string()))?;
            let rows = proxy
                .list_inhibitors()
                .await
                .map_err(|e| io::Error::other(e.to_string()))?;
            Ok(rows
                .into_iter()
                .map(|(what, who, why, mode, uid, pid)| InhibitorDto {
                    what,
                    who,
                    why,
                    mode,
                    uid,
                    pid,
                })
                .collect())
        })
    }

    fn power<'a>(&'a self, action: PowerAction) -> BoxFuture<'a, io::Result<()>> {
        let conn = self.conn.clone();
        Box::pin(async move {
            let proxy = logind_proxy(&conn)
                .await
                .map_err(|e| io::Error::other(e.to_string()))?;
            let result = match action {
                PowerAction::Suspend => proxy.suspend_with_flags(SKIP_INHIBITORS).await,
                PowerAction::Reboot => proxy.reboot_with_flags(SKIP_INHIBITORS).await,
                PowerAction::PowerOff => proxy.power_off_with_flags(SKIP_INHIBITORS).await,
            };
            result.map_err(|e| io::Error::other(e.to_string()))
        })
    }
}

#[zbus::proxy(
    interface = "org.freedesktop.login1.Manager",
    default_service = "org.freedesktop.login1",
    default_path = "/org/freedesktop/login1"
)]
trait Login1Manager {
    fn list_inhibitors(&self) -> zbus::Result<Vec<(String, String, String, String, u32, u32)>>;
    fn suspend_with_flags(&self, flags: u64) -> zbus::Result<()>;
    fn reboot_with_flags(&self, flags: u64) -> zbus::Result<()>;
    fn power_off_with_flags(&self, flags: u64) -> zbus::Result<()>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fake_is_selected_for_session_bus_or_other_sysfs_root() {
        assert!(!use_fake_backend(false, Path::new("/sys")));
        assert!(use_fake_backend(true, Path::new("/sys")));
        assert!(use_fake_backend(false, Path::new("/tmp/fake-sys")));
        assert!(use_fake_backend(true, Path::new("/tmp/fake-sys")));
    }

    #[test]
    fn fake_records_actions_without_touching_logind() {
        let backend = FakePowerBackend::new();
        assert!(
            zbus::block_on(backend.list_inhibitors())
                .unwrap()
                .is_empty()
        );
        for action in PowerAction::ALL {
            zbus::block_on(backend.power(action)).unwrap();
        }
        assert_eq!(backend.calls(), PowerAction::ALL);
    }
}
