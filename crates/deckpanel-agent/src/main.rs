//! Opens and closes the panel with the Armoury Crate button. Runs in the user
//! session; `deckpaneld` keeps InputPlumber watching the button for as long as
//! this process stays connected.

use std::{
    collections::HashMap,
    path::PathBuf,
    process::Command,
    thread,
    time::Duration,
};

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
    let _ = thread::Builder::new()
        .name("deckpanel-agent-battery".into())
        .spawn(|| loop {
            if let Err(error) = zbus::block_on(run_battery_alerts()) {
                eprintln!("deckpanel-agent: UPower: {error}");
            }
            // UPower may not be ready yet or may have restarted; retry with a
            // bounded delay instead of spinning or giving up forever.
            thread::sleep(upower_reconnect_delay());
        });
    if let Err(error) = zbus::block_on(run()) {
        eprintln!("deckpanel-agent: {error}");
        std::process::exit(1);
    }
}

fn upower_reconnect_delay() -> Duration {
    Duration::from_secs(1)
}

const DE_POWER_MANAGERS: [&str; 3] = [
    "org.kde.Solid.PowerManagement",
    "org.gnome.SettingsDaemon.Power",
    "org.xfce.PowerManager",
];
const UPOWER_DISPLAY_PATH: &str = "/org/freedesktop/UPower/devices/DisplayDevice";
const UPOWER_BATTERY_PATH: &str = "/org/freedesktop/UPower/devices/battery_BAT0";
const UPOWER_TYPE_BATTERY: u32 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BatteryState {
    Charging,
    Discharging,
    Full,
    Other,
}

fn battery_state(state: u32) -> BatteryState {
    match state {
        1 => BatteryState::Charging,
        2 | 3 => BatteryState::Discharging,
        4 => BatteryState::Full,
        _ => BatteryState::Other,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Alert {
    Low,
    Critical,
}

#[derive(Default)]
struct AlertTracker {
    low20_sent: bool,
    low10_sent: bool,
    charging_seen: bool,
}

impl AlertTracker {
    /// Emits at most one low (<=20 %) and one critical (<=10 %) alert while
    /// discharging; recovery needs charging above 25 %/15 % or a plug/unplug.
    fn observe(&mut self, percent: u8, state: BatteryState) -> Vec<Alert> {
        match state {
            BatteryState::Charging | BatteryState::Full => {
                self.charging_seen = true;
                if percent > 25 {
                    self.low20_sent = false;
                }
                if percent > 15 {
                    self.low10_sent = false;
                }
                Vec::new()
            }
            BatteryState::Discharging => {
                if self.charging_seen {
                    self.low20_sent = false;
                    self.low10_sent = false;
                    self.charging_seen = false;
                }
                if percent <= 10 {
                    if !self.low10_sent {
                        self.low10_sent = true;
                        self.low20_sent = true;
                        vec![Alert::Critical]
                    } else {
                        Vec::new()
                    }
                } else if percent <= 20 && !self.low20_sent {
                    self.low20_sent = true;
                    vec![Alert::Low]
                } else {
                    Vec::new()
                }
            }
            BatteryState::Other => Vec::new(),
        }
    }
}

fn notifications_allowed(presence: [bool; 3]) -> bool {
    presence.iter().all(|running| !running)
}

#[zbus::proxy(
    interface = "org.freedesktop.UPower.Device",
    default_service = "org.freedesktop.UPower",
    default_path = "/org/freedesktop/UPower/devices/DisplayDevice"
)]
trait UPowerDevice {
    #[zbus(property)]
    fn percentage(&self) -> zbus::Result<f64>;
    #[zbus(property)]
    fn state(&self) -> zbus::Result<u32>;
    #[zbus(property)]
    fn is_present(&self) -> zbus::Result<bool>;
    #[zbus(property, name = "Type")]
    fn device_type(&self) -> zbus::Result<u32>;
}

fn usable_display_device(present: bool, kind: u32) -> bool {
    present && kind == UPOWER_TYPE_BATTERY
}

async fn upower_proxy<'a>(
    conn: &'a zbus::Connection,
    path: &str,
) -> zbus::Result<UPowerDeviceProxy<'a>> {
    UPowerDeviceProxy::builder(conn)
        .destination("org.freedesktop.UPower")
        .path(path.to_owned())
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await
}

async fn find_upower_path(
    conn: &zbus::Connection,
) -> zbus::Result<(String, UPowerDeviceProxy<'_>)> {
    let display = upower_proxy(conn, UPOWER_DISPLAY_PATH).await?;
    // DisplayDevice exists even without a battery; verify IsPresent/Type.
    let present = display.is_present().await.unwrap_or(false);
    let kind = display.device_type().await.ok();
    if kind.is_some_and(|kind| usable_display_device(present, kind))
        && display.percentage().await.is_ok()
    {
        return Ok((UPOWER_DISPLAY_PATH.to_owned(), display));
    }
    let battery = upower_proxy(conn, UPOWER_BATTERY_PATH).await?;
    battery.percentage().await?;
    Ok((UPOWER_BATTERY_PATH.to_owned(), battery))
}

fn upower_alert_rule(path: &str) -> zbus::Result<zbus::MatchRule<'static>> {
    zbus::MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender("org.freedesktop.UPower")
        .interface("org.freedesktop.DBus.Properties")
        .member("PropertiesChanged")
        .path(path.to_owned())
        .build()
}

fn upower_alert_relevant(message: &zbus::Message, path: &str) -> bool {
    if message.header().path().map(|p| p.as_str()) != Some(path) {
        return false;
    }
    let Some(signal) = zbus::fdo::PropertiesChanged::from_message(message.clone()) else {
        return false;
    };
    let Ok(args) = signal.args() else {
        return false;
    };
    if args.interface_name.as_str() != "org.freedesktop.UPower.Device" {
        return false;
    }
    const KEYS: [&str; 2] = ["Percentage", "State"];
    args.changed_properties
        .keys()
        .chain(args.invalidated_properties.iter())
        .any(|key| KEYS.contains(key))
}

async fn read_battery(proxy: &UPowerDeviceProxy<'_>) -> zbus::Result<(u8, BatteryState)> {
    let percentage = proxy.percentage().await?;
    let state = proxy.state().await?;
    let percent = percentage.round().clamp(0.0, 100.0) as u8;
    Ok((percent, battery_state(state)))
}

async fn de_power_presence(session: &zbus::Connection) -> [bool; 3] {
    let Ok(bus) = zbus::fdo::DBusProxy::new(session).await else {
        return [true; 3];
    };
    let mut presence = [false; 3];
    for (slot, name) in presence.iter_mut().zip(DE_POWER_MANAGERS) {
        *slot = match zbus::names::BusName::try_from(name) {
            Ok(name) => bus.name_has_owner(name).await.unwrap_or(true),
            Err(_) => true,
        };
    }
    presence
}

async fn send_alert(
    session: &zbus::Connection,
    alert: Alert,
    percent: u8,
) -> zbus::Result<()> {
    if !notifications_allowed(de_power_presence(session).await) {
        return Ok(());
    }
    let (summary, body) = match alert {
        Alert::Low => (
            "Low battery",
            format!("Battery at {percent}%. Plug in to avoid shutting down."),
        ),
        Alert::Critical => (
            "Critical battery",
            format!("Battery at {percent}%. Plug in now!"),
        ),
    };
    let hints: HashMap<&str, zbus::Variant<'_>> = HashMap::new();
    session
        .call_method(
            Some("org.freedesktop.Notifications"),
            "/org/freedesktop/Notifications",
            Some("org.freedesktop.Notifications"),
            "Notify",
            &(
                "DeckPanel",
                0u32,
                "battery-caution",
                summary,
                body,
                Vec::<&str>::new(),
                hints,
                5000i32,
            ),
        )
        .await?;
    Ok(())
}

async fn run_battery_alerts() -> zbus::Result<()> {
    let system = zbus::connection::Builder::system()
        .method_timeout(Duration::from_secs(2))
        .build()
        .await?;
    let session = match zbus::connection::Builder::session()
        .method_timeout(Duration::from_secs(2))
        .build()
        .await
    {
        Ok(connection) => Some(connection),
        Err(error) => {
            eprintln!("deckpanel-agent: session bus for battery notification: {error}");
            None
        }
    };
    let (path, proxy) = find_upower_path(&system).await?;
    let rule = upower_alert_rule(&path)?;
    let mut events = zbus::MessageStream::for_match_rule(rule, &system, None).await?;
    let mut tracker = AlertTracker::default();
    let (mut percent, mut state) = read_battery(&proxy).await?;
    for alert in tracker.observe(percent, state) {
        if let Some(session) = &session
            && let Err(error) = send_alert(session, alert, percent).await
        {
            eprintln!("deckpanel-agent: battery notification: {error}");
        }
    }
    while let Some(message) = events.next().await {
        let message = message?;
        if !upower_alert_relevant(&message, &path) {
            continue;
        }
        let Ok((next_percent, next_state)) = read_battery(&proxy).await else {
            continue;
        };
        percent = next_percent;
        state = next_state;
        for alert in tracker.observe(percent, state) {
            if let Some(session) = &session
                && let Err(error) = send_alert(session, alert, percent).await
            {
                eprintln!("deckpanel-agent: battery notification: {error}");
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_device_is_only_used_when_present_battery() {
        assert!(usable_display_device(true, 2));
        assert!(!usable_display_device(false, 2));
        assert!(!usable_display_device(true, 1));
        assert!(!usable_display_device(true, 0));
    }

    #[test]
    fn upower_reconnect_has_a_nonzero_backoff() {
        assert!(!upower_reconnect_delay().is_zero());
        assert!(upower_reconnect_delay() <= Duration::from_secs(5));
    }

    #[test]
    fn only_a_press_of_the_quick_access_button_counts() {
        assert!(is_button_press("ui_quick", 1.0));
        assert!(!is_button_press("ui_quick", 0.0));
        assert!(!is_button_press("ui_guide", 1.0));
    }

    #[test]
    fn battery_alerts_fire_once_with_hysteresis_and_plug_reset() {
        let mut tracker = AlertTracker::default();
        assert_eq!(
            tracker.observe(21, BatteryState::Discharging),
            Vec::<Alert>::new()
        );
        assert_eq!(
            tracker.observe(20, BatteryState::Discharging),
            vec![Alert::Low]
        );
        assert!(tracker.observe(15, BatteryState::Discharging).is_empty());
        assert_eq!(
            tracker.observe(10, BatteryState::Discharging),
            vec![Alert::Critical]
        );
        assert!(tracker.observe(8, BatteryState::Discharging).is_empty());

        // Charging above 15 % only clears the critical alert; >25 % clears low.
        assert!(tracker.observe(16, BatteryState::Charging).is_empty());
        assert_eq!(
            tracker.observe(10, BatteryState::Discharging),
            vec![Alert::Critical]
        );
        assert!(tracker.observe(26, BatteryState::Charging).is_empty());
        assert_eq!(
            tracker.observe(18, BatteryState::Discharging),
            vec![Alert::Low]
        );

        // Plug then unplug resets both thresholds.
        assert!(tracker.observe(12, BatteryState::Charging).is_empty());
        assert_eq!(
            tracker.observe(12, BatteryState::Discharging),
            vec![Alert::Low]
        );

        // A full battery on AC produces no low alerts.
        let mut full = AlertTracker::default();
        assert!(full.observe(5, BatteryState::Full).is_empty());
        assert!(full.observe(4, BatteryState::Full).is_empty());
    }

    #[test]
    fn notifications_are_suppressed_when_a_de_power_manager_runs() {
        assert!(!notifications_allowed([true, false, false]));
        assert!(!notifications_allowed([false, false, true]));
        assert!(!notifications_allowed([true, true, true]));
        assert!(notifications_allowed([false, false, false]));
        assert_eq!(
            DE_POWER_MANAGERS,
            [
                "org.kde.Solid.PowerManagement",
                "org.gnome.SettingsDaemon.Power",
                "org.xfce.PowerManager",
            ]
        );
    }
}
