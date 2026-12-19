use std::{
    sync::mpsc,
    time::{Duration, Instant},
};

use super::{
    ADJUST_SUPPRESS, COMMAND_TIMEOUT, QuickBackend, QuickCommand, QuickEvent, QuickSnapshot,
    RadioKind, TRANSITION_TIMEOUT, VOLUME_DEBOUNCE, WRITE_INTERVAL, WorkerInput,
};

/// Folds rapid edits down to the latest value and spaces writes by [`WRITE_INTERVAL`].
pub(super) struct LatestWrite<T> {
    pending: Option<T>,
    last_write: Option<Instant>,
}

impl<T: Copy> LatestWrite<T> {
    pub(super) fn new() -> Self {
        Self {
            pending: None,
            last_write: None,
        }
    }

    pub(super) fn submit(&mut self, value: T) {
        self.pending = Some(value);
    }

    pub(super) fn next_due(&self, now: Instant, interval: Duration) -> Option<Instant> {
        self.pending?;
        match self.last_write {
            Some(last) if now < last + interval => Some(last + interval),
            _ => Some(now),
        }
    }

    pub(super) fn take_due(&mut self, now: Instant, interval: Duration) -> Option<T> {
        let due = self.next_due(now, interval)?;
        if now < due {
            return None;
        }
        self.last_write = Some(now);
        self.pending.take()
    }

    /// Takes the final value immediately (used on close).
    pub(super) fn take_now(&mut self) -> Option<T> {
        self.last_write = None;
        self.pending.take()
    }
}

pub(super) struct Worker {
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
    pub(super) fn new(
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

    pub(super) fn start(&mut self) {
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

    fn set_snapshot(&mut self, next: QuickSnapshot, force: bool) {
        let before = self.snapshot.unwrap_or_default();
        self.snapshot = Some(next);
        if force || next != before {
            self.emit(QuickEvent::State(next));
        }
    }

    fn update_snapshot(&mut self, update: impl FnOnce(&mut QuickSnapshot)) {
        let mut next = self.snapshot.unwrap_or_default();
        update(&mut next);
        self.set_snapshot(next, false);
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

    fn refresh_brightness(&mut self, force: bool) {
        let brightness = self.backend.brightness();
        let mut next = self.snapshot.unwrap_or_default();
        next.brightness = brightness;
        self.set_snapshot(next, force);
    }

    fn refresh_volume(&mut self, force: bool) {
        let volume = self.backend.volume();
        let mut next = self.snapshot.unwrap_or_default();
        next.volume = volume.map(|volume| volume.percent);
        next.volume_muted = volume.is_some_and(|volume| volume.muted);
        self.set_snapshot(next, force);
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

    pub(super) fn handle_command(&mut self, command: QuickCommand, now: Instant) {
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
            QuickCommand::SetWifi(enabled) => self.request_radio(RadioKind::Wifi, enabled, now),
            QuickCommand::SetBluetooth(enabled) => {
                self.request_radio(RadioKind::Bluetooth, enabled, now)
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

    fn radio_state(&self, kind: RadioKind) -> super::RadioState {
        let snapshot = self.snapshot.unwrap_or_default();
        match kind {
            RadioKind::Wifi => snapshot.wifi,
            RadioKind::Bluetooth => snapshot.bluetooth,
        }
    }

    fn request_radio(&mut self, kind: RadioKind, enabled: bool, now: Instant) {
        let state = self.radio_state(kind);
        if !state.available {
            return;
        }
        if state.hardware_blocked {
            if enabled {
                self.emit(QuickEvent::Notice(format!(
                    "{} đang bị khoá phần cứng",
                    kind.label()
                )));
            }
            return;
        }
        let busy = match kind {
            RadioKind::Wifi => self.wifi_busy_until,
            RadioKind::Bluetooth => self.bluetooth_busy_until,
        };
        if Self::busy_at(busy, now) || state.enabled == enabled {
            return;
        }
        let token = match kind {
            RadioKind::Wifi => {
                self.wifi_token = self.wifi_token.wrapping_add(1);
                self.wifi_busy_until = Some(now + TRANSITION_TIMEOUT);
                self.wifi_token
            }
            RadioKind::Bluetooth => {
                self.bluetooth_token = self.bluetooth_token.wrapping_add(1);
                self.bluetooth_busy_until = Some(now + TRANSITION_TIMEOUT);
                self.bluetooth_token
            }
        };
        self.update_snapshot(|snapshot| match kind {
            RadioKind::Wifi => snapshot.wifi.busy = true,
            RadioKind::Bluetooth => snapshot.bluetooth.busy = true,
        });
        let tx = self.tx.clone();
        let done = Box::new(move |result| {
            let _ = tx.send(WorkerInput::WirelessDone(kind, token, result));
        });
        match kind {
            RadioKind::Wifi => self.backend.set_wifi(enabled, done),
            RadioKind::Bluetooth => self.backend.set_bluetooth(enabled, done),
        }
    }

    fn handle_wireless_done(
        &mut self,
        kind: RadioKind,
        token: u64,
        result: Result<(), String>,
        now: Instant,
    ) {
        let current = match kind {
            RadioKind::Wifi => &mut self.wifi_token,
            RadioKind::Bluetooth => &mut self.bluetooth_token,
        };
        if token != *current {
            if let Err(error) = result {
                self.emit(QuickEvent::Notice(format!("{}: {error}", kind.label())));
            }
            return;
        }
        match kind {
            RadioKind::Wifi => self.wifi_busy_until = None,
            RadioKind::Bluetooth => self.bluetooth_busy_until = None,
        }
        if let Err(error) = result {
            self.emit(QuickEvent::Notice(format!("{}: {error}", kind.label())));
        }
        // Always show the backend's real state, even after an error.
        self.refresh_wireless(now);
    }

    fn schedule_volume_read(&mut self, now: Instant) {
        let due = now + VOLUME_DEBOUNCE;
        self.volume_read_due = Some(
            self.volume_read_due
                .map_or(due, |existing| existing.min(due)),
        );
    }

    pub(super) fn process_due(&mut self, now: Instant) {
        if let Some(percent) = self.brightness_write.take_due(now, WRITE_INTERVAL) {
            match self.backend.set_brightness(percent) {
                Ok(()) => self.update_snapshot(|snapshot| snapshot.brightness = Some(percent)),
                Err(error) => {
                    self.emit(QuickEvent::Notice(format!(
                        "Độ sáng: không ghi được ({error})"
                    )));
                    self.refresh_brightness(true);
                }
            }
        }
        if let Some(percent) = self.volume_write.take_due(now, WRITE_INTERVAL) {
            match self.backend.set_volume(percent) {
                Ok(()) => self.update_snapshot(|snapshot| snapshot.volume = Some(percent)),
                Err(error) => {
                    self.emit(QuickEvent::Notice(format!(
                        "Âm lượng: không ghi được ({error})"
                    )));
                    self.refresh_volume(true);
                }
            }
        }
        if let Some(muted) = self.mute_write.take_due(now, WRITE_INTERVAL) {
            match self.backend.set_mute(muted) {
                Ok(()) => self.update_snapshot(|snapshot| snapshot.volume_muted = muted),
                Err(error) => {
                    self.emit(QuickEvent::Notice(format!(
                        "Tắt tiếng: không ghi được ({error})"
                    )));
                    self.refresh_volume(true);
                }
            }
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
                self.refresh_brightness(false);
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
                self.refresh_volume(false);
            }
        }
    }

    fn next_deadline(&self, now: Instant) -> Option<Duration> {
        [
            self.brightness_write.next_due(now, WRITE_INTERVAL),
            self.volume_write.next_due(now, WRITE_INTERVAL),
            self.mute_write.next_due(now, WRITE_INTERVAL),
            self.brightness_read_due,
            self.volume_read_due,
            self.wifi_busy_until,
            self.bluetooth_busy_until,
        ]
        .into_iter()
        .flatten()
        .min()
        .map(|deadline| deadline.saturating_duration_since(now))
    }

    fn flush_writes(&mut self, deadline: Instant) {
        if let Some(percent) = self.brightness_write.take_now()
            && Instant::now() < deadline
            && let Err(error) = self.backend.set_brightness(percent)
        {
            self.emit(QuickEvent::Notice(format!(
                "Độ sáng: không ghi được ({error})"
            )));
        }
        if let Some(percent) = self.volume_write.take_now()
            && Instant::now() < deadline
            && let Err(error) = self.backend.set_volume(percent)
        {
            self.emit(QuickEvent::Notice(format!(
                "Âm lượng: không ghi được ({error})"
            )));
        }
        if let Some(muted) = self.mute_write.take_now()
            && Instant::now() < deadline
            && let Err(error) = self.backend.set_mute(muted)
        {
            self.emit(QuickEvent::Notice(format!(
                "Tắt tiếng: không ghi được ({error})"
            )));
        }
    }

    fn shutdown(&mut self) {
        self.flush_writes(Instant::now() + COMMAND_TIMEOUT);
        self.backend.shutdown();
        self.emit(QuickEvent::ShutdownComplete);
    }

    pub(super) fn handle_input(&mut self, input: WorkerInput, now: Instant) -> bool {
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
            WorkerInput::Flush(ack) => {
                self.flush_writes(Instant::now() + COMMAND_TIMEOUT);
                let _ = ack.send(());
                true
            }
        }
    }

    pub(super) fn run(mut self, rx: mpsc::Receiver<WorkerInput>) {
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
