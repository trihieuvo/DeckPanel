use std::{
    sync::mpsc,
    time::{Duration, Instant},
};

use crate::i18n::Lang;

use super::{
    ADJUST_SUPPRESS, COMMAND_TIMEOUT, QuickBackend, QuickCommand, QuickEvent, QuickSnapshot,
    ROTATION_CONFIRM_TIMEOUT, RadioKind, RadioState, TRANSITION_TIMEOUT, VOLUME_DEBOUNCE,
    Rotation, VrrPolicy, WRITE_INTERVAL, WorkerInput,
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

#[derive(Debug, Clone, Copy)]
pub(super) struct PendingRotation {
    original: Rotation,
    current: Rotation,
    deadline: Instant,
}

pub(super) struct Worker {
    backend: Box<dyn QuickBackend>,
    lang: Lang,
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
    pub(super) rotation_pending: Option<PendingRotation>,
}

impl Worker {
    pub(super) fn new(
        mut backend: Box<dyn QuickBackend>,
        lang: Lang,
        emit: Box<dyn FnMut(QuickEvent) + Send>,
        tx: mpsc::Sender<WorkerInput>,
    ) -> Self {
        let brightness = backend.brightness();
        let volume = backend.volume();
        let audio_outputs = backend.audio_outputs();
        let mic_muted = backend.mic_muted();
        let display = backend.display();
        let mangohud = backend.mangohud();
        let wifi = backend.wifi();
        let bluetooth = backend.bluetooth();
        let snapshot = QuickSnapshot {
            brightness,
            volume: volume.map(|volume| volume.percent),
            volume_muted: volume.is_some_and(|volume| volume.muted),
            audio_outputs,
            mic_muted,
            display,
            mangohud,
            wifi,
            bluetooth,
        };
        Self {
            backend,
            lang,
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
            rotation_pending: None,
        }
    }

    pub(super) fn start(&mut self) {
        if let Some(snapshot) = self.snapshot.clone() {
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
        let changed = force || self.snapshot.as_ref() != Some(&next);
        self.snapshot = Some(next.clone());
        if changed {
            self.emit(QuickEvent::State(next));
        }
    }

    fn update_snapshot(&mut self, update: impl FnOnce(&mut QuickSnapshot)) {
        let mut next = self.snapshot.clone().unwrap_or_default();
        update(&mut next);
        self.set_snapshot(next, false);
    }

    fn bytes_available(&self, brightness: bool) -> bool {
        match &self.snapshot {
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
        let mut next = self.snapshot.clone().unwrap_or_default();
        next.brightness = brightness;
        self.set_snapshot(next, force);
    }

    fn apply_volume(next: &mut QuickSnapshot, volume: Option<super::VolumeSnapshot>) {
        next.volume = volume.map(|volume| volume.percent);
        next.volume_muted = volume.is_some_and(|volume| volume.muted);
    }

    fn refresh_volume(&mut self, force: bool) {
        let volume = self.backend.volume();
        let mut next = self.snapshot.clone().unwrap_or_default();
        Self::apply_volume(&mut next, volume);
        self.set_snapshot(next, force);
    }

    fn refresh_audio_meta(&mut self, force: bool) {
        let audio_outputs = self.backend.audio_outputs();
        let mic_muted = self.backend.mic_muted();
        let mut next = self.snapshot.clone().unwrap_or_default();
        next.audio_outputs = audio_outputs;
        next.mic_muted = mic_muted;
        self.set_snapshot(next, force);
    }

    fn refresh_display(&mut self, force: bool) {
        let mut display = self.backend.display();
        display.rotation_pending = self.rotation_pending.is_some();
        let mut next = self.snapshot.clone().unwrap_or_default();
        next.display = display;
        self.set_snapshot(next, force);
    }

    fn set_refresh_rate(&mut self, hz: u32) {
        match self.backend.set_refresh_rate(hz) {
            Ok(()) => self.refresh_display(false),
            Err(error) => {
                self.emit(QuickEvent::Notice(self.lang.notice_refresh_rate(&error)));
                self.refresh_display(true);
            }
        }
    }

    fn set_vrr(&mut self, policy: VrrPolicy) {
        match self.backend.set_vrr(policy) {
            Ok(()) => self.refresh_display(false),
            Err(error) => {
                self.emit(QuickEvent::Notice(format!("VRR: {error}")));
                self.refresh_display(true);
            }
        }
    }

    fn set_rotation(&mut self, rotation: Rotation, now: Instant) {
        let Some(display) = self.snapshot.as_ref().map(|snapshot| &snapshot.display) else {
            return;
        };
        if !display.available || display.rotation.is_none() {
            return;
        }
        let current = display.rotation.unwrap_or(Rotation::Normal);
        let original = self
            .rotation_pending
            .map_or(current, |pending| pending.original);
        if self.rotation_pending.is_none() && current == rotation {
            return;
        }
        match self.backend.set_rotation(rotation) {
            Ok(()) => {
                self.rotation_pending = if rotation == original {
                    None
                } else {
                    Some(PendingRotation {
                        original,
                        current: rotation,
                        deadline: now + ROTATION_CONFIRM_TIMEOUT,
                    })
                };
                self.refresh_display(false);
            }
            Err(error) => {
                self.emit(QuickEvent::Notice(self.lang.notice_rotation(&error)));
                self.refresh_display(true);
            }
        }
    }

    fn confirm_rotation(&mut self) {
        if self.rotation_pending.take().is_some() {
            self.refresh_display(false);
        }
    }

    fn revert_rotation(&mut self, now: Instant) {
        let Some(pending) = self.rotation_pending.take() else {
            return;
        };
        if pending.current != pending.original {
            match self.backend.set_rotation(pending.original) {
                Ok(()) => self.emit(QuickEvent::Notice(
                    self.lang.strings().notice_rotation_reverted.into(),
                )),
                Err(error) => self.emit(QuickEvent::Notice(
                    self.lang.notice_rotation_revert_failed(&error),
                )),
            }
        }
        self.refresh_display(true);
        let _ = now;
    }

    fn refresh_mangohud(&mut self, force: bool) {
        let mangohud = self.backend.mangohud();
        let mut next = self.snapshot.clone().unwrap_or_default();
        next.mangohud = mangohud;
        self.set_snapshot(next, force);
    }

    fn set_mangohud_visible(&mut self, visible: bool) {
        if !self
            .snapshot
            .as_ref()
            .is_some_and(|snapshot| snapshot.mangohud.available)
        {
            return;
        }
        match self.backend.set_mangohud_visible(visible) {
            Ok(()) => {
                self.update_snapshot(|snapshot| snapshot.mangohud.visible = visible);
            }
            Err(error) => {
                self.emit(QuickEvent::Notice(format!("MangoHud: {error}")));
                self.refresh_mangohud(true);
            }
        }
    }

    fn refresh_audio(&mut self, force: bool) {
        let volume = self.backend.volume();
        let audio_outputs = self.backend.audio_outputs();
        let mic_muted = self.backend.mic_muted();
        let mut next = self.snapshot.clone().unwrap_or_default();
        Self::apply_volume(&mut next, volume);
        next.audio_outputs = audio_outputs;
        next.mic_muted = mic_muted;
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
            QuickCommand::SetAudioOutput(id) => self.set_audio_output(id),
            QuickCommand::SetMicMute(muted) => self.set_mic_mute(muted),
            QuickCommand::SetRefreshRate(hz) => self.set_refresh_rate(hz),
            QuickCommand::SetVrr(policy) => self.set_vrr(policy),
            QuickCommand::SetRotation(rotation) => self.set_rotation(rotation, now),
            QuickCommand::ConfirmRotation => self.confirm_rotation(),
            QuickCommand::SetMangoHudVisible(visible) => self.set_mangohud_visible(visible),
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

    fn set_audio_output(&mut self, id: u32) {
        let valid = self
            .snapshot
            .as_ref()
            .is_some_and(|snapshot| snapshot.audio_outputs.iter().any(|output| output.id == id));
        if !valid {
            return;
        }
        match self.backend.set_audio_output(id) {
            Ok(()) => {
                let audio_outputs = self.backend.audio_outputs();
                self.update_snapshot(|snapshot| snapshot.audio_outputs = audio_outputs);
            }
            Err(error) => {
                self.emit(QuickEvent::Notice(self.lang.notice_audio_output(&error)));
                self.refresh_audio_meta(true);
            }
        }
    }

    fn set_mic_mute(&mut self, muted: bool) {
        if self
            .snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.mic_muted)
            .is_none()
        {
            return;
        }
        match self.backend.set_mic_mute(muted) {
            Ok(()) => {
                let mic_muted = self.backend.mic_muted();
                self.update_snapshot(|snapshot| snapshot.mic_muted = mic_muted);
            }
            Err(error) => {
                self.emit(QuickEvent::Notice(format!("Micro: {error}")));
                self.refresh_audio_meta(true);
            }
        }
    }

    fn radio_state(&self, kind: RadioKind) -> super::RadioState {
        let snapshot = self.snapshot.as_ref();
        match kind {
            RadioKind::Wifi => snapshot.map_or(RadioState::default(), |snapshot| snapshot.wifi),
            RadioKind::Bluetooth => {
                snapshot.map_or(RadioState::default(), |snapshot| snapshot.bluetooth)
            }
        }
    }

    fn request_radio(&mut self, kind: RadioKind, enabled: bool, now: Instant) {
        let state = self.radio_state(kind);
        if !state.available {
            return;
        }
        if state.hardware_blocked {
            if enabled {
                self.emit(QuickEvent::Notice(
                    self.lang.notice_hardware_blocked(kind.label()),
                ));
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
        if self
            .rotation_pending
            .is_some_and(|pending| now >= pending.deadline)
        {
            self.revert_rotation(now);
        }
        if let Some(percent) = self.brightness_write.take_due(now, WRITE_INTERVAL) {
            match self.backend.set_brightness(percent) {
                Ok(()) => self.update_snapshot(|snapshot| snapshot.brightness = Some(percent)),
                Err(error) => {
                    self.emit(QuickEvent::Notice(
                        self.lang.notice_brightness_write(&error),
                    ));
                    self.refresh_brightness(true);
                }
            }
        }
        if let Some(percent) = self.volume_write.take_due(now, WRITE_INTERVAL) {
            match self.backend.set_volume(percent) {
                Ok(()) => self.update_snapshot(|snapshot| snapshot.volume = Some(percent)),
                Err(error) => {
                    self.emit(QuickEvent::Notice(
                        self.lang.notice_volume_write(&error),
                    ));
                    self.refresh_volume(true);
                }
            }
        }
        if let Some(muted) = self.mute_write.take_due(now, WRITE_INTERVAL) {
            match self.backend.set_mute(muted) {
                Ok(()) => self.update_snapshot(|snapshot| snapshot.volume_muted = muted),
                Err(error) => {
                    self.emit(QuickEvent::Notice(
                        self.lang.notice_mute_write(&error),
                    ));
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
                // Defer the whole audio read (wpctl get-volume/status/get-volume
                // for the mic) until after the user's adjustment window.
                self.volume_read_due = Some(until);
            } else {
                self.volume_read_due = None;
                self.suppress_volume_until = None;
                self.refresh_audio(false);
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
            self.rotation_pending.map(|pending| pending.deadline),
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
            self.emit(QuickEvent::Notice(
                self.lang.notice_brightness_write(&error),
            ));
        }
        if let Some(percent) = self.volume_write.take_now()
            && Instant::now() < deadline
            && let Err(error) = self.backend.set_volume(percent)
        {
            self.emit(QuickEvent::Notice(
                self.lang.notice_volume_write(&error),
            ));
        }
        if let Some(muted) = self.mute_write.take_now()
            && Instant::now() < deadline
            && let Err(error) = self.backend.set_mute(muted)
        {
            self.emit(QuickEvent::Notice(
                self.lang.notice_mute_write(&error),
            ));
        }
    }

    pub(super) fn shutdown(&mut self) {
        self.flush_writes(Instant::now() + COMMAND_TIMEOUT);
        // Closing the panel without confirming represents a rejection: return
        // the old orientation immediately so a closed panel can never leave
        // the built-in display rotated.
        if let Some(pending) = self.rotation_pending.take()
            && pending.current != pending.original
        {
            let _ = self.backend.set_rotation(pending.original);
        }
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
