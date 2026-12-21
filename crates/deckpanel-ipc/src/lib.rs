//! The D-Bus contract between `deckpaneld` (system bus) and its clients.

use deckpanel_core::{PowerLimit, Preset, Profile, Watts};
use serde::{Deserialize, Serialize};
use zbus::zvariant::Type;

pub const BUS_NAME: &str = "io.github.deckpanel.Daemon1";
pub const OBJECT_PATH: &str = "/io/github/deckpanel/Daemon1";
/// The polkit action guarding hardware settings.
pub const POLKIT_ACTION: &str = "io.github.deckpanel.control";
/// The separate polkit action guarding sleep, reboot and power-off.
pub const POLKIT_POWER_ACTION: &str = "io.github.deckpanel.power";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct LimitDto {
    pub current: u32,
    pub min: u32,
    pub max: u32,
}

impl From<PowerLimit> for LimitDto {
    fn from(l: PowerLimit) -> Self {
        Self {
            current: l.current,
            min: l.min,
            max: l.max,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct PresetDto {
    pub name: String,
    pub spl: u32,
    pub sppt: u32,
    pub fppt: u32,
    /// [`Profile::as_str`]
    pub profile: String,
}

impl From<&Preset> for PresetDto {
    fn from(p: &Preset) -> Self {
        Self {
            name: p.name.clone(),
            spl: p.watts.spl,
            sppt: p.watts.sppt,
            fppt: p.watts.fppt,
            profile: p.profile.as_str().to_owned(),
        }
    }
}

impl TryFrom<PresetDto> for Preset {
    type Error = std::io::Error;

    fn try_from(p: PresetDto) -> Result<Self, Self::Error> {
        Ok(Self {
            profile: p.profile.parse::<Profile>()?,
            watts: Watts {
                spl: p.spl,
                sppt: p.sppt,
                fppt: p.fppt,
            },
            name: p.name,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct State {
    /// spl, sppt, fppt
    pub limits: Vec<LimitDto>,
    pub profile: String,
    /// 0 when the battery has no charge threshold.
    pub charge_limit: u8,
    pub presets: Vec<PresetDto>,
    /// Empty when no preset is active (the user changed a value by hand).
    pub active_preset: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct FanStateDto {
    pub available: bool,
    /// [`deckpanel_core::FanMode::as_str`]
    pub mode: String,
    pub active_points: Vec<(u8, u8)>,
    pub custom_points: Vec<(u8, u8)>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct AcPolicyDto {
    pub enabled: bool,
    pub ac_preset: String,
    pub battery_preset: String,
    /// -1 unknown, 0 on battery, 1 on AC.
    pub on_ac: i8,
}

/// CPU boost and GPU clock lock state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct TuningStateDto {
    pub cpu_boost_supported: bool,
    pub cpu_boost: bool,
    pub gpu_supported: bool,
    pub gpu_manual: bool,
    pub gpu_clock_mhz: u32,
    pub gpu_min_mhz: u32,
    pub gpu_max_mhz: u32,
}

/// RGB joystick ring state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct RgbStateDto {
    pub available: bool,
    pub enabled: bool,
    /// 1..=100 %.
    pub brightness: u8,
    /// 0xRRGGBB applied to all zones.
    pub color: u32,
    /// Index of the effect: static, breathing, rainbow, battery.
    pub effect: u8,
    /// Battery color thresholds (inclusive), green > blue > yellow.
    pub battery_green_at: u8,
    pub battery_blue_at: u8,
    pub battery_yellow_at: u8,
}

/// InputPlumber input mode (Xbox 360 gamepad, mouse + keyboard, or Steam Deck).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct InputModeDto {
    pub available: bool,
    /// `gamepad`, `mouse`, or `deck`.
    pub mode: String,
}

/// The three controller modes supported via InputPlumber.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InputMode {
    /// Standard Xbox 360 controller (`xb360`) — real gamepad not hijacked by Steam Desktop Layout.
    #[default]
    Gamepad,
    /// Mouse + keyboard profile with DeckPanel `ui_*` navigation events.
    Mouse,
    /// Valve Steam Deck controller (`deck-uhid`) for Steam Input gyro, paddles, and layouts.
    Deck,
}

impl InputMode {
    pub const ALL: [Self; 3] = [Self::Gamepad, Self::Mouse, Self::Deck];

    /// Wire name used by `GetInputMode` / `SetInputMode`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Gamepad => "gamepad",
            Self::Mouse => "mouse",
            Self::Deck => "deck",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|mode| mode.as_str() == value)
    }

    pub fn cycle(self, delta: i32) -> Self {
        let count = Self::ALL.len() as i32;
        let current = Self::ALL.iter().position(|mode| *mode == self).unwrap_or(0) as i32;
        let next = (current + delta).rem_euclid(count) as usize;
        Self::ALL[next]
    }
}

/// Firmware switches (`asus-armoury` firmware-attributes).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct FirmwareStateDto {
    pub boot_sound_supported: bool,
    pub boot_sound: bool,
    pub mcu_powersave_supported: bool,
    pub mcu_powersave: bool,
}

/// An inhibitor reported by systemd-logind (`ListInhibitors`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct InhibitorDto {
    pub what: String,
    pub who: String,
    pub why: String,
    pub mode: String,
    pub uid: u32,
    pub pid: u32,
}

/// A logind `block` inhibitor held by a package manager means an update is in progress.
pub fn is_update_inhibitor(inhibitor: &InhibitorDto) -> bool {
    if !inhibitor.mode.eq_ignore_ascii_case("block") {
        return false;
    }
    let who = inhibitor.who.to_ascii_lowercase();
    ["pacman", "fwupd", "packagekit"]
        .iter()
        .any(|name| who.contains(name))
}

/// The three power actions offered by the panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PowerAction {
    Suspend,
    Reboot,
    PowerOff,
}

impl PowerAction {
    pub const ALL: [Self; 3] = [Self::Suspend, Self::Reboot, Self::PowerOff];

    /// Wire name used by `PowerAction(action)`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Suspend => "suspend",
            Self::Reboot => "reboot",
            Self::PowerOff => "power-off",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|a| a.as_str() == value)
    }

    /// The logind inhibitor `what` token that applies to this action.
    pub fn inhibitor_what(self) -> &'static str {
        match self {
            Self::Suspend => "sleep",
            Self::Reboot | Self::PowerOff => "shutdown",
        }
    }
}

#[zbus::proxy(
    interface = "io.github.deckpanel.Daemon1",
    default_service = "io.github.deckpanel.Daemon1",
    default_path = "/io/github/deckpanel/Daemon1"
)]
pub trait Daemon {
    fn get_state(&self) -> zbus::Result<State>;
    /// One number for all three limits; returns the applied (spl, sppt, fppt).
    fn set_tdp(&self, watts: u32) -> zbus::Result<(u32, u32, u32)>;
    fn set_power_limits(&self, spl: u32, sppt: u32, fppt: u32) -> zbus::Result<(u32, u32, u32)>;
    fn set_profile(&self, profile: &str) -> zbus::Result<()>;
    fn set_charge_limit(&self, percent: u8) -> zbus::Result<()>;
    fn apply_preset(&self, name: &str) -> zbus::Result<()>;
    fn save_preset(&self, preset: PresetDto) -> zbus::Result<()>;
    fn delete_preset(&self, name: &str) -> zbus::Result<()>;
    /// Restores the default presets (Silent, Performance, Turbo, Custom) to factory values.
    fn reset_default_presets(&self) -> zbus::Result<()>;
    /// While true, the gamepad only reaches D-Bus, not games. Released if the caller disconnects.
    fn set_hotkey(&self, enabled: bool) -> zbus::Result<()>;

    fn set_input_intercept(&self, enabled: bool) -> zbus::Result<()>;
    /// Current logind inhibitors (read-only).
    fn list_inhibitors(&self) -> zbus::Result<Vec<InhibitorDto>>;
    /// `action` is `suspend`, `reboot` or `power-off`.
    fn power_action(&self, action: &str) -> zbus::Result<()>;

    fn get_fan_state(&self) -> zbus::Result<FanStateDto>;
    /// `mode` is `auto`, `quiet`, `cool` or `custom`.
    fn set_fan_mode(&self, mode: &str) -> zbus::Result<()>;
    /// Eight (temperature °C, percent) points; returns the clamped points.
    fn set_custom_fan_curve(&self, points: Vec<(u8, u8)>) -> zbus::Result<Vec<(u8, u8)>>;

    fn get_ac_policy(&self) -> zbus::Result<AcPolicyDto>;
    /// An empty preset string means "no preset switch" for that source.
    fn set_ac_policy(
        &self,
        enabled: bool,
        ac_preset: &str,
        battery_preset: &str,
    ) -> zbus::Result<()>;

    fn get_tuning_state(&self) -> zbus::Result<TuningStateDto>;
    fn set_cpu_boost(&self, enabled: bool) -> zbus::Result<()>;
    /// `0` returns to automatic; returns the clamped applied clock in MHz.
    fn set_gpu_clock(&self, mhz: u32) -> zbus::Result<u32>;

    fn get_rgb_state(&self) -> zbus::Result<RgbStateDto>;
    /// `color` is 0xRRGGBB, `brightness` is 1..=100 %.
    fn set_rgb(&self, enabled: bool, color: u32, brightness: u8, effect: u8) -> zbus::Result<()>;
    /// Battery color thresholds; returns the clamped `(green_at, blue_at, yellow_at)`.
    fn set_rgb_battery_levels(
        &self,
        green_at: u8,
        blue_at: u8,
        yellow_at: u8,
    ) -> zbus::Result<(u8, u8, u8)>;

    fn get_firmware_state(&self) -> zbus::Result<FirmwareStateDto>;
    /// `option` is `boot_sound` or `mcu_powersave`.
    fn set_firmware_option(&self, option: &str, enabled: bool) -> zbus::Result<()>;

    fn get_input_mode(&self) -> zbus::Result<InputModeDto>;
    /// `mode` is `gamepad`, `mouse`, or `deck`.
    fn set_input_mode(&self, mode: &str) -> zbus::Result<()>;

    /// Taps an allowed key (currently `f10`) through a virtual keyboard.
    fn send_key(&self, key: &str) -> zbus::Result<()>;
}
