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
    task::{Poll, Waker},
    thread,
    time::{Duration, Instant},
};

use deckpanel_core::{Sysfs, brightness_to_percent, brightness_to_raw};
use futures_util::{
    StreamExt,
    future::{Either, poll_fn, select},
    stream::SelectAll,
};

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

const PACTL_RESTART: Duration = Duration::from_secs(2);
const PROCESS_POLL: Duration = Duration::from_millis(5);
const DEFAULT_SYSFS: &str = "/sys";
const DEFAULT_SINK: &str = "@DEFAULT_AUDIO_SINK@";
const LOGIND_DESTINATION: &str = "org.freedesktop.login1";
const LOGIND_SESSION_AUTO: &str = "/org/freedesktop/login1/session/auto";
const LOGIND_USER_SELF: &str = "/org/freedesktop/login1/user/self";
const NM_DESTINATION: &str = "org.freedesktop.NetworkManager";
const NM_PATH: &str = "/org/freedesktop/NetworkManager";
const NM_INTERFACE: &str = "org.freedesktop.NetworkManager";
const NM_DEVICE_INTERFACE: &str = "org.freedesktop.NetworkManager.Device";
const NM_WIFI_DEVICE_TYPE: u32 = 2;
const BLUEZ_DESTINATION: &str = "org.bluez";
const BLUEZ_ADAPTER_INTERFACE: &str = "org.bluez.Adapter1";

type NotifySlot = Arc<Mutex<Option<Box<dyn Fn() + Send>>>>;
type WirelessNotify = Arc<Mutex<Box<dyn Fn() + Send>>>;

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
    fn label(self) -> &'static str {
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

enum WorkerInput {
    Command(QuickCommand),
    VolumeNotify,
    WirelessNotify,
    WirelessDone(RadioKind, u64, Result<(), String>),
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
    pub wifi: RadioState,
    pub bluetooth: RadioState,
}

impl Default for FakeState {
    fn default() -> Self {
        Self {
            brightness: Some(50),
            volume: Some(VolumeSnapshot {
                percent: 50,
                muted: false,
            }),
            wifi: RadioState {
                available: true,
                enabled: true,
                ..RadioState::default()
            },
            bluetooth: RadioState {
                available: true,
                enabled: false,
                ..RadioState::default()
            },
        }
    }
}

#[cfg(test)]
struct PendingRadio {
    kind: RadioKind,
    enabled: bool,
    done: Box<dyn FnOnce(Result<(), String>) + Send>,
}

/// In-memory backend for `--session-bus`, alternate `--sysfs-root` and tests.
#[derive(Clone, Default)]
pub struct FakeBackend {
    state: Arc<Mutex<FakeState>>,
    writes: Arc<Mutex<Vec<String>>>,
    wireless_notify: NotifySlot,
    #[cfg(test)]
    defer_wireless: Arc<AtomicBool>,
    #[cfg(test)]
    pending_wireless: Arc<Mutex<Vec<PendingRadio>>>,
    fail_wifi: Arc<Mutex<Option<String>>>,
    fail_bluetooth: Arc<Mutex<Option<String>>>,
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

    #[cfg(test)]
    pub fn hold_wireless(&self) {
        self.defer_wireless.store(true, Ordering::Relaxed);
    }

    #[cfg(test)]
    pub fn fail_wifi(&self, error: &str) {
        *self.fail_wifi.lock().expect("fake fail poisoned") = Some(error.to_owned());
    }

    #[cfg(test)]
    pub fn fail_bluetooth(&self, error: &str) {
        *self.fail_bluetooth.lock().expect("fake fail poisoned") = Some(error.to_owned());
    }

    #[cfg(test)]
    pub fn notify_wireless(&self) {
        if let Ok(callback) = self.wireless_notify.lock()
            && let Some(callback) = callback.as_ref()
        {
            callback();
        }
    }

    #[cfg(test)]
    pub fn complete_next_wireless(&self, result: Result<(), String>) {
        let pending = {
            let mut queue = self
                .pending_wireless
                .lock()
                .expect("fake pending poisoned");
            if queue.is_empty() {
                return;
            }
            queue.remove(0)
        };
        let result = match result {
            Ok(()) => self.apply_radio(pending.kind, pending.enabled),
            Err(error) => Err(error),
        };
        (pending.done)(result);
    }

    fn record(&self, write: String) {
        self.writes
            .lock()
            .expect("fake writes poisoned")
            .push(write);
    }

    fn apply_radio(&self, kind: RadioKind, enabled: bool) -> Result<(), String> {
        let failure = match kind {
            RadioKind::Wifi => self.fail_wifi.lock().expect("fake fail poisoned").clone(),
            RadioKind::Bluetooth => self
                .fail_bluetooth
                .lock()
                .expect("fake fail poisoned")
                .clone(),
        };
        if let Some(error) = failure {
            return Err(error);
        }
        let mut state = self.state.lock().expect("fake state poisoned");
        let radio = match kind {
            RadioKind::Wifi => &mut state.wifi,
            RadioKind::Bluetooth => &mut state.bluetooth,
        };
        if !radio.available {
            return Err("không có adapter".into());
        }
        if radio.hardware_blocked {
            return Err("bị khoá phần cứng".into());
        }
        radio.enabled = enabled;
        if kind == RadioKind::Bluetooth && enabled {
            radio.soft_blocked = false;
        }
        Ok(())
    }

    fn start_radio(
        &self,
        kind: RadioKind,
        enabled: bool,
        done: Box<dyn FnOnce(Result<(), String>) + Send>,
    ) {
        let radio = match kind {
            RadioKind::Wifi => self.state().wifi,
            RadioKind::Bluetooth => self.state().bluetooth,
        };
        if !radio.available {
            done(Err("không có adapter".into()));
            return;
        }
        if radio.hardware_blocked {
            done(Err("bị khoá phần cứng".into()));
            return;
        }
        let prefix = match kind {
            RadioKind::Wifi => "wifi",
            RadioKind::Bluetooth => "bluetooth",
        };
        self.record(format!("{prefix}:{enabled}"));
        #[cfg(test)]
        if self.defer_wireless.load(Ordering::Relaxed) {
            self.pending_wireless
                .lock()
                .expect("fake pending poisoned")
                .push(PendingRadio { kind, enabled, done });
            return;
        }
        let result = self.apply_radio(kind, enabled);
        done(result);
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

    fn wifi(&mut self) -> RadioState {
        self.state().wifi
    }

    fn bluetooth(&mut self) -> RadioState {
        self.state().bluetooth
    }

    fn set_wifi(&mut self, enabled: bool, done: Box<dyn FnOnce(Result<(), String>) + Send>) {
        self.start_radio(RadioKind::Wifi, enabled, done);
    }

    fn set_bluetooth(&mut self, enabled: bool, done: Box<dyn FnOnce(Result<(), String>) + Send>) {
        self.start_radio(RadioKind::Bluetooth, enabled, done);
    }

    fn watch_wireless(&mut self, notify: Box<dyn Fn() + Send>) {
        *self
            .wireless_notify
            .lock()
            .expect("fake notify poisoned") = Some(notify);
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
    tx: mpsc::Sender<WorkerInput>,
    snapshot: Option<QuickSnapshot>,
    brightness_write: LatestWrite<u8>,
    volume_write: LatestWrite<u8>,
    mute_write: LatestWrite<bool>,
    suppress_brightness_until: Option<Instant>,
    suppress_volume_until: Option<Instant>,
    brightness_read_due: Option<Instant>,
    volume_read_due: Option<Instant>,
    wifi_busy_until: Option<Instant>,
    bluetooth_busy_until: Option<Instant>,
    wifi_token: u64,
    bluetooth_token: u64,
}

impl Worker {
    fn new(
        mut backend: Box<dyn QuickBackend>,
        emit: Box<dyn FnMut(QuickEvent) + Send>,
        tx: mpsc::Sender<WorkerInput>,
    ) -> Self {
        let brightness = backend.brightness();
        let volume = backend.volume();
        let wifi = backend.wifi();
        let bluetooth = backend.bluetooth();
        let snapshot = QuickSnapshot {
            brightness,
            volume: volume.map(|volume| volume.percent),
            volume_muted: volume.is_some_and(|volume| volume.muted),
            wifi,
            bluetooth,
        };
        Self {
            backend,
            emit,
            tx,
            snapshot: Some(snapshot),
            brightness_write: LatestWrite::new(),
            volume_write: LatestWrite::new(),
            mute_write: LatestWrite::new(),
            suppress_brightness_until: None,
            suppress_volume_until: None,
            brightness_read_due: None,
            volume_read_due: None,
            wifi_busy_until: None,
            bluetooth_busy_until: None,
            wifi_token: 0,
            bluetooth_token: 0,
        }
    }

    fn start(&mut self) {
        if let Some(snapshot) = self.snapshot {
            self.emit(QuickEvent::State(snapshot));
        }
        let volume_tx = self.tx.clone();
        self.backend.watch_volume(Box::new(move || {
            let _ = volume_tx.send(WorkerInput::VolumeNotify);
        }));
        let wireless_tx = self.tx.clone();
        self.backend.watch_wireless(Box::new(move || {
            let _ = wireless_tx.send(WorkerInput::WirelessNotify);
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

    fn busy_at(until: Option<Instant>, now: Instant) -> bool {
        until.is_some_and(|deadline| now < deadline)
    }

    fn refresh_wireless(&mut self, now: Instant) {
        let mut wifi = self.backend.wifi();
        wifi.busy = Self::busy_at(self.wifi_busy_until, now);
        let mut bluetooth = self.backend.bluetooth();
        bluetooth.busy = Self::busy_at(self.bluetooth_busy_until, now);
        self.update_snapshot(|snapshot| {
            snapshot.wifi = wifi;
            snapshot.bluetooth = bluetooth;
        });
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
            QuickCommand::SetWifi(enabled) => self.request_wifi(enabled, now),
            QuickCommand::SetBluetooth(enabled) => self.request_bluetooth(enabled, now),
            QuickCommand::PollBrightness => {
                self.brightness_read_due = Some(
                    self.brightness_read_due
                        .map_or(now, |existing| existing.min(now)),
                );
            }
            QuickCommand::Shutdown => {}
        }
    }

    fn request_wifi(&mut self, enabled: bool, now: Instant) {
        let wifi = self.snapshot.unwrap_or_default().wifi;
        if !wifi.available {
            return;
        }
        if wifi.hardware_blocked {
            if enabled {
                self.emit(QuickEvent::Notice(
                    "Wi-Fi đang bị khoá phần cứng".into(),
                ));
            }
            return;
        }
        if Self::busy_at(self.wifi_busy_until, now) || wifi.enabled == enabled {
            return;
        }
        self.wifi_token = self.wifi_token.wrapping_add(1);
        let token = self.wifi_token;
        self.wifi_busy_until = Some(now + TRANSITION_TIMEOUT);
        self.update_snapshot(|snapshot| snapshot.wifi.busy = true);
        let tx = self.tx.clone();
        self.backend.set_wifi(
            enabled,
            Box::new(move |result| {
                let _ = tx.send(WorkerInput::WirelessDone(RadioKind::Wifi, token, result));
            }),
        );
    }

    fn request_bluetooth(&mut self, enabled: bool, now: Instant) {
        let bluetooth = self.snapshot.unwrap_or_default().bluetooth;
        if !bluetooth.available {
            return;
        }
        if bluetooth.hardware_blocked {
            if enabled {
                self.emit(QuickEvent::Notice(
                    "Bluetooth đang bị khoá phần cứng".into(),
                ));
            }
            return;
        }
        if Self::busy_at(self.bluetooth_busy_until, now) || bluetooth.enabled == enabled {
            return;
        }
        self.bluetooth_token = self.bluetooth_token.wrapping_add(1);
        let token = self.bluetooth_token;
        self.bluetooth_busy_until = Some(now + TRANSITION_TIMEOUT);
        self.update_snapshot(|snapshot| snapshot.bluetooth.busy = true);
        let tx = self.tx.clone();
        self.backend.set_bluetooth(
            enabled,
            Box::new(move |result| {
                let _ = tx.send(WorkerInput::WirelessDone(
                    RadioKind::Bluetooth,
                    token,
                    result,
                ));
            }),
        );
    }

    fn handle_wireless_done(
        &mut self,
        kind: RadioKind,
        token: u64,
        result: Result<(), String>,
        now: Instant,
    ) {
        match kind {
            RadioKind::Wifi => {
                if token != self.wifi_token {
                    if let Err(error) = result {
                        self.emit(QuickEvent::Notice(format!("{}: {error}", kind.label())));
                    }
                    return;
                }
                self.wifi_busy_until = None;
            }
            RadioKind::Bluetooth => {
                if token != self.bluetooth_token {
                    if let Err(error) = result {
                        self.emit(QuickEvent::Notice(format!("{}: {error}", kind.label())));
                    }
                    return;
                }
                self.bluetooth_busy_until = None;
            }
        };
        if let Err(error) = result {
            self.emit(QuickEvent::Notice(format!("{}: {error}", kind.label())));
        }
        // Always show the backend's real state, even after an error.
        self.refresh_wireless(now);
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

        let mut wireless_expired = false;
        if self.wifi_busy_until.is_some_and(|until| now >= until) {
            self.wifi_busy_until = None;
            self.wifi_token = self.wifi_token.wrapping_add(1);
            wireless_expired = true;
        }
        if self.bluetooth_busy_until.is_some_and(|until| now >= until) {
            self.bluetooth_busy_until = None;
            self.bluetooth_token = self.bluetooth_token.wrapping_add(1);
            wireless_expired = true;
        }
        if wireless_expired {
            self.refresh_wireless(now);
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
            self.wifi_busy_until,
            self.bluetooth_busy_until,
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

    fn handle_input(&mut self, input: WorkerInput, now: Instant) -> bool {
        match input {
            WorkerInput::Command(QuickCommand::Shutdown) => {
                self.shutdown();
                false
            }
            WorkerInput::Command(command) => {
                self.handle_command(command, now);
                true
            }
            WorkerInput::VolumeNotify => {
                self.schedule_volume_read(now);
                true
            }
            WorkerInput::WirelessNotify => {
                self.refresh_wireless(now);
                true
            }
            WorkerInput::WirelessDone(kind, token, result) => {
                self.handle_wireless_done(kind, token, result, now);
                true
            }
        }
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
            if let Some(input) = input
                && !self.handle_input(input, Instant::now())
            {
                break;
            }
        }
    }
}

pub fn spawn_with_backend(
    backend: Box<dyn QuickBackend>,
    emit: impl FnMut(QuickEvent) + Send + 'static,
) -> QuickHandle {
    let (tx, rx) = mpsc::channel();
    let handle = QuickHandle { tx: tx.clone() };
    let _ = thread::Builder::new()
        .name("deckpanel-quick".into())
        .spawn(move || {
            let mut worker = Worker::new(backend, Box::new(emit), tx);
            worker.start();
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
struct StopLatch {
    inner: Arc<Mutex<StopInner>>,
}

impl StopLatch {
    fn new() -> Self {
        Self::default()
    }

    fn stop(&self) {
        let mut inner = self.inner.lock().expect("stop latch poisoned");
        inner.stopped = true;
        if let Some(waker) = inner.waker.take() {
            waker.wake();
        }
    }

    fn is_stopped(&self) -> bool {
        self.inner.lock().expect("stop latch poisoned").stopped
    }

    async fn wait(&self) {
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

enum RadioRequest {
    Set {
        enabled: bool,
        done: Box<dyn FnOnce(Result<(), String>) + Send>,
    },
    Stop,
}

struct WirelessRuntime {
    cache: Arc<Mutex<WirelessCache>>,
    wifi_tx: mpsc::Sender<RadioRequest>,
    bluetooth_tx: mpsc::Sender<RadioRequest>,
    wifi_stop: StopLatch,
    bluetooth_stop: StopLatch,
    wifi_listener: Option<thread::JoinHandle<()>>,
    bluetooth_listener: Option<thread::JoinHandle<()>>,
    wifi_commands: Option<thread::JoinHandle<()>>,
    bluetooth_commands: Option<thread::JoinHandle<()>>,
}

impl WirelessRuntime {
    fn new(sysfs: Sysfs, notify: Box<dyn Fn() + Send>) -> Self {
        let cache = Arc::new(Mutex::new(WirelessCache::default()));
        let notify: WirelessNotify = Arc::new(Mutex::new(notify));
        let (wifi_tx, wifi_rx) = mpsc::channel();
        let (bluetooth_tx, bluetooth_rx) = mpsc::channel();
        let wifi_stop = StopLatch::new();
        let bluetooth_stop = StopLatch::new();

        let wifi_listener = spawn_wifi_listener(cache.clone(), notify.clone(), wifi_stop.clone());
        let bluetooth_listener = spawn_bluetooth_listener(
            cache.clone(),
            notify.clone(),
            bluetooth_stop.clone(),
            sysfs.clone(),
        );
        let wifi_commands = spawn_command_worker(
            "deckpanel-wifi-cmd",
            wifi_rx,
            RadioKind::Wifi,
            cache.clone(),
            notify.clone(),
            sysfs.clone(),
        );
        let bluetooth_commands = spawn_command_worker(
            "deckpanel-bluetooth-cmd",
            bluetooth_rx,
            RadioKind::Bluetooth,
            cache.clone(),
            notify,
            sysfs,
        );

        Self {
            cache,
            wifi_tx,
            bluetooth_tx,
            wifi_stop,
            bluetooth_stop,
            wifi_listener,
            bluetooth_listener,
            wifi_commands,
            bluetooth_commands,
        }
    }

    fn cached(&self, kind: RadioKind) -> RadioState {
        let cache = self.cache.lock().expect("wireless cache poisoned");
        match kind {
            RadioKind::Wifi => cache.wifi,
            RadioKind::Bluetooth => cache.bluetooth,
        }
    }

    fn send(&self, kind: RadioKind, enabled: bool, done: Box<dyn FnOnce(Result<(), String>) + Send>) {
        let tx = match kind {
            RadioKind::Wifi => &self.wifi_tx,
            RadioKind::Bluetooth => &self.bluetooth_tx,
        };
        if let Err(error) = tx.send(RadioRequest::Set { enabled, done }) {
            let RadioRequest::Set { done, .. } = error.0 else {
                return;
            };
            done(Err("worker Wi-Fi/Bluetooth đã dừng".into()));
        }
    }

    fn shutdown(&mut self) {
        self.wifi_stop.stop();
        self.bluetooth_stop.stop();
        let _ = self.wifi_tx.send(RadioRequest::Stop);
        let _ = self.bluetooth_tx.send(RadioRequest::Stop);
        for join in [
            self.wifi_listener.take(),
            self.bluetooth_listener.take(),
            self.wifi_commands.take(),
            self.bluetooth_commands.take(),
        ]
        .into_iter()
        .flatten()
        {
            let _ = join.join();
        }
    }
}

impl Drop for WirelessRuntime {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn notify_wireless(notify: &WirelessNotify) {
    if let Ok(callback) = notify.lock() {
        callback();
    }
}

fn update_cache(
    cache: &Arc<Mutex<WirelessCache>>,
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
    if changed {
        notify_wireless(notify);
    }
}

fn bus_connection() -> Result<zbus::Connection, String> {
    zbus::block_on(
        zbus::connection::Builder::system()
            .method_timeout(COMMAND_TIMEOUT)
            .build(),
    )
    .map_err(|error| format!("system bus: {error}"))
}

fn name_owner_rule(name: &'static str) -> zbus::Result<zbus::MatchRule<'static>> {
    zbus::MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender("org.freedesktop.DBus")
        .interface("org.freedesktop.DBus")
        .member("NameOwnerChanged")
        .arg(0, name)
        .build()
}

async fn service_owned(conn: &zbus::Connection, name: &str) -> Option<bool> {
    let bus = zbus::fdo::DBusProxy::new(conn).await.ok()?;
    let name = zbus::names::BusName::try_from(name).ok()?;
    bus.name_has_owner(name).await.ok()
}

async fn read_wifi_state(conn: &zbus::Connection) -> Option<RadioState> {
    if !service_owned(conn, NM_DESTINATION).await? {
        return Some(RadioState::default());
    }
    let nm = zbus::proxy::Builder::<zbus::Proxy<'_>>::new(conn)
        .destination(NM_DESTINATION)
        .path(NM_PATH)
        .interface(NM_INTERFACE)
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await
        .ok()?;
    let enabled: bool = nm.get_property("WirelessEnabled").await.ok()?;
    let hardware_enabled: bool = nm.get_property("WirelessHardwareEnabled").await.ok()?;
    let devices: Vec<zbus::OwnedObjectPath> = nm.call("GetDevices", &()).await.ok()?;
    let mut has_wifi = false;
    for path in devices {
        let Ok(device) = zbus::proxy::Builder::<zbus::Proxy<'_>>::new(conn)
            .destination(NM_DESTINATION)
            .path(path.as_str())
            .interface(NM_DEVICE_INTERFACE)
            .cache_properties(zbus::proxy::CacheProperties::No)
            .build()
            .await
        else {
            continue;
        };
        let Ok(device_type) = device.get_property::<u32>("DeviceType").await else {
            continue;
        };
        if device_type == NM_WIFI_DEVICE_TYPE {
            has_wifi = true;
            break;
        }
    }
    Some(RadioState {
        available: has_wifi,
        enabled: has_wifi && enabled,
        hardware_blocked: has_wifi && !hardware_enabled,
        soft_blocked: false,
        busy: false,
    })
}

async fn set_wifi_state(conn: &zbus::Connection, enabled: bool) -> Result<(), String> {
    if !service_owned(conn, NM_DESTINATION)
        .await
        .ok_or_else(|| "không đọc được trạng thái NetworkManager".to_owned())?
    {
        return Err("NetworkManager không chạy".into());
    }
    let nm = zbus::proxy::Builder::<zbus::Proxy<'_>>::new(conn)
        .destination(NM_DESTINATION)
        .path(NM_PATH)
        .interface(NM_INTERFACE)
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await
        .map_err(|error| format!("NetworkManager: {error}"))?;
    nm.set_property("WirelessEnabled", enabled)
        .await
        .map_err(|error| format!("NetworkManager: {error}"))
}

fn adapter_from_objects(
    objects: &zbus::fdo::ManagedObjects,
) -> Option<(zbus::OwnedObjectPath, bool)> {
    for (path, interfaces) in objects {
        for (name, properties) in interfaces {
            if name.as_str() != BLUEZ_ADAPTER_INTERFACE {
                continue;
            }
            let powered = properties
                .get("Powered")
                .and_then(|value| bool::try_from(value).ok())
                .unwrap_or(false);
            return Some((path.clone(), powered));
        }
    }
    None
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
    let objects = managed_objects(conn).await?;
    let Some((_path, powered)) = adapter_from_objects(&objects) else {
        return Some(RadioState::default());
    };
    let rfkill = sysfs.rfkill("bluetooth");
    Some(RadioState {
        available: true,
        enabled: powered,
        hardware_blocked: rfkill.is_some_and(|state| state.hard_blocked),
        soft_blocked: rfkill.is_some_and(|state| state.soft_blocked),
        busy: false,
    })
}

async fn set_bluetooth_state(
    conn: &zbus::Connection,
    sysfs: &Sysfs,
    enabled: bool,
) -> Result<(), String> {
    if !service_owned(conn, BLUEZ_DESTINATION)
        .await
        .ok_or_else(|| "không đọc được trạng thái BlueZ".to_owned())?
    {
        return Err("BlueZ không chạy".into());
    }
    let objects = managed_objects(conn)
        .await
        .ok_or_else(|| "không đọc được adapter Bluetooth".to_owned())?;
    let Some((path, _powered)) = adapter_from_objects(&objects) else {
        return Err("không có adapter Bluetooth".into());
    };
    if enabled
        && let Some(rfkill) = sysfs.rfkill("bluetooth")
    {
        if rfkill.hard_blocked {
            return Err("bị khoá phần cứng (rfkill)".into());
        }
        if rfkill.soft_blocked {
            let mut command = Command::new("rfkill");
            command.args(["unblock", "bluetooth"]);
            let output = command_with_timeout(command, COMMAND_TIMEOUT)?;
            if !output.status.success() {
                return Err(format!("rfkill unblock bluetooth: {}", output.stderr.trim()));
            }
        }
    }
    let adapter = zbus::proxy::Builder::<zbus::Proxy<'_>>::new(conn)
        .destination(BLUEZ_DESTINATION)
        .path(path.as_str())
        .interface(BLUEZ_ADAPTER_INTERFACE)
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await
        .map_err(|error| format!("BlueZ: {error}"))?;
    adapter
        .set_property("Powered", enabled)
        .await
        .map_err(|error| format!("BlueZ: {error}"))
}

async fn refresh_wifi(
    conn: &zbus::Connection,
    cache: &Arc<Mutex<WirelessCache>>,
    notify: &WirelessNotify,
) {
    if let Some(state) = read_wifi_state(conn).await {
        update_cache(cache, notify, RadioKind::Wifi, state);
    }
}

async fn refresh_bluetooth(
    conn: &zbus::Connection,
    cache: &Arc<Mutex<WirelessCache>>,
    notify: &WirelessNotify,
    sysfs: &Sysfs,
) {
    if let Some(state) = read_bluetooth_state(conn, sysfs).await {
        update_cache(cache, notify, RadioKind::Bluetooth, state);
    }
}

fn spawn_wifi_listener(
    cache: Arc<Mutex<WirelessCache>>,
    notify: WirelessNotify,
    stop: StopLatch,
) -> Option<thread::JoinHandle<()>> {
    thread::Builder::new()
        .name("deckpanel-wifi".into())
        .spawn(move || {
            zbus::block_on(async move {
                let conn = match bus_connection() {
                    Ok(conn) => conn,
                    Err(error) => {
                        eprintln!("deckpanel-ui: Wi-Fi: {error}");
                        return;
                    }
                };
                let mut signals: SelectAll<zbus::MessageStream> = SelectAll::new();
                let rules = [
                    name_owner_rule(NM_DESTINATION),
                    zbus::MatchRule::builder()
                        .msg_type(zbus::message::Type::Signal)
                        .sender(NM_DESTINATION)
                        .interface("org.freedesktop.DBus.Properties")
                        .member("PropertiesChanged")
                        .path(NM_PATH)
                        .build(),
                    zbus::MatchRule::builder()
                        .msg_type(zbus::message::Type::Signal)
                        .sender(NM_DESTINATION)
                        .interface(NM_INTERFACE)
                        .member("DeviceAdded")
                        .build(),
                    zbus::MatchRule::builder()
                        .msg_type(zbus::message::Type::Signal)
                        .sender(NM_DESTINATION)
                        .interface(NM_INTERFACE)
                        .member("DeviceRemoved")
                        .build(),
                ];
                for rule in rules {
                    let Ok(rule) = rule else {
                        continue;
                    };
                    if let Ok(stream) =
                        zbus::MessageStream::for_match_rule(rule, &conn, None).await
                    {
                        signals.push(stream);
                    }
                }
                refresh_wifi(&conn, &cache, &notify).await;
                loop {
                    if stop.is_stopped() {
                        break;
                    }
                    let next = signals.next();
                    let stopped = stop.wait();
                    let mut next = std::pin::pin!(next);
                    let mut stopped = std::pin::pin!(stopped);
                    match select(next.as_mut(), stopped.as_mut()).await {
                        Either::Left((Some(_message), _)) => {
                            if stop.is_stopped() {
                                break;
                            }
                            refresh_wifi(&conn, &cache, &notify).await;
                        }
                        Either::Left((None, _)) | Either::Right(_) => break,
                    }
                }
            });
        })
        .ok()
}

fn spawn_bluetooth_listener(
    cache: Arc<Mutex<WirelessCache>>,
    notify: WirelessNotify,
    stop: StopLatch,
    sysfs: Sysfs,
) -> Option<thread::JoinHandle<()>> {
    thread::Builder::new()
        .name("deckpanel-bluetooth".into())
        .spawn(move || {
            zbus::block_on(async move {
                let conn = match bus_connection() {
                    Ok(conn) => conn,
                    Err(error) => {
                        eprintln!("deckpanel-ui: Bluetooth: {error}");
                        return;
                    }
                };
                let mut signals: SelectAll<zbus::MessageStream> = SelectAll::new();
                let rules = [
                    name_owner_rule(BLUEZ_DESTINATION),
                    zbus::MatchRule::builder()
                        .msg_type(zbus::message::Type::Signal)
                        .sender(BLUEZ_DESTINATION)
                        .interface("org.freedesktop.DBus.Properties")
                        .member("PropertiesChanged")
                        .build(),
                    zbus::MatchRule::builder()
                        .msg_type(zbus::message::Type::Signal)
                        .sender(BLUEZ_DESTINATION)
                        .interface("org.freedesktop.DBus.ObjectManager")
                        .member("InterfacesAdded")
                        .build(),
                    zbus::MatchRule::builder()
                        .msg_type(zbus::message::Type::Signal)
                        .sender(BLUEZ_DESTINATION)
                        .interface("org.freedesktop.DBus.ObjectManager")
                        .member("InterfacesRemoved")
                        .build(),
                ];
                for rule in rules {
                    let Ok(rule) = rule else {
                        continue;
                    };
                    if let Ok(stream) =
                        zbus::MessageStream::for_match_rule(rule, &conn, None).await
                    {
                        signals.push(stream);
                    }
                }
                refresh_bluetooth(&conn, &cache, &notify, &sysfs).await;
                loop {
                    if stop.is_stopped() {
                        break;
                    }
                    let next = signals.next();
                    let stopped = stop.wait();
                    let mut next = std::pin::pin!(next);
                    let mut stopped = std::pin::pin!(stopped);
                    match select(next.as_mut(), stopped.as_mut()).await {
                        Either::Left((Some(_message), _)) => {
                            if stop.is_stopped() {
                                break;
                            }
                            refresh_bluetooth(&conn, &cache, &notify, &sysfs).await;
                        }
                        Either::Left((None, _)) | Either::Right(_) => break,
                    }
                }
            });
        })
        .ok()
}

fn spawn_command_worker(
    name: &'static str,
    rx: mpsc::Receiver<RadioRequest>,
    kind: RadioKind,
    cache: Arc<Mutex<WirelessCache>>,
    notify: WirelessNotify,
    sysfs: Sysfs,
) -> Option<thread::JoinHandle<()>> {
    thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            let mut conn: Option<zbus::Connection> = None;
            while let Ok(request) = rx.recv() {
                let RadioRequest::Set { enabled, done } = request else {
                    break;
                };
                if conn.is_none() {
                    match bus_connection() {
                        Ok(connection) => conn = Some(connection),
                        Err(error) => {
                            eprintln!("deckpanel-ui: {name}: {error}");
                            update_cache(&cache, &notify, kind, RadioState::default());
                            done(Err(error));
                            continue;
                        }
                    }
                }
                let connection = conn.as_ref().expect("connection initialized");
                let result = zbus::block_on(async {
                    match kind {
                        RadioKind::Wifi => set_wifi_state(connection, enabled).await,
                        RadioKind::Bluetooth => {
                            set_bluetooth_state(connection, &sysfs, enabled).await
                        }
                    }
                });
                let state = zbus::block_on(async {
                    match kind {
                        RadioKind::Wifi => read_wifi_state(connection).await,
                        RadioKind::Bluetooth => read_bluetooth_state(connection, &sysfs).await,
                    }
                });
                if let Some(state) = state {
                    update_cache(&cache, &notify, kind, state);
                }
                done(result);
            }
        })
        .ok()
}

struct SystemBackend {
    sysfs: Sysfs,
    conn: Option<zbus::Connection>,
    watcher: Option<PactlWatcher>,
    wireless: Option<WirelessRuntime>,
}

impl SystemBackend {
    fn new(sysfs: Sysfs) -> Self {
        Self {
            sysfs,
            conn: None,
            watcher: None,
            wireless: None,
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

    fn fake_wifi(enabled: bool) -> RadioState {
        RadioState {
            available: true,
            enabled,
            ..RadioState::default()
        }
    }

    fn fake_bluetooth(enabled: bool) -> RadioState {
        RadioState {
            available: true,
            enabled,
            ..RadioState::default()
        }
    }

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
                volume_muted: false,
                wifi: fake_wifi(true),
                bluetooth: fake_bluetooth(false),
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
                volume_muted: false,
                wifi: fake_wifi(true),
                bluetooth: fake_bluetooth(false),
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
                volume_muted: false,
                wifi: fake_wifi(true),
                bluetooth: fake_bluetooth(false),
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
                volume_muted: false,
                wifi: fake_wifi(true),
                bluetooth: fake_bluetooth(false),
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

    fn started_worker(
        fake: FakeBackend,
    ) -> (
        Worker,
        mpsc::Receiver<WorkerInput>,
        mpsc::Receiver<QuickEvent>,
    ) {
        let (input_tx, input_rx) = mpsc::channel();
        let (event_tx, event_rx) = mpsc::channel();
        let mut worker = Worker::new(
            Box::new(fake),
            Box::new(move |event| {
                let _ = event_tx.send(event);
            }),
            input_tx,
        );
        worker.start();
        (worker, input_rx, event_rx)
    }

    #[test]
    fn worker_drops_duplicate_radio_commands_while_busy() {
        let fake = FakeBackend::new();
        fake.set_state(FakeState {
            wifi: fake_wifi(false),
            bluetooth: fake_bluetooth(false),
            ..FakeState::default()
        });
        fake.hold_wireless();
        let probe = fake.clone();
        let (mut worker, input_rx, events_rx) = started_worker(fake);
        let _initial = events_rx.recv_timeout(Duration::from_secs(1)).unwrap();

        let t0 = Instant::now();
        worker.handle_command(QuickCommand::SetWifi(true), t0);
        assert_eq!(probe.writes(), vec!["wifi:true"]);
        // Duplicate commands while busy are dropped, including just before 3s.
        worker.handle_command(QuickCommand::SetWifi(false), t0 + Duration::from_millis(100));
        worker.handle_command(
            QuickCommand::SetWifi(true),
            t0 + TRANSITION_TIMEOUT - Duration::from_millis(1),
        );
        assert_eq!(probe.writes(), vec!["wifi:true"]);

        // Bluetooth obeys the same rule independently.
        worker.handle_command(QuickCommand::SetBluetooth(true), t0);
        worker.handle_command(QuickCommand::SetBluetooth(false), t0 + Duration::from_secs(1));
        assert_eq!(probe.writes(), vec!["wifi:true", "bluetooth:true"]);

        // After the 3s cap the transition is no longer busy.
        worker.process_due(t0 + TRANSITION_TIMEOUT);
        // A late completion from the timed-out transition is stale and ignored.
        probe.complete_next_wireless(Ok(()));
        let stale = input_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        worker.handle_input(stale, t0 + TRANSITION_TIMEOUT);
        assert_eq!(probe.writes().len(), 2);

        // Bluetooth state is still the real off value in the fake, so a new
        // transition is accepted once the cap expired.
        worker.handle_command(
            QuickCommand::SetBluetooth(true),
            t0 + TRANSITION_TIMEOUT + Duration::from_millis(1),
        );
        assert_eq!(
            probe.writes(),
            vec!["wifi:true", "bluetooth:true", "bluetooth:true"]
        );
    }

    #[test]
    fn worker_ignores_radio_commands_without_adapter_or_hard_block() {
        let fake = FakeBackend::new();
        fake.set_state(FakeState {
            wifi: RadioState::default(),
            bluetooth: RadioState {
                available: true,
                enabled: false,
                hardware_blocked: true,
                ..RadioState::default()
            },
            ..FakeState::default()
        });
        let probe = fake.clone();
        let (mut worker, _input_rx, events_rx) = started_worker(fake);
        let _initial = events_rx.recv_timeout(Duration::from_secs(1)).unwrap();

        let t0 = Instant::now();
        worker.handle_command(QuickCommand::SetWifi(true), t0);
        worker.handle_command(QuickCommand::SetWifi(false), t0);
        worker.handle_command(QuickCommand::SetBluetooth(true), t0);
        worker.handle_command(QuickCommand::SetBluetooth(false), t0);
        assert!(probe.writes().is_empty());

        let mut notices = Vec::new();
        while let Ok(event) = events_rx.try_recv() {
            if let QuickEvent::Notice(notice) = event {
                notices.push(notice);
            }
        }
        assert!(
            notices.iter().any(|notice| notice.contains("Bluetooth")),
            "hard block must be reported: {notices:?}"
        );
    }

    #[test]
    fn worker_reports_radio_error_and_restores_real_state() {
        let fake = FakeBackend::new();
        fake.set_state(FakeState {
            wifi: fake_wifi(true),
            bluetooth: fake_bluetooth(true),
            ..FakeState::default()
        });
        fake.fail_wifi("NetworkManager từ chối");
        fake.fail_bluetooth("BlueZ từ chối");
        let probe = fake.clone();
        let (mut worker, input_rx, events_rx) = started_worker(fake);
        let _initial = events_rx.recv_timeout(Duration::from_secs(1)).unwrap();

        let t0 = Instant::now();
        worker.handle_command(QuickCommand::SetWifi(false), t0);
        assert_eq!(probe.writes(), vec!["wifi:false"]);
        assert!(probe.state().wifi.enabled);
        let done = input_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        worker.handle_input(done, t0 + Duration::from_millis(10));

        let mut notice = None;
        let mut state = None;
        while let Ok(event) = events_rx.try_recv() {
            match event {
                QuickEvent::Notice(message) => notice = Some(message),
                QuickEvent::State(snapshot) => state = Some(snapshot),
                QuickEvent::ShutdownComplete => {}
            }
        }
        assert!(
            notice
                .as_deref()
                .is_some_and(|message| message.contains("NetworkManager")),
            "expected Wi-Fi error notice, got {notice:?}"
        );
        let state = state.expect("state after error");
        assert!(state.wifi.enabled, "real state must be restored");
        assert!(!state.wifi.busy);

        // Same rule for Bluetooth, including re-reading the real state.
        worker.handle_command(QuickCommand::SetBluetooth(false), t0 + Duration::from_secs(1));
        let done = input_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        worker.handle_input(done, t0 + Duration::from_millis(1010));
        let mut notice = None;
        let mut state = None;
        while let Ok(event) = events_rx.try_recv() {
            match event {
                QuickEvent::Notice(message) => notice = Some(message),
                QuickEvent::State(snapshot) => state = Some(snapshot),
                QuickEvent::ShutdownComplete => {}
            }
        }
        assert!(
            notice
                .as_deref()
                .is_some_and(|message| message.contains("BlueZ")),
            "expected Bluetooth error notice, got {notice:?}"
        );
        let state = state.expect("state after error");
        assert!(state.bluetooth.enabled);
        assert!(!state.bluetooth.busy);
    }

    #[test]
    fn worker_soft_blocked_bluetooth_enable_is_sent_and_reports_change() {
        let fake = FakeBackend::new();
        fake.set_state(FakeState {
            bluetooth: RadioState {
                available: true,
                enabled: false,
                soft_blocked: true,
                ..RadioState::default()
            },
            ..FakeState::default()
        });
        let probe = fake.clone();
        let (mut worker, input_rx, events_rx) = started_worker(fake);
        let _initial = events_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        let t0 = Instant::now();
        worker.handle_command(QuickCommand::SetBluetooth(true), t0);
        assert_eq!(probe.writes(), vec!["bluetooth:true"]);
        let done = input_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        worker.handle_input(done, t0 + Duration::from_millis(10));
        let mut state = None;
        while let Ok(event) = events_rx.try_recv() {
            if let QuickEvent::State(snapshot) = event {
                state = Some(snapshot);
            }
        }
        let state = state.expect("state after enabling");
        assert!(state.bluetooth.enabled);
        assert!(!state.bluetooth.soft_blocked);
        assert!(!state.bluetooth.busy);
    }

    #[test]
    fn worker_updates_radio_state_on_backend_notification() {
        let fake = FakeBackend::new();
        let probe = fake.clone();
        let (mut worker, input_rx, events_rx) = started_worker(fake);
        let _initial = events_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        let mut state = probe.state();
        state.wifi = RadioState {
            available: true,
            enabled: false,
            ..RadioState::default()
        };
        probe.set_state(state);
        probe.notify_wireless();
        let notify = input_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        worker.handle_input(notify, Instant::now());
        let event = events_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        let QuickEvent::State(snapshot) = event else {
            panic!("expected state event, got {event:?}");
        };
        assert!(snapshot.wifi.available);
        assert!(!snapshot.wifi.enabled);
    }
}
