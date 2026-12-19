//! ASUS firmware toggles exposed through `asus-armoury` firmware-attributes.
//!
//! The firmware stores these values itself, so DeckPanel does not persist them
//! in `config.toml`.

use std::{fs, io, str::FromStr};

use crate::Sysfs;

const FIRMWARE_BASE: &str = "class/firmware-attributes/asus-armoury/attributes";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FirmwareOption {
    BootSound,
    McuPowersave,
}

impl FirmwareOption {
    pub const ALL: [Self; 2] = [Self::BootSound, Self::McuPowersave];

    /// Sysfs attribute directory name and D-Bus/CLI key.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::BootSound => "boot_sound",
            Self::McuPowersave => "mcu_powersave",
        }
    }

    /// CLI spelling.
    pub fn cli_name(self) -> &'static str {
        match self {
            Self::BootSound => "boot-sound",
            Self::McuPowersave => "mcu-powersave",
        }
    }
}

impl FromStr for FirmwareOption {
    type Err = io::Error;

    fn from_str(s: &str) -> io::Result<Self> {
        match s.trim() {
            "boot_sound" | "boot-sound" => Ok(Self::BootSound),
            "mcu_powersave" | "mcu-powersave" => Ok(Self::McuPowersave),
            other => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("unknown firmware option: {other}"),
            )),
        }
    }
}

impl Sysfs {
    fn firmware_path(&self, option: FirmwareOption) -> std::path::PathBuf {
        self.root
            .join(FIRMWARE_BASE)
            .join(option.as_str())
            .join("current_value")
    }

    pub fn firmware_supported(&self, option: FirmwareOption) -> bool {
        self.firmware_path(option).exists()
    }

    pub fn firmware_value(&self, option: FirmwareOption) -> io::Result<bool> {
        let path = self.firmware_path(option);
        let text = fs::read_to_string(&path)?;
        match text.trim() {
            "0" => Ok(false),
            "1" => Ok(true),
            other => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("invalid value in {}: {other}", path.display()),
            )),
        }
    }

    /// Writes `1`/`0` to the firmware attribute. Firmware remembers it.
    pub fn set_firmware_value(&self, option: FirmwareOption, enabled: bool) -> io::Result<()> {
        let path = self.firmware_path(option);
        if !path.exists() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("firmware attribute {} not found", option.as_str()),
            ));
        }
        fs::write(&path, if enabled { "1\n" } else { "0\n" })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn temp(tag: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "deckpanel-fw-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&path).unwrap();
        path
    }

    fn fake_attr(root: &std::path::Path, name: &str, value: &str) {
        let dir = root.join(FIRMWARE_BASE).join(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("current_value"), value).unwrap();
    }

    #[test]
    fn reads_and_writes_both_firmware_switches() {
        let root = temp("rw");
        fake_attr(&root, "boot_sound", "1\n");
        fake_attr(&root, "mcu_powersave", "1\n");
        let sysfs = Sysfs::new(&root);
        for option in FirmwareOption::ALL {
            assert!(sysfs.firmware_supported(option));
            assert!(sysfs.firmware_value(option).unwrap());
        }
        sysfs.set_firmware_value(FirmwareOption::BootSound, false).unwrap();
        assert!(!sysfs.firmware_value(FirmwareOption::BootSound).unwrap());
        sysfs.set_firmware_value(FirmwareOption::McuPowersave, false).unwrap();
        assert!(!sysfs.firmware_value(FirmwareOption::McuPowersave).unwrap());
        let path = root
            .join(FIRMWARE_BASE)
            .join("boot_sound")
            .join("current_value");
        assert_eq!(fs::read_to_string(path).unwrap().trim(), "0");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn missing_malformed_and_option_names() {
        let root = temp("missing");
        let sysfs = Sysfs::new(&root);
        assert!(!sysfs.firmware_supported(FirmwareOption::BootSound));
        assert_eq!(
            sysfs.firmware_value(FirmwareOption::BootSound).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        assert_eq!(
            sysfs
                .set_firmware_value(FirmwareOption::McuPowersave, true)
                .unwrap_err()
                .kind(),
            io::ErrorKind::NotFound
        );
        fake_attr(&root, "boot_sound", "maybe\n");
        assert_eq!(
            sysfs.firmware_value(FirmwareOption::BootSound).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(FirmwareOption::BootSound.as_str(), "boot_sound");
        assert_eq!("boot-sound".parse::<FirmwareOption>().unwrap(), FirmwareOption::BootSound);
        assert_eq!(
            "mcu_powersave".parse::<FirmwareOption>().unwrap(),
            FirmwareOption::McuPowersave
        );
        assert!("other".parse::<FirmwareOption>().is_err());
        let _ = fs::remove_dir_all(&root);
    }
}
