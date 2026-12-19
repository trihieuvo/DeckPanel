//! Quick controls: brightness and volume.
//!
//! Everything here runs on its own worker thread so a slow `wpctl` call or a
//! blocked logind write cannot delay TDP/intercept commands. Hardware access is
//! behind [`QuickBackend`], with an in-memory [`FakeBackend`] used automatically
//! for `--session-bus` and non-`/sys` sysfs roots (and by tests).

use std::{
    fmt,
    io::{BufRead, BufReader, Read},
    path::Path,
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use deckpanel_core::{Sysfs, brightness_to_percent, brightness_to_raw};

/// Minimum spacing between two hardware writes for the same control.
pub const WRITE_INTERVAL: Duration = Duration::from_millis(50);
/// External updates are ignored for this long after a user adjustment.
pub const ADJUST_SUPPRESS: Duration = Duration::from_millis(350);
/// `pactl subscribe` events are coalesced for about this long.
pub const VOLUME_DEBOUNCE: Duration = Duration::from_millis(40);
/// Timeout for short helper commands (`wpctl`, ...).
pub const COMMAND_TIMEOUT: Duration = Duration::from_secs(2);

const PACTL_RESTART: Duration = Duration::from_secs(2);
const PROCESS_POLL: Duration = Duration::from_millis(5);
const DEFAULT_SYSFS: &str = "/sys";
const DEFAULT_SINK: &str = "@DEFAULT_AUDIO_SINK@";
const LOGIND_DESTINATION: &str = "org.freedesktop.login1";
const LOGIND_SESSION_AUTO: &str = "/org/freedesktop/login1/session/auto";
const LOGIND_USER_SELF: &str = "/org/freedesktop/login1/user/self";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct QuickSnapshot {
    /// `None` when there is no backlight.
    pub brightness: Option<u8>,
    /// `None` when there is no default audio sink / `wpctl`.
    pub volume: Option<u8>,
    pub volume_muted: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WpctlVolume {
    /// Fraction as printed by `wpctl` (1.0 = 100 %); may be above 1.0.
    pub volume: f32,
    pub muted: bool,
}

impl WpctlVolume {
    /// Volume shown on the 0..=100 slider; values above 1.0 are clamped.
    pub fn percent(self) -> u8 {
        (self.volume * 100.0).round().clamp(0.0, 100.0) as u8
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VolumeSnapshot {
    pub percent: u8,
    pub muted: bool,
}

/// Parses the first `Volume: <float> [MUTED]` line from `LC_ALL=C wpctl get-volume`.
pub fn parse_wpctl_volume(output: &str) -> Option<WpctlVolume> {
    let line = output
        .lines()
        .map(str::trim)
        .find(|line| line.starts_with("Volume:"))?;
    let rest = line.strip_prefix("Volume:")?.trim();
    let number = rest.split_whitespace().next()?;
    let volume = number
        .parse::<f32>()
        .ok()
        .filter(|volume| volume.is_finite() && *volume >= 0.0)?;
    Some(WpctlVolume {
        volume,
        muted: rest.contains("[MUTED]"),
    })
}

/// A `pactl subscribe` line matters when it is for a sink or the server,
/// never for a `sink-input`/`source`/`card`.
pub fn pactl_sink_event(line: &str) -> bool {
    let mut words = line.split_whitespace();
    while let Some(word) = words.next() {
        if word == "on" {
            return matches!(words.next(), Some("sink" | "server"));
        }
    }
    false
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuickCommand {
    SetBrightness(u8),
    SetVolume(u8),
    SetMute(bool),
    PollBrightness,
    Shutdown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuickEvent {
    State(QuickSnapshot),
    ShutdownComplete,
}

enum WorkerInput {
    Command(QuickCommand),
    VolumeNotify,
}

#[derive(Clone)]
pub struct QuickHandle {
    tx: mpsc::Sender<WorkerInput>,
}

impl fmt::Debug for QuickHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("QuickHandle").finish_non_exhaustive()
    }
}

impl QuickHandle {
    pub fn send(&self, command: QuickCommand) {
        let _ = self.tx.send(WorkerInput::Command(command));
    }

    pub fn poll_brightness(&self) {
        self.send(QuickCommand::PollBrightness);
    }

    pub fn shutdown(&self) {
        self.send(QuickCommand::Shutdown);
    }
}

/// Hardware boundary for quick controls. Part 2 (Wi-Fi/Bluetooth) can extend
/// this trait and the fake in the same way.
pub trait QuickBackend: Send + 'static {
    fn brightness(&mut self) -> Option<u8>;
    fn set_brightness(&mut self, percent: u8) -> Result<(), String>;
    fn volume(&mut self) -> Option<VolumeSnapshot>;
    fn set_volume(&mut self, percent: u8) -> Result<(), String>;
    fn set_mute(&mut self, muted: bool) -> Result<(), String>;
    /// Starts backend change notifications for volume; the real backend runs
    /// `pactl subscribe` and calls `notify` after filtering sink/server events.
    fn watch_volume(&mut self, _notify: Box<dyn Fn() + Send>) {}
    /// Stops helper processes (`pactl`), kills and reaps them.
    fn shutdown(&mut self) {}
}

/// The fake is selected automatically for tests and for these CLI flags.
pub fn use_fake_backend(use_session_bus: bool, sysfs_root: &Path) -> bool {
    use_session_bus || sysfs_root != Path::new(DEFAULT_SYSFS)
}

pub fn backend_for(use_session_bus: bool, sysfs_root: &Path) -> Box<dyn QuickBackend> {
    if use_fake_backend(use_session_bus, sysfs_root) {
        Box::new(FakeBackend::new())
    } else {
        Box::new(SystemBackend::new(Sysfs::new(sysfs_root)))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FakeState {
    pub brightness: Option<u8>,
    pub volume: Option<VolumeSnapshot>,
}

impl Default for FakeState {
    fn default() -> Self {
        Self {
            brightness: Some(50),
            volume: Some(VolumeSnapshot {
                percent: 50,
                muted: false,
            }),
        }
    }
}

/// In-memory backend for `--session-bus`, alternate `--sysfs-root` and tests.
#[derive(Clone, Default)]
pub struct FakeBackend {
    state: Arc<Mutex<FakeState>>,
    writes: Arc<Mutex<Vec<String>>>,
}

impl FakeBackend {
    pub fn new() -> Self {
        Self::default()
    }

    #[cfg(test)]
    pub fn without_brightness() -> Self {
        let backend = Self::new();
        backend.set_state(FakeState {
            brightness: None,
            ..FakeState::default()
        });
        backend
    }

    #[cfg(test)]
    pub fn without_audio() -> Self {
        let backend = Self::new();
        backend.set_state(FakeState {
            volume: None,
            ..FakeState::default()
        });
        backend
    }

    pub fn state(&self) -> FakeState {
        *self.state.lock().expect("fake state poisoned")
    }

    #[cfg(test)]
    pub fn set_state(&self, state: FakeState) {
        *self.state.lock().expect("fake state poisoned") = state;
    }

    /// External value change used to simulate another program changing hardware.
    #[cfg(test)]
    pub fn external_brightness(&self, percent: Option<u8>) {
        self.state.lock().expect("fake state poisoned").brightness = percent;
    }

    #[cfg(test)]
    pub fn writes(&self) -> Vec<String> {
        self.writes.lock().expect("fake writes poisoned").clone()
    }

    fn record(&self, write: String) {
        self.writes
            .lock()
            .expect("fake writes poisoned")
            .push(write);
    }
}

impl QuickBackend for FakeBackend {
    fn brightness(&mut self) -> Option<u8> {
        self.state().brightness
    }

    fn set_brightness(&mut self, percent: u8) -> Result<(), String> {
        let percent = percent.clamp(1, 100);
        let mut state = self.state.lock().expect("fake state poisoned");
        if state.brightness.is_none() {
            return Err("không có đèn nền".into());
        }
        state.brightness = Some(percent);
        drop(state);
        self.record(format!("brightness:{percent}"));
        Ok(())
    }

    fn volume(&mut self) -> Option<VolumeSnapshot> {
        self.state().volume
    }

    fn set_volume(&mut self, percent: u8) -> Result<(), String> {
        let percent = percent.min(100);
        let mut state = self.state.lock().expect("fake state poisoned");
        let Some(volume) = state.volume.as_mut() else {
            return Err("không có âm thanh".into());
        };
        volume.percent = percent;
        drop(state);
        self.record(format!("volume:{percent}"));
        Ok(())
    }

    fn set_mute(&mut self, muted: bool) -> Result<(), String> {
        let mut state = self.state.lock().expect("fake state poisoned");
        let Some(volume) = state.volume.as_mut() else {
            return Err("không có âm thanh".into());
        };
        volume.muted = muted;
        drop(state);
        self.record(format!("mute:{muted}"));
        Ok(())
    }
}

/// Folds rapid edits down to the latest value and spaces writes by [`WRITE_INTERVAL`].
struct LatestWrite<T> {
    pending: Option<T>,
    last_write: Option<Instant>,
}

impl<T: Copy> LatestWrite<T> {
    fn new() -> Self {
        Self {
            pending: None,
            last_write: None,
        }
    }

    fn submit(&mut self, value: T) {
        self.pending = Some(value);
    }

    fn next_due(&self, now: Instant, interval: Duration) -> Option<Instant> {
        self.pending?;
        match self.last_write {
            Some(last) if now < last + interval => Some(last + interval),
            _ => Some(now),
        }
    }

    fn take_due(&mut self, now: Instant, interval: Duration) -> Option<T> {
        let due = self.next_due(now, interval)?;
        if now < due {
            return None;
        }
        self.last_write = Some(now);
        self.pending.take()
    }

    /// Takes the final value immediately (used on close).
    fn take_now(&mut self) -> Option<T> {
        self.last_write = None;
        self.pending.take()
    }
}

struct Worker {
    backend: Box<dyn QuickBackend>,
    emit: Box<dyn FnMut(QuickEvent) + Send>,
    snapshot: Option<QuickSnapshot>,
    brightness_write: LatestWrite<u8>,
    volume_write: LatestWrite<u8>,
    mute_write: LatestWrite<bool>,
    suppress_brightness_until: Option<Instant>,
    suppress_volume_until: Option<Instant>,
    brightness_read_due: Option<Instant>,
    volume_read_due: Option<Instant>,
}

impl Worker {
    fn new(mut backend: Box<dyn QuickBackend>, emit: Box<dyn FnMut(QuickEvent) + Send>) -> Self {
        let brightness = backend.brightness();
        let volume = backend.volume();
        let snapshot = QuickSnapshot {
            brightness,
            volume: volume.map(|volume| volume.percent),
            volume_muted: volume.is_some_and(|volume| volume.muted),
        };
        Self {
            backend,
            emit,
            snapshot: Some(snapshot),
            brightness_write: LatestWrite::new(),
            volume_write: LatestWrite::new(),
            mute_write: LatestWrite::new(),
            suppress_brightness_until: None,
            suppress_volume_until: None,
            brightness_read_due: None,
            volume_read_due: None,
        }
    }

    fn start(&mut self, notify_tx: mpsc::Sender<WorkerInput>) {
        if let Some(snapshot) = self.snapshot {
            self.emit(QuickEvent::State(snapshot));
        }
        self.backend.watch_volume(Box::new(move || {
            let _ = notify_tx.send(WorkerInput::VolumeNotify);
        }));
    }

    fn emit(&mut self, event: QuickEvent) {
        (self.emit)(event);
    }

    fn update_snapshot(&mut self, update: impl FnOnce(&mut QuickSnapshot)) {
        let before = self.snapshot.unwrap_or_default();
        let mut next = before;
        update(&mut next);
        self.snapshot = Some(next);
        if next != before {
            self.emit(QuickEvent::State(next));
        }
    }

    fn bytes_available(&self, brightness: bool) -> bool {
        match self.snapshot {
            Some(snapshot) if brightness => snapshot.brightness.is_some(),
            Some(snapshot) => snapshot.volume.is_some(),
            None => false,
        }
    }

    fn handle_command(&mut self, command: QuickCommand, now: Instant) {
        match command {
            QuickCommand::SetBrightness(percent) => {
                if !self.bytes_available(true) {
                    return;
                }
                self.brightness_write.submit(percent.clamp(1, 100));
                self.suppress_brightness_until = Some(now + ADJUST_SUPPRESS);
            }
            QuickCommand::SetVolume(percent) => {
                if !self.bytes_available(false) {
                    return;
                }
                self.volume_write.submit(percent.min(100));
                self.suppress_volume_until = Some(now + ADJUST_SUPPRESS);
            }
            QuickCommand::SetMute(muted) => {
                if !self.bytes_available(false) {
                    return;
                }
                self.mute_write.submit(muted);
                self.suppress_volume_until = Some(now + ADJUST_SUPPRESS);
            }
            QuickCommand::PollBrightness => {
                self.brightness_read_due = Some(
                    self.brightness_read_due
                        .map_or(now, |existing| existing.min(now)),
                );
            }
            QuickCommand::Shutdown => {}
        }
    }

    fn schedule_volume_read(&mut self, now: Instant) {
        let due = now + VOLUME_DEBOUNCE;
        self.volume_read_due = Some(self.volume_read_due.map_or(due, |existing| existing.min(due)));
    }

    fn process_due(&mut self, now: Instant) {
        if let Some(percent) = self.brightness_write.take_due(now, WRITE_INTERVAL)
            && let Err(error) = self.backend.set_brightness(percent)
        {
            eprintln!("deckpanel-ui: không ghi được độ sáng: {error}");
        }
        if let Some(percent) = self.volume_write.take_due(now, WRITE_INTERVAL)
            && let Err(error) = self.backend.set_volume(percent)
        {
            eprintln!("deckpanel-ui: không ghi được âm lượng: {error}");
        }
        if let Some(muted) = self.mute_write.take_due(now, WRITE_INTERVAL)
            && let Err(error) = self.backend.set_mute(muted)
        {
            eprintln!("deckpanel-ui: không ghi được tắt tiếng: {error}");
        }

        if let Some(due) = self.brightness_read_due
            && now >= due
        {
            if let Some(until) = self.suppress_brightness_until
                && now < until
            {
                self.brightness_read_due = Some(until);
            } else {
                self.brightness_read_due = None;
                self.suppress_brightness_until = None;
                let brightness = self.backend.brightness();
                self.update_snapshot(|snapshot| snapshot.brightness = brightness);
            }
        }

        if let Some(due) = self.volume_read_due
            && now >= due
        {
            if let Some(until) = self.suppress_volume_until
                && now < until
            {
                self.volume_read_due = Some(until);
            } else {
                self.volume_read_due = None;
                self.suppress_volume_until = None;
                let volume = self.backend.volume();
                self.update_snapshot(|snapshot| {
                    snapshot.volume = volume.map(|volume| volume.percent);
                    snapshot.volume_muted = volume.is_some_and(|volume| volume.muted);
                });
            }
        }
    }

    fn next_deadline(&self, now: Instant) -> Option<Duration> {
        let candidates = [
            self.brightness_write.next_due(now, WRITE_INTERVAL),
            self.volume_write.next_due(now, WRITE_INTERVAL),
            self.mute_write.next_due(now, WRITE_INTERVAL),
            self.brightness_read_due,
            self.volume_read_due,
        ];
        candidates
            .into_iter()
            .flatten()
            .min()
            .map(|deadline| deadline.saturating_duration_since(now))
    }

    fn shutdown(&mut self) {
        if let Some(percent) = self.brightness_write.take_now()
            && let Err(error) = self.backend.set_brightness(percent)
        {
            eprintln!("deckpanel-ui: không ghi được độ sáng lúc đóng: {error}");
        }
        if let Some(percent) = self.volume_write.take_now()
            && let Err(error) = self.backend.set_volume(percent)
        {
            eprintln!("deckpanel-ui: không ghi được âm lượng lúc đóng: {error}");
        }
        if let Some(muted) = self.mute_write.take_now()
            && let Err(error) = self.backend.set_mute(muted)
        {
            eprintln!("deckpanel-ui: không ghi được tắt tiếng lúc đóng: {error}");
        }
        self.backend.shutdown();
        self.emit(QuickEvent::ShutdownComplete);
    }

    fn run(mut self, rx: mpsc::Receiver<WorkerInput>) {
        loop {
            let now = Instant::now();
            self.process_due(now);
            let input = match self.next_deadline(now) {
                Some(timeout) => match rx.recv_timeout(timeout) {
                    Ok(input) => Some(input),
                    Err(mpsc::RecvTimeoutError::Timeout) => None,
                    Err(mpsc::RecvTimeoutError::Disconnected) => {
                        self.shutdown();
                        break;
                    }
                },
                None => match rx.recv() {
                    Ok(input) => Some(input),
                    Err(_) => {
                        self.shutdown();
                        break;
                    }
                },
            };
            match input {
                Some(WorkerInput::Command(QuickCommand::Shutdown)) => {
                    self.shutdown();
                    break;
                }
                Some(WorkerInput::Command(command)) => {
                    self.handle_command(command, Instant::now());
                }
                Some(WorkerInput::VolumeNotify) => self.schedule_volume_read(Instant::now()),
                None => {}
            }
        }
    }
}

pub fn spawn_with_backend(
    backend: Box<dyn QuickBackend>,
    emit: impl FnMut(QuickEvent) + Send + 'static,
) -> QuickHandle {
    let (tx, rx) = mpsc::channel();
    let notify_tx = tx.clone();
    let handle = QuickHandle { tx };
    let _ = thread::Builder::new()
        .name("deckpanel-quick".into())
        .spawn(move || {
            let mut worker = Worker::new(backend, Box::new(emit));
            worker.start(notify_tx);
            worker.run(rx);
        });
    handle
}

struct PactlWatcher {
    stop: Arc<AtomicBool>,
    child: Arc<Mutex<Option<Child>>>,
    join: Option<thread::JoinHandle<()>>,
}

impl PactlWatcher {
    fn spawn(notify: Box<dyn Fn() + Send>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let child = Arc::new(Mutex::new(None));
        let stop_thread = Arc::clone(&stop);
        let child_thread = Arc::clone(&child);
        let join = thread::Builder::new()
            .name("deckpanel-pactl".into())
            .spawn(move || {
                while !stop_thread.load(Ordering::Relaxed) {
                    let mut command = Command::new("pactl");
                    command
                        .env("LC_ALL", "C")
                        .arg("subscribe")
                        .stdin(Stdio::null())
                        .stdout(Stdio::piped())
                        .stderr(Stdio::null());
                    let Ok(mut process) = command.spawn() else {
                        // Missing pactl: volume controls still work, sync is lost.
                        break;
                    };
                    let Some(stdout) = process.stdout.take() else {
                        let _ = process.kill();
                        let _ = process.wait();
                        break;
                    };
                    let Ok(mut slot) = child_thread.lock() else {
                        let _ = process.kill();
                        let _ = process.wait();
                        break;
                    };
                    *slot = Some(process);
                    drop(slot);

                    for line in BufReader::new(stdout).lines() {
                        if stop_thread.load(Ordering::Relaxed) {
                            break;
                        }
                        let Ok(line) = line else {
                            break;
                        };
                        if pactl_sink_event(&line) {
                            notify();
                        }
                    }

                    // Reap the process unless stop() already took and reaped it.
                    let exited = child_thread.lock().ok().and_then(|mut slot| slot.take());
                    if let Some(mut process) = exited {
                        let _ = process.kill();
                        let _ = process.wait();
                    }
                    if stop_thread.load(Ordering::Relaxed) {
                        break;
                    }
                    let mut remaining = PACTL_RESTART;
                    while remaining > Duration::ZERO && !stop_thread.load(Ordering::Relaxed) {
                        let step = remaining.min(PROCESS_POLL);
                        thread::sleep(step);
                        remaining = remaining.saturating_sub(step);
                    }
                }
            })
            .ok();
        Self { stop, child, join }
    }

    fn stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let process = self.child.lock().ok().and_then(|mut slot| slot.take());
        if let Some(mut process) = process {
            let _ = process.kill();
            let _ = process.wait();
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
struct CommandOutput {
    status: std::process::ExitStatus,
    stdout: String,
    stderr: String,
}

/// Runs a short helper command with a timeout, killing and reaping on timeout
/// (and on any error) so no zombie is left behind.
fn command_with_timeout(mut command: Command, timeout: Duration) -> Result<CommandOutput, String> {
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
            Ok(None) => {
                if started.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("{program} quá hạn sau {timeout:?}"));
                }
                thread::sleep(PROCESS_POLL);
            }
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("không chờ được {program}: {error}"));
            }
        }
    }
}

struct SystemBackend {
    sysfs: Sysfs,
    conn: Option<zbus::Connection>,
    watcher: Option<PactlWatcher>,
}

impl SystemBackend {
    fn new(sysfs: Sysfs) -> Self {
        Self {
            sysfs,
            conn: None,
            watcher: None,
        }
    }

    fn system_connection(&mut self) -> Result<zbus::Connection, String> {
        if let Some(conn) = &self.conn {
            return Ok(conn.clone());
        }
        let conn = zbus::block_on(zbus::Connection::system())
            .map_err(|error| format!("system bus: {error}"))?;
        self.conn = Some(conn.clone());
        Ok(conn)
    }

    fn write_brightness(&mut self, percent: u8) -> Result<(), String> {
        let device = self
            .sysfs
            .backlight()
            .ok_or_else(|| "không có đèn nền".to_owned())?;
        let raw = brightness_to_raw(percent, device.max_brightness);
        let conn = self.system_connection()?;
        zbus::block_on(set_brightness_logind(&conn, &device.device, raw))
            .map_err(|error| format!("logind: {error}"))
    }
}

impl QuickBackend for SystemBackend {
    fn brightness(&mut self) -> Option<u8> {
        let device = self.sysfs.backlight()?;
        Some(brightness_to_percent(device.brightness, device.max_brightness))
    }

    fn set_brightness(&mut self, percent: u8) -> Result<(), String> {
        self.write_brightness(percent)
    }

    fn volume(&mut self) -> Option<VolumeSnapshot> {
        let mut command = wpctl_command();
        command.args(["get-volume", DEFAULT_SINK]);
        let output = command_with_timeout(command, COMMAND_TIMEOUT).ok()?;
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
        let mut command = wpctl_command();
        command.args([
            "set-volume",
            "-l",
            "1.0",
            DEFAULT_SINK,
            value.as_str(),
        ]);
        let output = command_with_timeout(command, COMMAND_TIMEOUT)?;
        if output.status.success() {
            Ok(())
        } else {
            Err(format!("wpctl set-volume: {}", output.stderr.trim()))
        }
    }

    fn set_mute(&mut self, muted: bool) -> Result<(), String> {
        let mut command = wpctl_command();
        command.args(["set-mute", DEFAULT_SINK, if muted { "1" } else { "0" }]);
        let output = command_with_timeout(command, COMMAND_TIMEOUT)?;
        if output.status.success() {
            Ok(())
        } else {
            Err(format!("wpctl set-mute: {}", output.stderr.trim()))
        }
    }

    fn watch_volume(&mut self, notify: Box<dyn Fn() + Send>) {
        if self.watcher.is_none() {
            self.watcher = Some(PactlWatcher::spawn(notify));
        }
    }

    fn shutdown(&mut self) {
        if let Some(mut watcher) = self.watcher.take() {
            watcher.stop();
        }
    }
}

fn wpctl_command() -> Command {
    let mut command = Command::new("wpctl");
    command.env("LC_ALL", "C");
    command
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

async fn set_brightness_logind(
    conn: &zbus::Connection,
    device: &str,
    raw: u32,
) -> zbus::Result<()> {
    let auto = LogindSessionProxy::builder(conn)
        .destination(LOGIND_DESTINATION)
        .path(LOGIND_SESSION_AUTO)
        .build()
        .await?;
    if auto.set_brightness("backlight", device, raw).await.is_ok() {
        return Ok(());
    }
    // `session/auto` can be missing (e.g. non-seat sessions); fall back to the
    // session attached to the user.
    let user = LogindUserProxy::builder(conn)
        .destination(LOGIND_DESTINATION)
        .path(LOGIND_USER_SELF)
        .build()
        .await?;
    let (_session_id, session_path) = user.display().await?;
    let session = LogindSessionProxy::builder(conn)
        .destination(LOGIND_DESTINATION)
        .path(session_path.as_str())
        .build()
        .await?;
    session.set_brightness("backlight", device, raw).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn parses_wpctl_volume_variants() {
        let normal = parse_wpctl_volume("Volume: 0.65\n").unwrap();
        assert_eq!(normal.volume, 0.65);
        assert!(!normal.muted);
        assert_eq!(normal.percent(), 65);

        let muted = parse_wpctl_volume("Volume: 0.30 [MUTED]\n").unwrap();
        assert_eq!(muted.volume, 0.30);
        assert!(muted.muted);
        assert_eq!(muted.percent(), 30);

        // Above 1.0 is valid output; the slider clamps it to 100 %.
        let loud = parse_wpctl_volume("Volume: 1.50\n").unwrap();
        assert_eq!(loud.volume, 1.5);
        assert!(!loud.muted);
        assert_eq!(loud.percent(), 100);

        assert_eq!(
            parse_wpctl_volume("Volume: 0.00 [MUTED]").unwrap(),
            WpctlVolume {
                volume: 0.0,
                muted: true
            }
        );

        for broken in [
            "",
            "Volume:\n",
            "Volume: abc\n",
            "Volume: NaN\n",
            "Volume: -0.2\n",
            "Volume: inf\n",
            "Something else 0.5\n",
        ] {
            assert_eq!(parse_wpctl_volume(broken), None, "input: {broken:?}");
        }
    }

    #[test]
    fn filters_pactl_events_for_sink_and_server_only() {
        assert!(pactl_sink_event("Event 'change' on sink #52"));
        assert!(pactl_sink_event("Event 'new' on sink #1"));
        assert!(pactl_sink_event("Event 'remove' on sink #3"));
        assert!(pactl_sink_event("Event 'change' on server #1"));
        assert!(pactl_sink_event("Event 'new' on server #1"));

        assert!(!pactl_sink_event("Event 'change' on sink-input #252"));
        assert!(!pactl_sink_event("Event 'change' on source #52"));
        assert!(!pactl_sink_event("Event 'change' on source-output #7"));
        assert!(!pactl_sink_event("Event 'change' on card #44"));
        assert!(!pactl_sink_event(""));
        assert!(!pactl_sink_event("garbage"));
    }

    #[test]
    fn latest_write_keeps_only_last_and_spaces_writes() {
        let mut queue = LatestWrite::<u8>::new();
        let t0 = Instant::now();
        queue.submit(10);
        assert_eq!(queue.take_due(t0, WRITE_INTERVAL), Some(10));

        // Rapid drag updates: only the last value is kept.
        queue.submit(20);
        queue.submit(30);
        queue.submit(40);
        assert_eq!(
            queue.take_due(t0 + Duration::from_millis(49), WRITE_INTERVAL),
            None
        );
        assert_eq!(
            queue.take_due(t0 + WRITE_INTERVAL, WRITE_INTERVAL),
            Some(40)
        );

        // Another update still waits for the spacing, then flushing at close
        // writes the final value even if the interval has not elapsed.
        queue.submit(55);
        assert_eq!(
            queue.take_due(t0 + Duration::from_millis(70), WRITE_INTERVAL),
            None
        );
        queue.submit(70);
        assert_eq!(queue.take_now(), Some(70));
        assert_eq!(queue.take_now(), None);
    }

    #[test]
    fn timeout_kills_and_reaps_child() {
        let mut command = Command::new("sleep");
        command.arg("10");
        let started = Instant::now();
        let error = command_with_timeout(command, Duration::from_millis(80)).unwrap_err();
        assert!(error.contains("quá hạn"), "{error}");
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn short_command_captures_output() {
        let mut command = Command::new("echo");
        command.arg("xin chào");
        let output = command_with_timeout(command, Duration::from_secs(1)).unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout.trim(), "xin chào");
        assert!(output.stderr.is_empty());
    }

    #[test]
    fn fake_is_selected_for_session_bus_or_other_sysfs_root() {
        assert!(!use_fake_backend(false, Path::new("/sys")));
        assert!(use_fake_backend(true, Path::new("/sys")));
        assert!(use_fake_backend(false, Path::new("/tmp/fake-sys")));
        assert!(use_fake_backend(true, Path::new("/tmp/fake-sys")));
    }

    #[test]
    fn fake_backend_handles_missing_controls_and_records_writes() {
        let mut fake = FakeBackend::new();
        assert_eq!(fake.brightness(), Some(50));
        assert_eq!(
            fake.volume(),
            Some(VolumeSnapshot {
                percent: 50,
                muted: false
            })
        );
        fake.set_brightness(80).unwrap();
        fake.set_volume(25).unwrap();
        fake.set_mute(true).unwrap();
        assert_eq!(fake.state().brightness, Some(80));
        assert_eq!(
            fake.state().volume,
            Some(VolumeSnapshot {
                percent: 25,
                muted: true
            })
        );
        assert_eq!(
            fake.writes(),
            vec!["brightness:80", "volume:25", "mute:true"]
        );

        let mut no_backlight = FakeBackend::without_brightness();
        assert_eq!(no_backlight.brightness(), None);
        assert!(no_backlight.set_brightness(50).is_err());
        assert!(no_backlight.writes().is_empty());

        let mut no_audio = FakeBackend::without_audio();
        assert_eq!(no_audio.volume(), None);
        assert!(no_audio.set_volume(50).is_err());
        assert!(no_audio.set_mute(true).is_err());
        assert!(no_audio.writes().is_empty());
    }

    #[test]
    fn worker_writes_latest_value_on_shutdown_and_acks() {
        let fake = FakeBackend::new();
        let probe = fake.clone();
        let (events_tx, events_rx) = mpsc::channel();
        let handle = spawn_with_backend(
            Box::new(fake),
            move |event| {
                let _ = events_tx.send(event);
            },
        );
        let initial = events_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        assert_eq!(
            initial,
            QuickEvent::State(QuickSnapshot {
                brightness: Some(50),
                volume: Some(50),
                volume_muted: false
            })
        );

        handle.send(QuickCommand::SetVolume(60));
        handle.send(QuickCommand::SetVolume(75));
        handle.send(QuickCommand::SetBrightness(80));
        handle.shutdown();

        loop {
            let event = events_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            if event == QuickEvent::ShutdownComplete {
                break;
            }
        }
        assert_eq!(probe.state().brightness, Some(80));
        assert_eq!(probe.state().volume.unwrap().percent, 75);
        assert_eq!(probe.writes().last().map(String::as_str), Some("volume:75"));
        assert!(probe.writes().contains(&"brightness:80".to_owned()));
    }

    #[test]
    fn worker_polls_brightness_and_only_emits_changes() {
        let fake = FakeBackend::new();
        let probe = fake.clone();
        let (events_tx, events_rx) = mpsc::channel();
        let handle = spawn_with_backend(
            Box::new(fake),
            move |event| {
                let _ = events_tx.send(event);
            },
        );
        let initial = events_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        assert_eq!(
            initial,
            QuickEvent::State(QuickSnapshot {
                brightness: Some(50),
                volume: Some(50),
                volume_muted: false
            })
        );

        // Same value: no second message.
        handle.poll_brightness();
        assert!(events_rx.recv_timeout(Duration::from_millis(100)).is_err());

        probe.external_brightness(Some(30));
        handle.poll_brightness();
        let changed = events_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        assert_eq!(
            changed,
            QuickEvent::State(QuickSnapshot {
                brightness: Some(30),
                volume: Some(50),
                volume_muted: false
            })
        );
        handle.shutdown();
        loop {
            let event = events_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            if event == QuickEvent::ShutdownComplete {
                break;
            }
        }
    }

    #[test]
    fn worker_ignores_commands_when_control_missing() {
        let fake = FakeBackend::without_audio();
        let probe = fake.clone();
        let (events_tx, events_rx) = mpsc::channel();
        let handle = spawn_with_backend(
            Box::new(fake),
            move |event| {
                let _ = events_tx.send(event);
            },
        );
        let initial = events_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        assert_eq!(
            initial,
            QuickEvent::State(QuickSnapshot {
                brightness: Some(50),
                volume: None,
                volume_muted: false
            })
        );
        handle.send(QuickCommand::SetVolume(80));
        handle.send(QuickCommand::SetMute(true));
        handle.shutdown();
        loop {
            let event = events_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            if event == QuickEvent::ShutdownComplete {
                break;
            }
        }
        assert!(probe.writes().is_empty());
    }
}
