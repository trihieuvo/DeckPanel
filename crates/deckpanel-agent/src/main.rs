//! Opens and closes the panel with the Armoury Crate button. Runs in the user
//! session; `deckpaneld` keeps InputPlumber watching the button for as long as
//! this process stays connected.

use std::{
    collections::HashMap,
    ffi::OsStr,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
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
    Osk,
    /// The daemon (re)started, or a panel we started has exited.
    Rearm,
    /// InputPlumber restarted; rebuild the signal subscription.
    InputPlumberChanged,
}

const INPUTPLUMBER_BUS: &str = "org.shadowblip.InputPlumber";

/// InputPlumber's name for a press of the Armoury Crate (QuickAccess) button.
fn is_button_press(event: &str, value: f64) -> bool {
    event == "ui_quick" && value > 0.5
}

/// InputPlumber's name for a press of the Armoury Crate (QuickAccess2) button,
/// either through DeckPanel's derived `ui_osk` mapping or the native `ui_quick2`.
fn is_osk_button_press(event: &str, value: f64) -> bool {
    (event == "ui_osk" || event == "ui_quick2") && value > 0.5
}

const GLASSKEY_BUS_NAME: &str = "io.github.glasskey.UI1";

#[zbus::proxy(
    interface = "io.github.glasskey.UI1",
    default_service = "io.github.glasskey.UI1",
    default_path = "/io/github/glasskey/UI"
)]
trait GlassKeyUi {
    fn toggle(&self) -> zbus::Result<()>;
}

#[zbus::proxy(
    interface = "io.github.trihieuvo.Fcitx5OskCustom.Controller1",
    default_service = "io.github.trihieuvo.Fcitx5OskCustom",
    default_path = "/io/github/trihieuvo/Fcitx5OskCustom/Controller"
)]
trait FcitxOsk {
    #[zbus(property)]
    fn visible(&self) -> zbus::Result<bool>;
    fn force_show(&self) -> zbus::Result<()>;
    fn force_hide(&self) -> zbus::Result<()>;
}

#[zbus::proxy(
    interface = "org.kde.kwin.VirtualKeyboard",
    default_service = "org.kde.KWin",
    default_path = "/VirtualKeyboard"
)]
trait VirtualKeyboard {
    #[zbus(property, name = "available")]
    fn available(&self) -> zbus::Result<bool>;
    #[zbus(property, name = "visible")]
    fn visible(&self) -> zbus::Result<bool>;
    #[zbus(property, name = "active")]
    fn set_active(&self, active: bool) -> zbus::Result<()>;
    #[zbus(name = "forceActivate")]
    fn force_activate(&self) -> zbus::Result<()>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OskBackend {
    GlassKeyDbus,
    GlassKeySpawn,
    Fcitx5,
    KWin,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ToggleAction {
    Show,
    Hide,
}

fn decide_toggle_action(currently_visible: bool) -> ToggleAction {
    if currently_visible {
        ToggleAction::Hide
    } else {
        ToggleAction::Show
    }
}

fn is_executable_file(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        path.metadata()
            .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

fn find_binary_in(exe_dir: Option<&Path>, path_var: Option<&OsStr>, name: &str) -> Option<PathBuf> {
    if let Some(dir) = exe_dir {
        let candidate = dir.join(name);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    if let Some(paths) = path_var {
        for dir in std::env::split_paths(paths) {
            let candidate = dir.join(name);
            if is_executable_file(&candidate) {
                return Some(candidate);
            }
        }
    }
    None
}

fn glasskey_binary_path() -> Option<PathBuf> {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf));
    let path_var = std::env::var_os("PATH");
    find_binary_in(exe_dir.as_deref(), path_var.as_deref(), "glasskey-ui")
}

fn spawn_glasskey_toggle(bin: &Path) -> std::io::Result<()> {
    let mut child = Command::new(bin)
        .arg("--toggle")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// Runs the virtual keyboard fallback chain:
/// GlassKey (D-Bus Toggle or spawn `--toggle`) -> Fcitx5OskCustom -> KWin VirtualKeyboard.
async fn toggle_osk_with<G, GFut, S, F, FFut, K, KFut>(
    glasskey_owned: bool,
    glasskey_dbus: G,
    glasskey_spawn: S,
    fcitx: F,
    kwin: K,
) -> Result<OskBackend, String>
where
    G: FnOnce() -> GFut,
    GFut: std::future::Future<Output = Result<(), String>>,
    S: FnOnce() -> Result<(), String>,
    F: FnOnce() -> FFut,
    FFut: std::future::Future<Output = Result<(), String>>,
    K: FnOnce() -> KFut,
    KFut: std::future::Future<Output = Result<(), String>>,
{
    let mut errors = Vec::new();
    if glasskey_owned {
        match glasskey_dbus().await {
            Ok(()) => return Ok(OskBackend::GlassKeyDbus),
            Err(err) => errors.push(format!("glasskey dbus: {err}")),
        }
    } else {
        match glasskey_spawn() {
            Ok(()) => return Ok(OskBackend::GlassKeySpawn),
            Err(err) => errors.push(format!("glasskey spawn: {err}")),
        }
    }
    match fcitx().await {
        Ok(()) => return Ok(OskBackend::Fcitx5),
        Err(err) => errors.push(format!("fcitx5-osk: {err}")),
    }
    match kwin().await {
        Ok(()) => return Ok(OskBackend::KWin),
        Err(err) => errors.push(format!("kwin: {err}")),
    }
    Err(errors.join("; "))
}

async fn toggle_virtual_keyboard() -> Result<(), String> {
    let conn = zbus::connection::Builder::session()
        .method_timeout(Duration::from_secs(2))
        .build()
        .await
        .map_err(|error| format!("session bus: {error}"))?;
    let glasskey_owned = match zbus::fdo::DBusProxy::new(&conn).await {
        Ok(bus) => match zbus::names::BusName::try_from(GLASSKEY_BUS_NAME) {
            Ok(name) => bus.name_has_owner(name).await.unwrap_or(false),
            Err(_) => false,
        },
        Err(_) => false,
    };

    toggle_osk_with(
        glasskey_owned,
        || async {
            let proxy = GlassKeyUiProxy::new(&conn)
                .await
                .map_err(|err| err.to_string())?;
            proxy.toggle().await.map_err(|err| err.to_string())
        },
        || {
            let bin =
                glasskey_binary_path().ok_or_else(|| "glasskey-ui not found".to_owned())?;
            spawn_glasskey_toggle(&bin).map_err(|err| err.to_string())
        },
        || async {
            let osk = FcitxOskProxy::builder(&conn)
                .cache_properties(zbus::proxy::CacheProperties::No)
                .build()
                .await
                .map_err(|err| err.to_string())?;
            let visible = osk.visible().await.map_err(|err| err.to_string())?;
            match decide_toggle_action(visible) {
                ToggleAction::Hide => osk.force_hide().await.map_err(|err| err.to_string()),
                ToggleAction::Show => osk.force_show().await.map_err(|err| err.to_string()),
            }
        },
        || async {
            let keyboard = VirtualKeyboardProxy::builder(&conn)
                .cache_properties(zbus::proxy::CacheProperties::No)
                .build()
                .await
                .map_err(|err| err.to_string())?;
            if !keyboard.available().await.map_err(|err| err.to_string())? {
                return Err("unavailable".into());
            }
            let visible = keyboard.visible().await.map_err(|err| err.to_string())?;
            match decide_toggle_action(visible) {
                ToggleAction::Hide => keyboard
                    .set_active(false)
                    .await
                    .map_err(|err| err.to_string()),
                ToggleAction::Show => {
                    keyboard.set_active(true).await.map_err(|err| err.to_string())?;
                    keyboard
                        .force_activate()
                        .await
                        .map_err(|err| err.to_string())
                }
            }
        },
    )
    .await
    .map(|_| ())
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

const OSK_DEBOUNCE: Duration = Duration::from_millis(300);

/// Serializes OSK toggles and drops duplicate triggers within [`OSK_DEBOUNCE`].
#[derive(Default)]
struct OskGate {
    in_flight: AtomicBool,
    last_trigger: Mutex<Option<Instant>>,
}

struct OskPermit(Arc<OskGate>);

impl Drop for OskPermit {
    fn drop(&mut self) {
        self.0.in_flight.store(false, Ordering::Release);
    }
}

impl OskGate {
    fn try_acquire(self: &Arc<Self>, now: Instant) -> Option<OskPermit> {
        if self
            .in_flight
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return None;
        }
        let mut last = self.last_trigger.lock().unwrap_or_else(|e| e.into_inner());
        if last.is_some_and(|prev| now.saturating_duration_since(prev) < OSK_DEBOUNCE) {
            drop(last);
            self.in_flight.store(false, Ordering::Release);
            return None;
        }
        *last = Some(now);
        drop(last);
        Some(OskPermit(Arc::clone(self)))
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
    let bus = zbus::fdo::DBusProxy::new(&conn).await?;
    let (exited, mut exits) = mpsc::unbounded::<Event>();
    let osk_gate = Arc::new(OskGate::default());

    arm(&daemon).await;

    loop {
        // Watch InputPlumber owner changes and rebuild the event stream when it
        // restarts so long-press Armoury Crate keeps working without restarting
        // deckpanel-agent.
        let inputplumber_changes = bus
            .receive_name_owner_changed_with_args(&[(0, INPUTPLUMBER_BUS)])
            .await?
            .filter_map(|signal| {
                let back = signal.args().is_ok_and(|args| args.new_owner.is_some());
                std::future::ready(back.then_some(Event::InputPlumberChanged))
            });
        let daemon_restarts = bus
            .receive_name_owner_changed_with_args(&[(0, BUS_NAME)])
            .await?
            .filter_map(|signal| {
                let back = signal.args().is_ok_and(|args| args.new_owner.is_some());
                std::future::ready(back.then_some(Event::Rearm))
            });
        let buttons = match InputPlumberDeviceProxy::new(&conn).await {
            Ok(device) => match device.receive_input_event().await {
                Ok(signals) => signals
                    .filter_map(|signal| {
                        let event = signal.args().ok().and_then(|args| {
                            if is_button_press(args.event, args.value) {
                                Some(Event::Button)
                            } else if is_osk_button_press(args.event, args.value) {
                                Some(Event::Osk)
                            } else {
                                None
                            }
                        });
                        std::future::ready(event)
                    })
                    .boxed(),
                Err(error) => {
                    eprintln!("deckpanel-agent: cannot watch InputPlumber events: {error}");
                    futures_util::stream::empty::<Event>().boxed()
                }
            },
            Err(error) => {
                eprintln!("deckpanel-agent: cannot connect to InputPlumber: {error}");
                futures_util::stream::empty::<Event>().boxed()
            }
        };

        let mut events = select_all([
            buttons,
            daemon_restarts.boxed(),
            inputplumber_changes.boxed(),
            (&mut exits).boxed(),
        ]);
        while let Some(event) = events.next().await {
            match event {
                Event::Button => toggle_panel(exited.clone()),
                Event::Osk => {
                    if let Some(permit) = osk_gate.try_acquire(Instant::now()) {
                        thread::spawn(move || {
                            let _permit = permit;
                            if let Err(error) = zbus::block_on(toggle_virtual_keyboard()) {
                                eprintln!(
                                    "deckpanel-agent: cannot toggle virtual keyboard: {error}"
                                );
                            }
                        });
                    }
                }
                Event::Rearm => arm(&daemon).await,
                Event::InputPlumberChanged => break,
            }
        }
    }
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
        assert!(!is_button_press("ui_quick", 0.5));
        assert!(!is_button_press("ui_guide", 1.0));
        assert!(!is_button_press("ui_osk", 1.0));
    }

    #[test]
    fn only_a_press_of_the_osk_button_counts() {
        assert!(is_osk_button_press("ui_osk", 1.0));
        assert!(is_osk_button_press("ui_osk", 0.8));
        assert!(is_osk_button_press("ui_quick2", 1.0));
        assert!(is_osk_button_press("ui_quick2", 0.8));
        assert!(!is_osk_button_press("ui_osk", 0.5));
        assert!(!is_osk_button_press("ui_osk", 0.0));
        assert!(!is_osk_button_press("ui_quick", 1.0));
        assert!(!is_osk_button_press("ui_guide", 1.0));
    }

    #[test]
    fn toggle_action_inverts_visibility() {
        assert_eq!(decide_toggle_action(true), ToggleAction::Hide);
        assert_eq!(decide_toggle_action(false), ToggleAction::Show);
    }

    #[test]
    fn osk_fallback_chain_prefers_glasskey_then_fcitx_then_kwin() {
        // GlassKey owned -> calls D-Bus Toggle(), never spawns or falls back.
        let picked = zbus::block_on(toggle_osk_with(
            true,
            || async { Ok(()) },
            || panic!("must not spawn when owned"),
            || async { panic!("must not fall back to fcitx") },
            || async { panic!("must not fall back to kwin") },
        ));
        assert_eq!(picked, Ok(OskBackend::GlassKeyDbus));

        // GlassKey not owned -> spawns glasskey-ui --toggle first.
        let picked = zbus::block_on(toggle_osk_with(
            false,
            || async { panic!("must not call dbus when unowned") },
            || Ok(()),
            || async { panic!("must not fall back to fcitx") },
            || async { panic!("must not fall back to kwin") },
        ));
        assert_eq!(picked, Ok(OskBackend::GlassKeySpawn));

        // GlassKey owned but D-Bus toggle fails transiently -> must NOT spawn a
        // duplicate instance; fall through to Fcitx5 directly.
        let picked = zbus::block_on(toggle_osk_with(
            true,
            || async { Err("dbus error".into()) },
            || panic!("must not spawn a duplicate while GlassKey owns the bus name"),
            || async { Ok(()) },
            || async { panic!("must not fall back to kwin") },
        ));
        assert_eq!(picked, Ok(OskBackend::Fcitx5));

        // GlassKey spawn missing & Fcitx5 failing -> falls back to KWin.
        let picked = zbus::block_on(toggle_osk_with(
            false,
            || async { panic!("must not call dbus when unowned") },
            || Err("not found".into()),
            || async { Err("absent".into()) },
            || async { Ok(()) },
        ));
        assert_eq!(picked, Ok(OskBackend::KWin));

        // All failing -> returns combined error.
        let err = zbus::block_on(toggle_osk_with(
            false,
            || async { Ok(()) },
            || Err("missing".into()),
            || async { Err("no fcitx".into()) },
            || async { Err("no kwin".into()) },
        ))
        .unwrap_err();
        assert!(err.contains("glasskey spawn: missing"));
        assert!(err.contains("fcitx5-osk: no fcitx"));
        assert!(err.contains("kwin: no kwin"));
    }

    #[test]
    fn osk_gate_serializes_in_flight_and_debounces_triggers() {
        let gate = Arc::new(OskGate::default());
        let t0 = Instant::now();

        let first = gate.try_acquire(t0);
        assert!(first.is_some());

        // Overlapping trigger is rejected even past the debounce window while in flight.
        assert!(gate.try_acquire(t0 + Duration::from_secs(1)).is_none());

        drop(first);

        // Trigger inside the debounce window after an accepted trigger is rejected.
        assert!(gate.try_acquire(t0 + Duration::from_millis(299)).is_none());

        // Trigger at or past the debounce boundary succeeds.
        let second = gate.try_acquire(t0 + OSK_DEBOUNCE);
        assert!(second.is_some());
        drop(second);

        assert!(gate.try_acquire(t0 + OSK_DEBOUNCE + OSK_DEBOUNCE).is_some());
    }

    #[test]
    fn find_binary_prefers_exe_dir_then_path() {
        let dir = std::env::temp_dir().join(format!(
            "deckpanel-agent-bin-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let exe_dir = dir.join("exe");
        let path_dir = dir.join("path");
        std::fs::create_dir_all(&exe_dir).unwrap();
        std::fs::create_dir_all(&path_dir).unwrap();
        let make_exec = |p: &Path| {
            std::fs::write(p, "#!/bin/sh\n").unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
        };
        let path_bin = path_dir.join("glasskey-ui");
        make_exec(&path_bin);
        assert_eq!(
            find_binary_in(
                Some(&exe_dir),
                Some(path_dir.as_os_str()),
                "glasskey-ui"
            ),
            Some(path_bin)
        );
        let exe_bin = exe_dir.join("glasskey-ui");
        make_exec(&exe_bin);
        assert_eq!(
            find_binary_in(
                Some(&exe_dir),
                Some(path_dir.as_os_str()),
                "glasskey-ui"
            ),
            Some(exe_bin)
        );
        let _ = std::fs::remove_dir_all(&dir);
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
