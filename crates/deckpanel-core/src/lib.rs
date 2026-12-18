//! Hardware access shared by all DeckPanel binaries.
//!
//! Every path is relative to [`Sysfs::root`], so tests run against a fake tree.

use std::{
    io,
    path::{Path, PathBuf},
    str::FromStr,
};

use serde::{Deserialize, Serialize};

/// The three power limits: sustained, short boost, instant boost.
pub const LIMITS: [&str; 3] = ["ppt_pl1_spl", "ppt_pl2_sppt", "ppt_pl3_fppt"];
pub const CHARGE_LIMIT_RANGE: std::ops::RangeInclusive<u8> = 40..=100;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PowerLimit {
    pub current: u32,
    pub min: u32,
    pub max: u32,
}

impl PowerLimit {
    /// Each limit has its own range, so a requested wattage is clamped per limit.
    pub fn clamp(&self, watts: u32) -> u32 {
        watts.max(self.min).min(self.max)
    }
}

/// Requested or applied wattages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Watts {
    pub spl: u32,
    pub sppt: u32,
    pub fppt: u32,
}

impl Watts {
    pub fn flat(watts: u32) -> Self {
        Self { spl: watts, sppt: watts, fppt: watts }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Profile {
    LowPower,
    Balanced,
    Performance,
}

impl Profile {
    pub const ALL: [Profile; 3] = [Self::LowPower, Self::Balanced, Self::Performance];

    /// The name used by sysfs, the CLI and D-Bus.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::LowPower => "low-power",
            Self::Balanced => "balanced",
            Self::Performance => "performance",
        }
    }
}

impl FromStr for Profile {
    type Err = io::Error;

    fn from_str(s: &str) -> io::Result<Self> {
        Self::ALL
            .into_iter()
            .find(|p| p.as_str() == s.trim())
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, format!("unknown profile: {s}")))
    }
}

/// A missing sensor is `None`, never an error.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Telemetry {
    pub apu_watts: Option<f32>,
    pub temp_c: Option<f32>,
    pub battery_percent: Option<u8>,
    pub battery_watts: Option<f32>,
    pub on_ac: Option<bool>,
    pub fan_rpm: Vec<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Preset {
    pub name: String,
    pub watts: Watts,
    pub profile: Profile,
}

/// User-editable settings, stored as TOML.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Config {
    pub presets: Vec<Preset>,
    /// Name of the preset to restore after boot or resume.
    pub active: Option<String>,
}

impl Default for Config {
    /// Presets "Silent" (10 W), "Performance" (15 W), "Turbo" (25 W), "Custom" (18 W); none active.
    fn default() -> Self {
        todo!()
    }
}

impl Config {
    /// A missing file gives the default; a broken file is an error.
    pub fn load(_path: &Path) -> io::Result<Self> {
        todo!()
    }

    /// Atomic (temporary file + rename), creating the parent directory.
    pub fn save(&self, _path: &Path) -> io::Result<()> {
        todo!()
    }

    pub fn preset(&self, _name: &str) -> Option<&Preset> {
        todo!()
    }

    /// Adds or replaces by name. The name is 1..=24 characters after trimming; at most 8 presets.
    pub fn upsert(&mut self, _preset: Preset) -> io::Result<()> {
        todo!()
    }

    /// The last preset cannot be removed; removing the active one clears `active`.
    pub fn remove(&mut self, _name: &str) -> io::Result<()> {
        todo!()
    }
}

#[derive(Debug, Clone)]
pub struct Sysfs {
    pub root: PathBuf,
}

impl Default for Sysfs {
    fn default() -> Self {
        Self::new("/sys")
    }
}

impl Sysfs {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// `class/firmware-attributes/asus-armoury/attributes/<name>/{current,min,max}_value`, in [`LIMITS`] order.
    pub fn power_limits(&self) -> io::Result<[PowerLimit; 3]> {
        todo!()
    }

    /// Clamps each value to its own range, keeps spl <= sppt <= fppt, writes, returns what was written.
    pub fn set_power_limits(&self, _watts: Watts) -> io::Result<Watts> {
        todo!()
    }

    /// `firmware/acpi/platform_profile`
    pub fn profile(&self) -> io::Result<Profile> {
        todo!()
    }

    pub fn set_profile(&self, _profile: Profile) -> io::Result<()> {
        todo!()
    }

    /// `class/power_supply/BAT*/charge_control_end_threshold`
    pub fn charge_limit(&self) -> io::Result<u8> {
        todo!()
    }

    /// Rejects values outside [`CHARGE_LIMIT_RANGE`].
    pub fn set_charge_limit(&self, _percent: u8) -> io::Result<()> {
        todo!()
    }

    /// hwmon by `name` (`amdgpu`: power1_average in uW, temp1_input in m°C; `asus`: fan*_input),
    /// `class/power_supply/BAT*` (capacity, power_now in uW) and `AC*/online`.
    pub fn telemetry(&self) -> Telemetry {
        todo!()
    }
}
