//! Analog RGB joystick-ring LED (`class/leds/ally:rgb:joystick_rings`).
//!
//! The ASUS driver exposes four zones (`multi_index` contains one `rgb` token
//! per zone). Each zone in `multi_intensity` is a decimal 0xRRGGBB value and
//! `brightness` is 0..=255.

use std::{fs, io, path::PathBuf};

use serde::{Deserialize, Serialize};

use crate::Sysfs;

pub const RGB_LED_DIR: &str = "class/leds/ally:rgb:joystick_rings";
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

/// Live RGB state read from sysfs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RgbReading {
    pub brightness: u8,
    pub zones: Vec<u32>,
}

impl RgbReading {
    /// The LED is on only if brightness is non-zero and at least one zone has
    /// a non-black color.
    pub fn enabled(&self) -> bool {
        self.brightness > 0 && self.zones.iter().any(|color| *color & 0x00FF_FFFF != 0)
    }

    pub fn color(&self) -> u32 {
        self.zones
            .iter()
            .map(|color| *color & 0x00FF_FFFF)
            .find(|color| *color != 0)
            .unwrap_or(RGB_DEFAULT_COLOR)
    }

    /// Brightness as 0..=100 %.
    pub fn percent(&self) -> u8 {
        ((u32::from(self.brightness) * 100 + 127) / 255) as u8
    }
}

/// Converts 1..=100 % to the hardware 0..=255 range.
pub fn rgb_brightness_to_raw(percent: u8) -> u8 {
    let percent = u32::from(percent.clamp(0, 100));
    ((percent * 255 + 50) / 100) as u8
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

fn read_trimmed(path: &std::path::Path) -> Option<String> {
    fs::read_to_string(path)
        .ok()
        .map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty())
}

impl Sysfs {
    fn rgb_dir(&self) -> PathBuf {
        self.root.join(RGB_LED_DIR)
    }

    pub fn rgb_supported(&self) -> bool {
        let dir = self.rgb_dir();
        dir.join("brightness").exists()
            && dir.join("multi_intensity").exists()
            && dir.join("multi_index").exists()
    }

    fn rgb_zone_count(&self) -> io::Result<usize> {
        let dir = self.rgb_dir();
        let index = read_trimmed(&dir.join("multi_index")).ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, "RGB multi_index not found")
        })?;
        let zones = index.split_whitespace().count();
        if zones == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "RGB multi_index is empty",
            ));
        }
        Ok(zones)
    }

    /// Reads live brightness and per-zone 0xRRGGBB values.
    pub fn rgb_reading(&self) -> io::Result<RgbReading> {
        let dir = self.rgb_dir();
        let zones = self.rgb_zone_count()?;
        let brightness_text = read_trimmed(&dir.join("brightness")).ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, "RGB brightness not found")
        })?;
        let brightness = brightness_text.parse::<u8>().map_err(|err| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("invalid RGB brightness: {err}"),
            )
        })?;
        let intensity_text = read_trimmed(&dir.join("multi_intensity")).ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, "RGB multi_intensity not found")
        })?;
        let values: Vec<u32> = intensity_text
            .split_whitespace()
            .map(|token| {
                token.parse::<u32>().map_err(|err| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("invalid RGB intensity {token}: {err}"),
                    )
                })
            })
            .collect::<Result<_, _>>()?;
        if values.len() < zones {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "RGB multi_intensity has {} values for {zones} zones",
                    values.len()
                ),
            ));
        }
        Ok(RgbReading {
            brightness,
            zones: values.into_iter().take(zones).collect(),
        })
    }

    /// Applies one solid color to every zone and the brightness. When disabled
    /// brightness is written as 0; color is still stored so turning it back on
    /// uses the selected color.
    pub fn set_rgb(&self, config: &RgbConfig) -> io::Result<()> {
        self.rgb_zone_count()?;
        let config = config.sanitize();
        let dir = self.rgb_dir();
        let zones = self.rgb_zone_count()?;
        let color = config.color & 0x00FF_FFFF;
        let intensity = std::iter::repeat_n(color.to_string(), zones)
            .collect::<Vec<_>>()
            .join(" ");
        fs::write(dir.join("multi_intensity"), format!("{intensity}\n"))?;
        let raw = if config.enabled {
            rgb_brightness_to_raw(config.brightness)
        } else {
            0
        };
        fs::write(dir.join("brightness"), format!("{raw}\n"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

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

    fn fake_led(root: &Path) {
        let dir = root.join(RGB_LED_DIR);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("brightness"), "128\n").unwrap();
        fs::write(dir.join("max_brightness"), "255\n").unwrap();
        fs::write(dir.join("multi_index"), "rgb rgb rgb rgb\n").unwrap();
        fs::write(dir.join("multi_intensity"), "0 0 0 0\n").unwrap();
    }

    #[test]
    fn reads_and_writes_four_rgb_zones_as_hex_colors() {
        let root = temp("rw");
        fake_led(&root);
        let sysfs = Sysfs::new(&root);
        assert!(sysfs.rgb_supported());
        let reading = sysfs.rgb_reading().unwrap();
        assert_eq!(reading.brightness, 128);
        assert_eq!(reading.zones, vec![0, 0, 0, 0]);
        assert!(!reading.enabled());
        assert_eq!(reading.percent(), 50);

        sysfs
            .set_rgb(&RgbConfig {
                enabled: true,
                color: 0xFF_00_00,
                brightness: 100,
            })
            .unwrap();
        let intensity = fs::read_to_string(root.join(RGB_LED_DIR).join("multi_intensity")).unwrap();
        assert_eq!(intensity.trim(), "16711680 16711680 16711680 16711680");
        let brightness = fs::read_to_string(root.join(RGB_LED_DIR).join("brightness")).unwrap();
        assert_eq!(brightness.trim(), "255");
        let reading = sysfs.rgb_reading().unwrap();
        assert!(reading.enabled());
        assert_eq!(reading.color(), 0xFF_00_00);

        // Off keeps the stored color in multi_intensity but writes brightness 0.
        sysfs
            .set_rgb(&RgbConfig {
                enabled: false,
                color: 0x12_34_56,
                brightness: 50,
            })
            .unwrap();
        let brightness = fs::read_to_string(root.join(RGB_LED_DIR).join("brightness")).unwrap();
        assert_eq!(brightness.trim(), "0");
        let intensity = fs::read_to_string(root.join(RGB_LED_DIR).join("multi_intensity")).unwrap();
        assert_eq!(intensity.trim(), "1193046 1193046 1193046 1193046");
        let reading = sysfs.rgb_reading().unwrap();
        assert!(!reading.enabled());
        assert_eq!(reading.color(), 0x12_34_56);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn missing_or_malformed_led_is_not_supported_or_errors() {
        let root = temp("missing");
        let sysfs = Sysfs::new(&root);
        assert!(!sysfs.rgb_supported());
        assert_eq!(sysfs.rgb_reading().unwrap_err().kind(), io::ErrorKind::NotFound);
        assert_eq!(
            sysfs.set_rgb(&RgbConfig::default()).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );

        fake_led(&root);
        fs::write(
            root.join(RGB_LED_DIR).join("multi_intensity"),
            "1 2\n",
        )
        .unwrap();
        assert_eq!(sysfs.rgb_reading().unwrap_err().kind(), io::ErrorKind::InvalidData);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn color_parsing_and_brightness_scaling() {
        assert_eq!(parse_rgb_color("#ff8000"), Some(0xFF_80_00));
        assert_eq!(parse_rgb_color("0x00FF00"), Some(0x00_FF_00));
        assert_eq!(parse_rgb_color("123456"), Some(0x12_34_56));
        assert_eq!(parse_rgb_color("xyz"), None);
        assert_eq!(parse_rgb_color("12345"), None);
        assert_eq!(parse_rgb_preset("red"), Some(0xFF_00_00));
        assert_eq!(parse_rgb_preset("Tím"), Some(0x80_00_FF));
        assert_eq!(parse_rgb_preset("#010203"), Some(0x01_02_03));
        assert_eq!(rgb_brightness_to_raw(0), 0);
        assert_eq!(rgb_brightness_to_raw(50), 128);
        assert_eq!(rgb_brightness_to_raw(100), 255);
    }
}
