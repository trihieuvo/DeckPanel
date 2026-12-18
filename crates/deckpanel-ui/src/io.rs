//! I/O boundary: D-Bus to `deckpaneld`, InputPlumber signals, sysfs telemetry,
//! timers and the single-instance socket. All of it runs on background threads
//! and talks to the UI through [`Message`].

use std::{
    fmt,
    os::unix::net::UnixListener,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};

use deckpanel_core::{Sysfs, Telemetry};
use deckpanel_ipc::DaemonProxy;
use futures_util::StreamExt;
use iced::futures::{Stream, channel::mpsc::UnboundedSender};

use crate::{input::map_inputplumber_event, message::Message, runtime, state::IoCommand};

#[derive(Clone)]
pub struct IoHandle {
    tx: mpsc::Sender<IoCommand>,
}

impl IoHandle {
    pub fn send(&self, command: IoCommand) {
        let _ = self.tx.send(command);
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

fn stream() -> impl Stream<Item = Message> {
    let (out, rx) = iced::futures::channel::mpsc::unbounded::<Message>();
    let (cmd_tx, cmd_rx) = mpsc::channel::<IoCommand>();
    let _ = out.unbounded_send(Message::IoReady(IoHandle { tx: cmd_tx }));

    let config = runtime::get();
    let use_session = config.use_session_bus;
    let sysfs_root = config.sysfs_root.clone();
    let socket_path = config.socket_path.clone();
    let listener = config
        .listener
        .lock()
        .ok()
        .and_then(|mut guard| guard.take());
    let shutdown = Arc::new(AtomicBool::new(false));

    spawn_daemon_worker(
        out.clone(),
        cmd_rx,
        shutdown.clone(),
        use_session,
        socket_path,
    );
    spawn_telemetry(out.clone(), shutdown.clone(), sysfs_root);
    spawn_ticker(out.clone(), shutdown.clone());
    spawn_input_listener(out.clone(), use_session);
    if let Some(listener) = listener {
        spawn_socket_listener(out, shutdown, listener);
    }

    rx
}

async fn connect_bus(use_session: bool) -> zbus::Result<zbus::Connection> {
    if use_session {
        zbus::Connection::session().await
    } else {
        zbus::Connection::system().await
    }
}

fn spawn_ticker(out: UnboundedSender<Message>, shutdown: Arc<AtomicBool>) {
    let _ = thread::Builder::new()
        .name("deckpanel-tick".into())
        .spawn(move || {
            while !shutdown.load(Ordering::Relaxed) {
                thread::sleep(Duration::from_millis(100));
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
                // Wake up promptly on shutdown while still sampling once per second.
                for _ in 0..10 {
                    if shutdown.load(Ordering::Relaxed) {
                        return;
                    }
                    thread::sleep(Duration::from_millis(100));
                }
            }
        });
}

fn spawn_socket_listener(
    out: UnboundedSender<Message>,
    shutdown: Arc<AtomicBool>,
    listener: UnixListener,
) {
    let _ = listener.set_nonblocking(true);
    let _ = thread::Builder::new()
        .name("deckpanel-single".into())
        .spawn(move || {
            while !shutdown.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((_stream, _addr)) => {
                        let _ = out.unbounded_send(Message::RemoteClose);
                        break;
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(50));
                    }
                    Err(_) => thread::sleep(Duration::from_millis(50)),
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
            let result: Result<(), String> = zbus::block_on(async {
                let conn = connect_bus(use_session).await.map_err(|e| e.to_string())?;
                let bus = zbus::fdo::DBusProxy::new(&conn)
                    .await
                    .map_err(|e| e.to_string())?;
                let name = zbus::names::BusName::try_from(INPUT_PLUMBER_NAME)
                    .map_err(|e| e.to_string())?;
                if !bus.name_has_owner(name).await.map_err(|e| e.to_string())? {
                    return Err("InputPlumber không chạy".to_owned());
                }
                let proxy = InputPlumberDeviceProxy::new(&conn)
                    .await
                    .map_err(|e| e.to_string())?;
                let mut events = proxy
                    .receive_input_event()
                    .await
                    .map_err(|e| e.to_string())?;
                // Match rule is registered: the UI may now enable interception.
                let _ = out.unbounded_send(Message::InputReady(Ok(())));
                while let Some(signal) = events.next().await {
                    let Ok(args) = signal.args() else {
                        continue;
                    };
                    if let Some(action) = map_inputplumber_event(args.event, args.value)
                        && out.unbounded_send(Message::Pad(action)).is_err()
                    {
                        break;
                    }
                }
                Ok(())
            });
            if let Err(error) = result {
                let _ = out.unbounded_send(Message::InputReady(Err(error)));
            }
        });
}

struct WorkerState {
    out: UnboundedSender<Message>,
    use_session: bool,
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
            IoCommand::SetProfile { profile, reapply } => self.call(|proxy| {
                zbus::block_on(proxy.set_profile(profile.as_str())).map_err(|e| e.to_string())?;
                if let Some(watts) = reapply {
                    zbus::block_on(proxy.set_power_limits(watts.spl, watts.sppt, watts.fppt))
                        .map_err(|e| e.to_string())?;
                }
                Ok(())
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
                self.maybe_enable_intercept();
            }
            IoCommand::Shutdown => {}
        }
    }
}

fn spawn_daemon_worker(
    out: UnboundedSender<Message>,
    rx: mpsc::Receiver<IoCommand>,
    shutdown: Arc<AtomicBool>,
    use_session: bool,
    socket_path: std::path::PathBuf,
) {
    let _ = thread::Builder::new()
        .name("deckpanel-daemon".into())
        .spawn(move || {
            let mut state = WorkerState {
                out,
                use_session,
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
            let _ = std::fs::remove_file(socket_path);
        });
}
