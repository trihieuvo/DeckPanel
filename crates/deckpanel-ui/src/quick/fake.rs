use std::sync::{Arc, Mutex};

#[cfg(test)]
use std::sync::atomic::{AtomicBool, Ordering};

use super::{NotifySlot, QuickBackend, RadioKind, RadioState, VolumeSnapshot};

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
pub(super) struct PendingRadio {
    pub kind: RadioKind,
    pub enabled: bool,
    pub done: Box<dyn FnOnce(Result<(), String>) + Send>,
}

/// In-memory backend for `--session-bus`, alternate `--sysfs-root` and tests.
#[derive(Clone, Default)]
pub struct FakeBackend {
    state: Arc<Mutex<FakeState>>,
    writes: Arc<Mutex<Vec<String>>>,
    wireless_notify: NotifySlot,
    fail_brightness: Arc<Mutex<Option<String>>>,
    fail_volume: Arc<Mutex<Option<String>>>,
    fail_mute: Arc<Mutex<Option<String>>>,
    fail_wifi: Arc<Mutex<Option<String>>>,
    fail_bluetooth: Arc<Mutex<Option<String>>>,
    #[cfg(test)]
    defer_wireless: Arc<AtomicBool>,
    #[cfg(test)]
    pub(super) pending_wireless: Arc<Mutex<Vec<PendingRadio>>>,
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
    pub fn fail_brightness(&self, error: &str) {
        *self.fail_brightness.lock().expect("fake fail poisoned") = Some(error.to_owned());
    }

    #[cfg(test)]
    pub fn fail_volume(&self, error: &str) {
        *self.fail_volume.lock().expect("fake fail poisoned") = Some(error.to_owned());
    }

    #[cfg(test)]
    pub fn fail_mute(&self, error: &str) {
        *self.fail_mute.lock().expect("fake fail poisoned") = Some(error.to_owned());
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
            let mut queue = self.pending_wireless.lock().expect("fake pending poisoned");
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

    fn failure(slot: &Mutex<Option<String>>) -> Result<(), String> {
        match slot.lock().expect("fake fail poisoned").clone() {
            Some(error) => Err(error),
            None => Ok(()),
        }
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
                .push(PendingRadio {
                    kind,
                    enabled,
                    done,
                });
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
        Self::failure(&self.fail_brightness)?;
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
        Self::failure(&self.fail_volume)?;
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
        Self::failure(&self.fail_mute)?;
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
        *self.wireless_notify.lock().expect("fake notify poisoned") = Some(notify);
    }
}
