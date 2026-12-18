use std::io;

use zbus::Connection;

use crate::traits::{BoxFuture, InterceptBackend};

const INPUTPLUMBER_BUS: &str = "org.shadowblip.InputPlumber";
const INPUTPLUMBER_PATH: &str = "/org/shadowblip/InputPlumber/CompositeDevice0";

pub const INTERCEPT_OFF: u32 = 0;
pub const INTERCEPT_PASS: u32 = 1;
pub const INTERCEPT_ALL: u32 = 2;

/// The Armoury Crate button.
const HOTKEY: &str = "Gamepad:Button:QuickAccess";

/// Writes InputPlumber's CompositeDevice0.InterceptMode property.
pub struct InputPlumberIntercept {
    conn: Connection,
}

impl InputPlumberIntercept {
    pub fn new(conn: Connection) -> Self {
        Self { conn }
    }
}

impl InterceptBackend for InputPlumberIntercept {
    fn set_intercept<'a>(&'a self, enabled: bool) -> BoxFuture<'a, io::Result<()>> {
        let conn = self.conn.clone();
        Box::pin(async move {
            let mode = if enabled {
                INTERCEPT_ALL
            } else {
                INTERCEPT_OFF
            };
            set_mode(&conn, mode)
                .await
                .map_err(|e| io::Error::other(format!("InputPlumber unavailable: {e}")))
        })
    }

    fn watch_hotkey<'a>(&'a self) -> BoxFuture<'a, io::Result<()>> {
        let conn = self.conn.clone();
        Box::pin(async move {
            arm(&conn)
                .await
                .map_err(|e| io::Error::other(format!("InputPlumber unavailable: {e}")))
        })
    }

    fn client_alive<'a>(&'a self, name: &'a str) -> BoxFuture<'a, bool> {
        let conn = self.conn.clone();
        // If the bus cannot be asked, keep the client: NameOwnerChanged still applies.
        Box::pin(async move { name_has_owner(&conn, name).await.unwrap_or(true) })
    }
}

#[zbus::proxy(
    interface = "org.shadowblip.Input.CompositeDevice",
    default_service = "org.shadowblip.InputPlumber",
    default_path = "/org/shadowblip/InputPlumber/CompositeDevice0"
)]
trait CompositeDevice {
    #[zbus(property)]
    fn set_intercept_mode(&self, mode: u32) -> zbus::Result<()>;

    fn set_intercept_activation(
        &self,
        activation_events: &[&str],
        target_event: &str,
    ) -> zbus::Result<()>;
}

async fn arm(conn: &Connection) -> zbus::Result<()> {
    let proxy = CompositeDeviceProxy::new(conn).await?;
    proxy.set_intercept_activation(&[HOTKEY], HOTKEY).await?;
    proxy.set_intercept_mode(INTERCEPT_PASS).await
}

pub async fn name_has_owner(conn: &Connection, name: &str) -> zbus::Result<bool> {
    let bus = zbus::fdo::DBusProxy::new(conn).await?;
    Ok(bus.name_has_owner(name.try_into()?).await?)
}

async fn set_mode(conn: &Connection, mode: u32) -> zbus::Result<()> {
    let proxy = CompositeDeviceProxy::builder(conn)
        .destination(INPUTPLUMBER_BUS)
        .path(INPUTPLUMBER_PATH)
        .build()
        .await?;
    proxy.set_intercept_mode(mode).await
}
