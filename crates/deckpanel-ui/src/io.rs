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
    time::Duration,
};

use deckpanel_core::{Sysfs, Telemetry};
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
    input::InputTracker,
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
        quick::spawn_with_backend(quick::backend_for(use_session, &sysfs_root), move |event| {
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
    let sleep = spawn_sleep_watcher(out.clone(), sleep::should_watch(use_session, &sysfs_root));
    if let Some(listener) = listener {
        spawn_socket_listener(out, listener);
    }

    QuickSubscription { rx, quick, sleep }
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
        return Err(zbus::Error::Failure("InputPlumber không chạy".into()));
    }
    let proxy = InputPlumberDeviceProxy::new(&conn).await?;
    let mut events = proxy.receive_input_event().await?;
    // Match rule is registered: the UI may now enable interception.
    let _ = out.unbounded_send(Message::InputReady(Ok(())));
    let mut tracker = InputTracker::default();
    loop {
        match select(events.next(), owner_changes.next()).await {
            Either::Left((Some(signal), _)) => {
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

const PACMAN_LOCK: &str = "/var/lib/pacman/db.lck";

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
                let extra = match self.proxy_or_connect() {
                    Ok(proxy) => (
                        zbus::block_on(proxy.get_fan_state()).ok(),
                        zbus::block_on(proxy.get_ac_policy()).ok(),
                        zbus::block_on(proxy.get_tuning_state()).ok(),
                    ),
                    Err(_) => (None, None, None),
                };
                if let Some(fan) = extra.0 {
                    self.emit(Message::FanState(fan));
                }
                if let Some(policy) = extra.1 {
                    self.emit(Message::AcPolicy(policy));
                }
                if let Some(tuning) = extra.2 {
                    self.emit(Message::TuningState(tuning));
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
        F: FnOnce(&DaemonProxy<'static>) -> Result<(), String>,
    {
        let result = match self.proxy_or_connect() {
            Ok(proxy) => action(&proxy),
            Err(error) => Err(error),
        };
        match result {
            Ok(()) => self.refresh_state(),
            Err(error) => self.fail(error),
        }
    }

    fn handle(&mut self, command: IoCommand) {
        match command {
            IoCommand::RefreshState => self.refresh_state(),
            IoCommand::SetTdp(watts) => self.call(|proxy| {
                zbus::block_on(proxy.set_tdp(watts))
                    .map(|_| ())
                    .map_err(|e| e.to_string())
            }),
            IoCommand::SetPowerLimits(watts) => self.call(|proxy| {
                zbus::block_on(proxy.set_power_limits(watts.spl, watts.sppt, watts.fppt))
                    .map(|_| ())
                    .map_err(|e| e.to_string())
            }),
            IoCommand::SetProfile(profile) => self.call(|proxy| {
                zbus::block_on(proxy.set_profile(profile.as_str())).map_err(|e| e.to_string())
            }),
            IoCommand::SetChargeLimit(percent) => self.call(|proxy| {
                zbus::block_on(proxy.set_charge_limit(percent)).map_err(|e| e.to_string())
            }),
            IoCommand::ApplyPreset(name) => self
                .call(|proxy| zbus::block_on(proxy.apply_preset(&name)).map_err(|e| e.to_string())),
            IoCommand::SavePreset(dto) => {
                self.call(|proxy| zbus::block_on(proxy.save_preset(dto)).map_err(|e| e.to_string()))
            }
            IoCommand::DeletePreset(name) => self.call(|proxy| {
                zbus::block_on(proxy.delete_preset(&name)).map_err(|e| e.to_string())
            }),
            IoCommand::SetFanMode(mode) => self.call(|proxy| {
                zbus::block_on(proxy.set_fan_mode(mode.as_str())).map_err(|e| e.to_string())
            }),
            IoCommand::SetCustomFanCurve(points) => self.call(|proxy| {
                zbus::block_on(proxy.set_custom_fan_curve(points))
                    .map(|_| ())
                    .map_err(|e| e.to_string())
            }),
            IoCommand::SetCpuBoost(enabled) => self.call(|proxy| {
                zbus::block_on(proxy.set_cpu_boost(enabled)).map_err(|e| e.to_string())
            }),
            IoCommand::SetGpuClock(mhz) => self.call(|proxy| {
                zbus::block_on(proxy.set_gpu_clock(mhz))
                    .map(|_| ())
                    .map_err(|e| e.to_string())
            }),
            IoCommand::SetAcPolicy {
                enabled,
                ac_preset,
                battery_preset,
            } => self.call(|proxy| {
                zbus::block_on(proxy.set_ac_policy(enabled, &ac_preset, &battery_preset))
                    .map_err(|e| e.to_string())
            }),
            IoCommand::EnableIntercept => {
                self.want_intercept = true;
                // Sent whenever InputPlumber (re)appears, which resets its mode.
                self.intercept_active = false;
                self.maybe_enable_intercept();
            }
            IoCommand::SaveScreen(pref) => {
                if let Err(error) = screen::save(&pref) {
                    eprintln!("deckpanel-ui: không lưu được lựa chọn màn hình: {error}");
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
            "đang cập nhật".into()
        ))));
        assert!(!is_transport_error(&fdo(zbus::fdo::Error::AccessDenied(
            "denied".into()
        ))));
        assert!(!is_transport_error(&fdo(zbus::fdo::Error::InvalidArgs(
            "bad".into()
        ))));
    }
}
