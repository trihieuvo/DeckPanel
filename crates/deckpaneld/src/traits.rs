//! Small async traits so the daemon's logic can be tested without hardware or D-Bus.

use std::{future::Future, io, pin::Pin};

use deckpanel_core::Profile;
use deckpanel_ipc::{InhibitorDto, PowerAction};

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Checks whether a bus peer may call a method that changes state.
pub trait Authorizer: Send + Sync {
    fn authorize<'a>(&'a self, sender: &'a str) -> BoxFuture<'a, bool>;

    /// Checks one specific polkit action. Test authorizers may keep the default.
    fn authorize_action<'a>(
        &'a self,
        sender: &'a str,
        _action: &'a str,
    ) -> BoxFuture<'a, bool> {
        self.authorize(sender)
    }
}

/// Switches the platform power profile (power-profiles-daemon or sysfs).
pub trait ProfileBackend: Send + Sync {
    fn set_profile<'a>(&'a self, profile: Profile) -> BoxFuture<'a, io::Result<()>>;
}

/// Sleep/reboot/power-off and logind inhibitors, behind a fake in tests.
pub trait PowerBackend: Send + Sync {
    fn list_inhibitors(&self) -> BoxFuture<'_, io::Result<Vec<InhibitorDto>>>;
    fn power<'a>(&'a self, action: PowerAction) -> BoxFuture<'a, io::Result<()>>;
}

/// Snapshot of InputPlumber's current composite device state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputModeSnapshot {
    /// Emulated device types, e.g. `deck-uhid`, without the `dbus` target.
    pub target_ids: Vec<String>,
    pub profile_path: String,
}

/// Switches InputPlumber between the gamepad and mouse/keyboard profiles.
pub trait InputModeBackend: Send + Sync {
    fn read_state<'a>(&'a self) -> BoxFuture<'a, io::Result<InputModeSnapshot>>;
    fn load_profile_path<'a>(&'a self, path: &'a str) -> BoxFuture<'a, io::Result<()>>;
    fn set_target_devices<'a>(&'a self, devices: &'a [String]) -> BoxFuture<'a, io::Result<()>>;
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

/// Taps a key on a virtual keyboard (e.g. `KEY_F10` via `/dev/uinput`).
pub trait KeySender: Send + Sync {
    fn tap_key(&self, key_code: u16) -> io::Result<()>;
}
