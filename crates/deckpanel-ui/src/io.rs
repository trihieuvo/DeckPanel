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
use iced::futures::{Stream, channel::mpsc::UnboundedSender};

use crate::{
    input::InputTracker,
    message::Message,
    quick::{self, QuickCommand, QuickEvent, QuickHandle},
    runtime, screen,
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

    pub fn shutdown_quick(&self) {
        self.quick.shutdown();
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
}

impl Stream for QuickSubscription {
    type Item = Message;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Message>> {
        Pin::new(&mut self.get_mut().rx).poll_next(cx)
    }
}

impl Drop for QuickSubscription {
    fn drop(&mut self) {
        self.quick.shutdown();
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
    spawn_telemetry(out.clone(), shutdown.clone(), sysfs_root, quick.clone());
    spawn_ticker(out.clone(), tick_rx);
    spawn_input_listener(out.clone(), use_session);
    if let Some(listener) = listener {
        spawn_socket_listener(out, listener);
    }

    QuickSubscription { rx, quick }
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

    fn list_inhibitors(&mut self) {
        let result = match self.proxy_or_connect() {
            Ok(proxy) => zbus::block_on(proxy.list_inhibitors()).map_err(|e| e.to_string()),
            Err(error) => Err(error),
        };
        match result {
            Ok(inhibitors) => self.emit(Message::PowerInhibitors {
                inhibitors,
                pacman_locked: std::path::Path::new(PACMAN_LOCK).exists(),
            }),
            Err(error) => self.emit(Message::PowerError(error)),
        }
    }

    fn perform_power(&mut self, action: PowerAction) {
        // Write pending sliders, hand back the gamepad, then ask the daemon.
        self.quick.flush();
        let had_intercept = self.intercept_active || self.want_intercept;
        self.release_intercept();
        let result = match self.proxy_or_connect() {
            Ok(proxy) => zbus::block_on(proxy.power_action(action.as_str())),
            Err(error) => Err(zbus::Error::Failure(error)),
        };
        match result {
            Ok(()) => {
                self.intercept_active = false;
                self.want_intercept = false;
                self.emit(Message::PowerDone);
            }
            Err(error) => {
                if had_intercept {
                    self.want_intercept = true;
                    self.intercept_active = false;
                    self.maybe_enable_intercept();
                }
                self.emit(Message::PowerError(error.to_string()));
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
            IoCommand::ListInhibitors => self.list_inhibitors(),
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
