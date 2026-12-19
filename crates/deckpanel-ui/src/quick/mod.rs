//! Quick controls: brightness, volume, Wi-Fi and Bluetooth.
//!
//! All hardware access happens behind [`QuickBackend`] on a background worker
//! so slow commands cannot delay TDP or gamepad input. The real backend runs
//! `pactl` on its own thread and all radio/logind D-Bus work on one async
//! thread with a single connection. [`FakeBackend`] is selected automatically
//! for `--session-bus`, a non-`/sys` `--sysfs-root`, and tests.

mod fake;
mod system;
#[cfg(test)]
mod test;
mod worker;

use std::{
    fmt,
    path::Path,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use deckpanel_core::Sysfs;

pub use fake::FakeBackend;
use system::SystemBackend;
use worker::Worker;

/// Minimum spacing between two hardware writes for the same control.
pub const WRITE_INTERVAL: Duration = Duration::from_millis(50);
/// External updates are ignored for this long after a user adjustment.
pub const ADJUST_SUPPRESS: Duration = Duration::from_millis(350);
/// `pactl subscribe` events are coalesced for about this long.
pub const VOLUME_DEBOUNCE: Duration = Duration::from_millis(40);
/// Timeout for short helper commands (`wpctl`, `rfkill`, D-Bus calls).
pub const COMMAND_TIMEOUT: Duration = Duration::from_secs(2);
/// Duplicate Wi-Fi/Bluetooth commands are dropped for at most this long.
pub const TRANSITION_TIMEOUT: Duration = Duration::from_secs(3);

const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(4);

pub(super) type NotifySlot = Arc<Mutex<Option<Box<dyn Fn() + Send>>>>;
pub(super) type WirelessNotify = Arc<Mutex<Box<dyn Fn() + Send>>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RadioState {
    /// `false` when the adapter is missing or the service is not running.
    pub available: bool,
    pub enabled: bool,
    /// Hardware kill switch / rfkill hard block.
    pub hardware_blocked: bool,
    /// rfkill soft block (Bluetooth only).
    pub soft_blocked: bool,
    pub busy: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RadioKind {
    Wifi,
    Bluetooth,
}

impl RadioKind {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Wifi => "Wi-Fi",
            Self::Bluetooth => "Bluetooth",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct QuickSnapshot {
    /// `None` when there is no backlight.
    pub brightness: Option<u8>,
    /// `None` when there is no default audio sink / `wpctl`.
    pub volume: Option<u8>,
    pub volume_muted: bool,
    pub wifi: RadioState,
    pub bluetooth: RadioState,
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
    SetWifi(bool),
    SetBluetooth(bool),
    PollBrightness,
    Shutdown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuickEvent {
    State(QuickSnapshot),
    Notice(String),
    ShutdownComplete,
}

pub(super) enum WorkerInput {
    Command(QuickCommand),
    VolumeNotify,
    WirelessNotify,
    WirelessDone(RadioKind, u64, Result<(), String>),
    Flush(mpsc::Sender<()>),
}

#[derive(Default)]
struct DoneSignal {
    done: Mutex<bool>,
    cv: Condvar,
}

impl DoneSignal {
    fn finish(&self) {
        let mut done = self.done.lock().unwrap_or_else(|e| e.into_inner());
        *done = true;
        self.cv.notify_all();
    }

    fn wait(&self, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        let mut done = self.done.lock().unwrap_or_else(|e| e.into_inner());
        while !*done {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            let (guard, wait) = self
                .cv
                .wait_timeout(done, deadline - now)
                .unwrap_or_else(|e| e.into_inner());
            done = guard;
            if wait.timed_out() {
                break;
            }
        }
    }
}

struct HandleShared {
    tx: mpsc::Sender<WorkerInput>,
    done: Arc<DoneSignal>,
    requested: AtomicBool,
}

#[derive(Clone)]
pub struct QuickHandle {
    shared: Arc<HandleShared>,
}

impl fmt::Debug for QuickHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("QuickHandle").finish_non_exhaustive()
    }
}

impl QuickHandle {
    fn send_input(&self, input: WorkerInput) {
        let _ = self.shared.tx.send(input);
    }

    pub fn send(&self, command: QuickCommand) {
        self.send_input(WorkerInput::Command(command));
    }

    pub fn poll_brightness(&self) {
        self.send(QuickCommand::PollBrightness);
    }

    /// Writes any pending brightness/volume/mute value now and waits a bounded
    /// time for the worker to acknowledge it (used before a power action).
    pub fn flush(&self) {
        let (tx, rx) = mpsc::channel();
        if self.shared.tx.send(WorkerInput::Flush(tx)).is_ok() {
            let _ = rx.recv_timeout(COMMAND_TIMEOUT);
        }
    }

    /// Requests a clean shutdown (flushing the last slider values and stopping
    /// helper processes) without waiting for the worker.
    pub fn request_shutdown(&self) {
        if !self.shared.requested.swap(true, Ordering::Relaxed) {
            self.send(QuickCommand::Shutdown);
        }
    }

    /// Waits a bounded time for an earlier [`Self::request_shutdown`].
    pub fn wait_shutdown(&self) {
        self.shared.done.wait(SHUTDOWN_TIMEOUT);
    }

    /// Requests a clean shutdown and waits a bounded time for the worker.
    pub fn shutdown(&self) {
        self.request_shutdown();
        self.wait_shutdown();
    }
}

/// Hardware boundary for quick controls.
pub trait QuickBackend: Send + 'static {
    fn brightness(&mut self) -> Option<u8>;
    fn set_brightness(&mut self, percent: u8) -> Result<(), String>;
    fn volume(&mut self) -> Option<VolumeSnapshot>;
    fn set_volume(&mut self, percent: u8) -> Result<(), String>;
    fn set_mute(&mut self, muted: bool) -> Result<(), String>;
    fn wifi(&mut self) -> RadioState;
    fn bluetooth(&mut self) -> RadioState;
    /// Starts a Wi-Fi transition. `done` must be called exactly once when the
    /// backend finishes (success or error) and has refreshed its cached state.
    fn set_wifi(&mut self, enabled: bool, done: Box<dyn FnOnce(Result<(), String>) + Send>);
    fn set_bluetooth(&mut self, enabled: bool, done: Box<dyn FnOnce(Result<(), String>) + Send>);
    /// Starts backend change notifications for volume; the real backend runs
    /// `pactl subscribe` and calls `notify` after filtering sink/server events.
    fn watch_volume(&mut self, _notify: Box<dyn Fn() + Send>) {}
    /// Starts D-Bus signal subscriptions for Wi-Fi/Bluetooth (no polling).
    fn watch_wireless(&mut self, _notify: Box<dyn Fn() + Send>) {}
    /// Stops helper processes and D-Bus workers, kills and reaps them.
    fn shutdown(&mut self) {}
}

/// The fake is selected automatically for tests and for these CLI flags.
pub fn use_fake_backend(use_session_bus: bool, sysfs_root: &Path) -> bool {
    use_session_bus || sysfs_root != Path::new(crate::runtime::DEFAULT_SYSFS_ROOT)
}

pub fn backend_for(use_session_bus: bool, sysfs_root: &Path) -> Box<dyn QuickBackend> {
    if use_fake_backend(use_session_bus, sysfs_root) {
        Box::new(FakeBackend::new())
    } else {
        Box::new(SystemBackend::new(Sysfs::new(sysfs_root)))
    }
}

pub fn spawn_with_backend(
    backend: Box<dyn QuickBackend>,
    emit: impl FnMut(QuickEvent) + Send + 'static,
) -> QuickHandle {
    let (tx, rx) = mpsc::channel();
    let done = Arc::new(DoneSignal::default());
    let handle = QuickHandle {
        shared: Arc::new(HandleShared {
            tx: tx.clone(),
            done: Arc::clone(&done),
            requested: AtomicBool::new(false),
        }),
    };
    struct FinishGuard(Arc<DoneSignal>);
    impl Drop for FinishGuard {
        fn drop(&mut self) {
            self.0.finish();
        }
    }
    let done_thread = Arc::clone(&done);
    let spawned = std::thread::Builder::new()
        .name("deckpanel-quick".into())
        .spawn(move || {
            let _finish = FinishGuard(done_thread);
            let mut worker = Worker::new(backend, Box::new(emit), tx);
            worker.start();
            worker.run(rx);
        });
    if spawned.is_err() {
        done.finish();
    }
    handle
}
