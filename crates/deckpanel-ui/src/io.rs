//! I/O boundary: D-Bus to `deckpaneld`, InputPlumber signals, sysfs telemetry,
//! timers and the single-instance socket. All of it runs on background threads
//! and talks to the UI through [`Message`].

use std::{
    fmt,
    os::unix::net::UnixListener,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    task::{Context, Poll},
    thread,
    time::{Duration, Instant},
};

use deckpanel_core::{BatteryReading, BatteryStatus, Sysfs, Telemetry};
use deckpanel_ipc::{DaemonProxy, PowerAction};
use futures_util::{
    StreamExt,
    future::{Either, select},
};
use iced::futures::{
    Stream,
    channel::{mpsc::UnboundedSender, oneshot},
};

use crate::{
    input::{HoldRepeat, InputTracker},
    message::Message,
    quick::{self, QuickCommand, QuickEvent, QuickHandle},
    runtime, screen, sleep,
    state::{DEBOUNCE, IoCommand},
};

#[derive(Clone)]
pub struct IoHandle {
    tx: mpsc::Sender<IoCommand>,
    quick: QuickHandle,
    tick_tx: mpsc::Sender<()>,
}

impl IoHandle {
    pub fn send(&self, command: IoCommand) {
        let _ = self.tx.send(command);
    }

    pub fn send_quick(&self, command: QuickCommand) {
        self.quick.send(command);
    }

    pub fn request_quick_shutdown(&self) {
        self.quick.request_shutdown();
    }

    /// Asks for one [`Message::DebounceTick`] once edits have been quiet for a
    /// debounce period, so the panel does not wake up while idle.
    pub fn arm_tick(&self) {
        let _ = self.tick_tx.send(());
    }
}

impl fmt::Debug for IoHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IoHandle").finish_non_exhaustive()
    }
}

pub fn subscription() -> iced::Subscription<Message> {
    iced::Subscription::run(stream)
}

struct QuickSubscription {
    rx: iced::futures::channel::mpsc::UnboundedReceiver<Message>,
    quick: QuickHandle,
    sleep: Option<SleepWatcher>,
    battery: Option<BatteryWatcher>,
}

impl Stream for QuickSubscription {
    type Item = Message;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Message>> {
        Pin::new(&mut self.get_mut().rx).poll_next(cx)
    }
}

impl Drop for QuickSubscription {
    fn drop(&mut self) {
        self.sleep.take();
        self.battery.take();
        self.quick.request_shutdown();
    }
}

fn stream() -> impl Stream<Item = Message> {
    let (out, rx) = iced::futures::channel::mpsc::unbounded::<Message>();
    let (cmd_tx, cmd_rx) = mpsc::channel::<IoCommand>();
    let (tick_tx, tick_rx) = mpsc::channel::<()>();

    let config = runtime::get();
    let use_session = config.use_session_bus;
    let sysfs_root = config.sysfs_root.clone();
    let listener = config
        .listener
        .lock()
        .ok()
        .and_then(|mut guard| guard.take());
    let shutdown = Arc::new(AtomicBool::new(false));

    let quick = {
        let out = out.clone();
        let preferred_output = config.screen.target(&config.connectors);
        quick::spawn_with_backend(
            quick::backend_for(use_session, &sysfs_root, preferred_output),
            config.lang,
            move |event| {
            match event {
                QuickEvent::State(state) => {
                    let _ = out.unbounded_send(Message::QuickState(state));
                }
                QuickEvent::Notice(notice) => {
                    let _ = out.unbounded_send(Message::QuickNotice(notice));
                }
                QuickEvent::ShutdownComplete => {
                    let _ = out.unbounded_send(Message::QuickShutdownComplete);
                }
            }
        })
    };
    let _ = out.unbounded_send(Message::IoReady(IoHandle {
        tx: cmd_tx,
        quick: quick.clone(),
        tick_tx,
    }));
    if let Ok(mut slot) = config.quick.lock() {
        *slot = Some(quick.clone());
    }

    spawn_daemon_worker(
        out.clone(),
        cmd_rx,
        shutdown.clone(),
        use_session,
        quick.clone(),
    );
    spawn_telemetry(
        out.clone(),
        shutdown.clone(),
        sysfs_root.clone(),
        quick.clone(),
    );
    spawn_ticker(out.clone(), tick_rx);
    spawn_input_listener(out.clone(), use_session);
    let watch_system = sleep::should_watch(use_session, &sysfs_root);
    let sleep = spawn_sleep_watcher(out.clone(), watch_system);
    let battery = spawn_upower_battery(out.clone(), watch_system);
    if let Some(listener) = listener {
        spawn_socket_listener(out, listener);
    }

    QuickSubscription {
        rx,
        quick,
        sleep,
        battery,
    }
}

struct SleepWatcher {
    stop: Option<oneshot::Sender<()>>,
    join: Option<thread::JoinHandle<()>>,
}

impl Drop for SleepWatcher {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

fn spawn_sleep_watcher(out: UnboundedSender<Message>, enabled: bool) -> Option<SleepWatcher> {
    if !enabled {
        return None;
    }
    let (stop_tx, stop_rx) = oneshot::channel::<()>();
    let join = thread::Builder::new()
        .name("deckpanel-sleep".into())
        .spawn(move || {
            let result = zbus::block_on(async move {
                let conn = zbus::Connection::system().await?;
                let rule = sleep::prepare_for_sleep_rule()?;
                let mut events = zbus::MessageStream::for_match_rule(rule, &conn, None).await?;
                let mut stop = std::pin::pin!(stop_rx);
                loop {
                    match select(events.next(), stop.as_mut()).await {
                        Either::Left((Some(Ok(message)), _)) => {
                            if sleep::is_sleep_start(&message)
                                && out.unbounded_send(Message::SystemSleep).is_err()
                            {
                                break;
                            }
                        }
                        Either::Left((Some(Err(error)), _)) => {
                            eprintln!("deckpanel-ui: PrepareForSleep watcher: {error}");
                            break;
                        }
                        Either::Left((None, _)) | Either::Right(_) => break,
                    }
                }
                Ok::<(), zbus::Error>(())
            });
            if let Err(error) = result {
                eprintln!("deckpanel-ui: PrepareForSleep watcher: {error}");
            }
        })
        .ok()?;
    Some(SleepWatcher {
        stop: Some(stop_tx),
        join: Some(join),
    })
}

struct BatteryWatcher {
    stop: Option<oneshot::Sender<()>>,
    join: Option<thread::JoinHandle<()>>,
    out: UnboundedSender<Message>,
}

impl Drop for BatteryWatcher {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
        let _ = self.out.unbounded_send(Message::UPowerBattery(None));
    }
}

const UPOWER_DEVICE_INTERFACE: &str = "org.freedesktop.UPower.Device";
const UPOWER_DISPLAY_PATH: &str = "/org/freedesktop/UPower/devices/DisplayDevice";
const UPOWER_BATTERY_PATH: &str = "/org/freedesktop/UPower/devices/battery_BAT0";
const UPOWER_TYPE_BATTERY: u32 = 2;

#[zbus::proxy(
    interface = "org.freedesktop.UPower.Device",
    default_service = "org.freedesktop.UPower",
    default_path = "/org/freedesktop/UPower/devices/DisplayDevice"
)]
trait UPowerDevice {
    #[zbus(property)]
    fn time_to_empty(&self) -> zbus::Result<i64>;
    #[zbus(property)]
    fn time_to_full(&self) -> zbus::Result<i64>;
    #[zbus(property)]
    fn energy_rate(&self) -> zbus::Result<f64>;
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

fn upower_battery(
    state: u32,
    time_to_empty: i64,
    time_to_full: i64,
    energy_rate: f64,
) -> BatteryReading {
    let status = match state {
        1 => Some(BatteryStatus::Charging),
        2 | 3 => Some(BatteryStatus::Discharging),
        4 => Some(BatteryStatus::Full),
        5 | 6 => Some(BatteryStatus::NotCharging),
        _ => None,
    };
    let time_secs = match status {
        Some(BatteryStatus::Discharging) => u64::try_from(time_to_empty).ok(),
        Some(BatteryStatus::Charging) => u64::try_from(time_to_full).ok(),
        _ => None,
    }
    .filter(|secs| *secs > 0);
    let watts = energy_rate
        .is_finite()
        .then(|| energy_rate.abs() as f32);
    BatteryReading {
        status,
        time_secs,
        watts,
    }
}

async fn read_upower_device(
    proxy: &UPowerDeviceProxy<'_>,
) -> zbus::Result<BatteryReading> {
    let state = proxy.state().await?;
    let time_to_empty = proxy.time_to_empty().await?;
    let time_to_full = proxy.time_to_full().await?;
    let energy_rate = proxy.energy_rate().await?;
    Ok(upower_battery(
        state,
        time_to_empty,
        time_to_full,
        energy_rate,
    ))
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

async fn find_upower_path(conn: &zbus::Connection) -> zbus::Result<(String, UPowerDeviceProxy<'_>)> {
    let display = upower_proxy(conn, UPOWER_DISPLAY_PATH).await?;
    // DisplayDevice exists even on machines without a battery; check that it
    // is present and really a battery before trusting its properties.
    let present = display.is_present().await;
    let kind = display.device_type().await;
    if let (Ok(present), Ok(kind)) = (present, kind)
        && usable_display_device(present, kind)
        && display.state().await.is_ok()
    {
        return Ok((UPOWER_DISPLAY_PATH.to_owned(), display));
    }
    let battery = upower_proxy(conn, UPOWER_BATTERY_PATH).await?;
    let present = battery.is_present().await.unwrap_or(true);
    let kind = battery.device_type().await.ok();
    if !present || kind.is_some_and(|kind| !usable_display_device(present, kind)) {
        return Err(zbus::Error::Failure(
            "UPower reports no battery present".into(),
        ));
    }
    battery.state().await?;
    Ok((UPOWER_BATTERY_PATH.to_owned(), battery))
}

fn upower_rule(path: &str) -> zbus::Result<zbus::MatchRule<'static>> {
    zbus::MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender("org.freedesktop.UPower")
        .interface("org.freedesktop.DBus.Properties")
        .member("PropertiesChanged")
        .path(path.to_owned())
        .build()
}

fn upower_properties_relevant(message: &zbus::Message, path: &str) -> bool {
    if message.header().path().map(|p| p.as_str()) != Some(path) {
        return false;
    }
    let Some(signal) = zbus::fdo::PropertiesChanged::from_message(message.clone()) else {
        return false;
    };
    let Ok(args) = signal.args() else {
        return false;
    };
    if args.interface_name.as_str() != UPOWER_DEVICE_INTERFACE {
        return false;
    }
    const KEYS: [&str; 4] = ["TimeToEmpty", "TimeToFull", "EnergyRate", "State"];
    args.changed_properties
        .keys()
        .chain(args.invalidated_properties.iter())
        .any(|key| KEYS.contains(key))
}

fn spawn_upower_battery(out: UnboundedSender<Message>, enabled: bool) -> Option<BatteryWatcher> {
    if !enabled {
        return None;
    }
    let (stop_tx, stop_rx) = oneshot::channel::<()>();
    let out_for_thread = out.clone();
    let out_for_async = out.clone();
    let join = thread::Builder::new()
        .name("deckpanel-upower".into())
        .spawn(move || {
            let result = zbus::block_on(async move {
                let conn = zbus::connection::Builder::system()
                    .method_timeout(quick::COMMAND_TIMEOUT)
                    .build()
                    .await?;
                let (path, proxy) = find_upower_path(&conn).await?;
                if let Ok(reading) = read_upower_device(&proxy).await {
                    let _ = out_for_async.unbounded_send(Message::UPowerBattery(Some(reading)));
                }
                let rule = upower_rule(&path)?;
                let mut events = zbus::MessageStream::for_match_rule(rule, &conn, None).await?;
                let mut stop = std::pin::pin!(stop_rx);
                loop {
                    match select(events.next(), stop.as_mut()).await {
                        Either::Left((Some(Ok(message)), _)) => {
                            if upower_properties_relevant(&message, &path)
                                && let Ok(reading) = read_upower_device(&proxy).await
                                && out_for_async
                                    .unbounded_send(Message::UPowerBattery(Some(reading)))
                                    .is_err()
                            {
                                break;
                            }
                        }
                        Either::Left((Some(Err(error)), _)) => {
                            eprintln!("deckpanel-ui: UPower watcher: {error}");
                            break;
                        }
                        Either::Left((None, _)) | Either::Right(_) => break,
                    }
                }
                Ok::<(), zbus::Error>(())
            });
            if let Err(error) = result {
                eprintln!("deckpanel-ui: UPower watcher: {error}");
            }
            let _ = out_for_thread.unbounded_send(Message::UPowerBattery(None));
        })
        .ok()?;
    Some(BatteryWatcher {
        stop: Some(stop_tx),
        join: Some(join),
        out,
    })
}

async fn connect_bus(use_session: bool) -> zbus::Result<zbus::Connection> {
    if use_session {
        zbus::Connection::session().await
    } else {
        zbus::Connection::system().await
    }
}

fn spawn_ticker(out: UnboundedSender<Message>, arm: mpsc::Receiver<()>) {
    let quiet = DEBOUNCE + Duration::from_millis(10);
    let _ = thread::Builder::new()
        .name("deckpanel-tick".into())
        .spawn(move || {
            while arm.recv().is_ok() {
                while arm.recv_timeout(quiet).is_ok() {}
                if out.unbounded_send(Message::DebounceTick).is_err() {
                    break;
                }
            }
        });
}

fn spawn_telemetry(
    out: UnboundedSender<Message>,
    shutdown: Arc<AtomicBool>,
    sysfs_root: std::path::PathBuf,
    quick: QuickHandle,
) {
    let _ = thread::Builder::new()
        .name("deckpanel-telemetry".into())
        .spawn(move || {
            let sysfs = Sysfs::new(sysfs_root);
            while !shutdown.load(Ordering::Relaxed) {
                let telemetry: Telemetry = sysfs.telemetry();
                if out.unbounded_send(Message::Telemetry(telemetry)).is_err() {
                    break;
                }
                // The existing 1 s telemetry cadence also syncs brightness
                // changes made by other programs.
                quick.poll_brightness();
                thread::sleep(Duration::from_secs(1));
            }
        });
}

fn spawn_socket_listener(out: UnboundedSender<Message>, listener: UnixListener) {
    let _ = thread::Builder::new()
        .name("deckpanel-single".into())
        .spawn(move || {
            // Keep listening while closing, so a new launch cannot steal the socket
            // path that `main` removes on exit.
            for stream in listener.incoming() {
                if stream.is_err() || out.unbounded_send(Message::RemoteClose).is_err() {
                    break;
                }
            }
        });
}

#[zbus::proxy(
    interface = "org.shadowblip.Input.DBusDevice",
    default_service = "org.shadowblip.InputPlumber",
    default_path = "/org/shadowblip/InputPlumber/devices/target/dbus0"
)]
trait InputPlumberDevice {
    #[zbus(signal)]
    fn input_event(&self, event: &str, value: f64) -> zbus::Result<()>;
}

const INPUT_PLUMBER_NAME: &str = "org.shadowblip.InputPlumber";

fn spawn_input_listener(out: UnboundedSender<Message>, use_session: bool) {
    let _ = thread::Builder::new()
        .name("deckpanel-input".into())
        .spawn(move || {
            loop {
                if let Err(error) = zbus::block_on(listen_input(&out, use_session))
                    && out
                        .unbounded_send(Message::InputReady(Err(error.to_string())))
                        .is_err()
                {
                    break;
                }
                thread::sleep(Duration::from_secs(2));
            }
        });
}

/// Forwards gamepad events until InputPlumber leaves or restarts.
async fn listen_input(out: &UnboundedSender<Message>, use_session: bool) -> zbus::Result<()> {
    let conn = connect_bus(use_session).await?;
    let bus = zbus::fdo::DBusProxy::new(&conn).await?;
    let mut owner_changes = bus
        .receive_name_owner_changed_with_args(&[(0, INPUT_PLUMBER_NAME)])
        .await?;
    if !bus.name_has_owner(INPUT_PLUMBER_NAME.try_into()?).await? {
        return Err(zbus::Error::Failure("InputPlumber is not running".into()));
    }
    let proxy = InputPlumberDeviceProxy::new(&conn).await?;
    let mut events = proxy.receive_input_event().await?;
    // Match rule is registered: the UI may now enable interception.
    let _ = out.unbounded_send(Message::InputReady(Ok(())));
    let mut tracker = InputTracker::default();
    let raw = spawn_hold_repeater(out.clone());
    loop {
        match select(events.next(), owner_changes.next()).await {
            Either::Left((Some(signal), _)) => {
                if let Ok(args) = signal.args() {
                    let _ = raw.send((args.event.to_owned(), args.value));
                }
                if let Ok(args) = signal.args()
                    && let Some(action) = tracker.map(args.event, args.value)
                    && out.unbounded_send(Message::Pad(action)).is_err()
                {
                    return Ok(());
                }
            }
            _ => return Ok(()),
        }
    }
}

/// Sends [`Message::PadHeld`] while a direction is held. Ends when the returned
/// sender is dropped.
fn spawn_hold_repeater(out: UnboundedSender<Message>) -> std::sync::mpsc::Sender<(String, f64)> {
    use std::sync::mpsc::RecvTimeoutError;
    let (tx, rx) = std::sync::mpsc::channel::<(String, f64)>();
    std::thread::spawn(move || {
        let mut hold = HoldRepeat::default();
        loop {
            let event = match hold.wait(Instant::now()) {
                Some(wait) => rx.recv_timeout(wait),
                None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
            };
            match event {
                Ok((event, value)) => hold.event(&event, value, Instant::now()),
                Err(RecvTimeoutError::Timeout) => {
                    if let Some(action) = hold.due(Instant::now())
                        && out.unbounded_send(Message::PadHeld(action)).is_err()
                    {
                        return;
                    }
                }
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    });
    tx
}

const PACMAN_LOCK: &str = "/var/lib/pacman/db.lck";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CallFailure {
    /// The daemon disappeared or the bus transport broke.
    DaemonDown,
    /// Business, polkit or sysfs rejection: show a notice and refresh state.
    Business,
}

fn call_failure(error: &zbus::Error) -> CallFailure {
    if is_transport_error(error) {
        CallFailure::DaemonDown
    } else {
        CallFailure::Business
    }
}

/// A daemon that went away or a bus transport failure means the cached proxy
/// is stale; ordinary D-Bus error replies keep the daemon online.
fn is_transport_error(error: &zbus::Error) -> bool {
    use zbus::fdo::Error as Fdo;
    match error {
        zbus::Error::InputOutput(_)
        | zbus::Error::Connection(..)
        | zbus::Error::Failure(_)
        | zbus::Error::Handshake(_) => true,
        zbus::Error::FDO(error) => matches!(
            error.as_ref(),
            Fdo::ServiceUnknown(_)
                | Fdo::NameHasNoOwner(_)
                | Fdo::ZBus(_)
                | Fdo::Disconnected(_)
                | Fdo::NoReply(_)
                | Fdo::IOError(_)
                | Fdo::NoServer(_)
                | Fdo::Timeout(_)
                | Fdo::TimedOut(_)
        ),
        _ => false,
    }
}

struct WorkerState {
    out: UnboundedSender<Message>,
    use_session: bool,
    quick: QuickHandle,
    proxy: Option<DaemonProxy<'static>>,
    daemon_ok: bool,
    want_intercept: bool,
    intercept_active: bool,
}

impl WorkerState {
    fn emit(&self, message: Message) {
        let _ = self.out.unbounded_send(message);
    }

    fn proxy_or_connect(&mut self) -> Result<DaemonProxy<'static>, String> {
        if let Some(proxy) = &self.proxy {
            return Ok(proxy.clone());
        }
        let use_session = self.use_session;
        let proxy = zbus::block_on(async {
            let conn = connect_bus(use_session).await.map_err(|e| e.to_string())?;
            DaemonProxy::new(&conn).await.map_err(|e| e.to_string())
        })?;
        self.proxy = Some(proxy.clone());
        Ok(proxy)
    }

    fn fail(&mut self, error: String) {
        self.proxy = None;
        self.daemon_ok = false;
        // A restarted daemon has forgotten us; ask again once it is back.
        self.intercept_active = false;
        self.emit(Message::DaemonError(error));
    }

    fn refresh_state(&mut self) {
        let result = match self.proxy_or_connect() {
            Ok(proxy) => zbus::block_on(proxy.get_state()).map_err(|e| e.to_string()),
            Err(error) => Err(error),
        };
        match result {
            Ok(state) => {
                self.daemon_ok = true;
                self.emit(Message::DaemonState(state));
                if let Ok(proxy) = self.proxy_or_connect() {
                    if let Ok(fan) = zbus::block_on(proxy.get_fan_state()) {
                        self.emit(Message::FanState(fan));
                    }
                    if let Ok(policy) = zbus::block_on(proxy.get_ac_policy()) {
                        self.emit(Message::AcPolicy(policy));
                    }
                    if let Ok(tuning) = zbus::block_on(proxy.get_tuning_state()) {
                        self.emit(Message::TuningState(tuning));
                    }
                    if let Ok(rgb) = zbus::block_on(proxy.get_rgb_state()) {
                        self.emit(Message::RgbState(rgb));
                    }
                    if let Ok(firmware) = zbus::block_on(proxy.get_firmware_state()) {
                        self.emit(Message::FirmwareState(firmware));
                    }
                    if let Ok(mode) = zbus::block_on(proxy.get_input_mode()) {
                        self.emit(Message::InputMode(mode));
                    }
                }
                self.maybe_enable_intercept();
            }
            Err(error) => self.fail(error),
        }
    }

    fn maybe_enable_intercept(&mut self) {
        if !self.want_intercept || self.intercept_active {
            return;
        }
        let result = match self.proxy_or_connect() {
            Ok(proxy) => zbus::block_on(proxy.set_input_intercept(true)).map_err(|e| e.to_string()),
            Err(error) => Err(error),
        };
        if result.is_ok() {
            self.intercept_active = true;
        }
    }

    fn release_intercept(&mut self) {
        if (self.intercept_active || self.want_intercept)
            && let Ok(proxy) = self.proxy_or_connect()
        {
            let _ = zbus::block_on(proxy.set_input_intercept(false));
        }
        self.intercept_active = false;
        self.want_intercept = false;
    }

    fn list_inhibitors(&mut self, request_id: u64) {
        let proxy = match self.proxy_or_connect() {
            Ok(proxy) => proxy,
            Err(error) => {
                self.fail(error);
                return;
            }
        };
        match zbus::block_on(proxy.list_inhibitors()) {
            Ok(inhibitors) => self.emit(Message::PowerInhibitors {
                request_id,
                inhibitors,
                pacman_locked: std::path::Path::new(PACMAN_LOCK).exists(),
            }),
            Err(error) if is_transport_error(&error) => self.fail(error.to_string()),
            Err(error) => self.emit(Message::PowerInhibitorError {
                request_id,
                error: error.to_string(),
            }),
        }
    }

    fn perform_power(&mut self, action: PowerAction) {
        // Write pending sliders, hand back the gamepad, then ask the daemon.
        self.quick.flush();
        let had_intercept = self.intercept_active || self.want_intercept;
        self.release_intercept();
        let result = match self.proxy_or_connect() {
            Ok(proxy) => zbus::block_on(proxy.power_action(action.as_str()))
                .map_err(|error| (error.to_string(), is_transport_error(&error))),
            Err(error) => Err((error, true)),
        };
        match result {
            Ok(()) => self.emit(Message::PowerDone),
            Err((error, transport)) => {
                if had_intercept {
                    self.want_intercept = true;
                    self.intercept_active = false;
                }
                if transport {
                    self.fail(error);
                } else {
                    if had_intercept {
                        self.maybe_enable_intercept();
                    }
                    self.emit(Message::PowerError(error));
                }
            }
        }
    }

    fn call<F>(&mut self, action: F)
    where
        F: FnOnce(&DaemonProxy<'static>) -> zbus::Result<()>,
    {
        let proxy = match self.proxy_or_connect() {
            Ok(proxy) => proxy,
            Err(error) => {
                self.fail(error);
                return;
            }
        };
        match action(&proxy) {
            Ok(()) => self.refresh_state(),
            Err(error) if call_failure(&error) == CallFailure::DaemonDown => {
                self.fail(error.to_string())
            }
            Err(error) => {
                // Business/polkit/sysfs rejection: keep the daemon online,
                // refresh the real state, then show the error.
                self.refresh_state();
                self.emit(Message::DaemonNotice(error.to_string()));
            }
        }
    }

    fn handle(&mut self, command: IoCommand) {
        match command {
            IoCommand::RefreshState => self.refresh_state(),
            IoCommand::SetTdp(watts) => self.call(|proxy| {
                zbus::block_on(proxy.set_tdp(watts)).map(|_| ())
            }),
            IoCommand::SetPowerLimits(watts) => self.call(|proxy| {
                zbus::block_on(proxy.set_power_limits(watts.spl, watts.sppt, watts.fppt))
                    .map(|_| ())
            }),
            IoCommand::SetProfile(profile) => self.call(|proxy| {
                zbus::block_on(proxy.set_profile(profile.as_str()))
            }),
            IoCommand::SetChargeLimit(percent) => self.call(|proxy| {
                zbus::block_on(proxy.set_charge_limit(percent))
            }),
            IoCommand::ApplyPreset(name) => {
                self.call(|proxy| zbus::block_on(proxy.apply_preset(&name)))
            }
            IoCommand::SavePreset(dto) => {
                self.call(|proxy| zbus::block_on(proxy.save_preset(dto)))
            }
            IoCommand::DeletePreset(name) => {
                self.call(|proxy| zbus::block_on(proxy.delete_preset(&name)))
            }
            IoCommand::ResetDefaultPresets => {
                self.call(|proxy| zbus::block_on(proxy.reset_default_presets()))
            }
            IoCommand::SetFanMode(mode) => {
                self.call(|proxy| zbus::block_on(proxy.set_fan_mode(mode.as_str())))
            }
            IoCommand::SetCustomFanCurve(points) => self.call(|proxy| {
                zbus::block_on(proxy.set_custom_fan_curve(points)).map(|_| ())
            }),
            IoCommand::SetCpuBoost(enabled) => {
                self.call(|proxy| zbus::block_on(proxy.set_cpu_boost(enabled)))
            }
            IoCommand::SetGpuClock(mhz) => self.call(|proxy| {
                zbus::block_on(proxy.set_gpu_clock(mhz)).map(|_| ())
            }),
            IoCommand::SetRgb {
                enabled,
                color,
                brightness,
                effect,
            } => self.call(|proxy| {
                zbus::block_on(proxy.set_rgb(enabled, color, brightness, effect))
            }),
            IoCommand::SetRgbBatteryLevels {
                green_at,
                blue_at,
                yellow_at,
            } => self.call(|proxy| {
                zbus::block_on(proxy.set_rgb_battery_levels(green_at, blue_at, yellow_at))
                    .map(|_| ())
            }),
            IoCommand::SetFirmware(option, enabled) => self.call(|proxy| {
                zbus::block_on(proxy.set_firmware_option(option.as_str(), enabled))
            }),
            IoCommand::SetInputMode(mode) => self.call(|proxy| {
                zbus::block_on(proxy.set_input_mode(mode.as_str()))
            }),
            IoCommand::SetAcPolicy {
                enabled,
                ac_preset,
                battery_preset,
            } => self.call(|proxy| {
                zbus::block_on(proxy.set_ac_policy(enabled, &ac_preset, &battery_preset))
            }),
            IoCommand::EnableIntercept => {
                self.want_intercept = true;
                // Sent whenever InputPlumber (re)appears, which resets its mode.
                self.intercept_active = false;
                self.maybe_enable_intercept();
            }
            IoCommand::SaveScreen(pref) => {
                if let Err(error) = screen::save(&pref) {
                    eprintln!("deckpanel-ui: failed to save display selection: {error}");
                }
            }
            IoCommand::ListInhibitors(request_id) => self.list_inhibitors(request_id),
            IoCommand::Power(action) => self.perform_power(action),
            IoCommand::Quick(_) => {}
            IoCommand::Shutdown => {}
        }
    }
}

fn spawn_daemon_worker(
    out: UnboundedSender<Message>,
    rx: mpsc::Receiver<IoCommand>,
    shutdown: Arc<AtomicBool>,
    use_session: bool,
    quick: QuickHandle,
) {
    let _ = thread::Builder::new()
        .name("deckpanel-daemon".into())
        .spawn(move || {
            let mut state = WorkerState {
                out,
                use_session,
                quick,
                proxy: None,
                daemon_ok: false,
                want_intercept: false,
                intercept_active: false,
            };
            state.refresh_state();

            loop {
                let command = if state.daemon_ok {
                    match rx.recv() {
                        Ok(command) => Some(command),
                        Err(_) => {
                            state.release_intercept();
                            break;
                        }
                    }
                } else {
                    match rx.recv_timeout(Duration::from_millis(1000)) {
                        Ok(command) => Some(command),
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            state.refresh_state();
                            continue;
                        }
                        Err(mpsc::RecvTimeoutError::Disconnected) => {
                            state.release_intercept();
                            break;
                        }
                    }
                };

                match command {
                    Some(IoCommand::Shutdown) => {
                        state.release_intercept();
                        let _ = state.out.unbounded_send(Message::ShutdownComplete);
                        break;
                    }
                    Some(command) => state.handle(command),
                    None => {}
                }
            }

            shutdown.store(true, Ordering::Relaxed);
        });
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    #[test]
    fn display_device_must_be_present_battery_before_trusting_it() {
        assert!(usable_display_device(true, 2));
        assert!(!usable_display_device(false, 2));
        assert!(!usable_display_device(true, 1));
        assert!(!usable_display_device(true, 0));
        assert!(!usable_display_device(false, 0));
    }

    #[test]
    fn dropped_battery_watcher_clears_upower_reading() {
        let (out, mut rx) = iced::futures::channel::mpsc::unbounded::<Message>();
        let watcher = BatteryWatcher {
            stop: None,
            join: None,
            out,
        };
        drop(watcher);
        assert!(matches!(rx.try_recv(), Ok(Message::UPowerBattery(None))));
    }

    #[test]
    fn maps_upower_device_properties_and_filters_estimates() {
        let discharging = upower_battery(2, 5340, 0, 8.2);
        assert_eq!(discharging.status, Some(BatteryStatus::Discharging));
        assert_eq!(discharging.time_secs, Some(5340));
        assert_eq!(discharging.watts, Some(8.2));
        assert!(deckpanel_core::valid_battery_time_secs(5340, discharging.watts).is_some());

        // UPower's absurd estimate is rejected by the same filter as sysfs.
        let bogus = upower_battery(2, 5_332_560, 0, 0.015);
        assert_eq!(bogus.time_secs, Some(5_332_560));
        assert_eq!(
            deckpanel_core::valid_battery_time_secs(bogus.time_secs.unwrap(), bogus.watts),
            None
        );

        let charging = upower_battery(1, 0, 2700, 12.5);
        assert_eq!(charging.status, Some(BatteryStatus::Charging));
        assert_eq!(charging.time_secs, Some(2700));
        let full = upower_battery(4, 0, 0, 0.0);
        assert_eq!(full.status, Some(BatteryStatus::Full));
        assert_eq!(full.time_secs, None);
    }

    #[test]
    fn call_failures_classify_business_polkit_and_sysfs_as_not_daemon_loss() {
        let fdo = |error| zbus::Error::FDO(Box::new(error));
        assert_eq!(
            call_failure(&zbus::Error::FDO(Box::new(zbus::fdo::Error::Failed(
                "sysfs write failed".into()
            )))),
            CallFailure::Business
        );
        assert_eq!(
            call_failure(&fdo(zbus::fdo::Error::AccessDenied("polkit".into()))),
            CallFailure::Business
        );
        assert_eq!(
            call_failure(&fdo(zbus::fdo::Error::InvalidArgs("bad".into()))),
            CallFailure::Business
        );
        assert_eq!(
            call_failure(&zbus::Error::InputOutput(Arc::new(std::io::Error::other(
                "closed"
            )))),
            CallFailure::DaemonDown
        );
        assert_eq!(
            call_failure(&fdo(zbus::fdo::Error::ServiceUnknown("gone".into()))),
            CallFailure::DaemonDown
        );
    }

    #[test]
    fn transport_and_missing_daemon_errors_are_not_business_failures() {
        let fdo = |error| zbus::Error::FDO(Box::new(error));
        assert!(is_transport_error(&zbus::Error::InputOutput(Arc::new(
            std::io::Error::other("bus closed")
        ))));
        assert!(is_transport_error(&fdo(zbus::fdo::Error::ServiceUnknown(
            "service unknown".into()
        ))));
        assert!(is_transport_error(&fdo(zbus::fdo::Error::NameHasNoOwner(
            "no owner".into()
        ))));
        assert!(is_transport_error(&fdo(zbus::fdo::Error::Disconnected(
            "gone".into()
        ))));

        // The daemon's own rejections (updating, denied, bad arguments) stay
        // business errors shown in the power section.
        assert!(!is_transport_error(&fdo(zbus::fdo::Error::Failed(
            "update in progress".into()
        ))));
        assert!(!is_transport_error(&fdo(zbus::fdo::Error::AccessDenied(
            "denied".into()
        ))));
        assert!(!is_transport_error(&fdo(zbus::fdo::Error::InvalidArgs(
            "bad".into()
        ))));
    }
}
