use std::{
    collections::HashSet,
    io::{BufRead, BufReader, Read},
    process::{Child, Command, Stdio},
    sync::{Arc, Condvar, Mutex},
    task::{Poll, Waker},
    thread,
    time::{Duration, Instant},
};

use deckpanel_core::{RfkillState, Sysfs, brightness_to_percent, brightness_to_raw};

use crate::display::{DisplayBackend, DisplayState, KScreenBackend, Rotation, VrrPolicy};
use crate::mangohud::{self, MangoHudState};
use futures_util::{
    StreamExt,
    future::{Either, poll_fn, select},
    stream::SelectAll,
};
use iced::futures::channel::{mpsc as fmpsc, oneshot};

use super::{
    AudioOutput, COMMAND_TIMEOUT, QuickBackend, RadioKind, RadioState, VolumeSnapshot,
    WirelessNotify, pactl_sink_event, parse_wpctl_status, parse_wpctl_volume,
};

const PACTL_RESTART: Duration = Duration::from_secs(2);
const PROCESS_POLL: Duration = Duration::from_millis(5);
const BLUETOOTH_RETRY: Duration = Duration::from_millis(100);
const DEFAULT_SINK: &str = "@DEFAULT_AUDIO_SINK@";
const DEFAULT_SOURCE: &str = "@DEFAULT_AUDIO_SOURCE@";
const LOGIND_DESTINATION: &str = "org.freedesktop.login1";
const LOGIND_SESSION_AUTO: &str = "/org/freedesktop/login1/session/auto";
const LOGIND_USER_SELF: &str = "/org/freedesktop/login1/user/self";
const NM_DESTINATION: &str = "org.freedesktop.NetworkManager";
const NM_PATH: &str = "/org/freedesktop/NetworkManager";
const NM_INTERFACE: &str = "org.freedesktop.NetworkManager";
const NM_WIFI_DEVICE_TYPE: u32 = 2;
const NM_WIFI_KEYS: [&str; 2] = ["WirelessEnabled", "WirelessHardwareEnabled"];
const BLUEZ_DESTINATION: &str = "org.bluez";
const BLUEZ_ADAPTER_INTERFACE: &str = "org.bluez.Adapter1";
const BLUEZ_ADAPTER_KEYS: [&str; 2] = ["Powered", "PowerState"];

#[zbus::proxy(
    interface = "org.freedesktop.NetworkManager",
    default_service = "org.freedesktop.NetworkManager",
    default_path = "/org/freedesktop/NetworkManager"
)]
trait NetworkManager {
    #[zbus(property)]
    fn wireless_enabled(&self) -> zbus::Result<bool>;
    #[zbus(property)]
    fn set_wireless_enabled(&self, value: bool) -> zbus::Result<()>;
    #[zbus(property)]
    fn wireless_hardware_enabled(&self) -> zbus::Result<bool>;
    fn get_devices(&self) -> zbus::Result<Vec<zbus::OwnedObjectPath>>;
}

#[zbus::proxy(
    interface = "org.freedesktop.NetworkManager.Device",
    default_service = "org.freedesktop.NetworkManager",
    default_path = "/"
)]
trait NetworkManagerDevice {
    #[zbus(property)]
    fn device_type(&self) -> zbus::Result<u32>;
}

#[zbus::proxy(
    interface = "org.bluez.Adapter1",
    default_service = "org.bluez",
    default_path = "/"
)]
trait BluezAdapter {
    #[zbus(property)]
    fn set_powered(&self, value: bool) -> zbus::Result<()>;
}

struct PactlInner {
    stopped: bool,
    child: Option<Child>,
}

struct PactlShared {
    inner: Mutex<PactlInner>,
    cv: Condvar,
}

impl PactlShared {
    fn lock(&self) -> std::sync::MutexGuard<'_, PactlInner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn is_stopped(&self) -> bool {
        self.lock().stopped
    }
}

fn kill_reap(process: &mut Child) {
    let _ = process.kill();
    let _ = process.wait();
}

pub(super) struct PactlWatcher {
    shared: Arc<PactlShared>,
    join: Option<thread::JoinHandle<()>>,
}

impl PactlWatcher {
    pub(super) fn spawn(notify: Box<dyn Fn() + Send>) -> Self {
        Self::start("pactl", &["subscribe"], Some(("LC_ALL", "C")), notify)
    }

    #[cfg(test)]
    pub(super) fn spawn_with(program: &str, args: &[&str], notify: Box<dyn Fn() + Send>) -> Self {
        Self::start(program, args, None, notify)
    }

    fn start(
        program: &str,
        args: &[&str],
        env: Option<(&str, &str)>,
        notify: Box<dyn Fn() + Send>,
    ) -> Self {
        let program = program.to_owned();
        let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
        let env = env.map(|(key, value)| (key.to_owned(), value.to_owned()));
        let shared = Arc::new(PactlShared {
            inner: Mutex::new(PactlInner {
                stopped: false,
                child: None,
            }),
            cv: Condvar::new(),
        });
        let thread_shared = Arc::clone(&shared);
        let join = thread::Builder::new()
            .name("deckpanel-pactl".into())
            .spawn(move || {
                loop {
                    if thread_shared.is_stopped() {
                        break;
                    }
                    let mut command = Command::new(&program);
                    command
                        .args(&args)
                        .stdin(Stdio::null())
                        .stdout(Stdio::piped())
                        .stderr(Stdio::null());
                    if let Some((key, value)) = &env {
                        command.env(key, value);
                    }
                    let Ok(mut process) = command.spawn() else {
                        // Missing pactl: volume controls still work, sync is lost.
                        break;
                    };
                    let Some(stdout) = process.stdout.take() else {
                        kill_reap(&mut process);
                        break;
                    };
                    {
                        let mut inner = thread_shared.lock();
                        if inner.stopped {
                            drop(inner);
                            kill_reap(&mut process);
                            break;
                        }
                        inner.child = Some(process);
                    }
                    for line in BufReader::new(stdout).lines() {
                        if thread_shared.is_stopped() {
                            break;
                        }
                        if let Ok(line) = line
                            && pactl_sink_event(&line)
                        {
                            notify();
                        }
                    }
                    let exited = thread_shared.lock().child.take();
                    if let Some(mut process) = exited {
                        kill_reap(&mut process);
                    }
                    let mut inner = thread_shared.lock();
                    let deadline = Instant::now() + PACTL_RESTART;
                    while !inner.stopped {
                        let now = Instant::now();
                        if now >= deadline {
                            break;
                        }
                        let (guard, result) = thread_shared
                            .cv
                            .wait_timeout(inner, deadline - now)
                            .unwrap_or_else(|e| e.into_inner());
                        inner = guard;
                        if result.timed_out() {
                            break;
                        }
                    }
                    if inner.stopped {
                        break;
                    }
                }
            })
            .ok();
        Self { shared, join }
    }

    pub(super) fn stop(&mut self) {
        let process = {
            let mut inner = self.shared.lock();
            inner.stopped = true;
            self.shared.cv.notify_all();
            inner.child.take()
        };
        if let Some(mut process) = process {
            kill_reap(&mut process);
        }
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

impl Drop for PactlWatcher {
    fn drop(&mut self) {
        self.stop();
    }
}

#[derive(Debug)]
pub(crate) struct CommandOutput {
    pub(crate) status: std::process::ExitStatus,
    pub(crate) stdout: String,
    pub(crate) stderr: String,
}

fn run_command(
    mut command: Command,
    timeout: Duration,
    stop: Option<&StopLatch>,
) -> Result<CommandOutput, String> {
    let program = command.get_program().to_string_lossy().into_owned();
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command
        .spawn()
        .map_err(|error| format!("không chạy được {program}: {error}"))?;
    let started = Instant::now();
    loop {
        if stop.is_some_and(StopLatch::is_stopped) {
            kill_reap(&mut child);
            return Err("đã dừng".into());
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                let mut stdout = String::new();
                let mut stderr = String::new();
                if let Some(mut pipe) = child.stdout.take() {
                    let _ = pipe.read_to_string(&mut stdout);
                }
                if let Some(mut pipe) = child.stderr.take() {
                    let _ = pipe.read_to_string(&mut stderr);
                }
                return Ok(CommandOutput {
                    status,
                    stdout,
                    stderr,
                });
            }
            Ok(None) if started.elapsed() >= timeout => {
                kill_reap(&mut child);
                return Err(format!("{program} quá hạn sau {timeout:?}"));
            }
            Ok(None) => thread::sleep(PROCESS_POLL),
            Err(error) => {
                kill_reap(&mut child);
                return Err(format!("không chờ được {program}: {error}"));
            }
        }
    }
}

/// Runs a short helper command with a timeout, killing and reaping on timeout
/// (and on any error) so no zombie is left behind.
pub(crate) fn command_with_timeout(
    command: Command,
    timeout: Duration,
) -> Result<CommandOutput, String> {
    run_command(command, timeout, None)
}

async fn command_with_stop(
    command: Command,
    timeout: Duration,
    stop: &StopLatch,
) -> Result<CommandOutput, String> {
    let (tx, rx) = oneshot::channel();
    let stop_thread = stop.clone();
    let _ = thread::Builder::new()
        .name("deckpanel-rfkill".into())
        .spawn(move || {
            let _ = tx.send(run_command(command, timeout, Some(&stop_thread)));
        });
    let mut rx = std::pin::pin!(rx);
    let mut stopped = std::pin::pin!(stop.wait());
    match select(rx.as_mut(), stopped.as_mut()).await {
        Either::Left((Ok(result), _)) => result,
        Either::Left((Err(_), _)) => Err("rfkill đã dừng".into()),
        Either::Right(_) => Err("đã dừng".into()),
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct WirelessCache {
    wifi: RadioState,
    bluetooth: RadioState,
}

#[derive(Default)]
struct StopInner {
    stopped: bool,
    waker: Option<Waker>,
}

#[derive(Clone, Default)]
pub(super) struct StopLatch {
    inner: Arc<Mutex<StopInner>>,
}

impl StopLatch {
    pub(super) fn new() -> Self {
        Self::default()
    }

    pub(super) fn stop(&self) {
        let mut inner = self.inner.lock().expect("stop latch poisoned");
        inner.stopped = true;
        if let Some(waker) = inner.waker.take() {
            waker.wake();
        }
    }

    pub(super) fn is_stopped(&self) -> bool {
        self.inner.lock().expect("stop latch poisoned").stopped
    }

    pub(super) async fn wait(&self) {
        poll_fn(|cx| {
            let mut inner = self.inner.lock().expect("stop latch poisoned");
            if inner.stopped {
                Poll::Ready(())
            } else {
                inner.waker = Some(cx.waker().clone());
                Poll::Pending
            }
        })
        .await
    }
}

pub(super) async fn until_stopped<F: std::future::Future>(
    stop: &StopLatch,
    future: F,
) -> Option<F::Output> {
    let mut future = std::pin::pin!(future);
    let mut stopped = std::pin::pin!(stop.wait());
    match select(future.as_mut(), stopped.as_mut()).await {
        Either::Left((output, _)) => Some(output),
        Either::Right(_) => None,
    }
}

async fn delay(duration: Duration) {
    let (tx, rx) = oneshot::channel();
    let _ = thread::Builder::new()
        .name("deckpanel-delay".into())
        .spawn(move || {
            thread::sleep(duration);
            let _ = tx.send(());
        });
    let _ = rx.await;
}

enum RadioRequest {
    Set {
        kind: RadioKind,
        enabled: bool,
        done: Box<dyn FnOnce(Result<(), String>) + Send>,
    },
}

struct RadioShared {
    cache: Mutex<WirelessCache>,
    notify: WirelessNotify,
    stop: StopLatch,
    connection: Mutex<Option<Result<zbus::Connection, String>>>,
    connection_cv: Condvar,
}

impl RadioShared {
    fn publish_connection(&self, result: Result<zbus::Connection, String>) {
        *self.connection.lock().expect("radio connection poisoned") = Some(result);
        self.connection_cv.notify_all();
    }

    fn connection(&self) -> Result<zbus::Connection, String> {
        let deadline = Instant::now() + COMMAND_TIMEOUT;
        let mut slot = self.connection.lock().expect("radio connection poisoned");
        loop {
            match slot.as_ref() {
                Some(Ok(connection)) => return Ok(connection.clone()),
                Some(Err(error)) => return Err(error.clone()),
                None => {}
            }
            if self.stop.is_stopped() {
                return Err("D-Bus đã dừng".into());
            }
            let now = Instant::now();
            if now >= deadline {
                return Err("D-Bus chưa sẵn sàng".into());
            }
            let (guard, _) = self
                .connection_cv
                .wait_timeout(slot, deadline - now)
                .unwrap_or_else(|e| e.into_inner());
            slot = guard;
        }
    }
}

struct WirelessRuntime {
    shared: Arc<RadioShared>,
    requests: fmpsc::UnboundedSender<RadioRequest>,
    thread: Option<thread::JoinHandle<()>>,
}

impl WirelessRuntime {
    fn new(sysfs: Sysfs, notify: Box<dyn Fn() + Send>) -> Self {
        let shared = Arc::new(RadioShared {
            cache: Mutex::new(WirelessCache::default()),
            notify: Arc::new(Mutex::new(notify)),
            stop: StopLatch::new(),
            connection: Mutex::new(None),
            connection_cv: Condvar::new(),
        });
        let (tx, rx) = fmpsc::unbounded();
        let thread = spawn_radio_thread(Arc::clone(&shared), rx, sysfs);
        Self {
            shared,
            requests: tx,
            thread,
        }
    }

    fn cached(&self, kind: RadioKind) -> RadioState {
        let cache = self.shared.cache.lock().expect("wireless cache poisoned");
        match kind {
            RadioKind::Wifi => cache.wifi,
            RadioKind::Bluetooth => cache.bluetooth,
        }
    }

    fn connection(&self) -> Result<zbus::Connection, String> {
        self.shared.connection()
    }

    fn send(
        &self,
        kind: RadioKind,
        enabled: bool,
        done: Box<dyn FnOnce(Result<(), String>) + Send>,
    ) {
        let request = RadioRequest::Set {
            kind,
            enabled,
            done,
        };
        if let Err(error) = self.requests.unbounded_send(request)
            && let RadioRequest::Set { done, .. } = error.into_inner()
        {
            done(Err("worker Wi-Fi/Bluetooth đã dừng".into()));
        }
    }

    fn shutdown(&mut self) {
        self.shared.stop.stop();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for WirelessRuntime {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn update_cache(
    cache: &Mutex<WirelessCache>,
    notify: &WirelessNotify,
    kind: RadioKind,
    state: RadioState,
) {
    let changed = {
        let mut cache = cache.lock().expect("wireless cache poisoned");
        let slot = match kind {
            RadioKind::Wifi => &mut cache.wifi,
            RadioKind::Bluetooth => &mut cache.bluetooth,
        };
        if *slot == state {
            false
        } else {
            *slot = state;
            true
        }
    };
    if changed && let Ok(callback) = notify.lock() {
        callback();
    }
}

async fn connect_bus() -> zbus::Result<zbus::Connection> {
    zbus::connection::Builder::system()
        .method_timeout(COMMAND_TIMEOUT)
        .build()
        .await
}

fn signal_rule(
    sender: &'static str,
    interface: &'static str,
    member: &'static str,
    path: Option<&'static str>,
    arg0: Option<&'static str>,
) -> Option<zbus::MatchRule<'static>> {
    let mut builder = zbus::MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender(sender)
        .interface(interface)
        .member(member);
    if let Some(path) = path {
        builder = builder.path(path);
    }
    if let Some(arg0) = arg0 {
        builder = builder.arg(0, arg0);
    }
    builder.build().ok()
}

fn name_owner_rule(name: &'static str) -> Option<zbus::MatchRule<'static>> {
    signal_rule(
        "org.freedesktop.DBus",
        "org.freedesktop.DBus",
        "NameOwnerChanged",
        None,
        Some(name),
    )
}

fn rules(rules: [Option<zbus::MatchRule<'static>>; 4]) -> Vec<zbus::MatchRule<'static>> {
    rules.into_iter().flatten().collect()
}

pub(super) fn wifi_rules() -> Vec<zbus::MatchRule<'static>> {
    rules([
        name_owner_rule(NM_DESTINATION),
        signal_rule(
            NM_DESTINATION,
            "org.freedesktop.DBus.Properties",
            "PropertiesChanged",
            Some(NM_PATH),
            Some(NM_INTERFACE),
        ),
        signal_rule(
            NM_DESTINATION,
            NM_INTERFACE,
            "DeviceAdded",
            Some(NM_PATH),
            None,
        ),
        signal_rule(
            NM_DESTINATION,
            NM_INTERFACE,
            "DeviceRemoved",
            Some(NM_PATH),
            None,
        ),
    ])
}

pub(super) fn bluetooth_rules() -> Vec<zbus::MatchRule<'static>> {
    rules([
        name_owner_rule(BLUEZ_DESTINATION),
        signal_rule(
            BLUEZ_DESTINATION,
            "org.freedesktop.DBus.Properties",
            "PropertiesChanged",
            None,
            Some(BLUEZ_ADAPTER_INTERFACE),
        ),
        signal_rule(
            BLUEZ_DESTINATION,
            "org.freedesktop.DBus.ObjectManager",
            "InterfacesAdded",
            None,
            None,
        ),
        signal_rule(
            BLUEZ_DESTINATION,
            "org.freedesktop.DBus.ObjectManager",
            "InterfacesRemoved",
            None,
            None,
        ),
    ])
}

pub(super) fn properties_changed_relevant(
    interface: &str,
    changed: &[&str],
    invalidated: &[&str],
    wanted_interface: &str,
    wanted: &[&str],
) -> bool {
    interface == wanted_interface
        && changed
            .iter()
            .chain(invalidated)
            .any(|key| wanted.contains(key))
}

pub(super) fn interfaces_changed_relevant<'a>(
    interfaces: impl IntoIterator<Item = &'a str>,
    wanted: &str,
) -> bool {
    interfaces.into_iter().any(|interface| interface == wanted)
}

fn properties_changed_match(msg: &zbus::Message, interface: &str, keys: &[&str]) -> bool {
    let Some(signal) = zbus::fdo::PropertiesChanged::from_message(msg.clone()) else {
        return false;
    };
    let Ok(args) = signal.args() else {
        return false;
    };
    let changed: Vec<&str> = args.changed_properties.keys().copied().collect();
    let invalidated: Vec<&str> = args.invalidated_properties.iter().copied().collect();
    properties_changed_relevant(
        args.interface_name.as_str(),
        &changed,
        &invalidated,
        interface,
        keys,
    )
}

pub(super) fn wifi_state(has_wifi: bool, enabled: bool, hardware_enabled: bool) -> RadioState {
    RadioState {
        available: has_wifi,
        enabled: has_wifi && enabled && hardware_enabled,
        hardware_blocked: has_wifi && !hardware_enabled,
        soft_blocked: false,
        busy: false,
    }
}

pub(super) fn bluetooth_state(adapter: Option<bool>, rfkill: Option<RfkillState>) -> RadioState {
    let hardware_blocked = rfkill.is_some_and(|state| state.hard_blocked);
    let soft_blocked = rfkill.is_some_and(|state| state.soft_blocked);
    match adapter {
        Some(powered) => RadioState {
            available: true,
            enabled: powered && !hardware_blocked && !soft_blocked,
            hardware_blocked,
            soft_blocked,
            busy: false,
        },
        None if hardware_blocked || soft_blocked => RadioState {
            available: true,
            enabled: false,
            hardware_blocked,
            soft_blocked,
            busy: false,
        },
        None => RadioState::default(),
    }
}

async fn service_owned(conn: &zbus::Connection, name: &str) -> Option<bool> {
    let bus = zbus::fdo::DBusProxy::new(conn).await.ok()?;
    let name = zbus::names::BusName::try_from(name).ok()?;
    bus.name_has_owner(name).await.ok()
}

async fn require_service(conn: &zbus::Connection, name: &str, label: &str) -> Result<(), String> {
    match service_owned(conn, name).await {
        Some(true) => Ok(()),
        Some(false) => Err(format!("{label} không chạy")),
        None => Err(format!("không đọc được trạng thái {label}")),
    }
}

async fn nm_device_type(conn: &zbus::Connection, path: &zbus::OwnedObjectPath) -> Option<u32> {
    let device = NetworkManagerDeviceProxy::builder(conn)
        .path(path.as_str())
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await
        .ok()?;
    device.device_type().await.ok()
}

async fn read_wifi_state(
    conn: &zbus::Connection,
) -> Option<(RadioState, HashSet<zbus::OwnedObjectPath>)> {
    let mut devices = HashSet::new();
    if !service_owned(conn, NM_DESTINATION).await? {
        return Some((RadioState::default(), devices));
    }
    let nm = NetworkManagerProxy::builder(conn)
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await
        .ok()?;
    let enabled = nm.wireless_enabled().await.ok()?;
    let hardware_enabled = nm.wireless_hardware_enabled().await.ok()?;
    for path in nm.get_devices().await.ok()? {
        if nm_device_type(conn, &path).await == Some(NM_WIFI_DEVICE_TYPE) {
            devices.insert(path);
        }
    }
    Some((
        wifi_state(!devices.is_empty(), enabled, hardware_enabled),
        devices,
    ))
}

async fn set_wifi_state(conn: &zbus::Connection, enabled: bool) -> Result<(), String> {
    require_service(conn, NM_DESTINATION, "NetworkManager").await?;
    let nm = NetworkManagerProxy::builder(conn)
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await
        .map_err(|error| format!("NetworkManager: {error}"))?;
    nm.set_wireless_enabled(enabled)
        .await
        .map_err(|error| format!("NetworkManager: {error}"))
}

pub(super) fn adapter_from_objects(
    objects: &zbus::fdo::ManagedObjects,
) -> Option<(zbus::OwnedObjectPath, bool)> {
    let mut adapters: Vec<_> = objects
        .iter()
        .filter_map(|(path, interfaces)| {
            let properties = interfaces
                .iter()
                .find(|(name, _)| name.as_str() == BLUEZ_ADAPTER_INTERFACE)?
                .1;
            let powered = properties
                .get("Powered")
                .and_then(|value| bool::try_from(value).ok())
                .unwrap_or(false);
            Some((path.clone(), powered))
        })
        .collect();
    adapters.sort_by(|a, b| a.0.as_str().cmp(b.0.as_str()));
    adapters.into_iter().next()
}

async fn managed_objects(conn: &zbus::Connection) -> Option<zbus::fdo::ManagedObjects> {
    let om = zbus::fdo::ObjectManagerProxy::builder(conn)
        .destination(BLUEZ_DESTINATION)
        .path("/")
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await
        .ok()?;
    om.get_managed_objects().await.ok()
}

async fn read_bluetooth_state(conn: &zbus::Connection, sysfs: &Sysfs) -> Option<RadioState> {
    if !service_owned(conn, BLUEZ_DESTINATION).await? {
        return Some(RadioState::default());
    }
    let rfkill = sysfs.rfkill("bluetooth");
    let objects = managed_objects(conn).await?;
    let adapter = adapter_from_objects(&objects).map(|(_, powered)| powered);
    Some(bluetooth_state(adapter, rfkill))
}

pub(super) fn blocked_by_rfkill(error: &str) -> bool {
    error
        .to_ascii_lowercase()
        .contains("blocked through rfkill")
}

pub(super) fn bluetooth_retryable(adapter_found: bool, error: Option<&str>) -> bool {
    match (adapter_found, error) {
        (false, _) => true,
        (true, Some(error)) => blocked_by_rfkill(error),
        (true, None) => false,
    }
}

async fn set_adapter_powered(
    conn: &zbus::Connection,
    path: &zbus::OwnedObjectPath,
    enabled: bool,
) -> Result<(), String> {
    let adapter = BluezAdapterProxy::builder(conn)
        .path(path.as_str())
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await
        .map_err(|error| format!("BlueZ: {error}"))?;
    adapter
        .set_powered(enabled)
        .await
        .map_err(|error| format!("BlueZ: {error}"))
}

async fn enable_bluetooth_retry(conn: &zbus::Connection, stop: &StopLatch) -> Result<(), String> {
    let deadline = Instant::now() + COMMAND_TIMEOUT;
    let mut last_error;
    loop {
        if stop.is_stopped() {
            return Err("đã dừng".into());
        }
        let objects = managed_objects(conn).await;
        match objects.as_ref().and_then(adapter_from_objects) {
            Some((path, _)) => match set_adapter_powered(conn, &path, true).await {
                Ok(()) => return Ok(()),
                Err(error) if bluetooth_retryable(true, Some(&error)) => last_error = error,
                Err(error) => return Err(error),
            },
            None => {
                last_error = if objects.is_none() {
                    "không đọc được adapter Bluetooth".into()
                } else {
                    "không có adapter Bluetooth".into()
                };
            }
        }
        if Instant::now() >= deadline {
            return Err(last_error);
        }
        let delay = std::pin::pin!(delay(BLUETOOTH_RETRY));
        let mut stopped = std::pin::pin!(stop.wait());
        if matches!(select(delay, stopped.as_mut()).await, Either::Right(_)) {
            return Err("đã dừng".into());
        }
    }
}

async fn set_bluetooth_state(
    conn: &zbus::Connection,
    sysfs: &Sysfs,
    enabled: bool,
    stop: &StopLatch,
) -> Result<(), String> {
    require_service(conn, BLUEZ_DESTINATION, "BlueZ").await?;
    let rfkill = sysfs.rfkill("bluetooth");
    if enabled {
        if rfkill.is_some_and(|state| state.hard_blocked) {
            return Err("bị khoá phần cứng (rfkill)".into());
        }
        if rfkill.is_some_and(|state| state.soft_blocked) {
            let mut command = Command::new("rfkill");
            command.args(["unblock", "bluetooth"]);
            let output = command_with_stop(command, COMMAND_TIMEOUT, stop).await?;
            if !output.status.success() {
                return Err(format!(
                    "rfkill unblock bluetooth: {}",
                    output.stderr.trim()
                ));
            }
        }
        return enable_bluetooth_retry(conn, stop).await;
    }
    let objects = managed_objects(conn)
        .await
        .ok_or_else(|| "không đọc được adapter Bluetooth".to_owned())?;
    let Some((path, _)) = adapter_from_objects(&objects) else {
        return Err("không có adapter Bluetooth".into());
    };
    set_adapter_powered(conn, &path, false).await
}

async fn refresh_radio(
    conn: &zbus::Connection,
    cache: &Mutex<WirelessCache>,
    notify: &WirelessNotify,
    sysfs: &Sysfs,
    kind: RadioKind,
    wifi_devices: &mut HashSet<zbus::OwnedObjectPath>,
) {
    match kind {
        RadioKind::Wifi => {
            if let Some((state, paths)) = read_wifi_state(conn).await {
                *wifi_devices = paths;
                update_cache(cache, notify, kind, state);
            }
        }
        RadioKind::Bluetooth => {
            if let Some(state) = read_bluetooth_state(conn, sysfs).await {
                update_cache(cache, notify, kind, state);
            }
        }
    }
}

fn device_path(msg: &zbus::Message) -> Option<zbus::OwnedObjectPath> {
    let (path,) = msg.body().deserialize::<(zbus::OwnedObjectPath,)>().ok()?;
    Some(path)
}

async fn signal_relevant(
    conn: &zbus::Connection,
    msg: &zbus::Message,
    kind: RadioKind,
    wifi_devices: &mut HashSet<zbus::OwnedObjectPath>,
) -> bool {
    let header = msg.header();
    let member = header.member().map(|m| m.as_str()).unwrap_or_default();
    let interface = header.interface().map(|i| i.as_str()).unwrap_or_default();
    match (interface, member) {
        ("org.freedesktop.DBus", "NameOwnerChanged") => true,
        ("org.freedesktop.DBus.Properties", "PropertiesChanged") => match kind {
            RadioKind::Wifi => properties_changed_match(msg, NM_INTERFACE, &NM_WIFI_KEYS),
            RadioKind::Bluetooth => {
                properties_changed_match(msg, BLUEZ_ADAPTER_INTERFACE, &BLUEZ_ADAPTER_KEYS)
            }
        },
        (NM_INTERFACE, "DeviceAdded") if kind == RadioKind::Wifi => {
            let Some(path) = device_path(msg) else {
                return false;
            };
            if nm_device_type(conn, &path).await == Some(NM_WIFI_DEVICE_TYPE) {
                wifi_devices.insert(path);
                true
            } else {
                false
            }
        }
        (NM_INTERFACE, "DeviceRemoved") if kind == RadioKind::Wifi => {
            device_path(msg).is_some_and(|path| wifi_devices.remove(&path))
        }
        ("org.freedesktop.DBus.ObjectManager", "InterfacesAdded")
            if kind == RadioKind::Bluetooth =>
        {
            let Some(signal) = zbus::fdo::InterfacesAdded::from_message(msg.clone()) else {
                return false;
            };
            signal.args().is_ok_and(|args| {
                interfaces_changed_relevant(
                    args.interfaces_and_properties.keys().map(|i| i.as_str()),
                    BLUEZ_ADAPTER_INTERFACE,
                )
            })
        }
        ("org.freedesktop.DBus.ObjectManager", "InterfacesRemoved")
            if kind == RadioKind::Bluetooth =>
        {
            let Some(signal) = zbus::fdo::InterfacesRemoved::from_message(msg.clone()) else {
                return false;
            };
            signal.args().is_ok_and(|args| {
                interfaces_changed_relevant(
                    args.interfaces.iter().map(|i| i.as_str()),
                    BLUEZ_ADAPTER_INTERFACE,
                )
            })
        }
        _ => false,
    }
}

async fn subscribe_rules(
    conn: &zbus::Connection,
    stop: &StopLatch,
    rules: Vec<zbus::MatchRule<'static>>,
) -> Option<SelectAll<zbus::MessageStream>> {
    let mut signals = SelectAll::new();
    for rule in rules {
        match until_stopped(stop, zbus::MessageStream::for_match_rule(rule, conn, None)).await {
            Some(Ok(stream)) => signals.push(stream),
            Some(Err(_)) => continue,
            None => return None,
        }
    }
    Some(signals)
}

async fn handle_radio_request(
    conn: &zbus::Connection,
    sysfs: &Sysfs,
    shared: &RadioShared,
    request: RadioRequest,
) {
    let RadioRequest::Set {
        kind,
        enabled,
        done,
    } = request;
    if shared.stop.is_stopped() {
        done(Err("đã dừng".into()));
        return;
    }
    let result = match kind {
        RadioKind::Wifi => set_wifi_state(conn, enabled).await,
        RadioKind::Bluetooth => set_bluetooth_state(conn, sysfs, enabled, &shared.stop).await,
    };
    if !shared.stop.is_stopped() {
        let mut devices = HashSet::new();
        refresh_radio(
            conn,
            &shared.cache,
            &shared.notify,
            sysfs,
            kind,
            &mut devices,
        )
        .await;
    }
    done(result);
}

enum BusEvent {
    Signal(RadioKind, Option<zbus::Message>),
    Request(RadioRequest),
    Closed,
}

async fn next_bus_event(
    wifi_signals: &mut SelectAll<zbus::MessageStream>,
    bluetooth_signals: &mut SelectAll<zbus::MessageStream>,
    requests: &mut fmpsc::UnboundedReceiver<RadioRequest>,
) -> BusEvent {
    let mut wifi_next = std::pin::pin!(wifi_signals.next());
    let mut bluetooth_next = std::pin::pin!(bluetooth_signals.next());
    let mut request_next = std::pin::pin!(requests.next());
    let mut signals = std::pin::pin!(select(wifi_next.as_mut(), bluetooth_next.as_mut()));
    match select(signals.as_mut(), request_next.as_mut()).await {
        Either::Left((Either::Left((next, _)), _)) => {
            BusEvent::Signal(RadioKind::Wifi, next.and_then(Result::ok))
        }
        Either::Left((Either::Right((next, _)), _)) => {
            BusEvent::Signal(RadioKind::Bluetooth, next.and_then(Result::ok))
        }
        Either::Right((Some(request), _)) => BusEvent::Request(request),
        Either::Right((None, _)) => BusEvent::Closed,
    }
}

async fn radio_loop(
    shared: &RadioShared,
    connection: zbus::Connection,
    sysfs: &Sysfs,
    mut wifi_signals: SelectAll<zbus::MessageStream>,
    mut bluetooth_signals: SelectAll<zbus::MessageStream>,
    mut requests: fmpsc::UnboundedReceiver<RadioRequest>,
) {
    let stop = &shared.stop;
    let mut wifi_devices = HashSet::new();
    let initial = refresh_radio(
        &connection,
        &shared.cache,
        &shared.notify,
        sysfs,
        RadioKind::Wifi,
        &mut wifi_devices,
    );
    if until_stopped(stop, initial).await.is_none() {
        return;
    }
    if until_stopped(
        stop,
        refresh_radio(
            &connection,
            &shared.cache,
            &shared.notify,
            sysfs,
            RadioKind::Bluetooth,
            &mut wifi_devices,
        ),
    )
    .await
    .is_none()
    {
        return;
    }
    loop {
        if stop.is_stopped() {
            break;
        }
        let Some(event) = until_stopped(
            stop,
            next_bus_event(&mut wifi_signals, &mut bluetooth_signals, &mut requests),
        )
        .await
        else {
            break;
        };
        match event {
            BusEvent::Signal(_, None) | BusEvent::Closed => break,
            BusEvent::Signal(kind, Some(msg)) => {
                if stop.is_stopped() {
                    break;
                }
                let relevant = until_stopped(
                    stop,
                    signal_relevant(&connection, &msg, kind, &mut wifi_devices),
                )
                .await;
                match relevant {
                    Some(true) if !stop.is_stopped() => {
                        let refresh = refresh_radio(
                            &connection,
                            &shared.cache,
                            &shared.notify,
                            sysfs,
                            kind,
                            &mut wifi_devices,
                        );
                        if until_stopped(stop, refresh).await.is_none() {
                            break;
                        }
                    }
                    Some(_) => {}
                    None => break,
                }
            }
            BusEvent::Request(request) => {
                if stop.is_stopped() {
                    break;
                }
                if until_stopped(
                    stop,
                    handle_radio_request(&connection, sysfs, shared, request),
                )
                .await
                .is_none()
                {
                    break;
                }
            }
        }
    }
}

fn spawn_radio_thread(
    shared: Arc<RadioShared>,
    requests: fmpsc::UnboundedReceiver<RadioRequest>,
    sysfs: Sysfs,
) -> Option<thread::JoinHandle<()>> {
    thread::Builder::new()
        .name("deckpanel-radio".into())
        .spawn(move || {
            zbus::block_on(async move {
                let stop = shared.stop.clone();
                let connection = match until_stopped(&stop, connect_bus()).await {
                    Some(Ok(connection)) => connection,
                    Some(Err(error)) => {
                        let message = format!("system bus: {error}");
                        shared.publish_connection(Err(message.clone()));
                        eprintln!("deckpanel-ui: Wi-Fi/Bluetooth: {message}");
                        return;
                    }
                    None => {
                        shared.publish_connection(Err("D-Bus đã dừng".into()));
                        return;
                    }
                };
                shared.publish_connection(Ok(connection.clone()));
                let Some(wifi_signals) = subscribe_rules(&connection, &stop, wifi_rules()).await
                else {
                    return;
                };
                let Some(bluetooth_signals) =
                    subscribe_rules(&connection, &stop, bluetooth_rules()).await
                else {
                    return;
                };
                if stop.is_stopped() {
                    return;
                }
                radio_loop(
                    &shared,
                    connection,
                    &sysfs,
                    wifi_signals,
                    bluetooth_signals,
                    requests,
                )
                .await;
            });
        })
        .ok()
}

pub(super) struct SystemBackend {
    sysfs: Sysfs,
    display: KScreenBackend,
    watcher: Option<PactlWatcher>,
    wireless: Option<WirelessRuntime>,
}

impl SystemBackend {
    pub(super) fn new(sysfs: Sysfs, preferred_output: Option<String>) -> Self {
        Self {
            sysfs,
            display: KScreenBackend::new(preferred_output),
            watcher: None,
            wireless: None,
        }
    }

    fn write_brightness(&mut self, percent: u8) -> Result<(), String> {
        let device = self
            .sysfs
            .backlight()
            .ok_or_else(|| "không có đèn nền".to_owned())?;
        let raw = brightness_to_raw(percent, device.max_brightness);
        let connection = self
            .wireless
            .as_ref()
            .ok_or_else(|| "chưa theo dõi D-Bus".to_owned())?
            .connection()?;
        zbus::block_on(set_brightness_logind(&connection, &device.device, raw))
            .map_err(|error| format!("logind: {error}"))
    }
}

impl QuickBackend for SystemBackend {
    fn brightness(&mut self) -> Option<u8> {
        let device = self.sysfs.backlight()?;
        Some(brightness_to_percent(
            device.brightness,
            device.max_brightness,
        ))
    }

    fn set_brightness(&mut self, percent: u8) -> Result<(), String> {
        self.write_brightness(percent)
    }

    fn volume(&mut self) -> Option<VolumeSnapshot> {
        let output = run_wpctl(&["get-volume", DEFAULT_SINK]).ok()?;
        if !output.status.success() {
            return None;
        }
        let parsed = parse_wpctl_volume(&output.stdout)?;
        Some(VolumeSnapshot {
            percent: parsed.percent(),
            muted: parsed.muted,
        })
    }

    fn set_volume(&mut self, percent: u8) -> Result<(), String> {
        let value = format!("{:.2}", f32::from(percent.min(100)) / 100.0);
        let output = run_wpctl(&["set-volume", "-l", "1.0", DEFAULT_SINK, &value])?;
        if output.status.success() {
            Ok(())
        } else {
            Err(format!("wpctl set-volume: {}", output.stderr.trim()))
        }
    }

    fn set_mute(&mut self, muted: bool) -> Result<(), String> {
        let output = run_wpctl(&["set-mute", DEFAULT_SINK, if muted { "1" } else { "0" }])?;
        if output.status.success() {
            Ok(())
        } else {
            Err(format!("wpctl set-mute: {}", output.stderr.trim()))
        }
    }

    fn audio_outputs(&mut self) -> Vec<AudioOutput> {
        let Ok(output) = run_wpctl(&["status"]) else {
            return Vec::new();
        };
        if !output.status.success() {
            return Vec::new();
        }
        parse_wpctl_status(&output.stdout)
    }

    fn set_audio_output(&mut self, id: u32) -> Result<(), String> {
        let id = id.to_string();
        let output = run_wpctl(&["set-default", &id])?;
        if output.status.success() {
            Ok(())
        } else {
            Err(format!("wpctl set-default: {}", output.stderr.trim()))
        }
    }

    fn mic_muted(&mut self) -> Option<bool> {
        let output = run_wpctl(&["get-volume", DEFAULT_SOURCE]).ok()?;
        if !output.status.success() {
            return None;
        }
        parse_wpctl_volume(&output.stdout).map(|volume| volume.muted)
    }

    fn set_mic_mute(&mut self, muted: bool) -> Result<(), String> {
        let output = run_wpctl(&[
            "set-mute",
            DEFAULT_SOURCE,
            if muted { "1" } else { "0" },
        ])?;
        if output.status.success() {
            Ok(())
        } else {
            Err(format!("wpctl set-mute micro: {}", output.stderr.trim()))
        }
    }

    fn display(&mut self) -> DisplayState {
        self.display.state()
    }

    fn set_refresh_rate(&mut self, hz: u32) -> Result<(), String> {
        self.display.set_refresh_rate(hz)
    }

    fn set_vrr(&mut self, policy: VrrPolicy) -> Result<(), String> {
        self.display.set_vrr(policy)
    }

    fn set_rotation(&mut self, rotation: Rotation) -> Result<(), String> {
        self.display.set_rotation(rotation)
    }

    fn mangohud(&mut self) -> MangoHudState {
        mangohud::config_path()
            .map(|path| mangohud::state_at(&path))
            .unwrap_or_default()
    }

    fn set_mangohud_visible(&mut self, visible: bool) -> Result<(), String> {
        let path = mangohud::config_path()
            .ok_or_else(|| "không tìm thấy thư mục cấu hình MangoHud".to_owned())?;
        mangohud::set_visible_at(&path, visible)
    }

    fn wifi(&mut self) -> RadioState {
        self.wireless
            .as_ref()
            .map_or_else(RadioState::default, |runtime| {
                runtime.cached(RadioKind::Wifi)
            })
    }

    fn bluetooth(&mut self) -> RadioState {
        self.wireless
            .as_ref()
            .map_or_else(RadioState::default, |runtime| {
                runtime.cached(RadioKind::Bluetooth)
            })
    }

    fn set_wifi(&mut self, enabled: bool, done: Box<dyn FnOnce(Result<(), String>) + Send>) {
        if let Some(runtime) = &self.wireless {
            runtime.send(RadioKind::Wifi, enabled, done);
        } else {
            done(Err("chưa theo dõi Wi-Fi".into()));
        }
    }

    fn set_bluetooth(&mut self, enabled: bool, done: Box<dyn FnOnce(Result<(), String>) + Send>) {
        if let Some(runtime) = &self.wireless {
            runtime.send(RadioKind::Bluetooth, enabled, done);
        } else {
            done(Err("chưa theo dõi Bluetooth".into()));
        }
    }

    fn watch_volume(&mut self, notify: Box<dyn Fn() + Send>) {
        if self.watcher.is_none() {
            self.watcher = Some(PactlWatcher::spawn(notify));
        }
    }

    fn watch_wireless(&mut self, notify: Box<dyn Fn() + Send>) {
        if self.wireless.is_none() {
            self.wireless = Some(WirelessRuntime::new(self.sysfs.clone(), notify));
        }
    }

    fn shutdown(&mut self) {
        if let Some(mut watcher) = self.watcher.take() {
            watcher.stop();
        }
        if let Some(mut wireless) = self.wireless.take() {
            wireless.shutdown();
        }
    }
}

fn run_wpctl(args: &[&str]) -> Result<CommandOutput, String> {
    let mut command = Command::new("wpctl");
    command.env("LC_ALL", "C").args(args);
    command_with_timeout(command, COMMAND_TIMEOUT)
}

#[zbus::proxy(
    interface = "org.freedesktop.login1.Session",
    default_service = "org.freedesktop.login1",
    default_path = "/org/freedesktop/login1/session/auto"
)]
trait LogindSession {
    fn set_brightness(&self, subsystem: &str, name: &str, value: u32) -> zbus::Result<()>;
}

#[zbus::proxy(
    interface = "org.freedesktop.login1.User",
    default_service = "org.freedesktop.login1",
    default_path = "/org/freedesktop/login1/user/self"
)]
trait LogindUser {
    #[zbus(property)]
    fn display(&self) -> zbus::Result<(String, zbus::OwnedObjectPath)>;
}

fn logind_session<'a>(
    conn: &'a zbus::Connection,
    path: &'a str,
) -> zbus::proxy::Builder<'a, LogindSessionProxy<'a>> {
    LogindSessionProxy::builder(conn)
        .destination(LOGIND_DESTINATION)
        .path(path)
        .cache_properties(zbus::proxy::CacheProperties::No)
}

async fn set_brightness_logind(
    conn: &zbus::Connection,
    device: &str,
    raw: u32,
) -> zbus::Result<()> {
    let auto = logind_session(conn, LOGIND_SESSION_AUTO).build().await?;
    if auto.set_brightness("backlight", device, raw).await.is_ok() {
        return Ok(());
    }
    // `session/auto` can be missing (e.g. non-seat sessions); fall back to the
    // session attached to the user.
    let user = LogindUserProxy::builder(conn)
        .destination(LOGIND_DESTINATION)
        .path(LOGIND_USER_SELF)
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await?;
    let (_session_id, session_path) = user.display().await?;
    logind_session(conn, session_path.as_str())
        .build()
        .await?
        .set_brightness("backlight", device, raw)
        .await
}
