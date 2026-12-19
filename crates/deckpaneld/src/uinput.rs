//! Minimal Linux `/dev/uinput` virtual keyboard for tapping whitelisted keys
//! (such as `F10` to toggle Steam's in-game FPS overlay on KDE Wayland).

use std::{
    fs::{File, OpenOptions},
    io::{self, Write},
    os::fd::AsRawFd,
    sync::Mutex,
    thread,
    time::Duration,
};

use crate::traits::KeySender;

const UINPUT_PATH: &str = "/dev/uinput";

const UI_SET_EVBIT: libc::c_ulong = 0x4004_5564;
const UI_SET_KEYBIT: libc::c_ulong = 0x4004_5565;
const UI_DEV_SETUP: libc::c_ulong = 0x405c_5503;
const UI_DEV_CREATE: libc::c_ulong = 0x5501;
const UI_DEV_DESTROY: libc::c_ulong = 0x5502;

const EV_SYN: u16 = 0;
const EV_KEY: u16 = 1;
const SYN_REPORT: u16 = 0;

const KEY_ESC: u16 = 1;
pub const KEY_F10: u16 = 68;
const KEY_F12: u16 = 88;

const BUS_VIRTUAL: u16 = 0x06;
const UINPUT_MAX_NAME_SIZE: usize = 80;
const DEVICE_NAME: &[u8] = b"DeckPanel Virtual Keyboard";

/// Delay after lazy creation so udev/libinput finishes registering the keyboard.
const LAZY_SETTLE: Duration = Duration::from_millis(150);
/// Hold duration so 60 Hz game/overlay loops reliably see the press.
const TAP_HOLD: Duration = Duration::from_millis(40);

/// Whitelist of key names `SendKey` accepts.
pub fn parse_allowed_key(name: &str) -> Option<u16> {
    match name.trim().to_ascii_lowercase().as_str() {
        "f10" => Some(KEY_F10),
        _ => None,
    }
}

#[repr(C)]
struct InputId {
    bustype: u16,
    vendor: u16,
    product: u16,
    version: u16,
}

#[repr(C)]
struct UinputSetup {
    id: InputId,
    name: [u8; UINPUT_MAX_NAME_SIZE],
    ff_effects_max: u32,
}

#[repr(C)]
struct InputEvent {
    time: libc::timeval,
    type_: u16,
    code: u16,
    value: i32,
}

struct UinputKeyboard {
    file: File,
}

impl UinputKeyboard {
    fn open() -> io::Result<Self> {
        let file = OpenOptions::new().write(true).open(UINPUT_PATH)?;
        let fd = file.as_raw_fd();

        ioctl_int(fd, UI_SET_EVBIT, libc::c_int::from(EV_KEY))?;
        // Register standard keyboard range (KEY_ESC..=KEY_F12) so systemd-udevd
        // tags this device with ID_INPUT_KEYBOARD=1 and libinput/KWin accepts it.
        for code in KEY_ESC..=KEY_F12 {
            ioctl_int(fd, UI_SET_KEYBIT, libc::c_int::from(code))?;
        }

        let mut name = [0u8; UINPUT_MAX_NAME_SIZE];
        name[..DEVICE_NAME.len()].copy_from_slice(DEVICE_NAME);
        let setup = UinputSetup {
            id: InputId {
                bustype: BUS_VIRTUAL,
                vendor: 0x1234,
                product: 0x5679,
                version: 1,
            },
            name,
            ff_effects_max: 0,
        };
        ioctl_ptr(fd, UI_DEV_SETUP, &setup)?;
        ioctl_none(fd, UI_DEV_CREATE)?;

        Ok(Self { file })
    }

    fn emit(&mut self, type_: u16, code: u16, value: i32) -> io::Result<()> {
        let event = InputEvent {
            time: libc::timeval {
                tv_sec: 0,
                tv_usec: 0,
            },
            type_,
            code,
            value,
        };
        let bytes = unsafe {
            std::slice::from_raw_parts(
                (&event as *const InputEvent).cast::<u8>(),
                std::mem::size_of::<InputEvent>(),
            )
        };
        self.file.write_all(bytes)
    }

    fn tap(&mut self, key_code: u16) -> io::Result<()> {
        self.emit(EV_KEY, key_code, 1)?;
        self.emit(EV_SYN, SYN_REPORT, 0)?;
        thread::sleep(TAP_HOLD);
        self.emit(EV_KEY, key_code, 0)?;
        self.emit(EV_SYN, SYN_REPORT, 0)?;
        Ok(())
    }
}

impl Drop for UinputKeyboard {
    fn drop(&mut self) {
        let _ = ioctl_none(self.file.as_raw_fd(), UI_DEV_DESTROY);
    }
}

fn ioctl_int(fd: libc::c_int, request: libc::c_ulong, value: libc::c_int) -> io::Result<()> {
    let rc = unsafe { libc::ioctl(fd, request, value) };
    if rc < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn ioctl_ptr<T>(fd: libc::c_int, request: libc::c_ulong, value: &T) -> io::Result<()> {
    let rc = unsafe { libc::ioctl(fd, request, value as *const T) };
    if rc < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn ioctl_none(fd: libc::c_int, request: libc::c_ulong) -> io::Result<()> {
    let rc = unsafe { libc::ioctl(fd, request) };
    if rc < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// Persistent virtual keyboard kept open for the daemon lifetime so key taps
/// have no udev/libinput enumeration lag.
pub struct UinputKeySender {
    device: Mutex<Option<UinputKeyboard>>,
}

impl UinputKeySender {
    pub fn new() -> Self {
        let device = match UinputKeyboard::open() {
            Ok(device) => Some(device),
            Err(err) => {
                eprintln!("deckpaneld: /dev/uinput unavailable at startup: {err}");
                None
            }
        };
        Self {
            device: Mutex::new(device),
        }
    }
}

impl KeySender for UinputKeySender {
    fn tap_key(&self, key_code: u16) -> io::Result<()> {
        let mut guard = self
            .device
            .lock()
            .map_err(|_| io::Error::other("uinput lock poisoned"))?;
        if guard.is_none() {
            let device = UinputKeyboard::open()?;
            *guard = Some(device);
            thread::sleep(LAZY_SETTLE);
        }
        let result = guard
            .as_mut()
            .expect("device initialized above")
            .tap(key_code);
        if result.is_err() {
            // Reopen next time if the fd went bad.
            *guard = None;
        }
        result
    }
}

/// No-op sender for `--session-bus` / fake sysfs runs.
pub struct FakeKeySender;

impl KeySender for FakeKeySender {
    fn tap_key(&self, _key_code: u16) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uinput_structs_match_linux_abi() {
        assert_eq!(std::mem::size_of::<UinputSetup>(), 92);
        assert_eq!(std::mem::size_of::<InputEvent>(), 24);
    }

    #[test]
    fn only_f10_is_allowed() {
        assert_eq!(parse_allowed_key("f10"), Some(KEY_F10));
        assert_eq!(parse_allowed_key("F10"), Some(KEY_F10));
        assert_eq!(parse_allowed_key(" f10 "), Some(KEY_F10));
        assert_eq!(parse_allowed_key("f11"), None);
        assert_eq!(parse_allowed_key("enter"), None);
        assert_eq!(parse_allowed_key(""), None);
    }
}
