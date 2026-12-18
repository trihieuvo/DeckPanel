//! Small async traits so the daemon's logic can be tested without hardware or D-Bus.

use std::{future::Future, io, pin::Pin};

use deckpanel_core::Profile;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Checks whether a bus peer may call a method that changes state.
pub trait Authorizer: Send + Sync {
    fn authorize<'a>(&'a self, sender: &'a str) -> BoxFuture<'a, bool>;
}

/// Switches the platform power profile (power-profiles-daemon or sysfs).
pub trait ProfileBackend: Send + Sync {
    fn set_profile<'a>(&'a self, profile: Profile) -> BoxFuture<'a, io::Result<()>>;
}

/// Sets InputPlumber's gamepad intercept mode (0 off, 2 everything).
pub trait InterceptBackend: Send + Sync {
    fn set_intercept<'a>(&'a self, enabled: bool) -> BoxFuture<'a, io::Result<()>>;

    /// Passes the gamepad through, but intercepts it when the panel button is pressed.
    fn watch_hotkey<'a>(&'a self) -> BoxFuture<'a, io::Result<()>>;

    /// Whether the bus peer that asked for interception is still connected.
    fn client_alive<'a>(&'a self, _name: &'a str) -> BoxFuture<'a, bool> {
        Box::pin(std::future::ready(true))
    }
}
