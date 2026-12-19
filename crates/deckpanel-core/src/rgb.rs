//! Analog stick RGB rings of the ROG Ally.
//!
//! The kernel LED (`ally:rgb:joystick_rings`) caps every packed 0xRRGGBB value
//! at 255 and lights nothing on the real machine, so the packets go straight to
//! the controller's hidraw node, the same way HHD does it.

use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    thread,
    time::Duration,
};

use serde::{Deserialize, Serialize};

use crate::Sysfs;

/// `HID_ID` of the ROG Ally controller as it appears in `uevent`.
const RGB_HID_ID: &str = "00000B05:00001ABE";
/// Report descriptor item declaring report ID 0x5A, which takes LED packets.
const RGB_REPORT_ITEM: [u8; 2] = [0x85, 0x5A];
const RGB_PACKET_LEN: usize = 64;
/// Preset colors offered by the UI and `deckpanelctl`.
pub const RGB_PRESET_COLORS: [u32; 6] = [
    0xFF_FF_FF, // Trắng
    0xFF_00_00, // Đỏ
    0x00_FF_00, // Xanh lá
    0x00_00_FF, // Xanh dương
    0x80_00_FF, // Tím
    0xFF_80_00, // Cam
];
pub const RGB_DEFAULT_COLOR: u32 = 0xFF_FF_FF;
pub const RGB_DEFAULT_BRIGHTNESS: u8 = 50;

/// Saved RGB choice. `None` in [`crate::Config`] means the LED has never been
/// touched by DeckPanel and must be left alone on boot/resume.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RgbConfig {
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    #[serde(default = "default_color")]
    pub color: u32,
    #[serde(default = "default_brightness")]
    pub brightness: u8,
}

fn default_enabled() -> bool {
    true
}

fn default_color() -> u32 {
    RGB_DEFAULT_COLOR
}

fn default_brightness() -> u8 {
    RGB_DEFAULT_BRIGHTNESS
}

impl Default for RgbConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            color: RGB_DEFAULT_COLOR,
            brightness: RGB_DEFAULT_BRIGHTNESS,
        }
    }
}

impl RgbConfig {
    pub fn sanitize(&self) -> Self {
        Self {
            enabled: self.enabled,
            color: self.color & 0x00FF_FFFF,
            brightness: self.brightness.clamp(1, 100),
        }
    }
}

/// Packets for one solid color on all zones. The controller has only a few
/// brightness levels, so the percentage scales the color instead.
pub fn rgb_packets(config: &RgbConfig) -> [[u8; RGB_PACKET_LEN]; 5] {
    let config = config.sanitize();
    let (level, color) = if config.enabled {
        (3, config.color)
    } else {
        (0, 0)
    };
    let scale = |shift: u32| {
        (((color >> shift) & 0xFF) * u32::from(config.brightness) + 50) as u16 / 100
    };
    let packet = |bytes: &[u8]| {
        let mut full = [0u8; RGB_PACKET_LEN];
        full[..bytes.len()].copy_from_slice(bytes);
        full
    };
    [
        packet(b"\x5AASUS Tech.Inc."),
        packet(&[0x5A, 0xBA, 0xC5, 0xC4, level]),
        packet(&[
            0x5A,
            0xB3,
            0,
            0,
            scale(16) as u8,
            scale(8) as u8,
            scale(0) as u8,
        ]),
        packet(&[0x5A, 0xB5]),
        packet(&[0x5A, 0xB4]),
    ]
}

/// Parses `RRGGBB`, `#RRGGBB` or `0xRRGGBB`.
pub fn parse_rgb_color(text: &str) -> Option<u32> {
    let trimmed = text.trim();
    let hex = trimmed
        .strip_prefix('#')
        .or_else(|| trimmed.strip_prefix("0x"))
        .or_else(|| trimmed.strip_prefix("0X"))
        .unwrap_or(trimmed);
    if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(hex, 16)
        .ok()
        .map(|color| color & 0x00FF_FFFF)
}

/// Named presets accepted by `deckpanelctl rgb color`.
pub fn parse_rgb_preset(name: &str) -> Option<u32> {
    match name.trim().to_ascii_lowercase().as_str() {
        "white" | "trang" | "trắng" => Some(0xFF_FF_FF),
        "red" | "do" | "đỏ" => Some(0xFF_00_00),
        "green" | "la" | "lá" | "xanh-la" | "xanh lá" => Some(0x00_FF_00),
        "blue" | "duong" | "dương" | "xanh-duong" | "xanh dương" => Some(0x00_00_FF),
        "purple" | "tim" | "tím" => Some(0x80_00_FF),
        "orange" | "cam" => Some(0xFF_80_00),
        _ => parse_rgb_color(name),
    }
}

impl Sysfs {
    /// hidraw node of the LED controller. A fake sysfs root looks for the node
    /// under `<root>/dev`, so tests never reach the real device.
    fn rgb_node(&self) -> Option<PathBuf> {
        let dev = if self.root == Path::new("/sys") {
            PathBuf::from("/dev")
        } else {
            self.root.join("dev")
        };
        fs::read_dir(self.root.join("class/hidraw"))
            .ok()?
            .flatten()
            .find(|entry| {
                let device = entry.path().join("device");
                fs::read_to_string(device.join("uevent"))
                    .is_ok_and(|text| text.contains(RGB_HID_ID))
                    && fs::read(device.join("report_descriptor"))
                        .is_ok_and(|bytes| bytes.windows(2).any(|w| w == RGB_REPORT_ITEM))
            })
            .map(|entry| dev.join(entry.file_name()))
    }

    pub fn rgb_supported(&self) -> bool {
        self.rgb_node().is_some()
    }

    /// Applies one solid color to every zone, or turns the rings off.
    pub fn set_rgb(&self, config: &RgbConfig) -> io::Result<()> {
        let node = self
            .rgb_node()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "RGB hidraw not found"))?;
        let mut device = fs::OpenOptions::new().write(true).open(node)?;
        for packet in rgb_packets(config) {
            // One write call is one HID report.
            device.write_all(&packet)?;
            thread::sleep(Duration::from_millis(20));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(tag: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "deckpanel-rgb-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&path).unwrap();
        path
    }

    fn fake_hidraw(root: &Path, name: &str, descriptor: &[u8]) {
        let device = root.join("class/hidraw").join(name).join("device");
        fs::create_dir_all(&device).unwrap();
        fs::write(device.join("uevent"), "HID_ID=0003:00000B05:00001ABE\n").unwrap();
        fs::write(device.join("report_descriptor"), descriptor).unwrap();
        fs::create_dir_all(root.join("dev")).unwrap();
        fs::write(root.join("dev").join(name), "").unwrap();
    }

    #[test]
    fn writes_packets_only_to_the_interface_with_the_led_report() {
        let root = temp("node");
        fake_hidraw(&root, "hidraw0", &[0x85, 0x01]);
        fake_hidraw(&root, "hidraw2", &[0x06, 0x85, 0x5A, 0xC0]);
        let sysfs = Sysfs::new(&root);
        assert!(sysfs.rgb_supported());
        sysfs
            .set_rgb(&RgbConfig {
                enabled: true,
                color: 0xFF_80_00,
                brightness: 50,
            })
            .unwrap();
        let sent = fs::read(root.join("dev/hidraw2")).unwrap();
        assert_eq!(sent.len(), 5 * RGB_PACKET_LEN);
        assert_eq!(&sent[..15], b"\x5AASUS Tech.Inc.");
        assert_eq!(&sent[64..69], &[0x5A, 0xBA, 0xC5, 0xC4, 3]);
        assert_eq!(&sent[128..135], &[0x5A, 0xB3, 0, 0, 128, 64, 0]);
        assert_eq!(&sent[192..194], &[0x5A, 0xB5]);
        assert_eq!(&sent[256..258], &[0x5A, 0xB4]);
        assert!(fs::read(root.join("dev/hidraw0")).unwrap().is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn off_sends_black_and_missing_controller_is_an_error() {
        let off = rgb_packets(&RgbConfig {
            enabled: false,
            color: 0xFF_FF_FF,
            brightness: 100,
        });
        assert_eq!(off[1][4], 0);
        assert_eq!(&off[2][4..7], &[0, 0, 0]);
        let root = temp("missing");
        let sysfs = Sysfs::new(&root);
        assert!(!sysfs.rgb_supported());
        assert_eq!(
            sysfs.set_rgb(&RgbConfig::default()).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn color_parsing() {
        assert_eq!(parse_rgb_color("#ff8000"), Some(0xFF_80_00));
        assert_eq!(parse_rgb_color("0x00FF00"), Some(0x00_FF_00));
        assert_eq!(parse_rgb_color("123456"), Some(0x12_34_56));
        assert_eq!(parse_rgb_color("xyz"), None);
        assert_eq!(parse_rgb_color("12345"), None);
        assert_eq!(parse_rgb_preset("red"), Some(0xFF_00_00));
        assert_eq!(parse_rgb_preset("Tím"), Some(0x80_00_FF));
        assert_eq!(parse_rgb_preset("#010203"), Some(0x01_02_03));
    }
}
