//! Hardware access shared by all DeckPanel binaries.
//!
//! Every path is relative to [`Sysfs::root`], so tests run against a fake tree.

use std::{
    fs, io,
    path::{Path, PathBuf},
    str::FromStr,
};

use serde::{Deserialize, Serialize};

mod fan;
pub use fan::*;
mod tuning;
pub use tuning::*;
mod rgb;
pub use rgb::*;
mod firmware;
pub use firmware::*;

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
        Self {
            spl: watts,
            sppt: watts,
            fppt: watts,
        }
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
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, format!("unknown profile: {s}"))
            })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BatteryStatus {
    Charging,
    Discharging,
    Full,
    NotCharging,
}

impl BatteryStatus {
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "charging" => Some(Self::Charging),
            "discharging" => Some(Self::Discharging),
            "full" => Some(Self::Full),
            "not charging" | "not-charging" => Some(Self::NotCharging),
            _ => None,
        }
    }
}

/// A missing sensor is `None`, never an error.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Telemetry {
    pub apu_watts: Option<f32>,
    pub temp_c: Option<f32>,
    pub battery_percent: Option<u8>,
    pub battery_watts: Option<f32>,
    pub battery_status: Option<BatteryStatus>,
    /// Seconds until empty (discharging) or full (charging), before filtering.
    pub battery_time_secs: Option<u64>,
    pub on_ac: Option<bool>,
    pub fan_rpm: Vec<u32>,
}

/// Battery values read from UPower (preferred by the UI) or sysfs telemetry.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct BatteryReading {
    pub status: Option<BatteryStatus>,
    pub time_secs: Option<u64>,
    pub watts: Option<f32>,
}

pub const MIN_BATTERY_TIME_SECS: u64 = 60;
pub const MAX_BATTERY_TIME_SECS: u64 = 48 * 3600;
/// The Ally's gauge sometimes reports 0..2 W while the APU alone draws 6 W, which
/// turns into "15 hours left". The handheld with its screen on never draws this little.
pub const MIN_BATTERY_POWER_W: f32 = 3.0;

/// Drops nonsensical battery estimates (0 or seconds outside 1 minute..48 hours,
/// or a battery power below [`MIN_BATTERY_POWER_W`]) instead of showing numbers like "61 days".
pub fn valid_battery_time_secs(secs: u64, battery_watts: Option<f32>) -> Option<u64> {
    if !(MIN_BATTERY_TIME_SECS..=MAX_BATTERY_TIME_SECS).contains(&secs) {
        return None;
    }
    let watts = battery_watts.filter(|watts| watts.is_finite())?;
    (watts.abs() >= MIN_BATTERY_POWER_W).then_some(secs)
}

/// Backlight device under `class/backlight`, with its current raw value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Backlight {
    pub device: String,
    pub brightness: u32,
    pub max_brightness: u32,
}

/// rfkill block flags for one radio kind (`bluetooth`, `wlan`, ...).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RfkillState {
    pub soft_blocked: bool,
    pub hard_blocked: bool,
}

/// Converts 0..=100 % to raw sysfs brightness.
///
/// The result never goes below `max(max_brightness / 100, 1)` (so the panel
/// cannot be turned completely off) and never exceeds `max_brightness`.
pub fn brightness_to_raw(percent: u8, max_brightness: u32) -> u32 {
    if max_brightness == 0 {
        return 0;
    }
    let max = u64::from(max_brightness);
    let floor = (max / 100).max(1);
    let raw = u64::from(percent.min(100)) * max / 100;
    raw.max(floor).min(max) as u32
}

/// Converts raw sysfs brightness to 0..=100 %, rounded to the nearest percent.
pub fn brightness_to_percent(raw: u32, max_brightness: u32) -> u8 {
    if max_brightness == 0 {
        return 0;
    }
    let max = u64::from(max_brightness);
    let raw = u64::from(raw.min(max_brightness));
    ((raw * 100 + max / 2) / max).min(100) as u8
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Preset {
    pub name: String,
    pub watts: Watts,
    pub profile: Profile,
}

/// Switches presets automatically when the power source changes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcPolicyConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub ac_preset: Option<String>,
    #[serde(default)]
    pub battery_preset: Option<String>,
}

/// User-editable settings, stored as TOML.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Config {
    pub presets: Vec<Preset>,
    /// Name of the preset to restore after boot or resume.
    pub active: Option<String>,
    /// Wattages last applied by hand or by a preset.
    #[serde(default)]
    pub last_watts: Option<Watts>,
    /// Platform profile last selected by hand or by a preset.
    #[serde(default)]
    pub last_profile: Option<Profile>,
    /// Charge threshold last set by the user.
    #[serde(default)]
    pub charge_limit: Option<u8>,
    #[serde(default)]
    pub fan: FanConfig,
    #[serde(default)]
    pub ac_policy: AcPolicyConfig,
    /// Last CPU boost choice.
    #[serde(default)]
    pub cpu_boost: Option<bool>,
    /// Last GPU clock lock in MHz; `None` means automatic.
    #[serde(default)]
    pub gpu_clock_mhz: Option<u32>,
    /// RGB joystick rings; `None` means never configured (leave hardware alone).
    #[serde(default)]
    pub rgb: Option<RgbConfig>,
}

const MAX_PRESET_NAME_CHARS: usize = 24;
const MAX_PRESETS: usize = 8;

/// Built-in base power presets that cannot be overwritten or deleted.
pub const BUILTIN_PRESET_NAMES: [&str; 3] = ["Silent", "Performance", "Turbo"];

/// Returns true when `name` is one of the three locked built-in base presets.
pub fn is_builtin_preset(name: &str) -> bool {
    BUILTIN_PRESET_NAMES.contains(&name.trim())
}

/// Factory definitions for the three locked built-in base presets.
pub fn builtin_presets() -> [Preset; 3] {
    [
        Preset {
            name: "Silent".to_owned(),
            watts: Watts::flat(10),
            profile: Profile::LowPower,
        },
        Preset {
            name: "Performance".to_owned(),
            watts: Watts::flat(15),
            profile: Profile::Performance,
        },
        Preset {
            name: "Turbo".to_owned(),
            watts: Watts::flat(25),
            profile: Profile::Performance,
        },
    ]
}

/// Factory definition for the default editable custom preset.
pub fn default_custom_preset() -> Preset {
    Preset {
        name: "Custom".to_owned(),
        watts: Watts::flat(18),
        profile: Profile::Balanced,
    }
}

/// Full factory preset list: Silent (10 W), Performance (15 W), Turbo (25 W), Custom (18 W).
pub fn default_presets() -> Vec<Preset> {
    let mut presets = builtin_presets().to_vec();
    presets.push(default_custom_preset());
    presets
}

impl Default for Config {
    /// Presets "Silent" (10 W), "Performance" (15 W), "Turbo" (25 W), "Custom" (18 W); none active.
    fn default() -> Self {
        Self {
            presets: default_presets(),
            active: None,
            last_watts: None,
            last_profile: None,
            charge_limit: None,
            fan: FanConfig::default(),
            ac_policy: AcPolicyConfig::default(),
            cpu_boost: None,
            gpu_clock_mhz: None,
            rgb: None,
        }
    }
}

impl Config {
    /// A missing file gives the default; a broken file is an error.
    pub fn load(path: &Path) -> io::Result<Self> {
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(err) => return Err(err),
        };
        let mut config: Self = toml::from_str(&text).map_err(|err| {
            io::Error::new(io::ErrorKind::InvalidData, format!("invalid config: {err}"))
        })?;
        // A hand-edited config must still respect the hard thermal safety floor.
        config.fan.sanitize();
        config.rgb = config.rgb.map(|rgb| rgb.sanitize());
        Ok(config)
    }

    /// Atomic (temporary file + rename), creating the parent directory.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }

        let mut safe = self.clone();
        safe.fan.sanitize();
        safe.rgb = safe.rgb.map(|rgb| rgb.sanitize());
        let text = toml::to_string(&safe).map_err(|err| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("serialize config: {err}"),
            )
        })?;

        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("config.toml");
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let tmp = parent.join(format!(".{file_name}.tmp.{}.{unique}", std::process::id()));

        let result = (|| {
            use io::Write;
            let mut file = fs::File::create(&tmp)?;
            file.write_all(text.as_bytes())?;
            file.sync_all()?;
            fs::rename(&tmp, path)
        })();
        if result.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        result
    }

    pub fn preset(&self, name: &str) -> Option<&Preset> {
        self.presets.iter().find(|p| p.name == name)
    }

    /// Adds or replaces by name. The name is 1..=24 characters after trimming; at most 8 presets.
    /// The three built-in presets (`Silent`, `Performance`, `Turbo`) are locked.
    pub fn upsert(&mut self, mut preset: Preset) -> io::Result<()> {
        let name = preset.name.trim().to_owned();
        let len = name.chars().count();
        if len == 0 || len > MAX_PRESET_NAME_CHARS {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("preset name must be 1..={MAX_PRESET_NAME_CHARS} characters"),
            ));
        }
        if is_builtin_preset(&name) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("built-in preset '{name}' is locked"),
            ));
        }
        preset.name = name;

        if let Some(slot) = self.presets.iter_mut().find(|p| p.name == preset.name) {
            *slot = preset;
            return Ok(());
        }
        if self.presets.len() >= MAX_PRESETS {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("at most {MAX_PRESETS} presets are allowed"),
            ));
        }
        self.presets.push(preset);
        Ok(())
    }

    /// The built-in presets and the last preset cannot be removed; removing the active one clears `active`.
    pub fn remove(&mut self, name: &str) -> io::Result<()> {
        if is_builtin_preset(name) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("built-in preset '{name}' is locked"),
            ));
        }
        let Some(index) = self.presets.iter().position(|p| p.name == name) else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("unknown preset: {name}"),
            ));
        };
        if self.presets.len() <= 1 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the last preset cannot be removed",
            ));
        }
        let removed = self.presets.remove(index);
        if self.active.as_deref() == Some(removed.name.as_str()) {
            self.active = None;
        }
        if self.ac_policy.ac_preset.as_deref() == Some(removed.name.as_str()) {
            self.ac_policy.ac_preset = None;
        }
        if self.ac_policy.battery_preset.as_deref() == Some(removed.name.as_str()) {
            self.ac_policy.battery_preset = None;
        }
        Ok(())
    }

    /// Restores `Silent`, `Performance`, `Turbo`, and `Custom` to their factory
    /// values at the front of the list while preserving other custom presets.
    pub fn reset_default_presets(&mut self) {
        let mut restored = default_presets();
        for preset in self.presets.drain(..) {
            if is_builtin_preset(&preset.name) || preset.name == "Custom" {
                continue;
            }
            if restored.len() < MAX_PRESETS && !restored.iter().any(|p| p.name == preset.name) {
                restored.push(preset);
            }
        }
        self.presets = restored;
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

    fn power_limit_dir(&self, name: &str) -> PathBuf {
        self.root
            .join("class/firmware-attributes/asus-armoury/attributes")
            .join(name)
    }

    fn battery_dirs(&self) -> Vec<PathBuf> {
        let base = self.root.join("class/power_supply");
        let Ok(entries) = fs::read_dir(&base) else {
            return Vec::new();
        };
        let mut dirs: Vec<PathBuf> = entries
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().starts_with("BAT"))
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        dirs.sort();
        dirs
    }

    fn find_battery_file(&self, file: &str) -> io::Result<PathBuf> {
        self.battery_dirs()
            .into_iter()
            .map(|dir| dir.join(file))
            .find(|path| path.exists())
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("no battery attribute {file} found"),
                )
            })
    }

    /// `class/firmware-attributes/asus-armoury/attributes/<name>/{current,min,max}_value`, in [`LIMITS`] order.
    pub fn power_limits(&self) -> io::Result<[PowerLimit; 3]> {
        let read = |dir: &Path, file: &str| -> io::Result<u32> {
            let path = dir.join(file);
            let text = fs::read_to_string(&path)?;
            text.trim().parse::<u32>().map_err(|err| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("invalid value in {}: {err}", path.display()),
                )
            })
        };

        let mut limits = [PowerLimit {
            current: 0,
            min: 0,
            max: 0,
        }; 3];
        for (slot, name) in limits.iter_mut().zip(LIMITS) {
            let dir = self.power_limit_dir(name);
            *slot = PowerLimit {
                current: read(&dir, "current_value")?,
                min: read(&dir, "min_value")?,
                max: read(&dir, "max_value")?,
            };
        }
        Ok(limits)
    }

    /// Clamps each value to its own range, keeps spl <= sppt <= fppt, writes, returns what was written.
    pub fn set_power_limits(&self, watts: Watts) -> io::Result<Watts> {
        let limits = self.power_limits()?;

        // Clamp each limit to its own hardware range.
        let spl = limits[0].clamp(watts.spl);
        let sppt = limits[1].clamp(watts.sppt).max(spl).min(limits[1].max);
        let fppt = limits[2].clamp(watts.fppt).max(sppt).min(limits[2].max);
        let target = Watts { spl, sppt, fppt };
        let current = [limits[0].current, limits[1].current, limits[2].current];
        let wanted = [spl, sppt, fppt];

        let write = |index: usize| -> io::Result<()> {
            let path = self.power_limit_dir(LIMITS[index]).join("current_value");
            fs::write(&path, format!("{}\n", wanted[index]))
        };

        // Safe order: lower limits before higher ones, then raise from the top down.
        // This keeps current_spl <= current_sppt <= current_fppt throughout.
        for i in 0..3 {
            if wanted[i] < current[i] {
                write(i)?;
            }
        }
        for i in (0..3).rev() {
            // Equal values are written too: the reported value may be a stale cache.
            if wanted[i] >= current[i] {
                write(i)?;
            }
        }
        Ok(target)
    }

    /// `firmware/acpi/platform_profile`
    pub fn profile(&self) -> io::Result<Profile> {
        let path = self.root.join("firmware/acpi/platform_profile");
        let text = fs::read_to_string(&path)?;
        text.parse()
    }

    pub fn set_profile(&self, profile: Profile) -> io::Result<()> {
        let path = self.root.join("firmware/acpi/platform_profile");
        fs::write(&path, format!("{}\n", profile.as_str()))
    }

    /// Picks the handheld panel backlight and reads its current raw value.
    ///
    /// Preference: device tied to an eDP/LVDS/DSI connector, then `type`
    /// `raw` > `platform` > `firmware`, then device name. `brightness` is read
    /// first and `actual_brightness` is the fallback.
    pub fn backlight(&self) -> Option<Backlight> {
        let entries = fs::read_dir(self.root.join("class/backlight")).ok()?;
        let mut candidates: Vec<((u8, u8, String), Backlight)> = Vec::new();
        for entry in entries.filter_map(|entry| entry.ok()) {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let Ok(device) = entry.file_name().into_string() else {
                continue;
            };
            let Some(max_brightness) =
                read_u32(&path.join("max_brightness")).filter(|max| *max > 0)
            else {
                continue;
            };
            let Some(brightness) = read_u32(&path.join("brightness"))
                .or_else(|| read_u32(&path.join("actual_brightness")))
            else {
                continue;
            };
            let connected_rank = if backlight_builtin_connected(&path) {
                0
            } else {
                1
            };
            let type_rank = match read_trimmed(&path.join("type")).as_deref() {
                Some("raw") => 0,
                Some("platform") => 1,
                Some("firmware") => 2,
                _ => 3,
            };
            candidates.push((
                (connected_rank, type_rank, device.clone()),
                Backlight {
                    device,
                    brightness,
                    max_brightness,
                },
            ));
        }
        candidates.sort_by(|a, b| a.0.cmp(&b.0));
        candidates
            .into_iter()
            .next()
            .map(|(_, backlight)| backlight)
    }

    /// Aggregates `class/rfkill/rfkill*/{type,soft,hard}` for `kind`.
    /// Returns `None` when no matching rfkill switch exists.
    pub fn rfkill(&self, kind: &str) -> Option<RfkillState> {
        let entries = fs::read_dir(self.root.join("class/rfkill")).ok()?;
        let mut found = false;
        let mut soft_blocked = false;
        let mut hard_blocked = false;
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() || read_trimmed(&path.join("type")).as_deref() != Some(kind) {
                continue;
            }
            found = true;
            soft_blocked |= read_trimmed(&path.join("soft")).as_deref() == Some("1");
            hard_blocked |= read_trimmed(&path.join("hard")).as_deref() == Some("1");
        }
        found.then_some(RfkillState {
            soft_blocked,
            hard_blocked,
        })
    }

    /// Reads `class/power_supply/AC*/online`; `None` when unknown.
    pub fn on_ac(&self) -> Option<bool> {
        let entries = fs::read_dir(self.root.join("class/power_supply")).ok()?;
        let mut paths: Vec<PathBuf> = entries
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| {
                p.is_dir()
                    && p.file_name()
                        .map(|n| n.to_string_lossy().starts_with("AC"))
                        .unwrap_or(false)
            })
            .collect();
        paths.sort();
        for dir in paths {
            match read_trimmed(&dir.join("online")).as_deref() {
                Some("1") => return Some(true),
                Some("0") => return Some(false),
                _ => {}
            }
        }
        None
    }

    /// `class/power_supply/BAT*/charge_control_end_threshold`
    pub fn charge_limit(&self) -> io::Result<u8> {
        let path = self.find_battery_file("charge_control_end_threshold")?;
        let text = fs::read_to_string(&path)?;
        text.trim().parse::<u8>().map_err(|err| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("invalid charge limit in {}: {err}", path.display()),
            )
        })
    }

    /// Rejects values outside [`CHARGE_LIMIT_RANGE`].
    pub fn set_charge_limit(&self, percent: u8) -> io::Result<()> {
        if !CHARGE_LIMIT_RANGE.contains(&percent) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "charge limit must be {}..={}",
                    CHARGE_LIMIT_RANGE.start(),
                    CHARGE_LIMIT_RANGE.end()
                ),
            ));
        }
        let path = self.find_battery_file("charge_control_end_threshold")?;
        fs::write(&path, format!("{percent}\n"))
    }

    /// hwmon by `name` (`amdgpu`: power1_average in uW, temp1_input in m°C; `asus`: fan*_input),
    /// `class/power_supply/BAT*` (capacity, power_now in uW) and `AC*/online`.
    pub fn telemetry(&self) -> Telemetry {
        let mut telemetry = Telemetry::default();

        if let Ok(entries) = fs::read_dir(self.root.join("class/hwmon")) {
            let mut hwmons: Vec<PathBuf> = entries
                .filter_map(|e| e.ok())
                .map(|e| e.path())
                .filter(|p| p.is_dir())
                .collect();
            hwmons.sort();

            for dir in hwmons {
                let Some(name) = read_trimmed(&dir.join("name")) else {
                    continue;
                };
                match name.as_str() {
                    "amdgpu" => {
                        if telemetry.apu_watts.is_none()
                            && let Some(uw) = read_f32(&dir.join("power1_average"))
                        {
                            telemetry.apu_watts = Some(uw / 1_000_000.0);
                        }
                        if telemetry.temp_c.is_none()
                            && let Some(mc) = read_f32(&dir.join("temp1_input"))
                        {
                            telemetry.temp_c = Some(mc / 1000.0);
                        }
                    }
                    "asus" => {
                        let mut fans: Vec<(u32, u32)> = Vec::new();
                        if let Ok(files) = fs::read_dir(&dir) {
                            for entry in files.filter_map(|e| e.ok()) {
                                let file_name = entry.file_name();
                                let file_name = file_name.to_string_lossy();
                                let Some(index) = fan_index(&file_name) else {
                                    continue;
                                };
                                if let Some(rpm) = read_u32(&entry.path()) {
                                    fans.push((index, rpm));
                                }
                            }
                        }
                        fans.sort_by_key(|(index, _)| *index);
                        telemetry
                            .fan_rpm
                            .extend(fans.into_iter().map(|(_, rpm)| rpm));
                    }
                    _ => {}
                }
            }
        }

        for dir in self.battery_dirs() {
            if telemetry.battery_percent.is_none()
                && let Some(value) = read_trimmed(&dir.join("capacity"))
            {
                telemetry.battery_percent = value.parse::<u8>().ok().or_else(|| {
                    value
                        .parse::<f32>()
                        .ok()
                        .map(|v| v.round().clamp(0.0, 100.0) as u8)
                });
            }
            if telemetry.battery_status.is_none()
                && let Some(status) = read_trimmed(&dir.join("status"))
                    .as_deref()
                    .and_then(BatteryStatus::parse)
            {
                telemetry.battery_status = Some(status);
            }
            if telemetry.battery_watts.is_none()
                && let Some(uw) = read_f32(&dir.join("power_now"))
            {
                telemetry.battery_watts = Some(uw / 1_000_000.0);
            }
            if telemetry.battery_time_secs.is_none() {
                let direct = match telemetry.battery_status {
                    Some(BatteryStatus::Charging) => {
                        read_u64(&dir.join("time_to_full_now"))
                    }
                    Some(BatteryStatus::Discharging) => {
                        read_u64(&dir.join("time_to_empty_now"))
                    }
                    _ => read_u64(&dir.join("time_to_empty_now"))
                        .or_else(|| read_u64(&dir.join("time_to_full_now"))),
                }
                .filter(|secs| *secs > 0);
                let estimated = match telemetry.battery_status {
                    Some(status @ BatteryStatus::Charging)
                    | Some(status @ BatteryStatus::Discharging) => {
                        estimate_battery_time(&dir, Some(status))
                    }
                    None => estimate_battery_time(&dir, None),
                    Some(BatteryStatus::Full | BatteryStatus::NotCharging) => None,
                };
                telemetry.battery_time_secs = direct.or(estimated);
            }
        }

        telemetry.on_ac = self.on_ac();

        telemetry
    }
}

fn read_trimmed(path: &Path) -> Option<String> {
    fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

fn read_f32(path: &Path) -> Option<f32> {
    read_trimmed(path)?
        .parse::<f32>()
        .ok()
        .filter(|v| v.is_finite())
}

fn read_u32(path: &Path) -> Option<u32> {
    read_trimmed(path)?.parse::<u32>().ok()
}

fn read_u64(path: &Path) -> Option<u64> {
    read_trimmed(path)?.parse::<u64>().ok()
}

/// Only trusts `power_now` once it reaches 0.5 W; the EC can report 0 or 15 mW.
/// When charging, the remaining energy is `energy_full - energy_now`; if it
/// cannot be computed the estimate is `None` instead of a bogus duration.
fn estimate_battery_time(dir: &Path, status: Option<BatteryStatus>) -> Option<u64> {
    let power_uw = read_u64(&dir.join("power_now"))?;
    if (power_uw as f32) < MIN_BATTERY_POWER_W * 1e6 {
        return None;
    }
    let energy_uwh = if status == Some(BatteryStatus::Charging) {
        let full = read_u64(&dir.join("energy_full"))?;
        let now = read_u64(&dir.join("energy_now"))?;
        full.checked_sub(now).filter(|remaining| *remaining > 0)?
    } else {
        read_u64(&dir.join("energy_now"))?
    };
    let secs = u128::from(energy_uwh) * 3600 / u128::from(power_uw);
    u64::try_from(secs).ok()
}

/// Whether the backlight belongs to a built-in display connector.
///
/// Real sysfs links `class/backlight/<dev>/device` to the DRM connector
/// (`.../card1-eDP-1`); fake trees in tests may use the same layout.
fn backlight_builtin_connected(dir: &Path) -> bool {
    let mut paths = vec![dir.to_path_buf()];
    if let Ok(target) = fs::read_link(dir) {
        paths.push(target.clone());
        if target.is_relative()
            && let Some(parent) = dir.parent()
        {
            paths.push(parent.join(target));
        }
    }
    let device = dir.join("device");
    if let Ok(target) = fs::read_link(&device) {
        paths.push(target.clone());
        if target.is_relative() {
            paths.push(dir.join(target));
        }
    }
    paths.push(device);
    paths.into_iter().any(|path| {
        path_has_builtin_connector(&path)
            || fs::canonicalize(&path).is_ok_and(|canonical| path_has_builtin_connector(&canonical))
    })
}

fn path_has_builtin_connector(path: &Path) -> bool {
    path.components().any(|component| {
        let text = component.as_os_str().to_string_lossy();
        ["eDP", "LVDS", "DSI"].iter().any(|kind| {
            text.starts_with(kind) || text.split('-').skip(1).any(|part| part.starts_with(kind))
        })
    })
}

/// Matches `fan<N>_input` and returns its numeric index.
fn fan_index(file_name: &str) -> Option<u32> {
    let rest = file_name.strip_prefix("fan")?.strip_suffix("_input")?;
    if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    rest.parse::<u32>().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_ID: AtomicU64 = AtomicU64::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(test: &str) -> Self {
            let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir()
                .join(format!("deckpanel-core-{test}-{}-{id}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self { path }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn write_file(path: &Path, contents: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, contents).unwrap();
    }

    fn make_limits(root: &Path, min: [u32; 3], cur: [u32; 3], max: [u32; 3]) {
        for i in 0..3 {
            let dir = root
                .join("class/firmware-attributes/asus-armoury/attributes")
                .join(LIMITS[i]);
            write_file(&dir.join("min_value"), &format!("{}\n", min[i]));
            write_file(&dir.join("current_value"), &format!("{}\n", cur[i]));
            write_file(&dir.join("max_value"), &format!("{}\n", max[i]));
        }
    }

    fn read_current_limits(root: &Path) -> [u32; 3] {
        let sysfs = Sysfs::new(root);
        let limits = sysfs.power_limits().unwrap();
        [limits[0].current, limits[1].current, limits[2].current]
    }

    #[test]
    fn power_limits_read_in_order() {
        let tmp = TempDir::new("limits-read");
        make_limits(&tmp.path, [7, 15, 15], [10, 18, 22], [25, 30, 35]);
        let limits = Sysfs::new(&tmp.path).power_limits().unwrap();
        assert_eq!(
            limits,
            [
                PowerLimit {
                    current: 10,
                    min: 7,
                    max: 25
                },
                PowerLimit {
                    current: 18,
                    min: 15,
                    max: 30
                },
                PowerLimit {
                    current: 22,
                    min: 15,
                    max: 35
                },
            ]
        );
    }

    #[test]
    fn power_limits_missing_file_is_error() {
        let tmp = TempDir::new("limits-missing");
        make_limits(&tmp.path, [7, 15, 15], [10, 18, 22], [25, 30, 35]);
        fs::remove_file(
            tmp.path
                .join("class/firmware-attributes/asus-armoury/attributes/ppt_pl2_sppt/max_value"),
        )
        .unwrap();
        let err = Sysfs::new(&tmp.path).power_limits().unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn set_power_limits_clamps_each_limit_independently() {
        let tmp = TempDir::new("limits-clamp");
        make_limits(&tmp.path, [7, 15, 15], [10, 18, 22], [25, 30, 35]);
        let sysfs = Sysfs::new(&tmp.path);

        let applied = sysfs
            .set_power_limits(Watts {
                spl: 1,
                sppt: 20,
                fppt: 99,
            })
            .unwrap();
        assert_eq!(
            applied,
            Watts {
                spl: 7,
                sppt: 20,
                fppt: 35
            }
        );
        assert_eq!(read_current_limits(&tmp.path), [7, 20, 35]);

        let applied = sysfs
            .set_power_limits(Watts {
                spl: 40,
                sppt: 40,
                fppt: 40,
            })
            .unwrap();
        assert_eq!(
            applied,
            Watts {
                spl: 25,
                sppt: 30,
                fppt: 35
            }
        );
        assert_eq!(read_current_limits(&tmp.path), [25, 30, 35]);
    }

    #[test]
    fn set_power_limits_raises_higher_limits_to_preserve_order() {
        let tmp = TempDir::new("limits-order");
        make_limits(&tmp.path, [7, 15, 15], [10, 18, 22], [25, 30, 35]);
        let sysfs = Sysfs::new(&tmp.path);

        // spl is raised only to sppt's clamp, sppt only to fppt's clamp.
        let applied = sysfs
            .set_power_limits(Watts {
                spl: 22,
                sppt: 20,
                fppt: 18,
            })
            .unwrap();
        assert_eq!(
            applied,
            Watts {
                spl: 22,
                sppt: 22,
                fppt: 22
            }
        );
        assert_eq!(read_current_limits(&tmp.path), [22, 22, 22]);

        let applied = sysfs
            .set_power_limits(Watts {
                spl: 10,
                sppt: 10,
                fppt: 10,
            })
            .unwrap();
        assert_eq!(
            applied,
            Watts {
                spl: 10,
                sppt: 15,
                fppt: 15
            }
        );
        assert_eq!(read_current_limits(&tmp.path), [10, 15, 15]);

        let applied = sysfs
            .set_power_limits(Watts {
                spl: 9,
                sppt: 20,
                fppt: 20,
            })
            .unwrap();
        assert_eq!(
            applied,
            Watts {
                spl: 9,
                sppt: 20,
                fppt: 20
            }
        );
        assert_eq!(read_current_limits(&tmp.path), [9, 20, 20]);
    }

    #[test]
    fn set_power_limits_write_failure_propagates() {
        let tmp = TempDir::new("limits-write-fail");
        make_limits(&tmp.path, [7, 15, 15], [10, 18, 22], [25, 30, 35]);
        let sysfs = Sysfs::new(&tmp.path);
        // Removing a limit directory makes the write fail instead of panicking.
        fs::remove_dir_all(
            tmp.path
                .join("class/firmware-attributes/asus-armoury/attributes/ppt_pl3_fppt"),
        )
        .unwrap();
        let err = sysfs.set_power_limits(Watts::flat(20)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn profile_reads_and_writes_supported_names() {
        let tmp = TempDir::new("profile");
        write_file(
            &tmp.path.join("firmware/acpi/platform_profile"),
            "balanced\n",
        );
        let sysfs = Sysfs::new(&tmp.path);
        assert_eq!(sysfs.profile().unwrap(), Profile::Balanced);

        for profile in Profile::ALL {
            sysfs.set_profile(profile).unwrap();
            assert_eq!(sysfs.profile().unwrap(), profile);
        }

        write_file(&tmp.path.join("firmware/acpi/platform_profile"), "bogus\n");
        assert_eq!(
            sysfs.profile().unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
    }

    #[test]
    fn charge_limit_round_trips_and_rejects_out_of_range() {
        let tmp = TempDir::new("charge");
        let threshold = tmp
            .path
            .join("class/power_supply/BAT0/charge_control_end_threshold");
        write_file(&threshold, "80\n");
        let sysfs = Sysfs::new(&tmp.path);
        assert_eq!(sysfs.charge_limit().unwrap(), 80);

        sysfs.set_charge_limit(40).unwrap();
        assert_eq!(sysfs.charge_limit().unwrap(), 40);
        sysfs.set_charge_limit(100).unwrap();
        assert_eq!(sysfs.charge_limit().unwrap(), 100);

        for bad in [0, 39, 101, 255] {
            let err = sysfs.set_charge_limit(bad).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
            assert_eq!(sysfs.charge_limit().unwrap(), 100);
        }
    }

    #[test]
    fn charge_limit_missing_battery_is_error() {
        let tmp = TempDir::new("charge-missing");
        let sysfs = Sysfs::new(&tmp.path);
        assert_eq!(
            sysfs.charge_limit().unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        assert_eq!(
            sysfs.set_charge_limit(80).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
    }

    #[test]
    fn config_default_has_expected_presets() {
        let config = Config::default();
        assert_eq!(config.active, None);
        let names: Vec<_> = config.presets.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["Silent", "Performance", "Turbo", "Custom"]);
        assert_eq!(config.preset("Silent").unwrap().watts, Watts::flat(10));
        assert_eq!(config.preset("Performance").unwrap().watts, Watts::flat(15));
        assert_eq!(config.preset("Turbo").unwrap().watts, Watts::flat(25));
        assert_eq!(config.preset("Custom").unwrap().watts, Watts::flat(18));
    }

    #[test]
    fn config_load_missing_returns_default() {
        let tmp = TempDir::new("config-missing");
        let config = Config::load(&tmp.path.join("does-not-exist.toml")).unwrap();
        assert_eq!(config, Config::default());
    }

    #[test]
    fn config_load_broken_is_error() {
        let tmp = TempDir::new("config-broken");
        let path = tmp.path.join("config.toml");
        write_file(&path, "this is not = [valid toml");
        let err = Config::load(&path).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn config_loads_old_file_without_new_fields() {
        let tmp = TempDir::new("config-old");
        let path = tmp.path.join("config.toml");
        write_file(
            &path,
            r#"
active = "Turbo"

[[presets]]
name = "Turbo"
watts = { spl = 25, sppt = 25, fppt = 25 }
profile = "performance"
"#,
        );
        let config = Config::load(&path).unwrap();
        assert_eq!(config.active.as_deref(), Some("Turbo"));
        assert_eq!(config.presets.len(), 1);
        assert_eq!(config.last_watts, None);
        assert_eq!(config.last_profile, None);
        assert_eq!(config.charge_limit, None);
        assert_eq!(config.fan, FanConfig::default());
        assert_eq!(config.ac_policy, AcPolicyConfig::default());
        assert_eq!(config.cpu_boost, None);
        assert_eq!(config.gpu_clock_mhz, None);
    }

    #[test]
    fn config_hand_edited_fan_curve_is_clamped_on_load_and_save() {
        let tmp = TempDir::new("config-fan-safety");
        let path = tmp.path.join("config.toml");
        write_file(
            &path,
            r#"
active = "Turbo"

[[presets]]
name = "Turbo"
watts = { spl = 25, sppt = 25, fppt = 25 }
profile = "performance"

[fan]
mode = "custom"
custom = [[20, 0], [70, 0], [75, 0], [80, 0], [85, 0], [90, 0], [96, 0], [99, 0]]
"#,
        );
        let loaded = Config::load(&path).unwrap();
        assert_eq!(loaded.fan.mode, FanMode::Custom);
        assert_eq!(loaded.fan.custom, enforce_fan_safety(loaded.fan.custom));
        assert!(loaded.fan.custom[0].0 >= 30);
        assert_eq!(loaded.fan.custom[7].0, 95);
        assert_eq!(loaded.fan.custom[7].1, 100);
        assert!(
            loaded
                .fan
                .custom
                .iter()
                .all(|point| point.1 >= FAN_MIN_PCT)
        );

        let mut unsafe_config = loaded.clone();
        unsafe_config.fan.custom = [(10, 0); 8];
        unsafe_config.save(&path).unwrap();
        let saved = Config::load(&path).unwrap();
        assert_eq!(saved.fan.custom, enforce_fan_safety([(10, 0); 8]));
    }

    #[test]
    fn config_remove_clears_ac_policy_references() {
        let mut config = Config::default();
        config
            .upsert(Preset {
                name: "Travel".into(),
                watts: Watts::flat(12),
                profile: Profile::Balanced,
            })
            .unwrap();
        config.ac_policy = AcPolicyConfig {
            enabled: true,
            ac_preset: Some("Custom".into()),
            battery_preset: Some("Travel".into()),
        };
        config.remove("Custom").unwrap();
        assert_eq!(config.ac_policy.ac_preset, None);
        assert_eq!(config.ac_policy.battery_preset.as_deref(), Some("Travel"));

        config.remove("Travel").unwrap();
        assert_eq!(config.ac_policy.battery_preset, None);
        assert!(config.ac_policy.enabled);
    }

    #[test]
    fn on_ac_reads_ac_online_or_none() {
        let tmp = TempDir::new("on-ac");
        let root = &tmp.path;
        assert_eq!(Sysfs::new(root).on_ac(), None);
        write_file(&root.join("class/power_supply/AC0/online"), "1\n");
        assert_eq!(Sysfs::new(root).on_ac(), Some(true));
        write_file(&root.join("class/power_supply/AC0/online"), "0\n");
        assert_eq!(Sysfs::new(root).on_ac(), Some(false));
        write_file(&root.join("class/power_supply/AC0/online"), "bogus\n");
        assert_eq!(Sysfs::new(root).on_ac(), None);
    }

    #[test]
    fn config_save_and_load_round_trip_creates_parent() {
        let tmp = TempDir::new("config-roundtrip");
        let path = tmp.path.join("nested/dir/config.toml");
        let mut config = Config {
            active: Some("Turbo".to_owned()),
            last_watts: Some(Watts {
                spl: 10,
                sppt: 12,
                fppt: 15,
            }),
            last_profile: Some(Profile::LowPower),
            charge_limit: Some(80),
            ..Default::default()
        };
        config
            .upsert(Preset {
                name: "Mine".to_owned(),
                watts: Watts {
                    spl: 8,
                    sppt: 12,
                    fppt: 20,
                },
                profile: Profile::LowPower,
            })
            .unwrap();

        config.save(&path).unwrap();
        assert_eq!(Config::load(&path).unwrap(), config);

        // No temp files left next to the target.
        let leftovers: Vec<_> = fs::read_dir(path.parent().unwrap())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp."))
            .collect();
        assert!(leftovers.is_empty());
    }

    #[test]
    fn config_upsert_replaces_trims_validates_and_locks_builtins() {
        let mut config = Config::default();
        for builtin in ["Silent", "Performance", "Turbo", "  Turbo  "] {
            let err = config
                .upsert(Preset {
                    name: builtin.to_owned(),
                    watts: Watts::flat(27),
                    profile: Profile::Balanced,
                })
                .unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        }

        config
            .upsert(Preset {
                name: "  Custom  ".to_owned(),
                watts: Watts::flat(20),
                profile: Profile::Performance,
            })
            .unwrap();
        assert_eq!(config.presets.len(), 4);
        let custom = config.preset("Custom").unwrap();
        assert_eq!(custom.watts, Watts::flat(20));
        assert_eq!(custom.profile, Profile::Performance);

        for bad_name in ["", "   ", &"x".repeat(25)] {
            let err = config
                .upsert(Preset {
                    name: bad_name.to_owned(),
                    watts: Watts::flat(10),
                    profile: Profile::Balanced,
                })
                .unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        }

        // 24 characters is allowed.
        config
            .upsert(Preset {
                name: "y".repeat(24),
                watts: Watts::flat(10),
                profile: Profile::Balanced,
            })
            .unwrap();
        assert_eq!(config.presets.len(), 5);

        while config.presets.len() < MAX_PRESETS {
            let n = config.presets.len();
            config
                .upsert(Preset {
                    name: format!("P{n}"),
                    watts: Watts::flat(10),
                    profile: Profile::Balanced,
                })
                .unwrap();
        }
        let err = config
            .upsert(Preset {
                name: "TooMany".to_owned(),
                watts: Watts::flat(10),
                profile: Profile::Balanced,
            })
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);

        // Replacing an existing custom preset at the cap still works.
        config
            .upsert(Preset {
                name: "P7".to_owned(),
                watts: Watts::flat(11),
                profile: Profile::Performance,
            })
            .unwrap();
        assert_eq!(config.presets.len(), MAX_PRESETS);
        assert_eq!(config.preset("P7").unwrap().watts, Watts::flat(11));
    }

    #[test]
    fn config_remove_locks_builtins_and_clears_active_on_custom() {
        let mut config = Config {
            active: Some("Custom".to_owned()),
            ..Default::default()
        };
        for builtin in BUILTIN_PRESET_NAMES {
            let err = config.remove(builtin).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        }

        config.remove("Custom").unwrap();
        assert!(config.preset("Custom").is_none());
        assert_eq!(config.active, None);
        assert_eq!(
            config.remove("Custom").unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
    }

    #[test]
    fn config_reset_default_presets_restores_defaults_and_keeps_extras() {
        let mut config = Config::default();
        // Simulate hand-edited or broken config.toml.
        config.presets.clear();
        config.presets.push(Preset {
            name: "Silent".to_owned(),
            watts: Watts::flat(30),
            profile: Profile::Performance,
        });
        config.presets.push(Preset {
            name: "Indie".to_owned(),
            watts: Watts::flat(12),
            profile: Profile::Balanced,
        });
        config.presets.push(Preset {
            name: "Custom".to_owned(),
            watts: Watts::flat(28),
            profile: Profile::Performance,
        });

        config.reset_default_presets();
        let names: Vec<&str> = config.presets.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, vec!["Silent", "Performance", "Turbo", "Custom", "Indie"]);
        assert_eq!(config.preset("Silent").unwrap().watts, Watts::flat(10));
        assert_eq!(config.preset("Silent").unwrap().profile, Profile::LowPower);
        assert_eq!(config.preset("Performance").unwrap().watts, Watts::flat(15));
        assert_eq!(config.preset("Turbo").unwrap().watts, Watts::flat(25));
        assert_eq!(config.preset("Custom").unwrap().watts, Watts::flat(18));
        assert_eq!(config.preset("Custom").unwrap().profile, Profile::Balanced);
        assert_eq!(config.preset("Indie").unwrap().watts, Watts::flat(12));
    }

    #[test]
    fn telemetry_reads_all_sensors() {
        let tmp = TempDir::new("telemetry-full");
        let root = &tmp.path;
        write_file(&root.join("class/hwmon/hwmon0/name"), "amdgpu\n");
        write_file(
            &root.join("class/hwmon/hwmon0/power1_average"),
            "12500000\n",
        );
        write_file(&root.join("class/hwmon/hwmon0/temp1_input"), "64500\n");
        write_file(&root.join("class/hwmon/hwmon1/name"), "asus\n");
        write_file(&root.join("class/hwmon/hwmon1/fan2_input"), "2400\n");
        write_file(&root.join("class/hwmon/hwmon1/fan1_input"), "1800\n");
        write_file(&root.join("class/hwmon/hwmon1/fan1_label"), "cpu\n");
        write_file(&root.join("class/power_supply/BAT0/capacity"), "73\n");
        write_file(&root.join("class/power_supply/BAT0/power_now"), "8200000\n");
        write_file(&root.join("class/power_supply/AC0/online"), "1\n");

        let telemetry = Sysfs::new(root).telemetry();
        assert_eq!(telemetry.apu_watts, Some(12.5));
        assert_eq!(telemetry.temp_c, Some(64.5));
        assert_eq!(telemetry.battery_percent, Some(73));
        assert_eq!(telemetry.battery_watts, Some(8.2));
        assert_eq!(telemetry.on_ac, Some(true));
        assert_eq!(telemetry.fan_rpm, vec![1800, 2400]);
    }

    #[test]
    fn telemetry_missing_sensors_are_none_not_errors() {
        let tmp = TempDir::new("telemetry-missing");
        let root = &tmp.path;
        // hwmon exists but has no name, and asus has no fan files.
        write_file(&root.join("class/hwmon/hwmon0/temp1_input"), "50000\n");
        write_file(&root.join("class/hwmon/hwmon1/name"), "asus\n");
        write_file(
            &root.join("class/power_supply/BAT0/model_name"),
            "battery\n",
        );

        let telemetry = Sysfs::new(root).telemetry();
        assert_eq!(telemetry, Telemetry::default());

        // No sysfs tree at all.
        let empty = TempDir::new("telemetry-empty");
        let telemetry = Sysfs::new(&empty.path).telemetry();
        assert_eq!(telemetry, Telemetry::default());
    }

    #[test]
    fn telemetry_partial_sensors_and_ac_off() {
        let tmp = TempDir::new("telemetry-partial");
        let root = &tmp.path;
        write_file(&root.join("class/hwmon/hwmon0/name"), "amdgpu\n");
        write_file(
            &root.join("class/hwmon/hwmon0/temp1_input"),
            "not-a-number\n",
        );
        write_file(&root.join("class/power_supply/BAT0/capacity"), "55\n");
        write_file(&root.join("class/power_supply/AC1/online"), "0\n");

        let telemetry = Sysfs::new(root).telemetry();
        assert_eq!(telemetry.apu_watts, None);
        assert_eq!(telemetry.temp_c, None);
        assert_eq!(telemetry.battery_percent, Some(55));
        assert_eq!(telemetry.battery_watts, None);
        assert_eq!(telemetry.on_ac, Some(false));
        assert!(telemetry.fan_rpm.is_empty());
    }

    #[test]
    fn telemetry_reads_battery_status_and_calculates_time() {
        let tmp = TempDir::new("telemetry-battery-time");
        let root = &tmp.path;
        let bat = root.join("class/power_supply/BAT0");
        write_file(&bat.join("capacity"), "55\n");
        write_file(&bat.join("status"), "Discharging\n");
        write_file(&bat.join("power_now"), "4000000\n");
        write_file(&bat.join("energy_now"), "10000000\n");
        let telemetry = Sysfs::new(root).telemetry();
        assert_eq!(telemetry.battery_status, Some(BatteryStatus::Discharging));
        assert_eq!(telemetry.battery_watts, Some(4.0));
        assert_eq!(telemetry.battery_time_secs, Some(9000));

        // A direct kernel estimate wins over the energy/power calculation.
        write_file(&bat.join("time_to_empty_now"), "4200\n");
        let telemetry = Sysfs::new(root).telemetry();
        assert_eq!(telemetry.battery_time_secs, Some(4200));

        // Charging uses time_to_full_now.
        write_file(&bat.join("status"), "Charging\n");
        write_file(&bat.join("time_to_full_now"), "1800\n");
        write_file(&bat.join("time_to_empty_now"), "0\n");
        let telemetry = Sysfs::new(root).telemetry();
        assert_eq!(telemetry.battery_status, Some(BatteryStatus::Charging));
        assert_eq!(telemetry.battery_time_secs, Some(1800));

        // Low EC power reports are not used for an estimate.
        write_file(&bat.join("status"), "Discharging\n");
        fs::remove_file(bat.join("time_to_empty_now")).unwrap();
        write_file(&bat.join("power_now"), "15000\n");
        let telemetry = Sysfs::new(root).telemetry();
        assert_eq!(telemetry.battery_time_secs, None);
    }

    #[test]
    fn charging_time_uses_energy_full_minus_energy_now() {
        let tmp = TempDir::new("telemetry-charging-time");
        let root = &tmp.path;
        let bat = root.join("class/power_supply/BAT0");
        write_file(&bat.join("status"), "Charging\n");
        write_file(&bat.join("power_now"), "4000000\n");
        write_file(&bat.join("energy_now"), "10000000\n");
        write_file(&bat.join("energy_full"), "16000000\n");
        let telemetry = Sysfs::new(root).telemetry();
        // (16 - 10) Wh / 4 W = 1.5 h = 5400 s, not 10 Wh / 4 W = 9000 s.
        assert_eq!(telemetry.battery_time_secs, Some(5400));

        // Missing energy_full cannot be estimated.
        fs::remove_file(bat.join("energy_full")).unwrap();
        assert_eq!(Sysfs::new(root).telemetry().battery_time_secs, None);

        // Full or over-reported energy gives None, never 0 or a wrapped value.
        write_file(&bat.join("energy_full"), "10000000\n");
        assert_eq!(Sysfs::new(root).telemetry().battery_time_secs, None);
        write_file(&bat.join("energy_full"), "8000000\n");
        assert_eq!(Sysfs::new(root).telemetry().battery_time_secs, None);
    }

    #[test]
    fn battery_time_filter_rejects_bogus_values() {
        assert_eq!(valid_battery_time_secs(5332560, Some(0.015)), None);
        assert_eq!(valid_battery_time_secs(0, Some(8.0)), None);
        assert_eq!(valid_battery_time_secs(59, Some(8.0)), None);
        assert_eq!(valid_battery_time_secs(60, Some(8.0)), Some(60));
        assert_eq!(valid_battery_time_secs(48 * 3600, Some(8.0)), Some(48 * 3600));
        assert_eq!(valid_battery_time_secs(48 * 3600 + 1, Some(8.0)), None);
        // The gauge's bogus low reading on the Ally (1.5 W while the APU draws 6 W).
        assert_eq!(valid_battery_time_secs(54352, Some(1.479)), None);
        assert_eq!(valid_battery_time_secs(3600, Some(2.99)), None);
        assert_eq!(valid_battery_time_secs(3600, None), None);
        assert_eq!(valid_battery_time_secs(3600, Some(3.0)), Some(3600));
    }

    #[test]
    fn brightness_conversion_has_nonzero_floor_and_clamps() {
        assert_eq!(brightness_to_raw(0, 100), 1);
        assert_eq!(brightness_to_raw(0, 1000), 10);
        assert_eq!(brightness_to_raw(0, 50), 1);
        assert_eq!(brightness_to_raw(50, 1000), 500);
        assert_eq!(brightness_to_raw(100, 65535), 65535);
        assert_eq!(brightness_to_raw(200, 1000), 1000);
        assert_eq!(brightness_to_raw(50, 0), 0);

        assert_eq!(brightness_to_percent(0, 100), 0);
        assert_eq!(brightness_to_percent(500, 1000), 50);
        assert_eq!(brightness_to_percent(65535, 65535), 100);
        assert_eq!(brightness_to_percent(999, 100), 100);
        assert_eq!(brightness_to_percent(1, 0), 0);
    }

    #[test]
    fn backlight_prefers_builtin_connector_then_type_then_name() {
        use std::os::unix::fs::symlink;

        let tmp = TempDir::new("backlight-select");
        let root = &tmp.path;
        let add = |device: &str, kind: &str, brightness: &str, actual: Option<&str>| {
            let dir = root.join("class/backlight").join(device);
            write_file(&dir.join("max_brightness"), "1000\n");
            write_file(&dir.join("type"), kind);
            if !brightness.is_empty() {
                write_file(&dir.join("brightness"), brightness);
            }
            if let Some(actual) = actual {
                write_file(&dir.join("actual_brightness"), actual);
            }
            dir
        };

        // No connector: raw wins over platform/firmware, then name.
        add("fw0", "firmware\n", "100\n", None);
        add("plat0", "platform\n", "200\n", None);
        add("raw_b", "raw\n", "300\n", None);
        add("raw_a", "raw\n", "400\n", None);
        let picked = Sysfs::new(root).backlight().unwrap();
        assert_eq!(picked.device, "raw_a");
        assert_eq!(picked.brightness, 400);
        assert_eq!(picked.max_brightness, 1000);

        // A platform device tied to eDP beats a non-connected raw device.
        let edp_connector = root.join("devices/card0-eDP-1");
        fs::create_dir_all(&edp_connector).unwrap();
        let amdgpu = add("amdgpu_bl1", "platform\n", "", Some("650\n"));
        symlink(&edp_connector, amdgpu.join("device")).unwrap();
        let picked = Sysfs::new(root).backlight().unwrap();
        assert_eq!(picked.device, "amdgpu_bl1");
        // brightness missing falls back to actual_brightness.
        assert_eq!(picked.brightness, 650);

        // Among built-in connectors, type raw > platform > firmware, then name.
        let dsi = root.join("devices/card0-DSI-1");
        fs::create_dir_all(&dsi).unwrap();
        let raw_builtin = add("z_bl1", "raw\n", "700\n", None);
        symlink(&dsi, raw_builtin.join("device")).unwrap();
        let picked = Sysfs::new(root).backlight().unwrap();
        assert_eq!(picked.device, "z_bl1");
        assert_eq!(picked.brightness, 700);
    }

    #[test]
    fn backlight_missing_or_invalid_returns_none() {
        let tmp = TempDir::new("backlight-missing");
        assert!(Sysfs::new(&tmp.path).backlight().is_none());

        let dir = tmp.path.join("class/backlight/broken");
        write_file(&dir.join("max_brightness"), "0\n");
        write_file(&dir.join("brightness"), "10\n");
        assert!(Sysfs::new(&tmp.path).backlight().is_none());

        write_file(&dir.join("max_brightness"), "100\n");
        write_file(&dir.join("brightness"), "nope\n");
        assert!(Sysfs::new(&tmp.path).backlight().is_none());
        write_file(&dir.join("actual_brightness"), "42\n");
        assert_eq!(Sysfs::new(&tmp.path).backlight().unwrap().brightness, 42);
    }

    #[test]
    fn rfkill_reads_matching_kind_only() {
        let tmp = TempDir::new("rfkill");
        let root = &tmp.path;
        assert_eq!(Sysfs::new(root).rfkill("bluetooth"), None);

        let bt = root.join("class/rfkill/rfkill0");
        write_file(&bt.join("type"), "bluetooth\n");
        write_file(&bt.join("soft"), "1\n");
        write_file(&bt.join("hard"), "0\n");
        let wifi = root.join("class/rfkill/rfkill1");
        write_file(&wifi.join("type"), "wlan\n");
        write_file(&wifi.join("soft"), "0\n");
        write_file(&wifi.join("hard"), "1\n");

        assert_eq!(
            Sysfs::new(root).rfkill("bluetooth"),
            Some(RfkillState {
                soft_blocked: true,
                hard_blocked: false
            })
        );
        write_file(&bt.join("soft"), "0\n");
        write_file(&bt.join("hard"), "1\n");
        assert_eq!(
            Sysfs::new(root).rfkill("bluetooth"),
            Some(RfkillState {
                soft_blocked: false,
                hard_blocked: true
            })
        );
        assert_eq!(
            Sysfs::new(root).rfkill("wlan"),
            Some(RfkillState {
                soft_blocked: false,
                hard_blocked: true
            })
        );
    }
}
