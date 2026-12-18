//! Opens and closes the panel with the Armoury Crate button. Runs in the user
//! session; `deckpaneld` keeps InputPlumber watching the button for as long as
//! this process stays connected.

use std::{path::PathBuf, process::Command, thread};

use deckpanel_ipc::{BUS_NAME, DaemonProxy};
use futures_channel::mpsc;
use futures_util::stream::{StreamExt, select_all};

#[zbus::proxy(
    interface = "org.shadowblip.Input.DBusDevice",
    default_service = "org.shadowblip.InputPlumber",
    default_path = "/org/shadowblip/InputPlumber/devices/target/dbus0"
)]
trait InputPlumberDevice {
    #[zbus(signal)]
    fn input_event(&self, event: &str, value: f64) -> zbus::Result<()>;
}

enum Event {
    Button,
    /// The daemon (re)started, or a panel we started has exited.
    Rearm,
}

/// InputPlumber's name for a press of the Armoury Crate (QuickAccess) button.
fn is_button_press(event: &str, value: f64) -> bool {
    event == "ui_quick" && value > 0.5
}

fn panel_path() -> PathBuf {
    std::env::current_exe()
        .ok()
        .map(|exe| exe.with_file_name("deckpanel-ui"))
        .filter(|path| path.exists())
        .unwrap_or_else(|| PathBuf::from("deckpanel-ui"))
}

/// Starts the panel. A second copy tells the running one to close, so this toggles.
fn toggle_panel(exited: mpsc::UnboundedSender<Event>) {
    match Command::new(panel_path()).spawn() {
        Ok(mut child) => {
            thread::spawn(move || {
                let _ = child.wait();
                let _ = exited.unbounded_send(Event::Rearm);
            });
        }
        Err(error) => {
            eprintln!("deckpanel-agent: cannot start the panel: {error}");
            // The button press left the gamepad intercepted: hand it back.
            let _ = exited.unbounded_send(Event::Rearm);
        }
    }
}

async fn arm(daemon: &DaemonProxy<'_>) {
    if let Err(error) = daemon.set_hotkey(true).await {
        eprintln!("deckpanel-agent: cannot watch the button: {error}");
    }
}

async fn run() -> zbus::Result<()> {
    let conn = zbus::Connection::system().await?;
    let daemon = DaemonProxy::new(&conn).await?;
    let device = InputPlumberDeviceProxy::new(&conn).await?;
    let bus = zbus::fdo::DBusProxy::new(&conn).await?;

    let buttons = device.receive_input_event().await?.filter_map(|signal| {
        let pressed = signal
            .args()
            .is_ok_and(|args| is_button_press(args.event, args.value));
        std::future::ready(pressed.then_some(Event::Button))
    });
    let daemon_restarts = bus
        .receive_name_owner_changed_with_args(&[(0, BUS_NAME)])
        .await?
        .filter_map(|signal| {
            let back = signal.args().is_ok_and(|args| args.new_owner.is_some());
            std::future::ready(back.then_some(Event::Rearm))
        });
    let (exited, exits) = mpsc::unbounded::<Event>();

    arm(&daemon).await;
    let mut events = select_all([buttons.boxed(), daemon_restarts.boxed(), exits.boxed()]);
    while let Some(event) = events.next().await {
        match event {
            Event::Button => toggle_panel(exited.clone()),
            Event::Rearm => arm(&daemon).await,
        }
    }
    Ok(())
}

fn main() {
    if let Err(error) = zbus::block_on(run()) {
        eprintln!("deckpanel-agent: {error}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_press_of_the_quick_access_button_counts() {
        assert!(is_button_press("ui_quick", 1.0));
        assert!(!is_button_press("ui_quick", 0.0));
        assert!(!is_button_press("ui_guide", 1.0));
    }
}
