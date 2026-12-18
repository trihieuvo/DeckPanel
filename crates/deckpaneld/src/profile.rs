use std::io;

use deckpanel_core::{Profile, Sysfs};
use zbus::Connection;

use crate::traits::{BoxFuture, ProfileBackend};

const PPD_BUS: &str = "org.freedesktop.UPower.PowerProfiles";
const PPD_PATH: &str = "/org/freedesktop/UPower/PowerProfiles";

/// Preference order: power-profiles-daemon over D-Bus, sysfs as fallback.
pub struct SystemProfileBackend {
    conn: Connection,
    sysfs: Sysfs,
}

impl SystemProfileBackend {
    pub fn new(conn: Connection, sysfs: Sysfs) -> Self {
        Self { conn, sysfs }
    }
}

impl ProfileBackend for SystemProfileBackend {
    fn set_profile<'a>(&'a self, profile: Profile) -> BoxFuture<'a, io::Result<()>> {
        let conn = self.conn.clone();
        let sysfs = self.sysfs.clone();
        Box::pin(async move {
            if set_ppd_profile(&conn, profile).await.is_ok() {
                return Ok(());
            }
            sysfs.set_profile(profile)
        })
    }
}

/// The profile names understood by power-profiles-daemon.
pub fn ppd_profile_name(profile: Profile) -> &'static str {
    match profile {
        Profile::LowPower => "power-saver",
        Profile::Balanced => "balanced",
        Profile::Performance => "performance",
    }
}

#[zbus::proxy(
    interface = "org.freedesktop.UPower.PowerProfiles",
    default_service = "org.freedesktop.UPower.PowerProfiles",
    default_path = "/org/freedesktop/UPower/PowerProfiles"
)]
trait PowerProfiles {
    #[zbus(property)]
    fn set_active_profile(&self, profile: &str) -> zbus::Result<()>;
}

async fn set_ppd_profile(conn: &Connection, profile: Profile) -> zbus::Result<()> {
    let proxy = PowerProfilesProxy::builder(conn)
        .destination(PPD_BUS)
        .path(PPD_PATH)
        .build()
        .await?;
    proxy.set_active_profile(ppd_profile_name(profile)).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_profiles_for_ppd() {
        assert_eq!(ppd_profile_name(Profile::LowPower), "power-saver");
        assert_eq!(ppd_profile_name(Profile::Balanced), "balanced");
        assert_eq!(ppd_profile_name(Profile::Performance), "performance");
    }
}
