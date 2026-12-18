//! The D-Bus contract between `deckpaneld` (system bus) and its clients.

use deckpanel_core::{PowerLimit, Preset, Profile, Watts};
use serde::{Deserialize, Serialize};
use zbus::zvariant::Type;

pub const BUS_NAME: &str = "io.github.deckpanel.Daemon1";
pub const OBJECT_PATH: &str = "/io/github/deckpanel/Daemon1";
/// The one polkit action guarding every method that changes something.
pub const POLKIT_ACTION: &str = "io.github.deckpanel.control";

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
    /// While true, the gamepad only reaches D-Bus, not games. Released if the caller disconnects.
    fn set_hotkey(&self, enabled: bool) -> zbus::Result<()>;

    fn set_input_intercept(&self, enabled: bool) -> zbus::Result<()>;
}
