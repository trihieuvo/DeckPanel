//! Pure UI state and update logic. No D-Bus, sysfs or iced types are used here,
//! so every rule can be unit-tested with synthetic daemon snapshots.

use std::time::{Duration, Instant};

use deckpanel_core::{
    BatteryLevels, BatteryReading, BatteryStatus, CHARGE_LIMIT_RANGE, FanMode, FirmwareOption,
    PowerLimit, Profile, RGB_PRESET_COLORS, RgbEffect, Telemetry, Watts, default_fan_custom_points,
    enforce_fan_safety, fan_safety_floor, is_builtin_preset, valid_battery_time_secs,
};
use deckpanel_ipc::{
    AcPolicyDto, FanStateDto, FirmwareStateDto, InhibitorDto, InputMode, InputModeDto, PowerAction,
    PresetDto, RgbStateDto, State as DaemonState, TuningStateDto, is_update_inhibitor,
};

use crate::{
    i18n::Lang,
    quick::{
        ADJUST_SUPPRESS, AudioOutput, DisplayState, QuickCommand, QuickSnapshot, RadioState,
        Rotation, VrrPolicy,
    },
    runtime::PostCloseAction,
    screen::{ScreenPref, is_builtin},
};

pub const DEBOUNCE: Duration = Duration::from_millis(500);
pub const MAX_PRESETS: usize = 8;
pub const CHARGE_STEP: u8 = 5;
/// How long the UI keeps refreshing daemon state after the power source flips,
/// covering the daemon's AC debounce and profile settle window.
pub const AC_SYNC_WINDOW: Duration = Duration::from_secs(3);
/// Taps within this window after the inhibitor list arrives are ignored.
pub const POWER_FIRST_PRESS_IGNORE: Duration = Duration::from_millis(400);
/// A power confirmation expires after this long once its inhibitor list arrives.
pub const POWER_CONFIRM_TIMEOUT: Duration = Duration::from_secs(5);
/// Wait at most this long for the inhibitor list before cancelling.
pub const POWER_INHIBITOR_WAIT: Duration = Duration::from_secs(2);
pub const POWER_INHIBITOR_LINES: usize = 3;
/// Display mode/VRR changes are locked for this long to avoid double modesets.
pub const DISPLAY_TRANSITION: Duration = Duration::from_millis(1500);

#[derive(Debug, Clone, PartialEq)]
pub enum IoCommand {
    RefreshState,
    SetTdp(u32),
    SetPowerLimits(Watts),
    SetProfile(Profile),
    SetChargeLimit(u8),
    ApplyPreset(String),
    SavePreset(PresetDto),
    DeletePreset(String),
    ResetDefaultPresets,
    SetFanMode(FanMode),
    SetCustomFanCurve(Vec<(u8, u8)>),
    SetCpuBoost(bool),
    SetGpuClock(u32),
    SetRgb {
        enabled: bool,
        color: u32,
        brightness: u8,
        effect: u8,
    },
    SetRgbBatteryLevels {
        green_at: u8,
        blue_at: u8,
        yellow_at: u8,
    },
    SetFirmware(FirmwareOption, bool),
    SetInputMode(InputMode),
    SetAcPolicy {
        enabled: bool,
        ac_preset: String,
        battery_preset: String,
    },
    SaveScreen(ScreenPref),
    Quick(QuickCommand),
    EnableIntercept,
    ListInhibitors(u64),
    Power(PowerAction),
    Shutdown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Quick,
    Performance,
    Media,
    Rgb,
    Power,
    System,
}

impl Tab {
    pub const ALL: [Self; 6] = [
        Self::Quick,
        Self::Performance,
        Self::Media,
        Self::Rgb,
        Self::Power,
        Self::System,
    ];

    pub fn label(self, lang: Lang) -> &'static str {
        let s = lang.strings();
        match self {
            Self::Quick => s.tab_quick,
            Self::Performance => s.tab_performance,
            Self::Media => s.tab_media,
            Self::Rgb => s.tab_rgb,
            Self::Power => s.tab_power,
            Self::System => s.tab_system,
        }
    }

    pub fn rail_label(self, lang: Lang) -> &'static str {
        let s = lang.strings();
        match self {
            Self::Quick => s.rail_quick,
            Self::Performance => s.rail_performance,
            Self::Media => s.rail_media,
            Self::Rgb => s.rail_rgb,
            Self::Power => s.rail_power,
            Self::System => s.rail_system,
        }
    }

    pub fn previous(self) -> Self {
        let index = Self::ALL.iter().position(|tab| *tab == self).unwrap_or(0);
        Self::ALL[(index + Self::ALL.len() - 1) % Self::ALL.len()]
    }

    pub fn next(self) -> Self {
        let index = Self::ALL.iter().position(|tab| *tab == self).unwrap_or(0);
        Self::ALL[(index + 1) % Self::ALL.len()]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavAction {
    Up,
    Down,
    Left,
    Right,
    Enter,
    Close,
    PrevTab,
    NextTab,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiAction {
    SelectTab(Tab),
    ApplyPreset(usize),
    ToggleExpand,
    SetFlat(u32),
    NudgeFlat(i32),
    SetLimit(usize, u32),
    NudgeLimit(usize, i32),
    SetProfile(Profile),
    SetCharge(u8),
    AddPreset,
    DeletePreset,
    ResetDefaultPresets,
    SetScreen(ScreenPref),
    SetBrightness(u8),
    SetVolume(u8),
    ToggleMute,
    CycleAudioOutput(i32),
    SetMicMute(bool),
    SetRefreshRate(u32),
    SetVrr(VrrPolicy),
    SetRotation(Rotation),
    ConfirmRotation,
    SetWifi(bool),
    SetBluetooth(bool),
    SetFanMode(FanMode),
    SelectFanPoint(usize),
    SetFanPoint(usize, u8),
    SetCpuBoost(bool),
    SetGpuMode(bool),
    SetGpuClock(u32),
    NudgeGpuClock(i32),
    SetRgbEnabled(bool),
    SetRgbColor(u32),
    SetRgbEffect(u8),
    SetRgbBrightness(u8),
    SetRgbBatteryGreen(u8),
    SetRgbBatteryBlue(u8),
    SetRgbBatteryYellow(u8),
    SetBootSound(bool),
    SetMcuPowersave(bool),
    SetInputMode(InputMode),
    ToggleSteamFps,
    SetAcEnabled(bool),
    CycleAcPreset(bool, i32),
    OpenVirtualKeyboard,
    TakeScreenshot,
    PowerPress(PowerAction),
    Refresh,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Row {
    Brightness,
    Volume,
    AudioOutput,
    MicMute,
    RefreshRate,
    Vrr,
    Rotation,
    RotationConfirm,
    Wifi,
    Bluetooth,
    InputMode,
    Preset,
    Tdp,
    Spl,
    Sppt,
    Fppt,
    Profile,
    CpuBoost,
    GpuClock,
    GpuClockValue,
    FanMode,
    FanCurve,
    Rgb,
    RgbEffect,
    RgbColor,
    RgbBrightness,
    RgbBatteryGreen,
    RgbBatteryBlue,
    RgbBatteryYellow,
    BootSound,
    McuPowersave,
    Charge,
    AcPolicy,
    AcPreset,
    BatteryPreset,
    /// "Add custom" and "Delete preset" share one line; left/right switches
    /// between the two buttons.
    PresetActions,
    ResetPresets,
    Screen,
    Power,
    Tools,
}

impl Row {
    /// Left and right step through a range of values rather than choices.
    fn is_value(self) -> bool {
        matches!(
            self,
            Row::Brightness
                | Row::Volume
                | Row::Tdp
                | Row::Spl
                | Row::Sppt
                | Row::Fppt
                | Row::GpuClockValue
                | Row::FanCurve
                | Row::RgbBrightness
                | Row::RgbBatteryGreen
                | Row::RgbBatteryBlue
                | Row::RgbBatteryYellow
                | Row::Charge
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GamepadStatus {
    Pending,
    Ready,
    Unavailable(String),
}

#[derive(Debug, Clone, PartialEq)]
enum PendingApply {
    Flat(u32),
    Custom(Watts),
}

#[derive(Debug, Clone)]
struct PendingState {
    apply: PendingApply,
    deadline: Instant,
}

#[derive(Debug, Clone)]
struct PendingFan {
    points: [(u8, u8); 8],
    deadline: Instant,
}

#[derive(Debug, Clone)]
struct PendingGpu {
    mhz: u32,
    deadline: Instant,
}

#[derive(Debug, Clone)]
struct PendingRgb {
    enabled: bool,
    color: u32,
    brightness: u8,
    effect: u8,
    deadline: Instant,
}

#[derive(Debug, Clone)]
struct PendingRgbLevels {
    green_at: u8,
    blue_at: u8,
    yellow_at: u8,
    deadline: Instant,
}

#[derive(Debug, Clone)]
struct PendingCharge {
    percent: u8,
    deadline: Instant,
}

#[derive(Debug, Clone)]
struct PowerConfirmation {
    action: PowerAction,
    request_id: u64,
    requested_at: Instant,
    /// Set when the inhibitor list (or its business error) arrives.
    ready_at: Option<Instant>,
    inhibitors: Vec<InhibitorDto>,
    pacman_locked: bool,
}

impl PowerConfirmation {
    /// While waiting for the list the confirmation lasts 2 s; once it arrives
    /// the 5 s deadline starts.
    fn deadline(&self) -> Instant {
        match self.ready_at {
            Some(ready) => ready + POWER_CONFIRM_TIMEOUT,
            None => self.requested_at + POWER_INHIBITOR_WAIT,
        }
    }

    fn is_active(&self, now: Instant) -> bool {
        now < self.deadline()
    }

    fn can_execute(&self, now: Instant) -> bool {
        self.ready_at
            .is_some_and(|ready| now >= ready + POWER_FIRST_PRESS_IGNORE)
            && self.is_active(now)
    }
}

pub struct App {
    pub lang: Lang,
    pub limits: [PowerLimit; 3],
    pub limits_known: bool,
    pub daemon_online: bool,
    pub daemon_error: Option<String>,
    pub presets: Vec<PresetDto>,
    pub active_preset: String,
    pub selected_preset: usize,
    preset_selection_initialized: bool,
    pending_select_preset: Option<String>,
    /// Preset whose deletion waits for a second tap.
    pub confirm_delete: Option<String>,
    /// True while "Restore default presets" waits for a second confirmation tap.
    pub confirm_reset_presets: bool,
    /// 0 = "Add custom", 1 = "Delete preset" inside [`Row::PresetActions`].
    pub preset_action_selected: usize,
    pub profile: Profile,
    /// 0 when the battery has no charge threshold.
    pub charge_limit: u8,
    pub watts: Watts,
    pub tdp_expanded: bool,
    pub tab: Tab,
    pub selected_row: usize,
    pending: Option<PendingState>,
    pub telemetry: Telemetry,
    pub telemetry_seen: bool,
    pub upower_battery: Option<BatteryReading>,
    pub gamepad_status: GamepadStatus,
    /// Monitors connected at launch.
    pub connectors: Vec<String>,
    pub screen: ScreenPref,
    /// `None` when there is no backlight.
    pub brightness: Option<u8>,
    /// `None` when there is no audio sink / `wpctl`.
    pub volume: Option<u8>,
    pub volume_muted: bool,
    pub audio_outputs: Vec<AudioOutput>,
    /// `None` when there is no microphone/source.
    pub mic_muted: Option<bool>,
    pub display: DisplayState,
    display_busy_until: Option<Instant>,
    pub wifi: RadioState,
    pub bluetooth: RadioState,
    pub fan_available: bool,
    pub fan_mode: FanMode,
    pub fan_active: Vec<(u8, u8)>,
    pub fan_custom: [(u8, u8); 8],
    pub fan_selected_point: usize,
    pub fan_editing: bool,
    pending_fan: Option<PendingFan>,
    fan_mode_selected: Option<FanMode>,
    pub cpu_boost_supported: bool,
    pub cpu_boost: bool,
    pub gpu_supported: bool,
    pub gpu_manual: bool,
    pub gpu_clock_mhz: u32,
    pub gpu_min_mhz: u32,
    pub gpu_max_mhz: u32,
    pending_gpu: Option<PendingGpu>,
    gpu_mode_selected: Option<bool>,
    pub rgb_available: bool,
    pub rgb_enabled: bool,
    pub rgb_color: u32,
    pub rgb_effect: u8,
    pub rgb_brightness: u8,
    pub rgb_battery_green: u8,
    pub rgb_battery_blue: u8,
    pub rgb_battery_yellow: u8,
    pending_rgb: Option<PendingRgb>,
    pending_rgb_levels: Option<PendingRgbLevels>,
    pending_charge: Option<PendingCharge>,
    ac_sync_until: Option<Instant>,
    pub boot_sound_supported: bool,
    pub boot_sound: bool,
    pub mcu_powersave_supported: bool,
    pub mcu_powersave: bool,
    pub input_mode_available: bool,
    pub input_mode: InputMode,
    pub ac_enabled: bool,
    pub ac_preset: String,
    pub battery_preset: String,
    /// -1 unknown, 0 on battery, 1 on AC.
    pub ac_on: i8,
    pub power_choice: PowerAction,
    power_confirm: Option<PowerConfirmation>,
    next_power_request_id: u64,
    /// Set when a power command is sent; clears on Done/Error/DaemonError.
    pub power_busy: bool,
    pub power_error: Option<String>,
    /// False when running with a fake sysfs root without `--session-bus`.
    pub power_allowed: bool,
    pub tool_selected: usize,
    pub post_close_action: Option<PostCloseAction>,
    last_brightness_adjust: Option<Instant>,
    last_volume_adjust: Option<Instant>,
    pub notice: Option<String>,
    pub closing: bool,
}

impl Default for App {
    fn default() -> Self {
        Self::new()
    }
}

impl App {
    pub fn new() -> Self {
        let placeholder = PowerLimit {
            current: 15,
            min: 5,
            max: 30,
        };
        Self {
            lang: Lang::En,
            limits: [placeholder; 3],
            limits_known: false,
            daemon_online: false,
            daemon_error: None,
            presets: Vec::new(),
            active_preset: String::new(),
            selected_preset: 0,
            preset_selection_initialized: false,
            pending_select_preset: None,
            confirm_delete: None,
            confirm_reset_presets: false,
            preset_action_selected: 0,
            profile: Profile::Balanced,
            charge_limit: 0,
            watts: Watts::flat(15),
            tdp_expanded: false,
            tab: Tab::Quick,
            selected_row: 0,
            pending: None,
            telemetry: Telemetry::default(),
            telemetry_seen: false,
            upower_battery: None,
            gamepad_status: GamepadStatus::Pending,
            connectors: Vec::new(),
            screen: ScreenPref::default(),
            brightness: None,
            volume: None,
            volume_muted: false,
            audio_outputs: Vec::new(),
            mic_muted: None,
            display: DisplayState::default(),
            display_busy_until: None,
            wifi: RadioState::default(),
            bluetooth: RadioState::default(),
            fan_available: false,
            fan_mode: FanMode::Auto,
            fan_active: Vec::new(),
            fan_custom: default_fan_custom_points(),
            fan_selected_point: 0,
            fan_editing: false,
            pending_fan: None,
            fan_mode_selected: None,
            cpu_boost_supported: false,
            cpu_boost: false,
            gpu_supported: false,
            gpu_manual: false,
            gpu_clock_mhz: 0,
            gpu_min_mhz: 0,
            gpu_max_mhz: 0,
            pending_gpu: None,
            gpu_mode_selected: None,
            rgb_available: false,
            rgb_enabled: false,
            rgb_color: 0xFF_FF_FF,
            rgb_effect: 0,
            rgb_brightness: 50,
            rgb_battery_green: BatteryLevels::default().green_at,
            rgb_battery_blue: BatteryLevels::default().blue_at,
            rgb_battery_yellow: BatteryLevels::default().yellow_at,
            pending_rgb: None,
            pending_rgb_levels: None,
            pending_charge: None,
            ac_sync_until: None,
            boot_sound_supported: false,
            boot_sound: false,
            mcu_powersave_supported: false,
            mcu_powersave: false,
            input_mode_available: false,
            input_mode: InputMode::Gamepad,
            ac_enabled: false,
            ac_preset: String::new(),
            battery_preset: String::new(),
            ac_on: -1,
            power_choice: PowerAction::Suspend,
            power_confirm: None,
            next_power_request_id: 0,
            power_busy: false,
            power_error: None,
            power_allowed: true,
            tool_selected: 0,
            post_close_action: None,
            last_brightness_adjust: None,
            last_volume_adjust: None,
            notice: None,
            closing: false,
        }
    }

    pub fn row_list(&self) -> Vec<Row> {
        match self.tab {
            Tab::Quick => vec![
                Row::InputMode,
                Row::Tools,
                Row::Brightness,
                Row::Volume,
                Row::Wifi,
                Row::Bluetooth,
            ],
            Tab::Performance => {
                let mut rows = vec![Row::Preset, Row::Tdp];
                if self.tdp_expanded {
                    rows.extend([Row::Spl, Row::Sppt, Row::Fppt]);
                }
                rows.extend([Row::Profile, Row::CpuBoost, Row::GpuClock]);
                if self.gpu_manual && self.gpu_supported {
                    rows.push(Row::GpuClockValue);
                }
                rows.push(Row::FanMode);
                if self.fan_mode == FanMode::Custom && self.fan_available {
                    rows.push(Row::FanCurve);
                }
                rows.extend([Row::PresetActions, Row::ResetPresets]);
                rows
            }
            Tab::Media => {
                let mut rows = vec![Row::RefreshRate, Row::Vrr, Row::Rotation];
                if self.display.rotation_pending {
                    rows.push(Row::RotationConfirm);
                }
                rows.extend([Row::Screen, Row::AudioOutput, Row::MicMute]);
                rows
            }
            Tab::Rgb => {
                let mut rows = vec![Row::Rgb];
                if self.rgb_available && self.rgb_enabled {
                    rows.push(Row::RgbEffect);
                    // Rainbow and battery pick their own colors.
                    if self.rgb_effect_uses_color() {
                        rows.push(Row::RgbColor);
                    } else if self.rgb_effect_is_battery() {
                        rows.extend([
                            Row::RgbBatteryGreen,
                            Row::RgbBatteryBlue,
                            Row::RgbBatteryYellow,
                        ]);
                    }
                    rows.push(Row::RgbBrightness);
                }
                rows
            }
            Tab::Power => vec![
                Row::Power,
                Row::Charge,
                Row::AcPolicy,
                Row::AcPreset,
                Row::BatteryPreset,
            ],
            Tab::System => vec![Row::BootSound, Row::McuPowersave],
        }
    }

    /// Scroll position (0..=1) that keeps the focused row on screen: with the
    /// offset at `top / (content - row height)` the row is fully visible in any
    /// viewport at least as tall as itself. Only the active tab's rows count.
    pub fn focus_fraction(&self) -> f32 {
        let preset_lines = self.presets.len().max(1).div_ceil(2) as f32;
        let card_gap = 10.0;
        // Approximate card heights in logical pixels including CARD_GAP (10px),
        // mirroring `ui.rs` ("Floating Glass Blade" layout).
        let height = |row: &Row| {
            let body = match row {
                Row::Brightness | Row::Volume => 108.0,
                Row::AudioOutput => 108.0,
                Row::MicMute | Row::Wifi | Row::Bluetooth | Row::Rgb => 72.0,
                Row::RefreshRate | Row::Vrr => 108.0,
                Row::Rotation => 160.0, // 2x2 grid
                Row::RotationConfirm => 126.0,
                Row::InputMode => 132.0,
                Row::Tools => 108.0,
                Row::Preset => 60.0 + 52.0 * preset_lines,
                Row::Tdp => 164.0,
                Row::Spl | Row::Sppt | Row::Fppt => 104.0,
                Row::Profile | Row::Charge | Row::Screen => 108.0,
                Row::Power => 112.0,
                Row::CpuBoost | Row::BootSound | Row::McuPowersave => 72.0,
                Row::GpuClock => 108.0,
                Row::GpuClockValue => 104.0,
                Row::FanMode => 160.0,   // 2x2 grid
                Row::FanCurve => 296.0,  // graph (74) + 4x2 grid (98) + head + slider (44)
                Row::RgbEffect => 160.0, // 2x2 grid
                Row::RgbColor => 160.0,  // 3x2 grid
                Row::RgbBrightness
                | Row::RgbBatteryGreen
                | Row::RgbBatteryBlue
                | Row::RgbBatteryYellow => 108.0,
                Row::AcPolicy => 72.0,
                Row::AcPreset | Row::BatteryPreset => 96.0,
                Row::PresetActions => 64.0,
                Row::ResetPresets => 112.0,
            };
            body + card_gap
        };
        const TELEMETRY: f32 = 224.0;
        const SCROLL_PAD_V: f32 = 30.0;
        let rows = self.row_list();
        let selected = self.selected_row.min(rows.len() - 1);
        if selected == 0 {
            return 0.0;
        }
        let top: f32 = rows[..selected].iter().map(height).sum::<f32>();
        let mut content: f32 = rows.iter().map(height).sum::<f32>() + SCROLL_PAD_V;
        if self.tab == Tab::System {
            content += TELEMETRY;
        }
        let row = height(&rows[selected]).max(72.0);
        (top / (content - row).max(1.0)).clamp(0.0, 1.0)
    }

    /// Choices for the monitor setting: handheld, active, then external ones.
    pub fn screen_options(&self) -> Vec<ScreenPref> {
        let mut options = vec![ScreenPref::Handheld, ScreenPref::Active];
        options.extend(
            self.connectors
                .iter()
                .filter(|name| !is_builtin(name))
                .map(|name| ScreenPref::Named(name.clone())),
        );
        if !options.contains(&self.screen) {
            options.push(self.screen.clone());
        }
        options
    }

    fn set_screen(&mut self, screen: ScreenPref) -> Vec<IoCommand> {
        if screen == self.screen {
            return Vec::new();
        }
        self.screen = screen.clone();
        vec![IoCommand::SaveScreen(screen)]
    }

    fn cycle_screen(&mut self, delta: i32) -> Vec<IoCommand> {
        let options = self.screen_options();
        let current = options.iter().position(|o| *o == self.screen).unwrap_or(0) as i32;
        let next = (current + delta).rem_euclid(options.len() as i32) as usize;
        self.set_screen(options[next].clone())
    }

    pub fn current_row(&self) -> Row {
        let rows = self.row_list();
        rows[self.selected_row.min(rows.len().saturating_sub(1))]
    }

    pub fn is_active_preset_locked(&self) -> bool {
        is_builtin_preset(&self.active_preset)
    }

    pub fn is_selected_preset_locked(&self) -> bool {
        self.presets
            .get(self.selected_preset)
            .is_some_and(|preset| is_builtin_preset(&preset.name))
    }

    pub fn can_edit_tdp(&self) -> bool {
        self.daemon_online && self.limits_known && !self.is_active_preset_locked()
    }

    pub fn can_edit_profile(&self) -> bool {
        self.daemon_online && !self.is_active_preset_locked()
    }

    /// The single TDP bar spans the sustained limit; boost limits are raised to
    /// their own minimum, so 10 W means 10 / 15 / 15.
    pub fn flat_bounds(&self) -> (u32, u32) {
        self.limit_range(0)
    }

    pub fn flat_value(&self) -> u32 {
        let (lo, hi) = self.flat_bounds();
        self.watts.spl.clamp(lo, hi)
    }

    pub fn limit_range(&self, index: usize) -> (u32, u32) {
        let limit = self.limits[index.min(2)];
        if limit.min <= limit.max {
            (limit.min, limit.max)
        } else {
            (limit.max, limit.min)
        }
    }

    pub fn apply_daemon_state(&mut self, state: DaemonState) {
        self.daemon_online = true;
        self.daemon_error = None;
        self.notice = None;

        for (index, dto) in state.limits.iter().take(3).enumerate() {
            self.limits[index] = PowerLimit {
                current: dto.current,
                min: dto.min,
                max: dto.max,
            };
        }
        self.limits_known = state.limits.len() >= 3;

        self.presets = state.presets;
        self.active_preset = state.active_preset;
        if self.presets.is_empty() {
            self.selected_preset = 0;
        } else if !self.preset_selection_initialized {
            self.preset_selection_initialized = true;
            if let Some(index) = self
                .presets
                .iter()
                .position(|p| !self.active_preset.is_empty() && p.name == self.active_preset)
            {
                self.selected_preset = index;
            } else if let Some(index) = self
                .presets
                .iter()
                .position(|p| !is_builtin_preset(&p.name))
            {
                self.selected_preset = index;
            } else {
                self.selected_preset = 0;
            }
        } else {
            self.selected_preset = self.selected_preset.min(self.presets.len() - 1);
        }
        if let Some(name) = self.pending_select_preset.clone()
            && let Some(index) = self.presets.iter().position(|p| p.name == name)
        {
            self.selected_preset = index;
            self.pending_select_preset = None;
        }

        if let Ok(profile) = state.profile.parse::<Profile>() {
            self.profile = profile;
        }
        if self.pending_charge.is_none() {
            self.charge_limit = state.charge_limit;
        }

        if self.pending.is_none() {
            self.watts = Watts {
                spl: self.limits[0].current,
                sppt: self.limits[1].current,
                fppt: self.limits[2].current,
            };
        } else {
            // Keep the user's unsent edit, but stay inside the daemon's ranges.
            let (lo0, hi0) = self.limit_range(0);
            let (lo1, hi1) = self.limit_range(1);
            let (lo2, hi2) = self.limit_range(2);
            self.watts.spl = self.watts.spl.clamp(lo0, hi0);
            self.watts.sppt = self.watts.sppt.clamp(lo1, hi1);
            self.watts.fppt = self.watts.fppt.clamp(lo2, hi2);
        }
    }

    pub fn set_daemon_error(&mut self, error: String) {
        self.daemon_online = false;
        self.daemon_error = Some(error);
        self.power_confirm = None;
        self.power_busy = false;
    }

    pub fn apply_telemetry(&mut self, telemetry: Telemetry) -> bool {
        let previous = self.telemetry.on_ac;
        let ac_changed =
            matches!((previous, telemetry.on_ac), (Some(old), Some(new)) if old != new);
        if ac_changed {
            self.ac_sync_until = Some(Instant::now() + AC_SYNC_WINDOW);
        }
        self.telemetry = telemetry;
        self.telemetry_seen = true;
        ac_changed
    }

    /// True while the UI should keep pulling daemon state after a power-source
    /// change so the auto-switched preset/profile shows up even if the panel
    /// stayed open during the plug/unplug.
    pub fn wants_ac_state_refresh(&mut self, now: Instant) -> bool {
        match self.ac_sync_until {
            Some(deadline) if now < deadline => true,
            Some(_) => {
                self.ac_sync_until = None;
                false
            }
            None => false,
        }
    }

    pub fn apply_upower_battery(&mut self, reading: Option<BatteryReading>) {
        self.upower_battery = reading;
    }

    fn battery_source(&self) -> BatteryReading {
        if let Some(reading) = self.upower_battery {
            reading
        } else {
            BatteryReading {
                status: self.telemetry.battery_status,
                time_secs: self.telemetry.battery_time_secs,
                watts: self.telemetry.battery_watts,
            }
        }
    }

    pub fn battery_status(&self) -> Option<BatteryStatus> {
        self.battery_source().status
    }

    pub fn battery_time_secs(&self) -> Option<u64> {
        let reading = self.battery_source();
        valid_battery_time_secs(reading.time_secs?, reading.watts)
    }

    /// Low-battery banner level while discharging: `(percent, critical)`.
    pub fn weak_battery(&self) -> Option<(u8, bool)> {
        let percent = self.telemetry.battery_percent?;
        if self.battery_status() != Some(BatteryStatus::Discharging) {
            return None;
        }
        if percent <= 10 {
            Some((percent, true))
        } else if percent <= 20 {
            Some((percent, false))
        } else {
            None
        }
    }

    /// Applies brightness/volume read from outside. A value arriving within
    /// [`ADJUST_SUPPRESS`] of the user's last adjustment does not overwrite the
    /// slider being dragged; availability changes still apply immediately.
    pub fn apply_quick_state(&mut self, state: QuickSnapshot, now: Instant) {
        let suppress_brightness = self
            .last_brightness_adjust
            .is_some_and(|at| now.saturating_duration_since(at) < ADJUST_SUPPRESS);
        if state.brightness.is_none() {
            self.brightness = None;
        } else if !suppress_brightness {
            self.brightness = state.brightness;
        }

        let suppress_volume = self
            .last_volume_adjust
            .is_some_and(|at| now.saturating_duration_since(at) < ADJUST_SUPPRESS);
        if state.volume.is_none() {
            self.volume = None;
            self.volume_muted = false;
        } else if !suppress_volume {
            self.volume = state.volume;
            self.volume_muted = state.volume_muted;
        }

        self.audio_outputs = state.audio_outputs;
        self.mic_muted = state.mic_muted;
        self.display = state.display;
        self.wifi = state.wifi;
        self.bluetooth = state.bluetooth;
    }

    pub fn current_audio_output(&self) -> Option<&AudioOutput> {
        self.audio_outputs
            .iter()
            .find(|output| output.is_default)
            .or_else(|| self.audio_outputs.first())
    }

    pub fn apply_fan_state(&mut self, state: FanStateDto) {
        self.fan_available = state.available;
        self.fan_mode = state.mode.parse::<FanMode>().unwrap_or(FanMode::Auto);
        self.fan_active = state.active_points;
        let custom = fan_points_array(&state.custom_points);
        if self.pending_fan.is_none() {
            self.fan_custom = enforce_fan_safety(custom);
        }
        if self.fan_mode != FanMode::Custom || !self.fan_available {
            self.fan_editing = false;
        }
        if !self.fan_available {
            self.fan_mode_selected = None;
        }
        self.fan_selected_point = self.fan_selected_point.min(7);
        let rows = self.row_list().len();
        if rows > 0 && self.selected_row >= rows {
            self.selected_row = rows - 1;
        }
    }

    pub fn apply_tuning_state(&mut self, state: TuningStateDto) {
        self.cpu_boost_supported = state.cpu_boost_supported;
        self.cpu_boost = state.cpu_boost_supported && state.cpu_boost;
        self.gpu_supported = state.gpu_supported;
        self.gpu_min_mhz = state.gpu_min_mhz;
        self.gpu_max_mhz = state.gpu_max_mhz;
        self.gpu_manual = state.gpu_supported && state.gpu_manual;
        if !state.gpu_supported {
            self.gpu_manual = false;
            self.gpu_clock_mhz = 0;
            self.pending_gpu = None;
            self.gpu_mode_selected = None;
        } else if self.pending_gpu.is_none() {
            self.gpu_clock_mhz = state.gpu_clock_mhz;
        }
        let (lo, hi) = self.gpu_clock_bounds();
        if hi > 0 && lo <= hi {
            self.gpu_clock_mhz = self.gpu_clock_mhz.clamp(lo, hi);
        }
        let rows = self.row_list().len();
        if rows > 0 && self.selected_row >= rows {
            self.selected_row = rows - 1;
        }
    }

    pub fn apply_rgb_state(&mut self, state: RgbStateDto) {
        self.rgb_available = state.available;
        if !state.available {
            self.pending_rgb = None;
            self.pending_rgb_levels = None;
            self.rgb_enabled = false;
        } else {
            if self.pending_rgb.is_none() {
                self.rgb_enabled = state.enabled;
                self.rgb_color = state.color & 0x00FF_FFFF;
                self.rgb_effect = state.effect;
                self.rgb_brightness = state.brightness.clamp(1, 100);
            }
            if self.pending_rgb_levels.is_none() {
                let levels = BatteryLevels {
                    green_at: state.battery_green_at,
                    blue_at: state.battery_blue_at,
                    yellow_at: state.battery_yellow_at,
                }
                .sanitize();
                self.rgb_battery_green = levels.green_at;
                self.rgb_battery_blue = levels.blue_at;
                self.rgb_battery_yellow = levels.yellow_at;
            }
        }
        let rows = self.row_list().len();
        if rows > 0 && self.selected_row >= rows {
            self.selected_row = rows - 1;
        }
    }

    pub fn apply_firmware_state(&mut self, state: FirmwareStateDto) {
        self.boot_sound_supported = state.boot_sound_supported;
        self.boot_sound = state.boot_sound_supported && state.boot_sound;
        self.mcu_powersave_supported = state.mcu_powersave_supported;
        self.mcu_powersave = state.mcu_powersave_supported && state.mcu_powersave;
    }

    pub fn apply_input_mode(&mut self, mode: InputModeDto) {
        self.input_mode_available = mode.available;
        self.input_mode = if mode.available {
            InputMode::parse(&mode.mode).unwrap_or(InputMode::Gamepad)
        } else {
            InputMode::Gamepad
        };
    }

    pub fn apply_ac_policy(&mut self, policy: AcPolicyDto) {
        self.ac_enabled = policy.enabled;
        self.ac_preset = policy.ac_preset;
        self.battery_preset = policy.battery_preset;
        self.ac_on = policy.on_ac.clamp(-1, 1);
    }

    pub fn set_quick_notice(&mut self, notice: String) {
        self.notice = Some(notice);
        // A failed write is followed by the real hardware snapshot; let it
        // through instead of keeping the optimistic drag value.
        self.last_brightness_adjust = None;
        self.last_volume_adjust = None;
    }

    fn live_power_confirm(&self, now: Instant) -> Option<&PowerConfirmation> {
        self.power_confirm
            .as_ref()
            .filter(|confirm| confirm.is_active(now))
    }

    pub fn apply_power_inhibitors(
        &mut self,
        request_id: u64,
        inhibitors: Vec<InhibitorDto>,
        pacman_locked: bool,
        now: Instant,
    ) {
        self.expire_power_confirm(now);
        if let Some(confirm) = &mut self.power_confirm
            && confirm.request_id == request_id
            && confirm.ready_at.is_none()
        {
            confirm.inhibitors = inhibitors;
            confirm.pacman_locked = pacman_locked;
            confirm.ready_at = Some(now);
        }
    }

    /// A business error from the inhibitor lookup cancels only its own
    /// confirmation; a late error from an old request is ignored.
    pub fn set_power_inhibitor_error(&mut self, request_id: u64, error: String, now: Instant) {
        self.expire_power_confirm(now);
        if self
            .live_power_confirm(now)
            .is_some_and(|confirm| confirm.request_id == request_id)
        {
            self.set_power_error(error);
        }
    }

    pub fn power_confirmation(&self, now: Instant) -> Option<PowerAction> {
        self.live_power_confirm(now).map(|confirm| confirm.action)
    }

    pub fn power_inhibitor_lines(&self, now: Instant) -> Vec<String> {
        let Some(confirm) = self.live_power_confirm(now) else {
            return Vec::new();
        };
        if confirm.ready_at.is_none() {
            return Vec::new();
        }
        inhibitor_lines(&confirm.inhibitors, confirm.action)
    }

    pub fn power_updating(&self, now: Instant) -> bool {
        self.live_power_confirm(now)
            .filter(|confirm| confirm.ready_at.is_some())
            .is_some_and(|confirm| {
                confirm.pacman_locked || confirm.inhibitors.iter().any(is_update_inhibitor)
            })
    }

    pub fn set_power_error(&mut self, error: String) {
        self.power_error = Some(error);
        self.power_confirm = None;
        self.power_busy = false;
    }

    /// The power action succeeded; never leave the buttons locked.
    pub fn power_done(&mut self) {
        self.power_busy = false;
        self.power_confirm = None;
    }

    fn expire_power_confirm(&mut self, now: Instant) {
        if self.power_confirm.is_some() && self.live_power_confirm(now).is_none() {
            self.power_confirm = None;
        }
    }

    fn cycle_power_choice(&mut self, delta: i32) {
        if self.power_busy {
            return;
        }
        let len = PowerAction::ALL.len() as i32;
        let current = PowerAction::ALL
            .iter()
            .position(|action| *action == self.power_choice)
            .unwrap_or(0) as i32;
        let next = (current + delta).rem_euclid(len) as usize;
        self.power_choice = PowerAction::ALL[next];
        self.power_confirm = None;
    }

    fn select_power_row(&mut self) {
        self.tab = Tab::Power;
        if let Some(index) = self.row_list().iter().position(|row| *row == Row::Power) {
            self.selected_row = index;
        }
    }

    fn switch_tab(&mut self, tab: Tab) {
        if self.tab != tab {
            self.tab = tab;
            self.selected_row = 0;
            self.drop_unapplied_selection();
        }
        self.confirm_delete = None;
        self.confirm_reset_presets = false;
        self.power_confirm = None;
        self.fan_editing = false;
    }

    fn drop_unapplied_selection(&mut self) {
        self.fan_mode_selected = None;
        self.gpu_mode_selected = None;
    }

    pub fn selected_fan_mode(&self) -> FanMode {
        self.fan_mode_selected.unwrap_or(self.fan_mode)
    }

    pub fn selected_gpu_lock(&self) -> bool {
        self.gpu_mode_selected.unwrap_or(self.gpu_manual)
    }

    fn set_fan_mode(&mut self, mode: FanMode) -> Vec<IoCommand> {
        self.fan_mode_selected = None;
        if !self.daemon_online {
            self.warn(self.lang.strings().warn_daemon_offline);
            return Vec::new();
        }
        if !self.fan_available {
            self.warn(self.lang.strings().warn_fan_unsupported);
            return Vec::new();
        }
        if mode == self.fan_mode {
            return Vec::new();
        }
        self.pending_fan = None;
        self.fan_mode = mode;
        if mode != FanMode::Custom {
            self.fan_editing = false;
        }
        vec![IoCommand::SetFanMode(mode)]
    }

    fn select_fan_mode(&mut self, delta: i32) -> Vec<IoCommand> {
        if !self.daemon_online {
            self.warn(self.lang.strings().warn_daemon_offline);
            return Vec::new();
        }
        if !self.fan_available {
            self.warn(self.lang.strings().warn_fan_unsupported);
            return Vec::new();
        }
        let current = self.fan_mode;
        let position = FanMode::ALL
            .iter()
            .position(|mode| *mode == current)
            .unwrap_or(0) as i32;
        let len = FanMode::ALL.len() as i32;
        let next = FanMode::ALL[((position + delta).rem_euclid(len)) as usize];
        self.set_fan_mode(next)
    }

    fn apply_selected_fan_mode(&mut self) -> Vec<IoCommand> {
        self.select_fan_mode(1)
    }

    fn clamp_fan_point(&self, index: usize, pct: u8) -> u8 {
        let (temp, _) = self.fan_custom[index];
        let floor = fan_safety_floor(temp);
        let prev = if index > 0 {
            self.fan_custom[index - 1].1
        } else {
            deckpanel_core::FAN_MIN_PCT
        };
        let next = if index < 7 {
            self.fan_custom[index + 1].1
        } else {
            100
        };
        let lo = floor.max(prev);
        let hi = next.max(lo).min(100);
        pct.min(100).clamp(lo, hi)
    }

    fn set_fan_point(&mut self, index: usize, pct: i32, now: Instant) -> Vec<IoCommand> {
        if !self.daemon_online {
            self.warn(self.lang.strings().warn_daemon_offline);
            return Vec::new();
        }
        if !self.fan_available {
            self.warn(self.lang.strings().warn_fan_unsupported);
            return Vec::new();
        }
        if index >= 8 || self.fan_mode != FanMode::Custom {
            return Vec::new();
        }
        let pct = pct.clamp(0, 100) as u8;
        let value = self.clamp_fan_point(index, pct);
        self.fan_selected_point = index;
        if self.fan_custom[index].1 == value {
            return Vec::new();
        }
        self.fan_custom[index].1 = value;
        self.fan_custom = enforce_fan_safety(self.fan_custom);
        self.pending_fan = Some(PendingFan {
            points: self.fan_custom,
            deadline: now + DEBOUNCE,
        });
        Vec::new()
    }

    fn cycle_fan_point(&mut self, delta: i32) -> Vec<IoCommand> {
        if !self.daemon_online || !self.fan_available || self.fan_mode != FanMode::Custom {
            return Vec::new();
        }
        let next = (self.fan_selected_point as i32 + delta).clamp(0, 7);
        self.fan_selected_point = next as usize;
        Vec::new()
    }

    pub fn gpu_clock_bounds(&self) -> (u32, u32) {
        if self.gpu_min_mhz <= self.gpu_max_mhz {
            (self.gpu_min_mhz, self.gpu_max_mhz)
        } else {
            (self.gpu_max_mhz, self.gpu_min_mhz)
        }
    }

    fn set_cpu_boost(&mut self, enabled: bool) -> Vec<IoCommand> {
        if !self.daemon_online {
            self.warn(self.lang.strings().warn_daemon_offline);
            return Vec::new();
        }
        if !self.cpu_boost_supported {
            self.warn(self.lang.strings().warn_cpu_boost_unsupported);
            return Vec::new();
        }
        if self.cpu_boost == enabled {
            return Vec::new();
        }
        self.cpu_boost = enabled;
        vec![IoCommand::SetCpuBoost(enabled)]
    }

    fn set_gpu_mode(&mut self, lock: bool, _now: Instant) -> Vec<IoCommand> {
        self.gpu_mode_selected = None;
        if !self.daemon_online {
            self.warn(self.lang.strings().warn_daemon_offline);
            return Vec::new();
        }
        if !self.gpu_supported {
            self.warn(self.lang.strings().warn_gpu_unsupported);
            return Vec::new();
        }
        if self.gpu_manual == lock {
            return Vec::new();
        }
        if lock {
            let (lo, hi) = self.gpu_clock_bounds();
            if hi == 0 || lo > hi {
                self.warn(self.lang.strings().warn_gpu_range_unreadable);
                return Vec::new();
            }
            let value = if self.gpu_manual {
                self.gpu_clock_mhz.clamp(lo, hi)
            } else {
                // Enabling the lock from Auto starts in the middle of the range.
                let mid = lo + (hi - lo) / 2;
                let snapped = ((mid + 25) / 50) * 50;
                snapped.clamp(lo, hi)
            };
            self.gpu_manual = true;
            self.gpu_clock_mhz = value;
            self.pending_gpu = None;
            vec![IoCommand::SetGpuClock(value)]
        } else {
            self.gpu_manual = false;
            self.pending_gpu = None;
            vec![IoCommand::SetGpuClock(0)]
        }
    }

    fn select_gpu_mode(&mut self, delta: i32, now: Instant) -> Vec<IoCommand> {
        let lock = delta > 0;
        self.set_gpu_mode(lock, now)
    }

    fn apply_selected_gpu_mode(&mut self, now: Instant) -> Vec<IoCommand> {
        self.set_gpu_mode(!self.gpu_manual, now)
    }

    fn set_gpu_clock(&mut self, mhz: u32, now: Instant) -> Vec<IoCommand> {
        if !self.daemon_online {
            self.warn(self.lang.strings().warn_daemon_offline);
            return Vec::new();
        }
        if !self.gpu_supported {
            self.warn(self.lang.strings().warn_gpu_unsupported);
            return Vec::new();
        }
        if !self.gpu_manual {
            return Vec::new();
        }
        let (lo, hi) = self.gpu_clock_bounds();
        if hi == 0 || lo > hi {
            self.warn(self.lang.strings().warn_gpu_range_unreadable);
            return Vec::new();
        }
        let value = mhz.clamp(lo, hi);
        if self.gpu_clock_mhz == value {
            return Vec::new();
        }
        self.gpu_clock_mhz = value;
        self.pending_gpu = Some(PendingGpu {
            mhz: value,
            deadline: now + DEBOUNCE,
        });
        Vec::new()
    }

    fn nudge_gpu_clock(&mut self, delta: i32, now: Instant) -> Vec<IoCommand> {
        if !self.gpu_supported {
            return Vec::new();
        }
        let (lo, hi) = self.gpu_clock_bounds();
        if hi == 0 || lo > hi {
            return Vec::new();
        }
        let next = clamp_delta(self.gpu_clock_mhz, delta, lo, hi);
        self.set_gpu_clock(next, now)
    }

    fn ac_preset_options(&self) -> Vec<String> {
        let mut options = vec![String::new()];
        options.extend(self.presets.iter().map(|preset| preset.name.clone()));
        for current in [&self.ac_preset, &self.battery_preset] {
            if !current.is_empty() && !options.contains(current) {
                options.push(current.clone());
            }
        }
        options
    }

    fn require_rgb(&mut self) -> bool {
        if !self.daemon_online {
            self.warn(self.lang.strings().warn_daemon_offline);
            false
        } else if !self.rgb_available {
            self.warn(self.lang.strings().warn_rgb_missing);
            false
        } else {
            true
        }
    }

    fn rgb_command(&mut self) -> Vec<IoCommand> {
        self.pending_rgb = None;
        vec![IoCommand::SetRgb {
            enabled: self.rgb_enabled,
            color: self.rgb_color,
            brightness: self.rgb_brightness,
            effect: self.rgb_effect,
        }]
    }

    pub fn rgb_effect_uses_color(&self) -> bool {
        RgbEffect::from_u8(self.rgb_effect).is_none_or(RgbEffect::uses_color)
    }

    pub fn rgb_effect_is_battery(&self) -> bool {
        RgbEffect::from_u8(self.rgb_effect) == Some(RgbEffect::Battery)
    }

    pub fn rgb_battery_levels(&self) -> BatteryLevels {
        BatteryLevels {
            green_at: self.rgb_battery_green,
            blue_at: self.rgb_battery_blue,
            yellow_at: self.rgb_battery_yellow,
        }
        .sanitize()
    }

    fn clamp_selected_row(&mut self) {
        let rows = self.row_list().len();
        if rows > 0 && self.selected_row >= rows {
            self.selected_row = rows - 1;
        }
    }

    fn set_rgb_effect(&mut self, effect: u8) -> Vec<IoCommand> {
        if !self.require_rgb() || (self.rgb_effect == effect && self.pending_rgb.is_none()) {
            return Vec::new();
        }
        self.rgb_effect = effect;
        self.clamp_selected_row();
        self.rgb_command()
    }

    fn cycle_rgb_effect(&mut self, delta: i32) -> Vec<IoCommand> {
        let len = RgbEffect::ALL.len() as i32;
        let next = (i32::from(self.rgb_effect) + delta).rem_euclid(len);
        self.set_rgb_effect(next as u8)
    }

    fn set_rgb_enabled(&mut self, enabled: bool) -> Vec<IoCommand> {
        if !self.require_rgb() {
            return Vec::new();
        }
        if self.rgb_enabled == enabled && self.pending_rgb.is_none() {
            return Vec::new();
        }
        self.rgb_enabled = enabled;
        self.clamp_selected_row();
        self.rgb_command()
    }

    fn set_rgb_color(&mut self, color: u32) -> Vec<IoCommand> {
        if !self.require_rgb() {
            return Vec::new();
        }
        let color = color & 0x00FF_FFFF;
        if self.rgb_color == color && self.pending_rgb.is_none() {
            return Vec::new();
        }
        self.rgb_color = color;
        self.rgb_command()
    }

    fn cycle_rgb_color(&mut self, delta: i32) -> Vec<IoCommand> {
        let current = RGB_PRESET_COLORS
            .iter()
            .position(|color| *color == self.rgb_color)
            .unwrap_or(if delta < 0 {
                0
            } else {
                RGB_PRESET_COLORS.len() - 1
            }) as i32;
        let len = RGB_PRESET_COLORS.len() as i32;
        let next = RGB_PRESET_COLORS[((current + delta).rem_euclid(len)) as usize];
        self.set_rgb_color(next)
    }

    fn set_rgb_brightness(&mut self, brightness: u8, now: Instant) -> Vec<IoCommand> {
        if !self.require_rgb() {
            return Vec::new();
        }
        let brightness = brightness.clamp(1, 100);
        self.rgb_brightness = brightness;
        self.pending_rgb = Some(PendingRgb {
            enabled: self.rgb_enabled,
            color: self.rgb_color,
            brightness,
            effect: self.rgb_effect,
            deadline: now + DEBOUNCE,
        });
        Vec::new()
    }

    fn nudge_rgb_brightness(&mut self, delta: i32, now: Instant) -> Vec<IoCommand> {
        let mut value = i32::from(self.rgb_brightness) + delta;
        value = value.clamp(1, 100);
        self.set_rgb_brightness(value as u8, now)
    }

    fn set_rgb_battery_channel(&mut self, channel: u8, value: u8, now: Instant) -> Vec<IoCommand> {
        if !self.require_rgb() {
            return Vec::new();
        }
        let levels = self.rgb_battery_levels();
        let (lo, hi) = match channel {
            0 => (levels.blue_at + 1, 100),
            1 => (levels.yellow_at + 1, levels.green_at - 1),
            _ => (1, levels.blue_at - 1),
        };
        let value = value.clamp(lo, hi);
        let mut next = levels;
        match channel {
            0 => next.green_at = value,
            1 => next.blue_at = value,
            _ => next.yellow_at = value,
        }
        let next = next.sanitize();
        if next == levels && self.pending_rgb_levels.is_none() {
            return Vec::new();
        }
        self.rgb_battery_green = next.green_at;
        self.rgb_battery_blue = next.blue_at;
        self.rgb_battery_yellow = next.yellow_at;
        self.pending_rgb_levels = Some(PendingRgbLevels {
            green_at: next.green_at,
            blue_at: next.blue_at,
            yellow_at: next.yellow_at,
            deadline: now + DEBOUNCE,
        });
        Vec::new()
    }

    fn nudge_rgb_battery(&mut self, channel: u8, delta: i32, now: Instant) -> Vec<IoCommand> {
        let current = match channel {
            0 => self.rgb_battery_green,
            1 => self.rgb_battery_blue,
            _ => self.rgb_battery_yellow,
        };
        let next = (i32::from(current) + delta).clamp(1, 100) as u8;
        self.set_rgb_battery_channel(channel, next, now)
    }

    fn set_boot_sound(&mut self, enabled: bool) -> Vec<IoCommand> {
        if !self.daemon_online {
            self.warn(self.lang.strings().warn_daemon_offline);
            return Vec::new();
        }
        if !self.boot_sound_supported {
            self.warn(self.lang.strings().warn_boot_sound_unsupported);
            return Vec::new();
        }
        if self.boot_sound == enabled {
            return Vec::new();
        }
        self.boot_sound = enabled;
        vec![IoCommand::SetFirmware(FirmwareOption::BootSound, enabled)]
    }

    fn set_mcu_powersave(&mut self, enabled: bool) -> Vec<IoCommand> {
        if !self.daemon_online {
            self.warn(self.lang.strings().warn_daemon_offline);
            return Vec::new();
        }
        if !self.mcu_powersave_supported {
            self.warn(self.lang.strings().warn_mcu_powersave_unsupported);
            return Vec::new();
        }
        if self.mcu_powersave == enabled {
            return Vec::new();
        }
        self.mcu_powersave = enabled;
        vec![IoCommand::SetFirmware(
            FirmwareOption::McuPowersave,
            enabled,
        )]
    }

    fn set_input_mode(&mut self, mode: InputMode) -> Vec<IoCommand> {
        if !self.daemon_online {
            self.warn(self.lang.strings().warn_daemon_offline);
            return Vec::new();
        }
        if !self.input_mode_available {
            self.warn(self.lang.strings().warn_input_mode_unsupported);
            return Vec::new();
        }
        if self.input_mode == mode {
            return Vec::new();
        }
        self.input_mode = mode;
        vec![IoCommand::SetInputMode(mode)]
    }

    fn cycle_input_mode(&mut self, delta: i32) -> Vec<IoCommand> {
        self.set_input_mode(self.input_mode.cycle(delta))
    }

    fn toggle_steam_fps(&mut self) -> Vec<IoCommand> {
        if !self.daemon_online {
            self.warn(self.lang.strings().warn_daemon_offline);
            return Vec::new();
        }
        self.request_close_with(PostCloseAction::ToggleSteamFps)
    }

    fn set_ac_enabled(&mut self, enabled: bool) -> Vec<IoCommand> {
        if !self.daemon_online {
            self.warn(self.lang.strings().warn_daemon_offline);
            return Vec::new();
        }
        if self.ac_enabled == enabled {
            return Vec::new();
        }
        self.ac_enabled = enabled;
        vec![IoCommand::SetAcPolicy {
            enabled,
            ac_preset: self.ac_preset.clone(),
            battery_preset: self.battery_preset.clone(),
        }]
    }

    fn cycle_ac_preset(&mut self, for_ac: bool, delta: i32) -> Vec<IoCommand> {
        if !self.daemon_online {
            self.warn(self.lang.strings().warn_daemon_offline);
            return Vec::new();
        }
        let options = self.ac_preset_options();
        let current_name = if for_ac {
            &self.ac_preset
        } else {
            &self.battery_preset
        };
        let current = options
            .iter()
            .position(|name| name == current_name)
            .unwrap_or(0) as i32;
        let len = options.len() as i32;
        let chosen = options[((current + delta).rem_euclid(len)) as usize].clone();
        if for_ac {
            self.ac_preset = chosen;
        } else {
            self.battery_preset = chosen;
        }
        vec![IoCommand::SetAcPolicy {
            enabled: self.ac_enabled,
            ac_preset: self.ac_preset.clone(),
            battery_preset: self.battery_preset.clone(),
        }]
    }

    fn start_power_confirmation(&mut self, action: PowerAction, now: Instant) -> Vec<IoCommand> {
        self.next_power_request_id = self.next_power_request_id.wrapping_add(1);
        if self.next_power_request_id == 0 {
            self.next_power_request_id = 1;
        }
        let request_id = self.next_power_request_id;
        self.power_confirm = Some(PowerConfirmation {
            action,
            request_id,
            requested_at: now,
            ready_at: None,
            inhibitors: Vec::new(),
            pacman_locked: false,
        });
        vec![IoCommand::ListInhibitors(request_id)]
    }

    fn press_power(&mut self, action: PowerAction, now: Instant) -> Vec<IoCommand> {
        if self.power_busy {
            return Vec::new();
        }
        self.power_error = None;
        self.select_power_row();
        if !self.power_allowed {
            self.warn(self.lang.strings().warn_power_blocked_fake_sysfs);
            return Vec::new();
        }
        if !self.daemon_online {
            self.warn(self.lang.strings().warn_daemon_offline);
            return Vec::new();
        }
        self.expire_power_confirm(now);
        if action != self.power_choice {
            self.power_choice = action;
            return self.start_power_confirmation(action, now);
        }
        if let Some(confirm) = self.live_power_confirm(now)
            && confirm.action == action
        {
            if !confirm.can_execute(now) {
                return Vec::new();
            }
            self.power_confirm = None;
            return self.execute_power(action);
        }
        self.start_power_confirmation(action, now)
    }

    fn execute_power(&mut self, action: PowerAction) -> Vec<IoCommand> {
        let mut commands = self.flush_pending();
        commands.push(IoCommand::Power(action));
        self.power_busy = true;
        commands
    }

    fn set_brightness(&mut self, percent: u8, now: Instant) -> Vec<IoCommand> {
        let Some(current) = self.brightness else {
            return Vec::new();
        };
        let percent = percent.clamp(1, 100);
        if percent == current {
            return Vec::new();
        }
        self.brightness = Some(percent);
        self.last_brightness_adjust = Some(now);
        vec![IoCommand::Quick(QuickCommand::SetBrightness(percent))]
    }

    fn nudge_brightness(&mut self, delta: i32, now: Instant) -> Vec<IoCommand> {
        let Some(current) = self.brightness else {
            return Vec::new();
        };
        let next = clamp_delta(u32::from(current), delta, 1, 100) as u8;
        self.set_brightness(next, now)
    }

    fn set_volume(&mut self, percent: u8, now: Instant) -> Vec<IoCommand> {
        let Some(current) = self.volume else {
            return Vec::new();
        };
        let percent = percent.min(100);
        if percent == current {
            return Vec::new();
        }
        self.volume = Some(percent);
        self.last_volume_adjust = Some(now);
        vec![IoCommand::Quick(QuickCommand::SetVolume(percent))]
    }

    fn nudge_volume(&mut self, delta: i32, now: Instant) -> Vec<IoCommand> {
        let Some(current) = self.volume else {
            return Vec::new();
        };
        let next = clamp_delta(u32::from(current), delta, 0, 100) as u8;
        self.set_volume(next, now)
    }

    fn toggle_mute(&mut self, now: Instant) -> Vec<IoCommand> {
        if self.volume.is_none() {
            return Vec::new();
        }
        let muted = !self.volume_muted;
        self.volume_muted = muted;
        self.last_volume_adjust = Some(now);
        vec![IoCommand::Quick(QuickCommand::SetMute(muted))]
    }

    fn cycle_audio_output(&mut self, delta: i32) -> Vec<IoCommand> {
        if self.audio_outputs.len() <= 1 {
            return Vec::new();
        }
        let len = self.audio_outputs.len() as i32;
        let current = self
            .audio_outputs
            .iter()
            .position(|output| output.is_default)
            .unwrap_or(0) as i32;
        let next = (current + delta).rem_euclid(len) as usize;
        let id = self.audio_outputs[next].id;
        for (index, output) in self.audio_outputs.iter_mut().enumerate() {
            output.is_default = index == next;
        }
        vec![IoCommand::Quick(QuickCommand::SetAudioOutput(id))]
    }

    fn set_mic_muted(&mut self, muted: bool) -> Vec<IoCommand> {
        if self.mic_muted.is_none() || self.mic_muted == Some(muted) {
            return Vec::new();
        }
        self.mic_muted = Some(muted);
        vec![IoCommand::Quick(QuickCommand::SetMicMute(muted))]
    }

    pub fn display_busy(&self, now: Instant) -> bool {
        self.display_busy_until.is_some_and(|until| now < until)
    }

    fn set_refresh_rate(&mut self, hz: u32, now: Instant) -> Vec<IoCommand> {
        if !self.display.available
            || !self.display.hz_available(hz)
            || self.display_busy(now)
            || self.display.is_current_hz(hz)
        {
            return Vec::new();
        }
        self.display_busy_until = Some(now + DISPLAY_TRANSITION);
        vec![IoCommand::Quick(QuickCommand::SetRefreshRate(hz))]
    }

    fn toggle_refresh_rate(&mut self, now: Instant) -> Vec<IoCommand> {
        let target = if self.display.is_current_hz(60) {
            120
        } else {
            60
        };
        self.set_refresh_rate(target, now)
    }

    fn set_vrr(&mut self, policy: VrrPolicy, now: Instant) -> Vec<IoCommand> {
        if !self.display.available
            || !self.display.vrr_supported
            || self.display_busy(now)
            || self.display.vrr == Some(policy)
        {
            return Vec::new();
        }
        self.display.vrr = Some(policy);
        self.display_busy_until = Some(now + DISPLAY_TRANSITION);
        vec![IoCommand::Quick(QuickCommand::SetVrr(policy))]
    }

    fn cycle_vrr(&mut self, delta: i32, now: Instant) -> Vec<IoCommand> {
        let current = self
            .display
            .vrr
            .and_then(|policy| VrrPolicy::ALL.iter().position(|p| *p == policy))
            .unwrap_or(0) as i32;
        let len = VrrPolicy::ALL.len() as i32;
        let next = (current + delta).rem_euclid(len) as usize;
        self.set_vrr(VrrPolicy::ALL[next], now)
    }

    fn set_rotation(&mut self, rotation: Rotation, now: Instant) -> Vec<IoCommand> {
        if !self.display.available || self.display.rotation.is_none() {
            self.warn(self.lang.strings().warn_rotation_unsupported);
            return Vec::new();
        }
        if self.display_busy(now) {
            return Vec::new();
        }
        if self.display.rotation == Some(rotation) && !self.display.rotation_pending {
            return Vec::new();
        }
        self.display.rotation = Some(rotation);
        self.display.rotation_pending = true;
        self.display_busy_until = Some(now + DISPLAY_TRANSITION);
        vec![IoCommand::Quick(QuickCommand::SetRotation(rotation))]
    }

    fn confirm_rotation(&mut self) -> Vec<IoCommand> {
        if !self.display.rotation_pending {
            return Vec::new();
        }
        self.display.rotation_pending = false;
        vec![IoCommand::Quick(QuickCommand::ConfirmRotation)]
    }

    fn set_wifi(&mut self, enabled: bool) -> Vec<IoCommand> {
        if !self.wifi.available {
            return Vec::new();
        }
        if self.wifi.hardware_blocked {
            if enabled {
                self.warn(self.lang.strings().warn_wifi_hardware_blocked);
            }
            return Vec::new();
        }
        if self.wifi.busy || self.wifi.enabled == enabled {
            return Vec::new();
        }
        vec![IoCommand::Quick(QuickCommand::SetWifi(enabled))]
    }

    fn set_bluetooth(&mut self, enabled: bool) -> Vec<IoCommand> {
        if !self.bluetooth.available {
            return Vec::new();
        }
        if self.bluetooth.hardware_blocked {
            if enabled {
                self.warn(self.lang.strings().warn_bluetooth_hardware_blocked);
            }
            return Vec::new();
        }
        if self.bluetooth.busy || self.bluetooth.enabled == enabled {
            return Vec::new();
        }
        vec![IoCommand::Quick(QuickCommand::SetBluetooth(enabled))]
    }

    pub fn handle_input_ready(&mut self, result: Result<(), String>) -> Vec<IoCommand> {
        match result {
            Ok(()) => {
                self.gamepad_status = GamepadStatus::Ready;
                if self.closing || self.power_busy {
                    Vec::new()
                } else {
                    vec![IoCommand::EnableIntercept]
                }
            }
            Err(error) => {
                self.gamepad_status = GamepadStatus::Unavailable(error);
                Vec::new()
            }
        }
    }

    pub fn request_close(&mut self) -> Vec<IoCommand> {
        if self.closing {
            return Vec::new();
        }
        self.closing = true;
        // An edit still waiting for its debounce must not be lost.
        let mut commands = self.flush_pending();
        commands.push(IoCommand::Shutdown);
        commands
    }

    fn request_close_with(&mut self, action: PostCloseAction) -> Vec<IoCommand> {
        if self.closing {
            return Vec::new();
        }
        self.post_close_action = Some(action);
        self.request_close()
    }

    fn warn(&mut self, message: impl Into<String>) {
        self.notice = Some(message.into());
    }

    pub fn handle_ui(&mut self, action: UiAction, now: Instant) -> Vec<IoCommand> {
        self.expire_power_confirm(now);
        if action != UiAction::DeletePreset {
            self.confirm_delete = None;
        }
        if action != UiAction::ResetDefaultPresets {
            self.confirm_reset_presets = false;
        }
        if !matches!(action, UiAction::PowerPress(_)) {
            self.power_confirm = None;
        }
        match action {
            UiAction::SelectTab(tab) => {
                self.switch_tab(tab);
                Vec::new()
            }
            UiAction::ApplyPreset(index) => {
                if let Some(preset) = self.presets.get(index).cloned() {
                    self.selected_preset = index;
                    if !self.daemon_online {
                        self.warn(self.lang.strings().warn_daemon_offline);
                        return Vec::new();
                    }
                    // The preset replaces any edit that has not been sent yet.
                    self.pending = None;
                    vec![IoCommand::ApplyPreset(preset.name)]
                } else {
                    Vec::new()
                }
            }
            UiAction::ToggleExpand => {
                self.tdp_expanded = !self.tdp_expanded;
                Vec::new()
            }
            UiAction::SetFlat(value) => {
                if !self.require_tdp_edit() {
                    return Vec::new();
                }
                self.set_flat(value, now);
                Vec::new()
            }
            UiAction::NudgeFlat(delta) => {
                if !self.require_tdp_edit() {
                    return Vec::new();
                }
                self.nudge_flat(delta, now);
                Vec::new()
            }
            UiAction::SetLimit(index, value) => {
                if !self.require_tdp_edit() || index >= 3 {
                    return Vec::new();
                }
                self.set_limit_value(index, value, now);
                Vec::new()
            }
            UiAction::NudgeLimit(index, delta) => {
                if !self.require_tdp_edit() || index >= 3 {
                    return Vec::new();
                }
                self.nudge_limit(index, delta, now);
                Vec::new()
            }
            UiAction::SetProfile(profile) => self.set_profile(profile),
            UiAction::SetCharge(percent) => self.set_charge(percent, now),
            UiAction::AddPreset => self.add_preset(),
            UiAction::DeletePreset => self.delete_selected_preset(),
            UiAction::ResetDefaultPresets => self.reset_default_presets(),
            UiAction::SetScreen(screen) => self.set_screen(screen),
            UiAction::SetBrightness(percent) => self.set_brightness(percent, now),
            UiAction::SetVolume(percent) => self.set_volume(percent, now),
            UiAction::ToggleMute => self.toggle_mute(now),
            UiAction::CycleAudioOutput(delta) => self.cycle_audio_output(delta),
            UiAction::SetMicMute(muted) => self.set_mic_muted(muted),
            UiAction::SetRefreshRate(hz) => self.set_refresh_rate(hz, now),
            UiAction::SetVrr(policy) => self.set_vrr(policy, now),
            UiAction::SetRotation(rotation) => self.set_rotation(rotation, now),
            UiAction::ConfirmRotation => self.confirm_rotation(),
            UiAction::OpenVirtualKeyboard => {
                self.request_close_with(PostCloseAction::VirtualKeyboard)
            }
            UiAction::TakeScreenshot => self.request_close_with(PostCloseAction::Screenshot),
            UiAction::SetWifi(enabled) => self.set_wifi(enabled),
            UiAction::SetBluetooth(enabled) => self.set_bluetooth(enabled),
            UiAction::SetFanMode(mode) => self.set_fan_mode(mode),
            UiAction::SelectFanPoint(index) => {
                if self.fan_available && self.fan_mode == FanMode::Custom && index < 8 {
                    self.fan_selected_point = index;
                }
                Vec::new()
            }
            UiAction::SetFanPoint(index, pct) => self.set_fan_point(index, i32::from(pct), now),
            UiAction::SetCpuBoost(enabled) => self.set_cpu_boost(enabled),
            UiAction::SetGpuMode(lock) => self.set_gpu_mode(lock, now),
            UiAction::SetGpuClock(mhz) => self.set_gpu_clock(mhz, now),
            UiAction::NudgeGpuClock(delta) => self.nudge_gpu_clock(delta, now),
            UiAction::SetRgbEnabled(enabled) => self.set_rgb_enabled(enabled),
            UiAction::SetRgbColor(color) => self.set_rgb_color(color),
            UiAction::SetRgbEffect(effect) => self.set_rgb_effect(effect),
            UiAction::SetRgbBrightness(brightness) => self.set_rgb_brightness(brightness, now),
            UiAction::SetRgbBatteryGreen(value) => self.set_rgb_battery_channel(0, value, now),
            UiAction::SetRgbBatteryBlue(value) => self.set_rgb_battery_channel(1, value, now),
            UiAction::SetRgbBatteryYellow(value) => self.set_rgb_battery_channel(2, value, now),
            UiAction::SetBootSound(enabled) => self.set_boot_sound(enabled),
            UiAction::SetMcuPowersave(enabled) => self.set_mcu_powersave(enabled),
            UiAction::SetInputMode(mode) => self.set_input_mode(mode),
            UiAction::ToggleSteamFps => self.toggle_steam_fps(),
            UiAction::SetAcEnabled(enabled) => self.set_ac_enabled(enabled),
            UiAction::CycleAcPreset(for_ac, delta) => self.cycle_ac_preset(for_ac, delta),
            UiAction::PowerPress(action) => self.press_power(action, now),
            UiAction::Refresh => vec![IoCommand::RefreshState],
        }
    }

    fn require_tdp_edit(&mut self) -> bool {
        if !self.daemon_online {
            self.warn(self.lang.strings().warn_daemon_offline);
            false
        } else if !self.limits_known {
            self.warn(self.lang.strings().warn_tdp_limits_unknown);
            false
        } else if self.is_active_preset_locked() {
            self.warn(self.lang.strings().warn_preset_locked);
            false
        } else {
            true
        }
    }

    fn clamp_limit(&self, index: usize, value: u32) -> u32 {
        let (lo, hi) = self.limit_range(index);
        value.clamp(lo, hi)
    }

    fn flat_watts(&self, value: u32) -> Watts {
        Watts {
            spl: self.clamp_limit(0, value),
            sppt: self.clamp_limit(1, value),
            fppt: self.clamp_limit(2, value),
        }
    }

    fn set_flat(&mut self, value: u32, now: Instant) {
        let (lo, hi) = self.flat_bounds();
        let value = value.clamp(lo, hi);
        self.watts = self.flat_watts(value);
        self.pending = Some(PendingState {
            apply: PendingApply::Flat(value),
            deadline: now + DEBOUNCE,
        });
    }

    fn nudge_flat(&mut self, delta: i32, now: Instant) {
        let (lo, hi) = self.flat_bounds();
        let current = self.watts.spl.clamp(lo, hi);
        let next = clamp_delta(current, delta, lo, hi);
        self.set_flat(next, now);
    }

    fn limit_edit_bounds(&self, index: usize) -> (u32, u32) {
        let (own_lo, own_hi) = self.limit_range(index);
        let (lo, hi) = match index {
            0 => (own_lo, own_hi.min(self.watts.sppt)),
            1 => (own_lo.max(self.watts.spl), own_hi.min(self.watts.fppt)),
            2 => (own_lo.max(self.watts.sppt), own_hi),
            _ => (own_lo, own_hi),
        };
        if lo <= hi { (lo, hi) } else { (own_lo, own_hi) }
    }

    fn set_limit_value(&mut self, index: usize, value: u32, now: Instant) {
        let (lo, hi) = self.limit_edit_bounds(index);
        let value = value.clamp(lo, hi);
        match index {
            0 => self.watts.spl = value,
            1 => self.watts.sppt = value,
            2 => self.watts.fppt = value,
            _ => return,
        }
        self.schedule_custom(now);
    }

    fn nudge_limit(&mut self, index: usize, delta: i32, now: Instant) {
        let (lo, hi) = self.limit_edit_bounds(index);
        let current = match index {
            0 => self.watts.spl,
            1 => self.watts.sppt,
            2 => self.watts.fppt,
            _ => return,
        };
        let next = clamp_delta(current, delta, lo, hi);
        self.set_limit_value(index, next, now);
    }

    fn schedule_custom(&mut self, now: Instant) {
        self.pending = Some(PendingState {
            apply: PendingApply::Custom(self.watts),
            deadline: now + DEBOUNCE,
        });
    }

    /// Called on every UI timer tick; emits the pending TDP write once it has
    /// been stable for [`DEBOUNCE`].
    pub fn tick(&mut self, now: Instant) -> Vec<IoCommand> {
        self.expire_power_confirm(now);
        let mut commands = Vec::new();
        if self
            .pending
            .as_ref()
            .is_some_and(|pending| now >= pending.deadline)
            && let Some(pending) = self.pending.take()
        {
            match pending.apply {
                PendingApply::Flat(watts) => commands.push(IoCommand::SetTdp(watts)),
                PendingApply::Custom(watts) => commands.push(IoCommand::SetPowerLimits(watts)),
            }
            if let Some(save_cmd) = self.auto_save_active_preset() {
                commands.push(save_cmd);
            }
        }
        if self
            .pending_fan
            .as_ref()
            .is_some_and(|pending| now >= pending.deadline)
            && let Some(pending) = self.pending_fan.take()
        {
            commands.push(IoCommand::SetCustomFanCurve(pending.points.to_vec()));
        }
        if self
            .pending_gpu
            .as_ref()
            .is_some_and(|pending| now >= pending.deadline)
            && let Some(pending) = self.pending_gpu.take()
        {
            commands.push(IoCommand::SetGpuClock(pending.mhz));
        }
        if self
            .pending_rgb
            .as_ref()
            .is_some_and(|pending| now >= pending.deadline)
            && let Some(pending) = self.pending_rgb.take()
        {
            commands.push(IoCommand::SetRgb {
                enabled: pending.enabled,
                color: pending.color,
                brightness: pending.brightness,
                effect: pending.effect,
            });
        }
        if self
            .pending_rgb_levels
            .as_ref()
            .is_some_and(|pending| now >= pending.deadline)
            && let Some(pending) = self.pending_rgb_levels.take()
        {
            commands.push(IoCommand::SetRgbBatteryLevels {
                green_at: pending.green_at,
                blue_at: pending.blue_at,
                yellow_at: pending.yellow_at,
            });
        }
        if self
            .pending_charge
            .as_ref()
            .is_some_and(|pending| now >= pending.deadline)
            && let Some(pending) = self.pending_charge.take()
        {
            commands.push(IoCommand::SetChargeLimit(pending.percent));
        }
        commands
    }

    fn flush_pending(&mut self) -> Vec<IoCommand> {
        let mut commands = Vec::new();
        let flushed_watts = match self.pending.take().map(|p| p.apply) {
            Some(PendingApply::Flat(watts)) => {
                commands.push(IoCommand::SetTdp(watts));
                true
            }
            Some(PendingApply::Custom(watts)) => {
                commands.push(IoCommand::SetPowerLimits(watts));
                true
            }
            None => false,
        };
        if flushed_watts && let Some(save_cmd) = self.auto_save_active_preset() {
            commands.push(save_cmd);
        }
        if let Some(pending) = self.pending_fan.take() {
            commands.push(IoCommand::SetCustomFanCurve(pending.points.to_vec()));
        }
        if let Some(pending) = self.pending_gpu.take() {
            commands.push(IoCommand::SetGpuClock(pending.mhz));
        }
        if let Some(pending) = self.pending_rgb.take() {
            commands.push(IoCommand::SetRgb {
                enabled: pending.enabled,
                color: pending.color,
                brightness: pending.brightness,
                effect: pending.effect,
            });
        }
        if let Some(pending) = self.pending_rgb_levels.take() {
            commands.push(IoCommand::SetRgbBatteryLevels {
                green_at: pending.green_at,
                blue_at: pending.blue_at,
                yellow_at: pending.yellow_at,
            });
        }
        if let Some(pending) = self.pending_charge.take() {
            commands.push(IoCommand::SetChargeLimit(pending.percent));
        }
        commands
    }

    pub fn pending_debounce(&self) -> bool {
        self.pending.is_some()
            || self.pending_fan.is_some()
            || self.pending_gpu.is_some()
            || self.pending_rgb.is_some()
            || self.pending_rgb_levels.is_some()
            || self.pending_charge.is_some()
    }

    fn set_profile(&mut self, profile: Profile) -> Vec<IoCommand> {
        if !self.daemon_online {
            self.warn(self.lang.strings().warn_daemon_offline);
            return Vec::new();
        }
        if self.is_active_preset_locked() {
            self.warn(self.lang.strings().warn_preset_locked);
            return Vec::new();
        }
        if profile == self.profile {
            return Vec::new();
        }
        self.profile = profile;
        let mut commands = vec![IoCommand::SetProfile(profile)];
        if let Some(save_cmd) = self.auto_save_active_preset() {
            commands.push(save_cmd);
        }
        commands
    }

    fn cycle_profile(&mut self, delta: i32) -> Vec<IoCommand> {
        let current = Profile::ALL
            .iter()
            .position(|p| *p == self.profile)
            .unwrap_or(1) as i32;
        let len = Profile::ALL.len() as i32;
        let next = Profile::ALL[((current + delta).rem_euclid(len)) as usize];
        self.set_profile(next)
    }

    fn set_charge(&mut self, percent: u8, now: Instant) -> Vec<IoCommand> {
        if !CHARGE_LIMIT_RANGE.contains(&percent) {
            return Vec::new();
        }
        if !self.daemon_online {
            self.warn(self.lang.strings().warn_daemon_offline);
            return Vec::new();
        }
        if self.charge_limit == 0 {
            self.warn(self.lang.strings().warn_charge_unsupported);
            return Vec::new();
        }
        if self.charge_limit == percent && self.pending_charge.is_none() {
            return Vec::new();
        }
        self.charge_limit = percent;
        self.pending_charge = Some(PendingCharge {
            percent,
            deadline: now + DEBOUNCE,
        });
        Vec::new()
    }

    fn next_preset_name(&self) -> String {
        for n in 1..=100_000u32 {
            let name = format!("Preset {n}");
            if !self.presets.iter().any(|p| p.name == name) {
                return name;
            }
        }
        format!("Preset {}", self.presets.len() + 1)
    }

    fn current_preset_dto(&self, name: String) -> PresetDto {
        PresetDto {
            name,
            spl: self.watts.spl,
            sppt: self.watts.sppt,
            fppt: self.watts.fppt,
            profile: self.profile.as_str().to_owned(),
        }
    }

    /// Returns the name of the unlocked custom preset currently being edited,
    /// if any, so TDP and power-profile changes auto-save into it.
    pub fn auto_save_target_name(&self) -> Option<&str> {
        if !self.active_preset.is_empty() {
            if !is_builtin_preset(&self.active_preset)
                && self.presets.iter().any(|p| p.name == self.active_preset)
            {
                return Some(&self.active_preset);
            }
            return None;
        }
        self.presets
            .get(self.selected_preset)
            .map(|p| p.name.as_str())
            .filter(|name| !is_builtin_preset(name))
    }

    fn auto_save_active_preset(&mut self) -> Option<IoCommand> {
        if !self.daemon_online {
            return None;
        }
        let target = self.auto_save_target_name()?.to_owned();
        let dto = self.current_preset_dto(target.clone());
        if let Some(existing) = self.presets.iter_mut().find(|p| p.name == target) {
            existing.spl = dto.spl;
            existing.sppt = dto.sppt;
            existing.fppt = dto.fppt;
            existing.profile = dto.profile.clone();
        }
        self.active_preset = target;
        Some(IoCommand::SavePreset(dto))
    }

    fn add_preset(&mut self) -> Vec<IoCommand> {
        if !self.daemon_online {
            self.warn(self.lang.strings().warn_daemon_offline);
            return Vec::new();
        }
        if self.presets.len() >= MAX_PRESETS {
            self.warn(self.lang.strings().warn_max_presets);
            return Vec::new();
        }
        let name = self.next_preset_name();
        let dto = self.current_preset_dto(name.clone());
        self.pending_select_preset = Some(name);
        vec![IoCommand::SavePreset(dto)]
    }

    fn delete_selected_preset(&mut self) -> Vec<IoCommand> {
        if !self.daemon_online {
            self.warn(self.lang.strings().warn_daemon_offline);
            return Vec::new();
        }
        if self.presets.len() <= 1 {
            self.warn(self.lang.strings().warn_delete_last_preset);
            return Vec::new();
        }
        let Some(preset) = self.presets.get(self.selected_preset) else {
            return Vec::new();
        };
        if is_builtin_preset(&preset.name) {
            self.warn(self.lang.strings().warn_preset_locked);
            return Vec::new();
        }
        let name = preset.name.clone();
        if self.confirm_delete.as_ref() != Some(&name) {
            self.confirm_delete = Some(name);
            return Vec::new();
        }
        self.confirm_delete = None;
        vec![IoCommand::DeletePreset(name)]
    }

    fn reset_default_presets(&mut self) -> Vec<IoCommand> {
        if !self.daemon_online {
            self.warn(self.lang.strings().warn_daemon_offline);
            return Vec::new();
        }
        if !self.confirm_reset_presets {
            self.confirm_reset_presets = true;
            return Vec::new();
        }
        self.confirm_reset_presets = false;
        vec![IoCommand::ResetDefaultPresets]
    }

    fn cycle_preset(&mut self, delta: i32) {
        if self.presets.is_empty() {
            self.selected_preset = 0;
            return;
        }
        let len = self.presets.len() as i32;
        let current = self.selected_preset.min(self.presets.len() - 1) as i32;
        self.selected_preset = (current + delta).rem_euclid(len) as usize;
    }

    fn cycle_and_apply_preset(&mut self, delta: i32, now: Instant) -> Vec<IoCommand> {
        if self.presets.is_empty() {
            self.selected_preset = 0;
            return Vec::new();
        }
        self.cycle_preset(delta);
        self.handle_ui(UiAction::ApplyPreset(self.selected_preset), now)
    }

    fn move_selection(&mut self, delta: i32) {
        self.fan_editing = false;
        self.drop_unapplied_selection();
        let len = self.row_list().len() as i32;
        if len == 0 {
            self.selected_row = 0;
            return;
        }
        let current = self.selected_row.min(len as usize - 1) as i32;
        self.selected_row = (current + delta).rem_euclid(len) as usize;
    }

    pub fn handle_nav(&mut self, action: NavAction, repeat: bool, now: Instant) -> Vec<IoCommand> {
        self.expire_power_confirm(now);
        if action == NavAction::Close && self.power_confirm.is_some() {
            if !repeat {
                self.power_confirm = None;
            }
            return Vec::new();
        }
        if action == NavAction::Close && self.fan_editing {
            if !repeat {
                self.fan_editing = false;
            }
            return Vec::new();
        }
        if action != NavAction::Enter {
            self.confirm_delete = None;
            self.confirm_reset_presets = false;
        }
        let enter_on_power = action == NavAction::Enter && self.current_row() == Row::Power;
        if action != NavAction::Close && !enter_on_power {
            self.power_confirm = None;
        }
        match action {
            // Holding stops at the ends of the list; a new press wraps around.
            NavAction::Up => {
                if !repeat || self.selected_row > 0 {
                    self.move_selection(-1);
                }
                Vec::new()
            }
            NavAction::Down => {
                if !repeat || self.selected_row + 1 < self.row_list().len() {
                    self.move_selection(1);
                }
                Vec::new()
            }
            // Holding is for values; choices apply at once, one press each.
            NavAction::Left | NavAction::Right if repeat && !self.current_row().is_value() => {
                Vec::new()
            }
            NavAction::Left => self.adjust_current(-1, now),
            NavAction::Right => self.adjust_current(1, now),
            NavAction::Enter => {
                if repeat {
                    return Vec::new();
                }
                self.activate_current(now)
            }
            NavAction::Close => {
                if repeat {
                    return Vec::new();
                }
                self.request_close()
            }
            NavAction::PrevTab => {
                if !repeat {
                    self.switch_tab(self.tab.previous());
                }
                Vec::new()
            }
            NavAction::NextTab => {
                if !repeat {
                    self.switch_tab(self.tab.next());
                }
                Vec::new()
            }
        }
    }

    fn adjust_current(&mut self, delta: i32, now: Instant) -> Vec<IoCommand> {
        match self.current_row() {
            Row::Brightness => self.nudge_brightness(delta * 5, now),
            Row::Volume => self.nudge_volume(delta * 5, now),
            Row::AudioOutput => self.cycle_audio_output(delta),
            Row::MicMute => self.set_mic_muted(delta < 0),
            Row::RefreshRate => {
                let hz = if delta < 0 { 60 } else { 120 };
                self.set_refresh_rate(hz, now)
            }
            Row::Vrr => self.cycle_vrr(delta, now),
            Row::Rotation => {
                let current = self.display.rotation.unwrap_or(Rotation::Normal);
                self.set_rotation(current.cycle(delta), now)
            }
            Row::RotationConfirm => Vec::new(),
            Row::Wifi => self.set_wifi(delta > 0),
            Row::Bluetooth => self.set_bluetooth(delta > 0),
            Row::InputMode => self.cycle_input_mode(delta),
            Row::Preset => self.cycle_and_apply_preset(delta, now),
            Row::Tdp => {
                if !self.require_tdp_edit() {
                    return Vec::new();
                }
                self.nudge_flat(delta, now);
                Vec::new()
            }
            Row::Spl => self.adjust_limit_via_ui(0, delta, now),
            Row::Sppt => self.adjust_limit_via_ui(1, delta, now),
            Row::Fppt => self.adjust_limit_via_ui(2, delta, now),
            Row::Profile => self.cycle_profile(delta),
            Row::CpuBoost => self.set_cpu_boost(delta > 0),
            Row::GpuClock => self.select_gpu_mode(delta, now),
            Row::GpuClockValue => self.nudge_gpu_clock(delta * 100, now),
            Row::FanMode => self.select_fan_mode(delta),
            Row::FanCurve => {
                if self.fan_editing {
                    let step = if delta < 0 { -5 } else { 5 };
                    let current = i32::from(self.fan_custom[self.fan_selected_point].1);
                    self.set_fan_point(self.fan_selected_point, current + step, now)
                } else {
                    self.cycle_fan_point(delta)
                }
            }
            Row::Charge => {
                let step = if delta < 0 {
                    -i32::from(CHARGE_STEP)
                } else {
                    i32::from(CHARGE_STEP)
                };
                let current = i32::from(self.charge_limit);
                let next = (current + step).clamp(
                    i32::from(*CHARGE_LIMIT_RANGE.start()),
                    i32::from(*CHARGE_LIMIT_RANGE.end()),
                ) as u8;
                self.set_charge(next, now)
            }
            Row::Rgb => self.set_rgb_enabled(delta > 0),
            Row::RgbEffect => self.cycle_rgb_effect(delta),
            Row::RgbColor => self.cycle_rgb_color(delta),
            Row::RgbBrightness => self.nudge_rgb_brightness(delta * 5, now),
            Row::RgbBatteryGreen => self.nudge_rgb_battery(0, delta * 5, now),
            Row::RgbBatteryBlue => self.nudge_rgb_battery(1, delta * 5, now),
            Row::RgbBatteryYellow => self.nudge_rgb_battery(2, delta * 5, now),
            Row::BootSound => self.set_boot_sound(delta > 0),
            Row::McuPowersave => self.set_mcu_powersave(delta > 0),
            Row::AcPolicy => self.set_ac_enabled(delta > 0),
            Row::AcPreset => self.cycle_ac_preset(true, delta),
            Row::BatteryPreset => self.cycle_ac_preset(false, delta),
            Row::PresetActions => {
                let next = if delta < 0 { 0 } else { 1 };
                if next != self.preset_action_selected {
                    self.preset_action_selected = next;
                    self.confirm_delete = None;
                }
                Vec::new()
            }
            Row::ResetPresets => Vec::new(),
            Row::Screen => self.cycle_screen(delta),
            Row::Power => {
                self.cycle_power_choice(delta);
                Vec::new()
            }
            Row::Tools => {
                let current = (self.tool_selected.min(2)) as i32;
                self.tool_selected = (current + delta).rem_euclid(3) as usize;
                Vec::new()
            }
        }
    }

    fn adjust_limit_via_ui(&mut self, index: usize, delta: i32, now: Instant) -> Vec<IoCommand> {
        if !self.require_tdp_edit() {
            return Vec::new();
        }
        self.nudge_limit(index, delta, now);
        Vec::new()
    }

    fn activate_current(&mut self, now: Instant) -> Vec<IoCommand> {
        match self.current_row() {
            Row::Brightness => Vec::new(),
            Row::Volume => self.toggle_mute(now),
            Row::AudioOutput => self.cycle_audio_output(1),
            Row::MicMute => match self.mic_muted {
                Some(muted) => self.set_mic_muted(!muted),
                None => Vec::new(),
            },
            Row::RefreshRate => self.toggle_refresh_rate(now),
            Row::Vrr => self.cycle_vrr(1, now),
            Row::Rotation => Vec::new(),
            Row::RotationConfirm => self.confirm_rotation(),
            Row::Wifi => self.set_wifi(!self.wifi.enabled),
            Row::Bluetooth => self.set_bluetooth(!self.bluetooth.enabled),
            Row::InputMode => self.cycle_input_mode(1),
            Row::Preset => self.handle_ui(UiAction::ApplyPreset(self.selected_preset), now),
            Row::Tdp => {
                self.tdp_expanded = !self.tdp_expanded;
                Vec::new()
            }
            Row::Spl | Row::Sppt | Row::Fppt => Vec::new(),
            Row::Profile => self.cycle_profile(1),
            Row::CpuBoost => self.set_cpu_boost(!self.cpu_boost),
            Row::GpuClock => self.apply_selected_gpu_mode(now),
            Row::GpuClockValue => Vec::new(),
            Row::FanMode => self.apply_selected_fan_mode(),
            Row::FanCurve => {
                if self.daemon_online && self.fan_available && self.fan_mode == FanMode::Custom {
                    self.fan_editing = true;
                }
                Vec::new()
            }
            Row::Charge => Vec::new(),
            Row::Rgb => self.set_rgb_enabled(!self.rgb_enabled),
            Row::RgbEffect => self.cycle_rgb_effect(1),
            Row::RgbColor => self.cycle_rgb_color(1),
            Row::RgbBrightness => Vec::new(),
            Row::RgbBatteryGreen | Row::RgbBatteryBlue | Row::RgbBatteryYellow => Vec::new(),
            Row::BootSound => self.set_boot_sound(!self.boot_sound),
            Row::McuPowersave => self.set_mcu_powersave(!self.mcu_powersave),
            Row::AcPolicy => self.set_ac_enabled(!self.ac_enabled),
            Row::AcPreset => self.cycle_ac_preset(true, 1),
            Row::BatteryPreset => self.cycle_ac_preset(false, 1),
            Row::PresetActions => {
                if self.preset_action_selected == 0 {
                    self.add_preset()
                } else {
                    self.delete_selected_preset()
                }
            }
            Row::ResetPresets => self.reset_default_presets(),
            Row::Screen => self.cycle_screen(1),
            Row::Power => self.press_power(self.power_choice, now),
            Row::Tools => match self.tool_selected {
                0 => self.toggle_steam_fps(),
                1 => self.request_close_with(PostCloseAction::VirtualKeyboard),
                _ => self.request_close_with(PostCloseAction::Screenshot),
            },
        }
    }
}

/// Blocking inhibitors that apply to `action`, without delay or login-manager
/// internal `handle-*`/`idle` entries. Keeps at most [`POWER_INHIBITOR_LINES`].
pub fn relevant_inhibitors(inhibitors: &[InhibitorDto], action: PowerAction) -> Vec<&InhibitorDto> {
    let target = action.inhibitor_what();
    inhibitors
        .iter()
        .filter(|inhibitor| {
            !inhibitor.mode.eq_ignore_ascii_case("delay")
                && inhibitor
                    .what
                    .split(':')
                    .any(|token| token.trim().eq_ignore_ascii_case(target))
        })
        .take(POWER_INHIBITOR_LINES)
        .collect()
}

pub fn inhibitor_lines(inhibitors: &[InhibitorDto], action: PowerAction) -> Vec<String> {
    relevant_inhibitors(inhibitors, action)
        .into_iter()
        .map(|inhibitor| format!("{}: {}", inhibitor.who, inhibitor.why))
        .collect()
}

fn fan_points_array(points: &[(u8, u8)]) -> [(u8, u8); 8] {
    if points.len() == 8 {
        std::array::from_fn(|i| points[i])
    } else {
        default_fan_custom_points()
    }
}

fn clamp_delta(current: u32, delta: i32, lo: u32, hi: u32) -> u32 {
    let value = if delta >= 0 {
        current.saturating_add(delta as u32)
    } else {
        current.saturating_sub(delta.unsigned_abs())
    };
    value.clamp(lo, hi)
}

#[cfg(test)]
mod tests {
    use super::*;
    use deckpanel_ipc::LimitDto;

    fn wifi_state(enabled: bool) -> RadioState {
        RadioState {
            available: true,
            enabled,
            ..RadioState::default()
        }
    }

    fn bluetooth_state(enabled: bool) -> RadioState {
        RadioState {
            available: true,
            enabled,
            ..RadioState::default()
        }
    }

    fn limit(current: u32, min: u32, max: u32) -> LimitDto {
        LimitDto { current, min, max }
    }

    fn preset(name: &str, watts: u32) -> PresetDto {
        PresetDto {
            name: name.to_owned(),
            spl: watts,
            sppt: watts,
            fppt: watts,
            profile: "balanced".to_owned(),
        }
    }

    fn daemon_state() -> DaemonState {
        DaemonState {
            limits: vec![limit(15, 5, 30), limit(18, 6, 35), limit(25, 8, 45)],
            profile: "balanced".to_owned(),
            charge_limit: 80,
            presets: vec![
                preset("Silent", 10),
                preset("Turbo", 25),
                preset("Custom", 18),
            ],
            active_preset: "Custom".to_owned(),
        }
    }

    fn online() -> App {
        let mut app = App::new();
        app.apply_daemon_state(daemon_state());
        app
    }

    #[test]
    fn applies_daemon_state_and_clamps_selection() {
        let mut app = offline();
        app.selected_preset = 99;
        app.apply_daemon_state(daemon_state());
        assert!(app.daemon_online);
        assert!(app.limits_known);
        assert_eq!(app.limits[0].max, 30);
        assert_eq!(app.limits[2].min, 8);
        assert_eq!(
            app.watts,
            Watts {
                spl: 15,
                sppt: 18,
                fppt: 25
            }
        );
        assert_eq!(app.profile, Profile::Balanced);
        assert_eq!(app.charge_limit, 80);
        // Initial load syncs to active_preset ("Custom" at index 2).
        assert_eq!(app.selected_preset, 2);
        assert_eq!(app.presets.len(), 3);
        // Subsequent refresh clamps an out-of-range selected_preset.
        app.selected_preset = 99;
        app.apply_daemon_state(daemon_state());
        assert_eq!(app.selected_preset, 2);
    }

    #[test]
    fn daemon_error_is_shown_without_losing_telemetry() {
        let mut app = online();
        app.set_daemon_error("bus down".into());
        assert!(!app.daemon_online);
        assert_eq!(app.daemon_error.as_deref(), Some("bus down"));
        app.apply_telemetry(Telemetry {
            apu_watts: Some(12.5),
            temp_c: Some(55.0),
            battery_percent: Some(70),
            ..Telemetry::default()
        });
        assert!(app.telemetry_seen);
        assert_eq!(app.telemetry.apu_watts, Some(12.5));
    }

    #[test]
    fn offline_controls_do_not_emit_dbus_commands() {
        let mut app = offline();
        let now = Instant::now();
        assert!(app.handle_ui(UiAction::ApplyPreset(0), now).is_empty());
        assert!(app.handle_ui(UiAction::SetFlat(20), now).is_empty());
        assert!(
            app.handle_ui(UiAction::SetProfile(Profile::Performance), now)
                .is_empty()
        );
        assert!(app.handle_ui(UiAction::SetCharge(100), now).is_empty());
        assert!(
            app.handle_ui(UiAction::SetFanMode(FanMode::Quiet), now)
                .is_empty()
        );
        assert!(app.handle_ui(UiAction::SetFanPoint(0, 20), now).is_empty());
        assert!(app.handle_ui(UiAction::SetCpuBoost(true), now).is_empty());
        assert!(app.handle_ui(UiAction::SetGpuMode(true), now).is_empty());
        assert!(app.handle_ui(UiAction::SetGpuClock(1500), now).is_empty());
        assert!(app.handle_ui(UiAction::SetAcEnabled(true), now).is_empty());
        assert!(
            app.handle_ui(UiAction::CycleAcPreset(true, 1), now)
                .is_empty()
        );
        assert!(app.handle_ui(UiAction::AddPreset, now).is_empty());
        assert!(app.handle_ui(UiAction::DeletePreset, now).is_empty());
        assert!(app.handle_ui(UiAction::SetFlat(20), now).is_empty());
        assert!(app.tick(now + DEBOUNCE * 2).is_empty());
    }

    fn offline() -> App {
        App::new()
    }

    #[test]
    fn flat_tdp_is_clamped_to_every_limit_and_debounced() {
        let mut app = online();
        let t0 = Instant::now();
        assert!(app.handle_ui(UiAction::SetFlat(99), t0).is_empty());
        assert_eq!(
            app.watts,
            Watts {
                spl: 30,
                sppt: 30,
                fppt: 30
            }
        );
        assert!(app.tick(t0 + Duration::from_millis(200)).is_empty());
        // A second adjustment resets the debounce timer.
        assert!(
            app.handle_ui(UiAction::NudgeFlat(-5), t0 + Duration::from_millis(300))
                .is_empty()
        );
        assert_eq!(app.watts.spl, 25);
        assert!(
            app.tick(t0 + DEBOUNCE + Duration::from_millis(100))
                .is_empty()
        );
        let cmds = app.tick(t0 + Duration::from_millis(300) + DEBOUNCE);
        assert_eq!(
            cmds,
            vec![
                IoCommand::SetTdp(25),
                IoCommand::SavePreset(PresetDto {
                    name: "Custom".into(),
                    spl: 25,
                    sppt: 25,
                    fppt: 25,
                    profile: "balanced".into(),
                }),
            ]
        );
        assert!(!app.pending_debounce());
        assert!(app.tick(t0 + Duration::from_secs(5)).is_empty());
    }

    #[test]
    fn flat_tdp_reaches_the_sustained_minimum() {
        let mut app = online();
        for (limit, (min, max)) in app.limits.iter_mut().zip([(7, 25), (15, 30), (15, 35)]) {
            (limit.min, limit.max) = (min, max);
        }
        let t0 = Instant::now();
        app.handle_ui(UiAction::SetFlat(10), t0);
        assert_eq!(
            app.watts,
            Watts {
                spl: 10,
                sppt: 15,
                fppt: 15
            }
        );
        app.handle_ui(UiAction::NudgeFlat(-100), t0);
        assert_eq!(app.watts.spl, 7);
        app.handle_ui(UiAction::NudgeFlat(1000), t0);
        assert_eq!(
            app.watts,
            Watts {
                spl: 25,
                sppt: 25,
                fppt: 25
            }
        );
    }

    #[test]
    fn custom_limits_are_clamped_individually_and_keep_order() {
        let mut app = online();
        let t0 = Instant::now();
        // SPL cannot exceed SPPT.
        app.handle_ui(UiAction::SetLimit(0, 40), t0);
        assert_eq!(app.watts.spl, 18);
        assert_eq!(app.watts.sppt, 18);
        // SPPT stays between SPL and FPPT.
        app.handle_ui(UiAction::SetLimit(1, 99), t0);
        assert_eq!(app.watts.sppt, 25);
        // FPPT has its own min/max and cannot go below SPPT.
        app.handle_ui(UiAction::SetLimit(2, 1), t0);
        assert_eq!(app.watts.fppt, 25);
        app.handle_ui(UiAction::NudgeLimit(2, 5), t0);
        assert_eq!(app.watts.fppt, 30);
        let cmds = app.tick(t0 + DEBOUNCE);
        assert_eq!(
            cmds,
            vec![
                IoCommand::SetPowerLimits(Watts {
                    spl: 18,
                    sppt: 25,
                    fppt: 30
                }),
                IoCommand::SavePreset(PresetDto {
                    name: "Custom".into(),
                    spl: 18,
                    sppt: 25,
                    fppt: 30,
                    profile: "balanced".into(),
                }),
            ]
        );
    }

    #[test]
    fn pending_edit_is_not_clobbered_by_daemon_refresh() {
        let mut app = online();
        let t0 = Instant::now();
        app.handle_ui(UiAction::SetFlat(20), t0);
        app.apply_daemon_state(DaemonState {
            limits: vec![limit(15, 5, 30), limit(18, 6, 35), limit(25, 8, 45)],
            ..daemon_state()
        });
        assert_eq!(app.watts.spl, 20);
        app.tick(t0 + DEBOUNCE);
        app.apply_daemon_state(DaemonState {
            limits: vec![limit(20, 5, 30), limit(20, 6, 35), limit(20, 8, 45)],
            ..daemon_state()
        });
        assert_eq!(app.watts.spl, 20);
    }

    #[test]
    fn profile_cycle_emits_set_profile_and_reapplies_watts() {
        let mut app = online();
        let t0 = Instant::now();
        let cmds = app.handle_ui(UiAction::SetProfile(Profile::Performance), t0);
        assert_eq!(
            cmds,
            vec![
                IoCommand::SetProfile(Profile::Performance),
                IoCommand::SavePreset(PresetDto {
                    name: "Custom".into(),
                    spl: 15,
                    sppt: 18,
                    fppt: 25,
                    profile: "performance".into(),
                }),
            ]
        );
        assert!(
            app.handle_ui(UiAction::SetProfile(Profile::Performance), t0)
                .is_empty()
        );

        // A pending TDP edit is not sent early just because the profile changed;
        // both the profile change and the debounced TDP auto-save to the custom preset.
        let mut editing = online();
        editing.handle_ui(UiAction::SetFlat(22), t0);
        let cmds = editing.handle_ui(UiAction::SetProfile(Profile::Performance), t0);
        assert_eq!(cmds[0], IoCommand::SetProfile(Profile::Performance));
        assert!(matches!(cmds[1], IoCommand::SavePreset(_)));
        let tdp_cmds = editing.tick(t0 + DEBOUNCE);
        assert_eq!(
            tdp_cmds,
            vec![
                IoCommand::SetTdp(22),
                IoCommand::SavePreset(PresetDto {
                    name: "Custom".into(),
                    spl: 22,
                    sppt: 22,
                    fppt: 22,
                    profile: "performance".into(),
                }),
            ]
        );

        let cmds = app.cycle_profile(1);
        assert_eq!(cmds[0], IoCommand::SetProfile(Profile::LowPower));
        assert_eq!(app.profile, Profile::LowPower);
        let cmds = app.cycle_profile(-1);
        assert_eq!(cmds[0], IoCommand::SetProfile(Profile::Performance));
        assert_eq!(app.profile, Profile::Performance);
    }

    #[test]
    fn charge_limit_slider_accepts_range_and_debounces() {
        let mut app = online();
        let now = Instant::now();
        assert_eq!(app.charge_limit, 80);

        // Any value inside 40..=100 is accepted and debounced.
        assert!(app.handle_ui(UiAction::SetCharge(70), now).is_empty());
        assert_eq!(app.charge_limit, 70);
        assert!(app.pending_debounce());
        assert!(app.tick(now + Duration::from_millis(100)).is_empty());
        // A refresh while pending keeps the optimistic value.
        app.apply_daemon_state(DaemonState {
            charge_limit: 80,
            ..daemon_state()
        });
        assert_eq!(app.charge_limit, 70);
        assert_eq!(
            app.tick(now + DEBOUNCE),
            vec![IoCommand::SetChargeLimit(70)]
        );
        assert!(!app.pending_debounce());

        // Dragging updates the pending value; only the last one is written.
        app.handle_ui(UiAction::SetCharge(45), now);
        app.handle_ui(UiAction::SetCharge(40), now);
        assert_eq!(
            app.tick(now + DEBOUNCE),
            vec![IoCommand::SetChargeLimit(40)]
        );
        // Same value emits nothing; out-of-range values are ignored.
        assert!(app.handle_ui(UiAction::SetCharge(40), now).is_empty());
        assert!(!app.pending_debounce());
        assert!(app.handle_ui(UiAction::SetCharge(39), now).is_empty());
        assert!(app.handle_ui(UiAction::SetCharge(101), now).is_empty());
        assert_eq!(app.charge_limit, 40);

        // Closing flushes a pending value instead of losing it.
        app.handle_ui(UiAction::SetCharge(85), now);
        let cmds = app.request_close();
        assert!(cmds.contains(&IoCommand::SetChargeLimit(85)));

        let mut unsupported = online();
        unsupported.apply_daemon_state(DaemonState {
            charge_limit: 0,
            ..daemon_state()
        });
        assert!(
            unsupported
                .handle_ui(UiAction::SetCharge(80), now)
                .is_empty()
        );
        assert!(unsupported.notice.is_some());
    }

    #[test]
    fn preset_save_add_delete_and_apply() {
        let mut app = online();
        let now = Instant::now();
        app.handle_ui(UiAction::SetFlat(22), now);
        app.handle_ui(UiAction::ToggleExpand, now);
        let cmds = app.tick(now + DEBOUNCE);
        assert_eq!(
            cmds,
            vec![
                IoCommand::SetTdp(22),
                IoCommand::SavePreset(PresetDto {
                    name: "Custom".into(),
                    spl: 22,
                    sppt: 22,
                    fppt: 22,
                    profile: "balanced".into(),
                }),
            ]
        );

        let cmds = app.handle_ui(UiAction::AddPreset, now);
        assert_eq!(
            cmds,
            vec![IoCommand::SavePreset(PresetDto {
                name: "Preset 1".into(),
                spl: 22,
                sppt: 22,
                fppt: 22,
                profile: "balanced".into(),
            })]
        );

        app.handle_ui(UiAction::DeletePreset, now);
        let cmds = app.handle_ui(UiAction::DeletePreset, now);
        assert_eq!(cmds, vec![IoCommand::DeletePreset("Custom".into())]);

        let cmds = app.handle_ui(UiAction::ApplyPreset(1), now);
        assert_eq!(cmds, vec![IoCommand::ApplyPreset("Turbo".into())]);
        assert_eq!(app.selected_preset, 1);

        app.cycle_preset(1);
        assert_eq!(app.selected_preset, 2);
        app.cycle_preset(1);
        assert_eq!(app.selected_preset, 0);
    }

    #[test]
    fn add_preset_generates_unique_names_and_rejects_ninth() {
        let mut app = online();
        app.presets = vec![
            preset("Silent", 10),
            preset("Preset 1", 10),
            preset("Preset 3", 10),
        ];
        assert_eq!(app.next_preset_name(), "Preset 2");

        app.presets = vec![
            preset("Preset 1", 10),
            preset("Preset 2", 10),
            preset("Preset 3", 10),
            preset("Preset 4", 10),
            preset("Preset 5", 10),
            preset("Preset 6", 10),
            preset("Preset 7", 10),
            preset("Preset 8", 10),
        ];
        let now = Instant::now();
        assert!(app.handle_ui(UiAction::AddPreset, now).is_empty());
        assert!(app.notice.as_deref().unwrap_or("").contains("8"));
        app.handle_ui(UiAction::DeletePreset, now);
        assert!(!app.handle_ui(UiAction::DeletePreset, now).is_empty());
    }

    #[test]
    fn last_preset_cannot_be_deleted() {
        let mut app = online();
        app.presets = vec![preset("Only", 12)];
        let now = Instant::now();
        assert!(app.handle_ui(UiAction::DeletePreset, now).is_empty());
        assert!(app.notice.is_some());
    }

    #[test]
    fn added_preset_is_selected_after_refresh() {
        let mut app = online();
        let now = Instant::now();
        app.handle_ui(UiAction::AddPreset, now);
        let mut state = daemon_state();
        state.presets.push(preset("Preset 1", 15));
        app.apply_daemon_state(state);
        assert_eq!(app.presets[app.selected_preset].name, "Preset 1");
    }

    #[test]
    fn keyboard_navigation_moves_and_adjusts_rows() {
        let mut app = online();
        let t0 = Instant::now();
        app.tab = Tab::Performance;
        app.selected_row = app
            .row_list()
            .iter()
            .position(|row| *row == Row::Preset)
            .unwrap();
        assert_eq!(app.current_row(), Row::Preset);
        // Right cycles and applies the next preset immediately (2 -> 0 -> 1).
        let cmds = app.handle_nav(NavAction::Right, false, t0);
        assert_eq!(app.selected_preset, 0);
        assert_eq!(cmds, vec![IoCommand::ApplyPreset("Silent".into())]);
        let cmds = app.handle_nav(NavAction::Right, false, t0);
        assert_eq!(app.selected_preset, 1);
        assert_eq!(cmds, vec![IoCommand::ApplyPreset("Turbo".into())]);
        // Enter re-applies the selected preset.
        let cmds = app.handle_nav(NavAction::Enter, false, t0);
        assert_eq!(cmds, vec![IoCommand::ApplyPreset("Turbo".into())]);
        // Down to TDP, Right nudges by 1W with debounce.
        app.handle_nav(NavAction::Down, false, t0);
        assert_eq!(app.current_row(), Row::Tdp);
        app.handle_nav(NavAction::Right, false, t0);
        assert_eq!(app.watts.spl, 16);
        // Repeat Enter is ignored.
        app.handle_nav(NavAction::Enter, true, t0);
        assert!(!app.tdp_expanded);
        app.handle_nav(NavAction::Enter, false, t0);
        assert!(app.tdp_expanded);
        app.handle_nav(NavAction::Enter, false, t0);
        assert!(!app.tdp_expanded);
        // Esc closes once, sending & auto-saving the edit that was still waiting first.
        let cmds = app.handle_nav(NavAction::Close, false, t0);
        assert_eq!(
            cmds,
            vec![
                IoCommand::SetTdp(16),
                IoCommand::SavePreset(PresetDto {
                    name: "Custom".into(),
                    spl: 16,
                    sppt: 16,
                    fppt: 16,
                    profile: "balanced".into(),
                }),
                IoCommand::Shutdown,
            ]
        );
        assert!(app.handle_nav(NavAction::Close, false, t0).is_empty());
        assert!(app.closing);
    }

    #[test]
    fn expanded_rows_respect_selection_and_activation() {
        let mut app = online();
        let now = Instant::now();
        app.tab = Tab::Performance;
        app.handle_ui(UiAction::ToggleExpand, now);
        assert_eq!(
            app.row_list(),
            vec![
                Row::Preset,
                Row::Tdp,
                Row::Spl,
                Row::Sppt,
                Row::Fppt,
                Row::Profile,
                Row::CpuBoost,
                Row::GpuClock,
                Row::FanMode,
                Row::PresetActions,
                Row::ResetPresets,
            ]
        );
        // Navigate to Profile row: Preset(0) Tdp(1) Spl(2) Sppt(3) Fppt(4) Profile(5)
        for _ in 0..5 {
            app.handle_nav(NavAction::Down, false, now);
        }
        assert_eq!(app.current_row(), Row::Profile);
        let cmds = app.handle_nav(NavAction::Right, false, now);
        assert_eq!(cmds[0], IoCommand::SetProfile(Profile::Performance));
        assert!(matches!(cmds.get(1), Some(IoCommand::SavePreset(_))));
        assert_eq!(app.profile, Profile::Performance);
        // The Power tab has Power then Charge; Enter does nothing and Right nudges 5 %.
        app.handle_ui(UiAction::SelectTab(Tab::Power), now);
        assert_eq!(app.tab, Tab::Power);
        app.handle_nav(NavAction::Down, false, now);
        assert_eq!(app.current_row(), Row::Charge);
        assert!(app.handle_nav(NavAction::Enter, false, now).is_empty());
        assert!(app.handle_nav(NavAction::Right, false, now).is_empty());
        assert_eq!(app.charge_limit, 85);
        assert_eq!(
            app.tick(now + DEBOUNCE),
            vec![IoCommand::SetChargeLimit(85)]
        );
    }

    #[test]
    fn rgb_battery_levels_show_rows_and_clamp_thresholds() {
        let mut app = online();
        let now = Instant::now();
        app.apply_rgb_state(RgbStateDto {
            available: true,
            enabled: true,
            brightness: 50,
            color: 0xFF_FF_FF,
            effect: 3,
            battery_green_at: 75,
            battery_blue_at: 50,
            battery_yellow_at: 25,
        });
        app.tab = Tab::Rgb;
        assert_eq!(
            app.row_list(),
            vec![
                Row::Rgb,
                Row::RgbEffect,
                Row::RgbBatteryGreen,
                Row::RgbBatteryBlue,
                Row::RgbBatteryYellow,
                Row::RgbBrightness,
            ]
        );

        // Moving green below blue + 1 clamps at 51.
        assert!(
            app.handle_ui(UiAction::SetRgbBatteryGreen(30), now)
                .is_empty()
        );
        assert_eq!(app.rgb_battery_green, 51);
        assert!(app.pending_debounce());
        assert!(app.tick(now + Duration::from_millis(100)).is_empty());
        // A refresh while pending does not clobber the edited value.
        app.apply_rgb_state(RgbStateDto {
            available: true,
            enabled: true,
            brightness: 50,
            color: 0xFF_FF_FF,
            effect: 3,
            battery_green_at: 75,
            battery_blue_at: 50,
            battery_yellow_at: 25,
        });
        assert_eq!(app.rgb_battery_green, 51);
        assert_eq!(
            app.tick(now + DEBOUNCE),
            vec![IoCommand::SetRgbBatteryLevels {
                green_at: 51,
                blue_at: 50,
                yellow_at: 25,
            }]
        );

        // Yellow cannot reach blue or above.
        app.handle_ui(UiAction::SetRgbBatteryYellow(90), now);
        assert_eq!(app.rgb_battery_yellow, 49);
        assert_eq!(
            app.tick(now + DEBOUNCE),
            vec![IoCommand::SetRgbBatteryLevels {
                green_at: 51,
                blue_at: 50,
                yellow_at: 49,
            }]
        );

        // D-pad right nudges the selected threshold by 5 %.
        app.selected_row = app
            .row_list()
            .iter()
            .position(|row| *row == Row::RgbBatteryGreen)
            .unwrap();
        assert!(app.handle_nav(NavAction::Right, false, now).is_empty());
        assert_eq!(app.rgb_battery_green, 56);
        assert_eq!(
            app.tick(now + DEBOUNCE),
            vec![IoCommand::SetRgbBatteryLevels {
                green_at: 56,
                blue_at: 50,
                yellow_at: 49,
            }]
        );
    }

    #[test]
    fn battery_time_prefers_upower_and_filters_bogus_values() {
        let mut app = App::new();
        app.apply_telemetry(Telemetry {
            battery_percent: Some(18),
            battery_watts: Some(9.0),
            battery_status: Some(BatteryStatus::Discharging),
            battery_time_secs: Some(5400),
            ..Telemetry::default()
        });
        assert_eq!(app.battery_time_secs(), Some(5400));
        assert_eq!(app.weak_battery(), Some((18, false)));

        // Sysfs bogus values (0.015 W, 61 days) are filtered out.
        app.apply_telemetry(Telemetry {
            battery_percent: Some(8),
            battery_watts: Some(0.015),
            battery_status: Some(BatteryStatus::Discharging),
            battery_time_secs: Some(5_332_560),
            ..Telemetry::default()
        });
        assert_eq!(app.battery_time_secs(), None);
        assert_eq!(app.weak_battery(), Some((8, true)));

        // UPower takes priority over sysfs while present.
        app.apply_upower_battery(Some(BatteryReading {
            status: Some(BatteryStatus::Charging),
            time_secs: Some(2700),
            watts: Some(12.0),
        }));
        assert_eq!(app.battery_time_secs(), Some(2700));
        assert_eq!(app.weak_battery(), None);

        app.apply_upower_battery(Some(BatteryReading {
            status: Some(BatteryStatus::Discharging),
            time_secs: Some(5_332_560),
            watts: Some(0.015),
        }));
        assert_eq!(app.battery_time_secs(), None);

        // Without a battery there is no warning or time.
        let empty = App::new();
        assert_eq!(empty.battery_time_secs(), None);
        assert_eq!(empty.weak_battery(), None);
    }

    #[test]
    fn battery_time_formats_hours_and_minutes() {
        assert_eq!(Lang::En.format_battery_time(8100), "~2h15m");
        assert_eq!(Lang::En.format_battery_time(2700), "~45m");
        assert_eq!(Lang::En.format_battery_time(7200), "~2h0m");
        assert_eq!(Lang::En.format_battery_time(60), "~1m");
        assert_eq!(Lang::Vi.format_battery_time(8100), "~2g15p");
        assert_eq!(Lang::Vi.format_battery_time(2700), "~45p");
    }

    #[test]
    fn weak_battery_warning_only_while_discharging() {
        let mut app = App::new();
        app.apply_telemetry(Telemetry {
            battery_percent: Some(20),
            battery_status: Some(BatteryStatus::Charging),
            ..Telemetry::default()
        });
        assert_eq!(app.weak_battery(), None);
        app.apply_telemetry(Telemetry {
            battery_percent: Some(20),
            battery_status: Some(BatteryStatus::Discharging),
            ..Telemetry::default()
        });
        assert_eq!(app.weak_battery(), Some((20, false)));
        app.apply_telemetry(Telemetry {
            battery_percent: Some(21),
            battery_status: Some(BatteryStatus::Discharging),
            ..Telemetry::default()
        });
        assert_eq!(app.weak_battery(), None);
    }

    #[test]
    fn input_ready_only_enables_intercept_after_success() {
        let mut app = App::new();
        let cmds = app.handle_input_ready(Err("no InputPlumber".into()));
        assert!(cmds.is_empty());
        assert!(matches!(app.gamepad_status, GamepadStatus::Unavailable(_)));
        let cmds = app.handle_input_ready(Ok(()));
        assert_eq!(cmds, vec![IoCommand::EnableIntercept]);
        assert_eq!(app.gamepad_status, GamepadStatus::Ready);
    }

    #[test]
    fn screen_setting_cycles_and_is_saved() {
        let mut app = online();
        app.connectors = vec!["DP-2".into(), "eDP-1".into()];
        let now = Instant::now();
        app.tab = Tab::Media;
        app.selected_row = app
            .row_list()
            .iter()
            .position(|row| *row == Row::Screen)
            .unwrap();
        assert_eq!(app.current_row(), Row::Screen);
        let cmds = app.handle_nav(NavAction::Left, false, now);
        let external = ScreenPref::Named("DP-2".into());
        assert_eq!(cmds, vec![IoCommand::SaveScreen(external.clone())]);
        assert_eq!(app.screen, external);
        assert!(app.handle_ui(UiAction::SetScreen(external), now).is_empty());
    }

    #[test]
    fn preset_actions_share_one_row_and_left_right_switches_buttons() {
        let mut app = online();
        let now = Instant::now();
        app.tab = Tab::Performance;
        let rows = app.row_list();
        let fan = rows.iter().position(|row| *row == Row::FanMode).unwrap();
        let actions = rows
            .iter()
            .position(|row| *row == Row::PresetActions)
            .unwrap();
        assert_eq!(actions, fan + 1);
        assert_eq!(actions, rows.len() - 2);
        app.selected_row = actions;
        assert_eq!(app.current_row(), Row::PresetActions);
        assert_eq!(app.preset_action_selected, 0);

        // Left/right switches between "Add" and "Delete" without moving rows.
        assert!(app.handle_nav(NavAction::Right, false, now).is_empty());
        assert_eq!(app.preset_action_selected, 1);
        assert_eq!(app.current_row(), Row::PresetActions);
        assert!(app.handle_nav(NavAction::Left, false, now).is_empty());
        assert_eq!(app.preset_action_selected, 0);

        // Enter on the delete button still needs two taps (selected_preset is "Custom").
        app.handle_nav(NavAction::Right, false, now);
        assert!(app.handle_nav(NavAction::Enter, false, now).is_empty());
        assert!(app.confirm_delete.is_some());
        assert_eq!(
            app.handle_nav(NavAction::Enter, false, now),
            vec![IoCommand::DeletePreset("Custom".into())]
        );
        assert_eq!(app.confirm_delete, None);

        // Switching back to add cancels a pending delete confirmation; add works.
        app.handle_nav(NavAction::Right, false, now);
        app.handle_nav(NavAction::Enter, false, now);
        assert!(app.confirm_delete.is_some());
        app.handle_nav(NavAction::Left, false, now);
        assert_eq!(app.confirm_delete, None);
        let cmds = app.handle_nav(NavAction::Enter, false, now);
        assert_eq!(
            cmds,
            vec![IoCommand::SavePreset(PresetDto {
                name: "Preset 1".into(),
                spl: 15,
                sppt: 18,
                fppt: 25,
                profile: "balanced".into(),
            })]
        );

        // Up/down move past the whole line, not between add and delete.
        app.selected_row = actions;
        app.handle_nav(NavAction::Up, false, now);
        assert_eq!(app.current_row(), Row::FanMode);
        app.handle_nav(NavAction::Down, false, now);
        assert_eq!(app.current_row(), Row::PresetActions);
        app.handle_nav(NavAction::Down, false, now);
        assert_eq!(app.current_row(), Row::ResetPresets);
        app.handle_nav(NavAction::Down, false, now);
        assert_eq!(app.current_row(), Row::Preset);
    }

    #[test]
    fn deleting_a_preset_needs_a_second_tap() {
        let mut app = online();
        let now = Instant::now();
        assert!(app.handle_ui(UiAction::DeletePreset, now).is_empty());
        // Doing anything else cancels the confirmation.
        app.handle_ui(UiAction::ToggleExpand, now);
        assert!(app.handle_ui(UiAction::DeletePreset, now).is_empty());
        assert_eq!(
            app.handle_ui(UiAction::DeletePreset, now),
            vec![IoCommand::DeletePreset("Custom".into())]
        );
        assert_eq!(app.confirm_delete, None);
    }

    #[test]
    fn rgb_effect_cycles_and_hides_the_color_row_when_unused() {
        let now = Instant::now();
        let mut app = App::new();
        app.daemon_online = true;
        app.apply_rgb_state(RgbStateDto {
            available: true,
            enabled: true,
            brightness: 50,
            color: 0xFF_00_00,
            effect: 1,
            battery_green_at: 75,
            battery_blue_at: 50,
            battery_yellow_at: 25,
        });
        app.tab = Tab::Rgb;
        assert!(app.row_list().contains(&Row::RgbColor));
        assert!(app.rgb_effect_uses_color());
        assert_eq!(
            app.handle_ui(UiAction::SetRgbEffect(3), now),
            vec![IoCommand::SetRgb {
                enabled: true,
                color: 0xFF_00_00,
                brightness: 50,
                effect: 3,
            }]
        );
        assert!(!app.rgb_effect_uses_color());
        assert!(app.row_list().contains(&Row::RgbEffect));
        assert!(!app.row_list().contains(&Row::RgbColor));
    }

    #[test]
    fn rgb_controls_only_work_when_led_is_available_and_debounce_brightness() {
        let mut app = online();
        let now = Instant::now();
        app.tab = Tab::Rgb;
        assert!(!app.rgb_available);
        assert!(app.handle_ui(UiAction::SetRgbEnabled(true), now).is_empty());
        assert!(
            app.handle_ui(UiAction::SetRgbColor(0xFF_00_00), now)
                .is_empty()
        );
        assert!(
            app.handle_ui(UiAction::SetRgbBrightness(60), now)
                .is_empty()
        );
        assert!(app.notice.is_some());

        // When RGB is off, child rows are hidden to keep the RGB tab tidy.
        app.apply_rgb_state(RgbStateDto {
            available: true,
            enabled: false,
            brightness: 50,
            effect: 0,
            color: 0xFF_FF_FF,
            battery_green_at: 75,
            battery_blue_at: 50,
            battery_yellow_at: 25,
        });
        assert_eq!(app.row_list(), vec![Row::Rgb]);

        assert_eq!(
            app.handle_ui(UiAction::SetRgbEnabled(true), now),
            vec![IoCommand::SetRgb {
                enabled: true,
                color: 0xFF_FF_FF,
                brightness: 50,
                effect: 0,
            }]
        );
        assert!(app.row_list().contains(&Row::RgbColor));
        assert!(app.row_list().contains(&Row::RgbBrightness));
        assert_eq!(
            app.handle_ui(UiAction::SetRgbColor(0xFF_00_00), now),
            vec![IoCommand::SetRgb {
                enabled: true,
                color: 0xFF_00_00,
                brightness: 50,
                effect: 0,
            }]
        );
        assert!(
            app.handle_ui(UiAction::SetRgbBrightness(70), now)
                .is_empty()
        );
        // A stale daemon state does not clobber the slider while debouncing.
        app.apply_rgb_state(RgbStateDto {
            available: true,
            enabled: true,
            brightness: 50,
            effect: 0,
            color: 0xFF_00_00,
            battery_green_at: 75,
            battery_blue_at: 50,
            battery_yellow_at: 25,
        });
        assert_eq!(app.rgb_brightness, 70);
        assert!(app.tick(now + Duration::from_millis(100)).is_empty());
        assert_eq!(
            app.tick(now + DEBOUNCE),
            vec![IoCommand::SetRgb {
                enabled: true,
                color: 0xFF_00_00,
                brightness: 70,
                effect: 0,
            }]
        );
        assert!(!app.pending_debounce());

        // D-pad: left/right on the brightness row nudges by 5 %, enters toggle.
        app.tab = Tab::Rgb;
        app.selected_row = app
            .row_list()
            .iter()
            .position(|row| *row == Row::RgbBrightness)
            .unwrap();
        app.handle_nav(NavAction::Right, false, now);
        assert_eq!(app.rgb_brightness, 75);
        app.selected_row = app
            .row_list()
            .iter()
            .position(|row| *row == Row::Rgb)
            .unwrap();
        assert_eq!(
            app.handle_nav(NavAction::Left, false, now),
            vec![IoCommand::SetRgb {
                enabled: false,
                color: 0xFF_00_00,
                brightness: 75,
                effect: 0,
            }]
        );
        // Turning RGB off collapses child rows immediately.
        assert_eq!(app.row_list(), vec![Row::Rgb]);

        // Missing LED: rows collapse and commands are ignored.
        app.apply_rgb_state(RgbStateDto {
            available: false,
            enabled: false,
            brightness: 50,
            effect: 0,
            color: 0xFF_FF_FF,
            battery_green_at: 75,
            battery_blue_at: 50,
            battery_yellow_at: 25,
        });
        assert!(!app.row_list().contains(&Row::RgbColor));
        assert!(app.handle_ui(UiAction::SetRgbEnabled(true), now).is_empty());
        app.handle_nav(NavAction::Close, false, now);
    }

    #[test]
    fn firmware_toggles_only_emit_commands_when_supported() {
        let mut app = online();
        let now = Instant::now();
        assert!(app.handle_ui(UiAction::SetBootSound(true), now).is_empty());
        assert!(
            app.handle_ui(UiAction::SetMcuPowersave(false), now)
                .is_empty()
        );
        assert!(app.notice.is_some());

        app.apply_firmware_state(FirmwareStateDto {
            boot_sound_supported: true,
            boot_sound: true,
            mcu_powersave_supported: false,
            mcu_powersave: false,
        });
        // No-op when already in that state.
        assert!(app.handle_ui(UiAction::SetBootSound(true), now).is_empty());
        assert_eq!(
            app.handle_ui(UiAction::SetBootSound(false), now),
            vec![IoCommand::SetFirmware(FirmwareOption::BootSound, false)]
        );
        assert!(
            app.handle_ui(UiAction::SetMcuPowersave(true), now)
                .is_empty()
        );

        app.apply_firmware_state(FirmwareStateDto {
            boot_sound_supported: true,
            boot_sound: false,
            mcu_powersave_supported: true,
            mcu_powersave: true,
        });
        app.tab = Tab::System;
        app.selected_row = app
            .row_list()
            .iter()
            .position(|row| *row == Row::McuPowersave)
            .unwrap();
        assert_eq!(
            app.handle_nav(NavAction::Left, false, now),
            vec![IoCommand::SetFirmware(FirmwareOption::McuPowersave, false)]
        );
        app.handle_nav(NavAction::Up, false, now);
        assert_eq!(app.current_row(), Row::BootSound);
        assert_eq!(
            app.handle_nav(NavAction::Enter, false, now),
            vec![IoCommand::SetFirmware(FirmwareOption::BootSound, true)]
        );
    }

    fn test_audio_outputs() -> Vec<AudioOutput> {
        vec![
            AudioOutput {
                id: 52,
                name: "Ryzen HD Audio Controller Analog Stereo".into(),
                is_default: true,
            },
            AudioOutput {
                id: 89,
                name: "Radeon High Definition Audio Controller Digital Stereo (HDMI)".into(),
                is_default: false,
            },
        ]
    }

    fn quick_ready() -> App {
        let mut app = online();
        app.apply_quick_state(
            QuickSnapshot {
                brightness: Some(50),
                volume: Some(50),
                volume_muted: false,
                audio_outputs: test_audio_outputs(),
                mic_muted: Some(false),
                display: DisplayState::default(),
                wifi: wifi_state(true),
                bluetooth: bluetooth_state(false),
            },
            Instant::now() - Duration::from_secs(1),
        );
        app
    }

    #[test]
    fn tabs_group_rows_and_up_down_stays_inside_the_active_tab() {
        let mut app = online();
        let now = Instant::now();
        assert_eq!(app.tab, Tab::Quick);
        assert_eq!(
            app.row_list(),
            vec![
                Row::InputMode,
                Row::Tools,
                Row::Brightness,
                Row::Volume,
                Row::Wifi,
                Row::Bluetooth,
            ]
        );
        // Up from the first row wraps inside Quick, never into another tab.
        app.handle_nav(NavAction::Up, false, now);
        assert_eq!(app.current_row(), Row::Bluetooth);
        app.handle_nav(NavAction::Down, false, now);
        assert_eq!(app.current_row(), Row::InputMode);

        app.handle_nav(NavAction::NextTab, false, now);
        assert_eq!(app.tab, Tab::Performance);
        assert_eq!(app.selected_row, 0);
        assert_eq!(
            app.row_list(),
            vec![
                Row::Preset,
                Row::Tdp,
                Row::Profile,
                Row::CpuBoost,
                Row::GpuClock,
                Row::FanMode,
                Row::PresetActions,
                Row::ResetPresets,
            ]
        );
        app.handle_nav(NavAction::Up, false, now);
        assert_eq!(app.current_row(), Row::ResetPresets);

        app.handle_nav(NavAction::NextTab, false, now);
        assert_eq!(app.tab, Tab::Media);
        assert_eq!(app.selected_row, 0);
        assert_eq!(
            app.row_list(),
            vec![
                Row::RefreshRate,
                Row::Vrr,
                Row::Rotation,
                Row::Screen,
                Row::AudioOutput,
                Row::MicMute,
            ]
        );

        app.handle_nav(NavAction::NextTab, false, now);
        assert_eq!(app.tab, Tab::Rgb);
        assert_eq!(app.selected_row, 0);
        assert_eq!(app.row_list(), vec![Row::Rgb]);

        app.handle_nav(NavAction::NextTab, false, now);
        assert_eq!(app.tab, Tab::Power);
        assert_eq!(app.selected_row, 0);
        assert_eq!(
            app.row_list(),
            vec![
                Row::Power,
                Row::Charge,
                Row::AcPolicy,
                Row::AcPreset,
                Row::BatteryPreset,
            ]
        );

        app.handle_nav(NavAction::NextTab, false, now);
        assert_eq!(app.tab, Tab::System);
        assert_eq!(app.selected_row, 0);
        assert_eq!(app.row_list(), vec![Row::BootSound, Row::McuPowersave]);

        app.handle_nav(NavAction::NextTab, false, now);
        assert_eq!(app.tab, Tab::Quick);
        app.handle_nav(NavAction::PrevTab, false, now);
        assert_eq!(app.tab, Tab::System);

        // Repeat tab events are ignored, like other edge-only buttons.
        app.handle_nav(NavAction::PrevTab, true, now);
        assert_eq!(app.tab, Tab::System);

        // Tapping a tab switches directly and resets the row selection.
        app.selected_row = 2;
        assert!(
            app.handle_ui(UiAction::SelectTab(Tab::Performance), now)
                .is_empty()
        );
        assert_eq!(app.tab, Tab::Performance);
        assert_eq!(app.selected_row, 0);
    }

    #[test]
    fn changing_tab_cancels_confirmations() {
        let mut app = online();
        let now = Instant::now();
        // Power confirmation is cancelled by leaving the Power tab.
        select_power_row(&mut app);
        app.handle_nav(NavAction::Enter, false, now);
        assert!(app.power_confirmation(now).is_some());
        app.handle_nav(NavAction::PrevTab, false, now);
        assert_eq!(app.tab, Tab::Rgb);
        assert_eq!(app.power_confirmation(now), None);

        // Delete & reset confirmations are cancelled by switching tabs too.
        app.handle_ui(UiAction::SelectTab(Tab::Performance), now);
        app.handle_ui(UiAction::DeletePreset, now);
        assert!(app.confirm_delete.is_some());
        app.handle_nav(NavAction::NextTab, false, now);
        assert_eq!(app.confirm_delete, None);

        app.handle_ui(UiAction::SelectTab(Tab::Performance), now);
        app.handle_ui(UiAction::ResetDefaultPresets, now);
        assert!(app.confirm_reset_presets);
        app.handle_nav(NavAction::NextTab, false, now);
        assert!(!app.confirm_reset_presets);

        // Touch tab selection also cancels pending confirmations.
        select_power_row(&mut app);
        app.handle_nav(NavAction::Enter, false, now);
        assert!(app.power_confirmation(now).is_some());
        app.handle_ui(UiAction::SelectTab(Tab::Quick), now);
        assert_eq!(app.power_confirmation(now), None);
    }

    #[test]
    fn focus_fraction_tracks_only_the_active_tab() {
        let mut app = online();
        app.tab = Tab::Quick;
        app.selected_row = 2;
        let quick = app.focus_fraction();
        assert!((0.0..=1.0).contains(&quick) && quick > 0.0);

        app.tab = Tab::System;
        app.selected_row = 2;
        let system = app.focus_fraction();
        assert!((0.0..=1.0).contains(&system) && system > 0.0);
        assert_ne!(quick, system);

        app.tab = Tab::Performance;
        app.selected_row = app
            .row_list()
            .iter()
            .position(|row| *row == Row::PresetActions)
            .unwrap();
        let last = app.focus_fraction();
        assert!(last > system && last <= 1.0);
    }

    #[test]
    fn quick_rows_are_first_and_missing_controls_are_ignored() {
        let mut app = App::new();
        assert_eq!(
            app.row_list(),
            vec![
                Row::InputMode,
                Row::Tools,
                Row::Brightness,
                Row::Volume,
                Row::Wifi,
                Row::Bluetooth,
            ]
        );
        app.tab = Tab::Performance;
        assert_eq!(app.row_list()[0], Row::Preset);
        app.tab = Tab::Quick;
        let now = Instant::now();
        app.selected_row = 2;
        assert_eq!(app.current_row(), Row::Brightness);
        assert!(app.handle_ui(UiAction::SetBrightness(40), now).is_empty());
        assert!(app.handle_nav(NavAction::Right, false, now).is_empty());
        app.handle_nav(NavAction::Down, false, now);
        assert_eq!(app.current_row(), Row::Volume);
        assert!(app.handle_ui(UiAction::SetVolume(40), now).is_empty());
        assert!(app.handle_ui(UiAction::ToggleMute, now).is_empty());
        assert!(app.handle_nav(NavAction::Left, false, now).is_empty());
        assert!(app.handle_nav(NavAction::Enter, false, now).is_empty());

        // A control that disappears later is muted and stops sending writes.
        let mut app = quick_ready();
        app.apply_quick_state(
            QuickSnapshot {
                brightness: None,
                volume: Some(50),
                volume_muted: false,
                audio_outputs: test_audio_outputs(),
                mic_muted: Some(false),
                display: DisplayState::default(),
                wifi: wifi_state(true),
                bluetooth: bluetooth_state(false),
            },
            now + Duration::from_secs(1),
        );
        assert!(app.handle_ui(UiAction::SetBrightness(40), now).is_empty());
    }

    #[test]
    fn gamepad_navigation_adjusts_by_five_percent_and_toggles_mute() {
        let mut app = quick_ready();
        let now = Instant::now();
        app.selected_row = app
            .row_list()
            .iter()
            .position(|row| *row == Row::Brightness)
            .unwrap();
        assert_eq!(app.current_row(), Row::Brightness);
        assert_eq!(
            app.handle_nav(NavAction::Left, false, now),
            vec![IoCommand::Quick(QuickCommand::SetBrightness(45))]
        );
        assert_eq!(app.brightness, Some(45));
        assert_eq!(
            app.handle_nav(NavAction::Right, false, now),
            vec![IoCommand::Quick(QuickCommand::SetBrightness(50))]
        );
        // Brightness never goes below 1 %.
        app.handle_ui(UiAction::SetBrightness(3), now);
        assert_eq!(
            app.handle_nav(NavAction::Left, false, now),
            vec![IoCommand::Quick(QuickCommand::SetBrightness(1))]
        );
        assert!(app.handle_nav(NavAction::Left, false, now).is_empty());

        app.handle_nav(NavAction::Down, false, now);
        assert_eq!(app.current_row(), Row::Volume);
        assert_eq!(
            app.handle_nav(NavAction::Right, false, now),
            vec![IoCommand::Quick(QuickCommand::SetVolume(55))]
        );
        assert_eq!(
            app.handle_nav(NavAction::Enter, false, now),
            vec![IoCommand::Quick(QuickCommand::SetMute(true))]
        );
        assert!(app.volume_muted);
        assert_eq!(
            app.handle_nav(NavAction::Enter, false, now),
            vec![IoCommand::Quick(QuickCommand::SetMute(false))]
        );
        assert!(!app.volume_muted);
    }

    #[test]
    fn slider_set_uses_touch_step_values() {
        let mut app = quick_ready();
        let now = Instant::now();
        assert_eq!(
            app.handle_ui(UiAction::SetBrightness(73), now),
            vec![IoCommand::Quick(QuickCommand::SetBrightness(73))]
        );
        assert_eq!(
            app.handle_ui(UiAction::SetVolume(42), now),
            vec![IoCommand::Quick(QuickCommand::SetVolume(42))]
        );
        assert_eq!(
            app.handle_ui(UiAction::ToggleMute, now),
            vec![IoCommand::Quick(QuickCommand::SetMute(true))]
        );
    }

    #[test]
    fn external_values_do_not_overwrite_sliders_while_dragging() {
        let mut app = quick_ready();
        let t0 = Instant::now();
        assert_eq!(
            app.handle_ui(UiAction::SetBrightness(70), t0),
            vec![IoCommand::Quick(QuickCommand::SetBrightness(70))]
        );
        // External change within 350 ms is ignored for the edited slider only.
        app.apply_quick_state(
            QuickSnapshot {
                brightness: Some(20),
                volume: Some(20),
                volume_muted: true,
                audio_outputs: test_audio_outputs(),
                mic_muted: Some(false),
                display: DisplayState::default(),
                wifi: wifi_state(true),
                bluetooth: bluetooth_state(false),
            },
            t0 + Duration::from_millis(100),
        );
        assert_eq!(app.brightness, Some(70));
        assert_eq!(app.volume, Some(20));
        assert!(app.volume_muted);

        let volume_adjust = t0 + Duration::from_millis(200);
        assert_eq!(
            app.handle_ui(UiAction::SetVolume(80), volume_adjust),
            vec![IoCommand::Quick(QuickCommand::SetVolume(80))]
        );
        // 200 ms later volume is still protected; brightness protection ended.
        app.apply_quick_state(
            QuickSnapshot {
                brightness: Some(25),
                volume: Some(30),
                volume_muted: false,
                audio_outputs: test_audio_outputs(),
                mic_muted: Some(false),
                display: DisplayState::default(),
                wifi: wifi_state(true),
                bluetooth: bluetooth_state(false),
            },
            t0 + Duration::from_millis(400),
        );
        assert_eq!(app.brightness, Some(25));
        assert_eq!(app.volume, Some(80));
        assert!(app.volume_muted);

        // After ~350 ms from the last adjustment external values are accepted.
        app.apply_quick_state(
            QuickSnapshot {
                brightness: Some(25),
                volume: Some(30),
                volume_muted: false,
                audio_outputs: test_audio_outputs(),
                mic_muted: Some(false),
                display: DisplayState::default(),
                wifi: wifi_state(true),
                bluetooth: bluetooth_state(false),
            },
            volume_adjust + ADJUST_SUPPRESS,
        );
        assert_eq!(app.volume, Some(30));
        assert!(!app.volume_muted);
    }

    #[test]
    fn notice_after_failed_write_allows_real_values_through_suppression() {
        let mut app = quick_ready();
        let t0 = Instant::now();
        app.handle_ui(UiAction::SetBrightness(70), t0);
        app.handle_ui(UiAction::SetVolume(80), t0);
        app.set_quick_notice("Brightness: write failed".into());
        app.apply_quick_state(
            QuickSnapshot {
                brightness: Some(50),
                volume: Some(50),
                volume_muted: false,
                audio_outputs: test_audio_outputs(),
                mic_muted: Some(false),
                display: DisplayState::default(),
                wifi: wifi_state(true),
                bluetooth: bluetooth_state(false),
            },
            t0 + Duration::from_millis(10),
        );
        assert_eq!(app.brightness, Some(50));
        assert_eq!(app.volume, Some(50));
    }

    fn display_state(current_hz: f32) -> DisplayState {
        DisplayState {
            available: true,
            output: "eDP-1".into(),
            resolution: "1600x900".into(),
            current_hz: Some(current_hz),
            can_60: true,
            can_120: true,
            vrr_supported: true,
            vrr: Some(VrrPolicy::Automatic),
            rotation: Some(crate::display::Rotation::Normal),
            rotation_pending: false,
        }
    }

    fn snapshot_with_display(display: DisplayState) -> QuickSnapshot {
        QuickSnapshot {
            brightness: Some(50),
            volume: Some(50),
            volume_muted: false,
            audio_outputs: test_audio_outputs(),
            mic_muted: Some(false),
            display,
            wifi: wifi_state(true),
            bluetooth: bluetooth_state(false),
        }
    }

    #[test]
    fn refresh_rate_and_vrr_lock_duplicate_changes() {
        let mut app = quick_ready();
        app.tab = Tab::Media;
        let now = Instant::now();
        app.apply_quick_state(snapshot_with_display(display_state(59.95)), now);
        app.selected_row = app
            .row_list()
            .iter()
            .position(|row| *row == Row::RefreshRate)
            .unwrap();
        assert_eq!(
            app.handle_nav(NavAction::Right, false, now),
            vec![IoCommand::Quick(QuickCommand::SetRefreshRate(120))]
        );
        // The backend now reports the requested mode; the lock still blocks.
        app.apply_quick_state(snapshot_with_display(display_state(120.0)), now);
        assert!(app.handle_nav(NavAction::Left, false, now).is_empty());
        assert!(app.handle_ui(UiAction::SetRefreshRate(60), now).is_empty());
        let after_lock = now + DISPLAY_TRANSITION;
        assert_eq!(
            app.handle_ui(UiAction::SetRefreshRate(60), after_lock),
            vec![IoCommand::Quick(QuickCommand::SetRefreshRate(60))]
        );

        let mut snapshot = snapshot_with_display(display_state(60.0));
        snapshot.display.vrr = Some(VrrPolicy::Automatic);
        let vrr_now = after_lock + DISPLAY_TRANSITION;
        app.apply_quick_state(snapshot.clone(), vrr_now);
        app.selected_row = app
            .row_list()
            .iter()
            .position(|row| *row == Row::Vrr)
            .unwrap();
        assert_eq!(
            app.handle_nav(NavAction::Right, false, vrr_now),
            vec![IoCommand::Quick(QuickCommand::SetVrr(VrrPolicy::Always))]
        );
        assert!(app.handle_nav(NavAction::Left, false, vrr_now).is_empty());
        snapshot.display.vrr = Some(VrrPolicy::Always);
        app.apply_quick_state(snapshot.clone(), vrr_now);
        assert!(
            app.handle_ui(UiAction::SetVrr(VrrPolicy::Never), vrr_now)
                .is_empty()
        );
        let vrr_after = vrr_now + DISPLAY_TRANSITION;
        assert_eq!(
            app.handle_ui(UiAction::SetVrr(VrrPolicy::Never), vrr_after),
            vec![IoCommand::Quick(QuickCommand::SetVrr(VrrPolicy::Never))]
        );

        // Unsupported modes or incapable VRR send nothing.
        let mut unsupported = display_state(60.0);
        unsupported.can_120 = false;
        unsupported.vrr_supported = false;
        unsupported.vrr = None;
        app.apply_quick_state(snapshot_with_display(unsupported), vrr_after);
        let later = vrr_after + DISPLAY_TRANSITION * 2;
        assert!(
            app.handle_ui(UiAction::SetRefreshRate(120), later)
                .is_empty()
        );
        assert_eq!(
            app.handle_ui(UiAction::SetRefreshRate(120), later),
            Vec::new()
        );
        app.selected_row = app
            .row_list()
            .iter()
            .position(|row| *row == Row::Vrr)
            .unwrap();
        for action in [NavAction::Left, NavAction::Right, NavAction::Enter] {
            assert!(app.handle_nav(action, false, later).is_empty());
        }
    }

    #[test]
    fn display_rotation_needs_confirmation_and_works_from_nav() {
        let mut app = quick_ready();
        app.tab = Tab::Media;
        let now = Instant::now();
        app.apply_quick_state(snapshot_with_display(display_state(119.95)), now);
        assert!(app.row_list().contains(&Row::Rotation));
        assert!(!app.row_list().contains(&Row::RotationConfirm));
        assert_eq!(
            app.handle_ui(UiAction::SetRotation(Rotation::Left), now),
            vec![IoCommand::Quick(QuickCommand::SetRotation(Rotation::Left))]
        );
        assert_eq!(app.display.rotation, Some(Rotation::Left));
        assert!(app.display.rotation_pending);
        assert!(app.row_list().contains(&Row::RotationConfirm));
        // Lock blocks a second rotation during the modeset transition.
        assert!(
            app.handle_ui(UiAction::SetRotation(Rotation::Right), now)
                .is_empty()
        );
        let after = now + DISPLAY_TRANSITION;
        assert_eq!(
            app.handle_ui(UiAction::ConfirmRotation, after),
            vec![IoCommand::Quick(QuickCommand::ConfirmRotation)]
        );
        assert!(!app.display.rotation_pending);
        assert!(!app.row_list().contains(&Row::RotationConfirm));
        assert!(app.handle_ui(UiAction::ConfirmRotation, after).is_empty());

        // Pending rotation can be confirmed with A on the confirmation row.
        let mut snapshot = snapshot_with_display(display_state(119.95));
        snapshot.display.rotation = Some(Rotation::Right);
        snapshot.display.rotation_pending = true;
        app.apply_quick_state(snapshot, after);
        app.selected_row = app
            .row_list()
            .iter()
            .position(|row| *row == Row::RotationConfirm)
            .unwrap();
        assert_eq!(
            app.handle_nav(NavAction::Enter, false, after),
            vec![IoCommand::Quick(QuickCommand::ConfirmRotation)]
        );

        // External output never offers rotation.
        let mut external = display_state(60.0);
        external.output = "DP-2".into();
        external.rotation = None;
        app.apply_quick_state(snapshot_with_display(external), after + DISPLAY_TRANSITION);
        let later = after + DISPLAY_TRANSITION * 2;
        assert!(
            app.handle_ui(UiAction::SetRotation(Rotation::Left), later)
                .is_empty()
        );
        assert!(app.notice.is_some());
    }

    #[test]
    fn steam_fps_closes_panel_with_post_close_action_when_online() {
        let mut app = App::new();
        let now = Instant::now();
        // Offline daemon cannot send the uinput F10 key.
        assert!(app.handle_ui(UiAction::ToggleSteamFps, now).is_empty());
        assert!(app.notice.is_some());
        assert_eq!(app.post_close_action, None);

        let mut app = online();
        app.selected_row = app
            .row_list()
            .iter()
            .position(|row| *row == Row::Tools)
            .unwrap();
        app.tool_selected = 0;
        let commands = app.handle_nav(NavAction::Enter, false, now);
        assert!(commands.contains(&IoCommand::Shutdown));
        assert_eq!(app.post_close_action, Some(PostCloseAction::ToggleSteamFps));
    }

    #[test]
    fn input_mode_cycles_xbox_mouse_and_deck_only_when_available() {
        let mut app = online();
        let now = Instant::now();
        assert!(
            app.handle_ui(UiAction::SetInputMode(InputMode::Mouse), now)
                .is_empty()
        );
        assert!(app.notice.is_some());

        app.apply_input_mode(InputModeDto {
            available: true,
            mode: "deck".into(),
        });
        assert_eq!(app.input_mode, InputMode::Deck);
        assert_eq!(
            app.handle_ui(UiAction::SetInputMode(InputMode::Gamepad), now),
            vec![IoCommand::SetInputMode(InputMode::Gamepad)]
        );
        assert_eq!(app.input_mode, InputMode::Gamepad);
        assert!(
            app.handle_ui(UiAction::SetInputMode(InputMode::Gamepad), now)
                .is_empty()
        );

        // Enter/Right cycles Gamepad -> Mouse -> Deck -> Gamepad.
        app.selected_row = app
            .row_list()
            .iter()
            .position(|row| *row == Row::InputMode)
            .unwrap();
        assert_eq!(
            app.handle_nav(NavAction::Right, false, now),
            vec![IoCommand::SetInputMode(InputMode::Mouse)]
        );
        assert_eq!(
            app.handle_nav(NavAction::Enter, false, now),
            vec![IoCommand::SetInputMode(InputMode::Deck)]
        );
        assert_eq!(
            app.handle_nav(NavAction::Left, false, now),
            vec![IoCommand::SetInputMode(InputMode::Mouse)]
        );

        app.apply_input_mode(InputModeDto {
            available: false,
            mode: "mouse".into(),
        });
        assert_eq!(app.input_mode, InputMode::Gamepad);
        assert!(
            app.handle_ui(UiAction::SetInputMode(InputMode::Mouse), now)
                .is_empty()
        );
    }

    #[test]
    fn tools_choose_and_close_with_post_close_action() {
        let mut app = quick_ready();
        let now = Instant::now();
        app.selected_row = app
            .row_list()
            .iter()
            .position(|row| *row == Row::Tools)
            .unwrap();
        assert_eq!(app.tool_selected, 0);
        app.handle_nav(NavAction::Right, false, now);
        assert_eq!(app.tool_selected, 1);
        app.handle_nav(NavAction::Right, false, now);
        assert_eq!(app.tool_selected, 2);
        app.handle_nav(NavAction::Left, false, now);
        assert_eq!(app.tool_selected, 1);
        let commands = app.handle_nav(NavAction::Enter, false, now);
        assert!(commands.contains(&IoCommand::Shutdown));
        assert_eq!(
            app.post_close_action,
            Some(PostCloseAction::VirtualKeyboard)
        );
        assert!(app.closing);

        let mut app = quick_ready();
        let commands = app.handle_ui(UiAction::TakeScreenshot, now);
        assert!(commands.contains(&IoCommand::Shutdown));
        assert_eq!(app.post_close_action, Some(PostCloseAction::Screenshot));
        // Once closing, a second action is ignored and does not overwrite.
        assert!(app.handle_ui(UiAction::OpenVirtualKeyboard, now).is_empty());
        assert_eq!(app.post_close_action, Some(PostCloseAction::Screenshot));
    }

    fn radio_snapshot(wifi: RadioState, bluetooth: RadioState) -> QuickSnapshot {
        QuickSnapshot {
            brightness: Some(50),
            volume: Some(50),
            volume_muted: false,
            audio_outputs: test_audio_outputs(),
            mic_muted: Some(false),
            display: DisplayState::default(),
            wifi,
            bluetooth,
        }
    }

    #[test]
    fn audio_output_and_mic_navigation_and_touch() {
        let mut app = quick_ready();
        app.tab = Tab::Media;
        let now = Instant::now();
        app.selected_row = app
            .row_list()
            .iter()
            .position(|row| *row == Row::AudioOutput)
            .unwrap();
        assert_eq!(
            app.handle_nav(NavAction::Right, false, now),
            vec![IoCommand::Quick(QuickCommand::SetAudioOutput(89))]
        );
        assert!(app.audio_outputs[1].is_default);
        assert_eq!(
            app.handle_nav(NavAction::Enter, false, now),
            vec![IoCommand::Quick(QuickCommand::SetAudioOutput(52))]
        );
        assert!(app.audio_outputs[0].is_default);
        assert_eq!(
            app.handle_ui(UiAction::CycleAudioOutput(-1), now),
            vec![IoCommand::Quick(QuickCommand::SetAudioOutput(89))]
        );

        app.selected_row = app
            .row_list()
            .iter()
            .position(|row| *row == Row::MicMute)
            .unwrap();
        assert_eq!(
            app.handle_nav(NavAction::Enter, false, now),
            vec![IoCommand::Quick(QuickCommand::SetMicMute(true))]
        );
        assert_eq!(app.mic_muted, Some(true));
        assert_eq!(
            app.handle_nav(NavAction::Right, false, now),
            vec![IoCommand::Quick(QuickCommand::SetMicMute(false))]
        );
        assert_eq!(app.mic_muted, Some(false));
        assert_eq!(
            app.handle_nav(NavAction::Left, false, now),
            vec![IoCommand::Quick(QuickCommand::SetMicMute(true))]
        );
        assert_eq!(
            app.handle_ui(UiAction::SetMicMute(false), now),
            vec![IoCommand::Quick(QuickCommand::SetMicMute(false))]
        );

        // One sink disables switching; a missing source disables the mic.
        app.apply_quick_state(
            QuickSnapshot {
                brightness: Some(50),
                volume: Some(50),
                volume_muted: false,
                audio_outputs: vec![AudioOutput {
                    id: 52,
                    name: "Chỉ một đầu ra".into(),
                    is_default: true,
                }],
                mic_muted: None,
                display: DisplayState::default(),
                wifi: wifi_state(true),
                bluetooth: bluetooth_state(false),
            },
            now,
        );
        app.selected_row = app
            .row_list()
            .iter()
            .position(|row| *row == Row::AudioOutput)
            .unwrap();
        for action in [NavAction::Left, NavAction::Right, NavAction::Enter] {
            assert!(app.handle_nav(action, false, now).is_empty());
        }
        app.selected_row = app
            .row_list()
            .iter()
            .position(|row| *row == Row::MicMute)
            .unwrap();
        for action in [NavAction::Left, NavAction::Right, NavAction::Enter] {
            assert!(app.handle_nav(action, false, now).is_empty());
        }
        assert!(app.handle_ui(UiAction::SetMicMute(true), now).is_empty());
    }

    #[test]
    fn gamepad_navigation_controls_wifi_and_bluetooth() {
        let mut app = quick_ready();
        let now = Instant::now();
        let mut snapshot = radio_snapshot(wifi_state(false), bluetooth_state(false));
        app.apply_quick_state(snapshot.clone(), now);

        // InputMode(0) Tools(1) Brightness(2) Volume(3) Wifi(4) Bluetooth(5).
        for _ in 0..4 {
            app.handle_nav(NavAction::Down, false, now);
        }
        assert_eq!(app.current_row(), Row::Wifi);

        // Right turns on, left turns off.
        assert_eq!(
            app.handle_nav(NavAction::Right, false, now),
            vec![IoCommand::Quick(QuickCommand::SetWifi(true))]
        );
        snapshot.wifi = wifi_state(true);
        app.apply_quick_state(snapshot.clone(), now);
        assert_eq!(
            app.handle_nav(NavAction::Left, false, now),
            vec![IoCommand::Quick(QuickCommand::SetWifi(false))]
        );
        snapshot.wifi = wifi_state(false);
        app.apply_quick_state(snapshot.clone(), now);

        // A (Enter) toggles both ways.
        assert_eq!(
            app.handle_nav(NavAction::Enter, false, now),
            vec![IoCommand::Quick(QuickCommand::SetWifi(true))]
        );
        snapshot.wifi = wifi_state(true);
        app.apply_quick_state(snapshot.clone(), now);
        assert_eq!(
            app.handle_nav(NavAction::Enter, false, now),
            vec![IoCommand::Quick(QuickCommand::SetWifi(false))]
        );
        snapshot.wifi = wifi_state(false);
        app.apply_quick_state(snapshot.clone(), now);

        app.handle_nav(NavAction::Down, false, now);
        assert_eq!(app.current_row(), Row::Bluetooth);
        assert_eq!(
            app.handle_nav(NavAction::Right, false, now),
            vec![IoCommand::Quick(QuickCommand::SetBluetooth(true))]
        );
        snapshot.bluetooth = bluetooth_state(true);
        app.apply_quick_state(snapshot.clone(), now);
        assert_eq!(
            app.handle_nav(NavAction::Left, false, now),
            vec![IoCommand::Quick(QuickCommand::SetBluetooth(false))]
        );
        snapshot.bluetooth = bluetooth_state(false);
        app.apply_quick_state(snapshot.clone(), now);
        assert_eq!(
            app.handle_nav(NavAction::Enter, false, now),
            vec![IoCommand::Quick(QuickCommand::SetBluetooth(true))]
        );
        snapshot.bluetooth = bluetooth_state(true);
        app.apply_quick_state(snapshot.clone(), now);
        assert_eq!(
            app.handle_nav(NavAction::Enter, false, now),
            vec![IoCommand::Quick(QuickCommand::SetBluetooth(false))]
        );
    }

    #[test]
    fn radio_touch_toggle_sends_commands() {
        let mut app = quick_ready();
        let now = Instant::now();
        let snapshot = radio_snapshot(wifi_state(false), bluetooth_state(false));
        app.apply_quick_state(snapshot.clone(), now);
        assert_eq!(
            app.handle_ui(UiAction::SetWifi(true), now),
            vec![IoCommand::Quick(QuickCommand::SetWifi(true))]
        );
        assert_eq!(
            app.handle_ui(UiAction::SetBluetooth(true), now),
            vec![IoCommand::Quick(QuickCommand::SetBluetooth(true))]
        );
    }

    #[test]
    fn radio_commands_are_ignored_when_missing_blocked_or_busy() {
        let mut app = quick_ready();
        let now = Instant::now();
        let wifi_row = app
            .row_list()
            .iter()
            .position(|row| *row == Row::Wifi)
            .unwrap();
        let bluetooth_row = app
            .row_list()
            .iter()
            .position(|row| *row == Row::Bluetooth)
            .unwrap();

        // No adapter / service off: no commands in any direction.
        app.apply_quick_state(
            radio_snapshot(RadioState::default(), RadioState::default()),
            now,
        );
        app.selected_row = wifi_row;
        for action in [NavAction::Left, NavAction::Right, NavAction::Enter] {
            assert!(app.handle_nav(action, false, now).is_empty());
        }
        assert!(app.handle_ui(UiAction::SetWifi(true), now).is_empty());
        app.selected_row = bluetooth_row;
        for action in [NavAction::Left, NavAction::Right, NavAction::Enter] {
            assert!(app.handle_nav(action, false, now).is_empty());
        }
        assert!(app.handle_ui(UiAction::SetBluetooth(true), now).is_empty());

        let blocked_wifi = RadioState {
            available: true,
            hardware_blocked: true,
            ..RadioState::default()
        };
        let blocked_bluetooth = RadioState {
            available: true,
            hardware_blocked: true,
            ..RadioState::default()
        };
        app.notice = None;
        app.apply_quick_state(radio_snapshot(blocked_wifi, blocked_bluetooth), now);
        app.selected_row = wifi_row;
        assert!(app.handle_nav(NavAction::Right, false, now).is_empty());
        assert!(app.notice.as_deref().is_some_and(|n| n.contains("Wi-Fi")));
        app.notice = None;
        app.selected_row = bluetooth_row;
        assert!(app.handle_nav(NavAction::Right, false, now).is_empty());
        assert!(
            app.notice
                .as_deref()
                .is_some_and(|n| n.contains("Bluetooth"))
        );

        // Busy transition: duplicate commands are dropped.
        let busy_wifi = RadioState {
            available: true,
            enabled: false,
            busy: true,
            ..RadioState::default()
        };
        let busy_bluetooth = RadioState {
            available: true,
            enabled: false,
            busy: true,
            ..RadioState::default()
        };
        app.notice = None;
        app.apply_quick_state(radio_snapshot(busy_wifi, busy_bluetooth), now);
        app.selected_row = wifi_row;
        for action in [NavAction::Left, NavAction::Right, NavAction::Enter] {
            assert!(app.handle_nav(action, false, now).is_empty());
        }
        app.selected_row = bluetooth_row;
        for action in [NavAction::Left, NavAction::Right, NavAction::Enter] {
            assert!(app.handle_nav(action, false, now).is_empty());
        }
        assert!(app.notice.is_none());
    }

    fn inhibitor(what: &str, who: &str, why: &str, mode: &str) -> InhibitorDto {
        InhibitorDto {
            what: what.into(),
            who: who.into(),
            why: why.into(),
            mode: mode.into(),
            uid: 0,
            pid: 1,
        }
    }

    fn select_power_row(app: &mut App) {
        app.tab = Tab::Power;
        app.selected_row = app
            .row_list()
            .iter()
            .position(|row| *row == Row::Power)
            .unwrap();
    }

    fn listed_request(cmds: &[IoCommand]) -> u64 {
        match cmds {
            [IoCommand::ListInhibitors(id)] => *id,
            other => panic!("expected one inhibitor request, got {other:?}"),
        }
    }

    fn ready_confirmation(
        app: &mut App,
        request_id: u64,
        now: Instant,
        inhibitors: Vec<InhibitorDto>,
        pacman_locked: bool,
    ) {
        app.apply_power_inhibitors(request_id, inhibitors, pacman_locked, now);
    }

    #[test]
    fn power_inhibitor_filter_keeps_target_tokens_and_drops_only_delay() {
        let inhibitors = vec![
            inhibitor("sleep", "ModemManager", "modem đang bận", "block"),
            inhibitor("sleep", "plasmashell", "chờ chút", "delay"),
            inhibitor("sleep:handle-lid-switch", "systemd-logind", "nắp", "block"),
            inhibitor(
                "shutdown:sleep:handle-power-key",
                "systemd-logind",
                "phím nguồn",
                "block",
            ),
            inhibitor("idle", "idle", "không dùng", "block"),
            inhibitor("shutdown", "PackageKit", "cập nhật", "block"),
            inhibitor("sleep", "Game", "đang lưu", "block"),
            inhibitor("sleep", "Video", "đang phát", "block"),
            inhibitor("sleep", "Fourth", "bị cắt", "block"),
        ];
        let sleep = relevant_inhibitors(&inhibitors, PowerAction::Suspend);
        assert_eq!(sleep.len(), POWER_INHIBITOR_LINES);
        let lines = inhibitor_lines(&inhibitors, PowerAction::Suspend);
        assert_eq!(
            lines,
            vec![
                "ModemManager: modem đang bận",
                "systemd-logind: nắp",
                "systemd-logind: phím nguồn"
            ]
        );
        let shutdown = inhibitor_lines(&inhibitors, PowerAction::Reboot);
        assert_eq!(
            shutdown,
            vec!["systemd-logind: phím nguồn", "PackageKit: cập nhật"]
        );
        assert_eq!(
            inhibitor_lines(&inhibitors, PowerAction::PowerOff),
            shutdown
        );

        // Mixed/merged `what` tokens still match, and who handle-/idle does not
        // exclude a valid sleep inhibitor.
        let merged = vec![
            inhibitor("sleep:idle", "systemd-logind", "ghép", "block"),
            inhibitor("sleep", "handle-power-key", "who lạ", "block"),
            inhibitor("idle", "systemd-logind", "không", "block"),
            inhibitor("sleep", "x", "trễ", "delay"),
        ];
        assert_eq!(
            inhibitor_lines(&merged, PowerAction::Suspend),
            vec!["systemd-logind: ghép", "handle-power-key: who lạ"]
        );
    }

    #[test]
    fn power_second_press_waits_for_inhibitors_then_four_hundred_ms() {
        let mut app = online();
        select_power_row(&mut app);
        let t0 = Instant::now();
        assert_eq!(app.power_choice, PowerAction::Suspend);
        let cmds = app.handle_nav(NavAction::Enter, false, t0);
        let request_id = listed_request(&cmds);
        assert_eq!(app.power_confirmation(t0), Some(PowerAction::Suspend));

        // Before the inhibitor list returns a second press does nothing.
        assert!(
            app.handle_nav(NavAction::Enter, false, t0 + Duration::from_millis(500))
                .is_empty()
        );
        assert_eq!(
            app.power_confirmation(t0 + Duration::from_millis(500)),
            Some(PowerAction::Suspend)
        );
        assert!(!app.power_busy);

        let ready = t0 + Duration::from_millis(600);
        ready_confirmation(&mut app, request_id, ready, Vec::new(), false);
        assert!(app.power_inhibitor_lines(ready).is_empty());

        // The 400 ms grace counts from the list arriving, not the first tap.
        assert!(
            app.handle_nav(
                NavAction::Enter,
                false,
                ready + POWER_FIRST_PRESS_IGNORE - Duration::from_millis(1)
            )
            .is_empty()
        );
        assert_eq!(app.power_confirmation(ready), Some(PowerAction::Suspend));

        let cmds = app.handle_nav(NavAction::Enter, false, ready + POWER_FIRST_PRESS_IGNORE);
        assert_eq!(cmds, vec![IoCommand::Power(PowerAction::Suspend)]);
        assert!(app.power_busy);
        assert_eq!(app.power_confirmation(ready), None);
    }

    #[test]
    fn power_inhibitor_wait_and_confirmation_timeouts() {
        let mut app = online();
        select_power_row(&mut app);
        let t0 = Instant::now();
        let request_id = listed_request(&app.handle_nav(NavAction::Enter, false, t0));

        // Waiting more than 2 s for the inhibitor list cancels the confirmation.
        let late = t0 + POWER_INHIBITOR_WAIT;
        assert_eq!(app.power_confirmation(late), None);
        let cmds = app.handle_nav(NavAction::Enter, false, late);
        let replacement = listed_request(&cmds);
        assert_ne!(replacement, request_id);
        assert_eq!(app.power_confirmation(late), Some(PowerAction::Suspend));

        // Late result/error from the old request cannot touch the new one.
        ready_confirmation(
            &mut app,
            request_id,
            late + Duration::from_millis(1),
            vec![inhibitor("sleep", "Old", "cũ", "block")],
            true,
        );
        assert!(
            app.power_inhibitor_lines(late + Duration::from_millis(1))
                .is_empty()
        );
        assert!(!app.power_updating(late + Duration::from_millis(1)));
        app.set_power_inhibitor_error(request_id, "lỗi cũ".into(), late + Duration::from_millis(2));
        assert_eq!(app.power_error, None);
        assert_eq!(
            app.power_confirmation(late + Duration::from_millis(2)),
            Some(PowerAction::Suspend)
        );

        // The matching request still works, and its 5 s deadline starts on arrival.
        let ready = late + Duration::from_millis(10);
        ready_confirmation(
            &mut app,
            replacement,
            ready,
            vec![inhibitor("sleep", "New", "mới", "block")],
            false,
        );
        assert_eq!(app.power_inhibitor_lines(ready), vec!["New: mới"]);
        assert_eq!(
            app.power_confirmation(ready + POWER_CONFIRM_TIMEOUT - Duration::from_millis(1)),
            Some(PowerAction::Suspend)
        );
        assert_eq!(app.power_confirmation(ready + POWER_CONFIRM_TIMEOUT), None);
        assert!(
            app.power_inhibitor_lines(ready + POWER_CONFIRM_TIMEOUT)
                .is_empty()
        );
        let cmds = app.handle_nav(NavAction::Enter, false, ready + POWER_CONFIRM_TIMEOUT);
        assert_ne!(listed_request(&cmds), replacement);
    }

    #[test]
    fn power_lookup_business_error_cancels_only_matching_confirmation() {
        let mut app = online();
        let t0 = Instant::now();
        app.handle_ui(UiAction::PowerPress(PowerAction::Suspend), t0);
        let first = match app.power_confirm.as_ref() {
            Some(confirm) => confirm.request_id,
            None => panic!("confirmation expected"),
        };
        app.set_power_inhibitor_error(first, "lỗi tra cứu".into(), t0);
        assert_eq!(app.power_error.as_deref(), Some("lỗi tra cứu"));
        assert_eq!(app.power_confirmation(t0), None);
        assert!(!app.power_busy);
    }

    #[test]
    fn tapping_another_power_button_switches_and_starts_new_confirmation() {
        let mut app = online();
        let t0 = Instant::now();
        let first = listed_request(&app.handle_ui(UiAction::PowerPress(PowerAction::Suspend), t0));
        assert_eq!(app.power_choice, PowerAction::Suspend);
        assert_eq!(app.power_confirmation(t0), Some(PowerAction::Suspend));

        let second = listed_request(&app.handle_ui(
            UiAction::PowerPress(PowerAction::PowerOff),
            t0 + Duration::from_millis(10),
        ));
        assert_ne!(first, second);
        assert_eq!(app.power_choice, PowerAction::PowerOff);
        assert_eq!(
            app.power_confirmation(t0 + Duration::from_millis(10)),
            Some(PowerAction::PowerOff)
        );
        assert_eq!(app.current_row(), Row::Power);
        assert_eq!(app.tab, Tab::Power);
        assert_eq!(
            app.selected_row,
            app.row_list()
                .iter()
                .position(|row| *row == Row::Power)
                .unwrap()
        );

        // Old lookup result/error does not affect the new button's confirmation.
        ready_confirmation(
            &mut app,
            first,
            t0 + Duration::from_millis(20),
            Vec::new(),
            true,
        );
        assert!(!app.power_updating(t0 + Duration::from_millis(20)));
        app.set_power_inhibitor_error(first, "lỗi cũ".into(), t0 + Duration::from_millis(30));
        assert_eq!(app.power_error, None);
        assert_eq!(
            app.power_confirmation(t0 + Duration::from_millis(30)),
            Some(PowerAction::PowerOff)
        );

        // Two taps are enough: the first already selected and opened confirmation.
        let ready = t0 + Duration::from_millis(40);
        ready_confirmation(&mut app, second, ready, Vec::new(), false);
        let cmds = app.handle_ui(
            UiAction::PowerPress(PowerAction::PowerOff),
            ready + POWER_FIRST_PRESS_IGNORE,
        );
        assert_eq!(cmds, vec![IoCommand::Power(PowerAction::PowerOff)]);
        assert!(app.power_busy);
    }

    #[test]
    fn tapping_reboot_without_confirmation_needs_only_two_taps() {
        let mut app = online();
        let t0 = Instant::now();
        let request = listed_request(&app.handle_ui(UiAction::PowerPress(PowerAction::Reboot), t0));
        assert_eq!(app.power_choice, PowerAction::Reboot);
        assert_eq!(app.power_confirmation(t0), Some(PowerAction::Reboot));
        let ready = t0 + Duration::from_millis(10);
        ready_confirmation(&mut app, request, ready, Vec::new(), false);
        let cmds = app.handle_ui(
            UiAction::PowerPress(PowerAction::Reboot),
            ready + POWER_FIRST_PRESS_IGNORE,
        );
        assert_eq!(cmds, vec![IoCommand::Power(PowerAction::Reboot)]);
    }

    #[test]
    fn power_busy_locks_buttons_and_never_sticks() {
        let mut app = online();
        select_power_row(&mut app);
        let t0 = Instant::now();
        app.power_busy = true;
        for action in PowerAction::ALL {
            assert!(app.handle_ui(UiAction::PowerPress(action), t0).is_empty());
            assert!(app.handle_nav(NavAction::Enter, false, t0).is_empty());
        }
        assert!(app.handle_nav(NavAction::Right, false, t0).is_empty());
        assert_eq!(app.power_choice, PowerAction::Suspend);
        assert_eq!(app.power_confirmation(t0), None);
        assert!(app.handle_input_ready(Ok(())).is_empty());

        app.set_power_error("lỗi".into());
        assert!(!app.power_busy);
        app.power_busy = true;
        app.power_done();
        assert!(!app.power_busy);
        app.power_busy = true;
        app.set_daemon_error("daemon chết".into());
        assert!(!app.power_busy);
    }

    #[test]
    fn late_input_ready_after_closing_does_not_enable_intercept() {
        let mut app = online();
        app.request_close();
        assert!(app.closing);
        assert!(app.handle_input_ready(Ok(())).is_empty());
        assert_eq!(app.gamepad_status, GamepadStatus::Ready);
    }

    #[test]
    fn power_confirmation_cancels_on_choice_move_row_b_and_other_action() {
        let mut app = online();
        let t0 = Instant::now();
        select_power_row(&mut app);
        app.handle_nav(NavAction::Enter, false, t0);
        assert!(app.power_confirmation(t0).is_some());

        // Changing the button with left/right cancels; the new choice needs two taps.
        assert!(app.handle_nav(NavAction::Right, false, t0).is_empty());
        assert_eq!(app.power_choice, PowerAction::Reboot);
        assert_eq!(app.power_confirmation(t0), None);
        listed_request(&app.handle_nav(NavAction::Enter, false, t0));
        assert_eq!(app.power_confirmation(t0), Some(PowerAction::Reboot));

        // Leaving the row cancels.
        assert!(app.handle_nav(NavAction::Up, false, t0).is_empty());
        assert_eq!(app.power_confirmation(t0), None);

        // B/Esc while confirming cancels only, it does not close the panel.
        select_power_row(&mut app);
        app.handle_nav(NavAction::Enter, false, t0);
        assert!(app.power_confirmation(t0).is_some());
        assert!(app.handle_nav(NavAction::Close, false, t0).is_empty());
        assert_eq!(app.power_confirmation(t0), None);
        assert!(!app.closing);
        assert!(!app.handle_nav(NavAction::Close, false, t0).is_empty());
        assert!(app.closing);

        // Another action also cancels.
        let mut app = online();
        select_power_row(&mut app);
        app.handle_nav(NavAction::Enter, false, t0);
        app.handle_ui(UiAction::ToggleExpand, t0);
        assert_eq!(app.power_confirmation(t0), None);

        // A/Enter on another row cancels too.
        let mut app = online();
        app.handle_ui(UiAction::PowerPress(PowerAction::Suspend), t0);
        assert!(app.power_confirmation(t0).is_some());
        app.tab = Tab::Performance;
        app.selected_row = app
            .row_list()
            .iter()
            .position(|row| *row == Row::Profile)
            .unwrap();
        app.handle_nav(NavAction::Enter, false, t0);
        assert_eq!(app.power_confirmation(t0), None);

        // Daemon loss clears any pending confirmation.
        let mut app = online();
        app.handle_ui(UiAction::PowerPress(PowerAction::Suspend), t0);
        app.set_daemon_error("daemon chết".into());
        assert_eq!(app.power_confirmation(t0), None);
    }

    #[test]
    fn power_flushes_pending_tdp_before_calling_daemon() {
        let mut app = online();
        let t0 = Instant::now();
        app.handle_ui(UiAction::SetFlat(20), t0);
        select_power_row(&mut app);
        let request = listed_request(&app.handle_nav(
            NavAction::Enter,
            false,
            t0 + Duration::from_millis(10),
        ));
        let ready = t0 + Duration::from_millis(20);
        ready_confirmation(&mut app, request, ready, Vec::new(), false);
        let cmds = app.handle_nav(NavAction::Enter, false, ready + POWER_FIRST_PRESS_IGNORE);
        assert_eq!(
            cmds,
            vec![
                IoCommand::SetTdp(20),
                IoCommand::SavePreset(PresetDto {
                    name: "Custom".into(),
                    spl: 20,
                    sppt: 20,
                    fppt: 20,
                    profile: "balanced".into(),
                }),
                IoCommand::Power(PowerAction::Suspend),
            ]
        );
        assert!(!app.pending_debounce());
    }

    #[test]
    fn power_update_warning_and_error_keep_panel_open() {
        let mut app = online();
        let t0 = Instant::now();
        let request =
            listed_request(&app.handle_ui(UiAction::PowerPress(PowerAction::Suspend), t0));
        ready_confirmation(
            &mut app,
            request,
            t0,
            vec![inhibitor("sleep", "fwupd", "đang cập nhật", "block")],
            false,
        );
        assert!(app.power_updating(t0));
        assert_eq!(app.power_inhibitor_lines(t0), vec!["fwupd: đang cập nhật"]);

        let mut locked = online();
        let request =
            listed_request(&locked.handle_ui(UiAction::PowerPress(PowerAction::Suspend), t0));
        ready_confirmation(&mut locked, request, t0, Vec::new(), true);
        assert!(locked.power_updating(t0));
        // Not ready yet: no warning before the inhibitors are known.
        let mut waiting = online();
        waiting.handle_ui(UiAction::PowerPress(PowerAction::Suspend), t0);
        assert!(!waiting.power_updating(t0));

        app.set_power_error("Cannot reboot or power off while an update is in progress".into());
        assert!(!app.closing);
        assert_eq!(app.power_confirmation(t0), None);
        assert!(
            app.power_error
                .as_deref()
                .is_some_and(|error| error.contains("update"))
        );
    }

    #[test]
    fn power_error_clears_only_on_a_new_power_button_press() {
        let mut app = online();
        let t0 = Instant::now();
        app.set_power_error("lỗi cũ".into());
        app.handle_ui(UiAction::ToggleExpand, t0);
        assert_eq!(app.power_error.as_deref(), Some("lỗi cũ"));
        app.handle_nav(NavAction::Down, false, t0);
        assert_eq!(app.power_error.as_deref(), Some("lỗi cũ"));
        app.apply_daemon_state(daemon_state());
        assert_eq!(app.power_error.as_deref(), Some("lỗi cũ"));

        let cmds = app.handle_ui(UiAction::PowerPress(PowerAction::Suspend), t0);
        assert!(matches!(cmds.as_slice(), [IoCommand::ListInhibitors(_)]));
        assert_eq!(app.power_error, None);
    }

    #[test]
    fn power_is_not_sent_when_test_sysfs_disables_it() {
        let mut app = online();
        app.power_allowed = false;
        select_power_row(&mut app);
        let now = Instant::now();
        let cmds = app.handle_nav(NavAction::Enter, false, now);
        assert!(cmds.is_empty());
        assert!(app.power_confirmation(now).is_none());
        assert!(app.notice.is_some());
        assert!(
            app.handle_ui(UiAction::PowerPress(PowerAction::Suspend), now)
                .is_empty()
        );
    }

    fn fan_state(mode: &str, available: bool) -> FanStateDto {
        FanStateDto {
            available,
            mode: mode.to_owned(),
            active_points: default_fan_custom_points().to_vec(),
            custom_points: default_fan_custom_points().to_vec(),
        }
    }

    #[test]
    fn fan_mode_cycle_and_touch_curve_debounce() {
        let mut app = online();
        app.apply_fan_state(fan_state("auto", true));
        assert!(app.fan_available);
        app.tab = Tab::Performance;
        app.selected_row = app
            .row_list()
            .iter()
            .position(|row| *row == Row::FanMode)
            .unwrap();
        let t0 = Instant::now();
        // Gamepad left/right applies immediately for unified navigation.
        assert_eq!(
            app.handle_nav(NavAction::Right, false, t0),
            vec![IoCommand::SetFanMode(FanMode::Quiet)]
        );
        assert_eq!(app.fan_mode, FanMode::Quiet);
        // Touch still applies immediately.
        assert_eq!(
            app.handle_ui(UiAction::SetFanMode(FanMode::Custom), t0),
            vec![IoCommand::SetFanMode(FanMode::Custom)]
        );
        app.apply_fan_state(fan_state("custom", true));
        assert!(app.row_list().contains(&Row::FanCurve));

        assert_eq!(
            app.handle_ui(UiAction::SelectFanPoint(1), t0),
            Vec::<IoCommand>::new()
        );
        assert_eq!(app.fan_selected_point, 1);
        // Touch drag is clamped by the neighbor above and below.
        app.handle_ui(UiAction::SetFanPoint(1, 99), t0);
        assert_eq!(app.fan_custom[1].1, 28);
        app.handle_ui(UiAction::SetFanPoint(1, 5), t0);
        assert_eq!(app.fan_custom[1].1, 10);
        // Safety floor at 90 °C is 80 %.
        app.fan_custom = enforce_fan_safety([
            (35, 0),
            (45, 0),
            (55, 0),
            (65, 0),
            (75, 0),
            (80, 55),
            (85, 55),
            (90, 100),
        ]);
        app.handle_ui(UiAction::SetFanPoint(7, 0), t0);
        // The last point is held through 100 °C, so 95 °C forces it to 100 %.
        assert_eq!(app.fan_custom[7].1, 100);

        assert!(
            app.tick(t0 + DEBOUNCE - Duration::from_millis(1))
                .is_empty()
        );
        let cmds = app.tick(t0 + DEBOUNCE);
        assert_eq!(
            cmds,
            vec![IoCommand::SetCustomFanCurve(app.fan_custom.to_vec())]
        );
        assert!(!app.pending_debounce());
        app.handle_ui(UiAction::SetFanPoint(7, 95), t0 + DEBOUNCE);
        let cmds = app.request_close();
        assert_eq!(
            cmds,
            vec![
                IoCommand::SetCustomFanCurve(app.fan_custom.to_vec()),
                IoCommand::Shutdown
            ]
        );
    }

    #[test]
    fn gamepad_fan_curve_points_and_back_exits_editing() {
        let mut app = online();
        app.apply_fan_state(fan_state("custom", true));
        app.tab = Tab::Performance;
        app.selected_row = app
            .row_list()
            .iter()
            .position(|row| *row == Row::FanCurve)
            .unwrap();
        let t0 = Instant::now();
        app.handle_nav(NavAction::Right, false, t0);
        assert_eq!(app.fan_selected_point, 1);
        app.handle_nav(NavAction::Left, false, t0);
        assert_eq!(app.fan_selected_point, 0);
        assert!(app.handle_nav(NavAction::Enter, false, t0).is_empty());
        assert!(app.fan_editing);
        app.handle_nav(NavAction::Right, false, t0);
        assert_eq!(app.fan_custom[0].1, 15);
        let cmds = app.tick(t0 + DEBOUNCE);
        assert_eq!(
            cmds,
            vec![IoCommand::SetCustomFanCurve(app.fan_custom.to_vec())]
        );

        // B/Esc leaves point editing without closing the panel.
        assert!(app.handle_nav(NavAction::Close, false, t0).is_empty());
        assert!(!app.fan_editing);
        assert!(!app.closing);
        let cmds = app.handle_nav(NavAction::Close, false, t0);
        assert!(cmds.contains(&IoCommand::Shutdown));
        assert!(app.closing);
    }

    fn tuning_state(
        cpu_boost_supported: bool,
        cpu_boost: bool,
        gpu_supported: bool,
        gpu_manual: bool,
    ) -> TuningStateDto {
        TuningStateDto {
            cpu_boost_supported,
            cpu_boost,
            gpu_supported,
            gpu_manual,
            gpu_clock_mhz: if gpu_manual { 1500 } else { 2700 },
            gpu_min_mhz: if gpu_supported { 800 } else { 0 },
            gpu_max_mhz: if gpu_supported { 2700 } else { 0 },
        }
    }

    #[test]
    fn cpu_boost_toggles_and_unsupported_is_muted() {
        let mut app = online();
        let now = Instant::now();
        app.apply_tuning_state(tuning_state(true, true, true, false));
        assert!(app.cpu_boost_supported);
        assert!(app.cpu_boost);
        assert_eq!(
            app.handle_ui(UiAction::SetCpuBoost(false), now),
            vec![IoCommand::SetCpuBoost(false)]
        );
        assert!(!app.cpu_boost);
        assert!(app.handle_ui(UiAction::SetCpuBoost(false), now).is_empty());

        app.apply_tuning_state(tuning_state(false, false, true, false));
        assert!(!app.cpu_boost_supported);
        assert!(app.handle_ui(UiAction::SetCpuBoost(true), now).is_empty());
        assert!(app.notice.as_deref().is_some_and(|n| n.contains("Boost")));
    }

    #[test]
    fn gpu_mode_slider_debounces_and_auto_cancels_pending() {
        let mut app = online();
        app.apply_tuning_state(tuning_state(true, true, true, false));
        app.tab = Tab::Performance;
        assert!(app.row_list().contains(&Row::GpuClock));
        assert!(!app.row_list().contains(&Row::GpuClockValue));
        let t0 = Instant::now();

        // Locking from auto starts in the middle of the range, not at 2700.
        assert_eq!(
            app.handle_ui(UiAction::SetGpuMode(true), t0),
            vec![IoCommand::SetGpuClock(1750)]
        );
        assert_eq!(app.gpu_clock_mhz, 1750);
        assert!(app.gpu_manual);
        assert!(app.row_list().contains(&Row::GpuClockValue));

        // Touch slider changes are clamped and debounced 500 ms.
        assert!(app.handle_ui(UiAction::SetGpuClock(100), t0).is_empty());
        assert_eq!(app.gpu_clock_mhz, 800);
        assert!(
            app.tick(t0 + DEBOUNCE - Duration::from_millis(1))
                .is_empty()
        );
        let cmds = app.tick(t0 + DEBOUNCE);
        assert_eq!(cmds, vec![IoCommand::SetGpuClock(800)]);
        assert!(!app.pending_debounce());

        // Gamepad nudges by 100 MHz.
        assert!(
            app.handle_ui(UiAction::NudgeGpuClock(100), t0 + DEBOUNCE)
                .is_empty()
        );
        assert_eq!(app.gpu_clock_mhz, 900);
        // Switching to auto unlocks immediately and drops the pending edit.
        assert_eq!(
            app.handle_ui(UiAction::SetGpuMode(false), t0 + DEBOUNCE),
            vec![IoCommand::SetGpuClock(0)]
        );
        assert!(!app.gpu_manual);
        assert!(!app.row_list().contains(&Row::GpuClockValue));
        assert!(app.tick(t0 + DEBOUNCE * 2).is_empty());

        app.apply_tuning_state(tuning_state(true, true, false, false));
        assert!(!app.gpu_supported);
        assert!(
            app.handle_ui(UiAction::SetGpuMode(true), t0 + DEBOUNCE * 3)
                .is_empty()
        );
        assert!(app.notice.as_deref().is_some_and(|n| n.contains("GPU")));
    }

    #[test]
    fn gamepad_gpu_and_fan_modes_apply_immediately_on_left_right() {
        let mut app = online();
        app.apply_fan_state(fan_state("auto", true));
        app.apply_tuning_state(tuning_state(true, true, true, false));
        app.tab = Tab::Performance;
        let t0 = Instant::now();
        app.selected_row = app
            .row_list()
            .iter()
            .position(|row| *row == Row::GpuClock)
            .unwrap();
        // Right locks GPU clock immediately at midpoint.
        assert_eq!(
            app.handle_nav(NavAction::Right, false, t0),
            vec![IoCommand::SetGpuClock(1750)]
        );
        assert!(app.gpu_manual);

        // Left returns to Auto immediately.
        assert_eq!(
            app.handle_nav(NavAction::Left, false, t0),
            vec![IoCommand::SetGpuClock(0)]
        );
        assert!(!app.gpu_manual);

        // Enter toggles GPU lock immediately.
        assert_eq!(
            app.handle_nav(NavAction::Enter, false, t0),
            vec![IoCommand::SetGpuClock(1750)]
        );
        assert!(app.gpu_manual);

        // FanMode also applies immediately on Left/Right and touch.
        app.selected_row = app
            .row_list()
            .iter()
            .position(|row| *row == Row::FanMode)
            .unwrap();
        assert_eq!(
            app.handle_nav(NavAction::Right, false, t0),
            vec![IoCommand::SetFanMode(FanMode::Quiet)]
        );
        assert_eq!(app.fan_mode, FanMode::Quiet);
        assert_eq!(
            app.handle_ui(UiAction::SetFanMode(FanMode::Cool), t0),
            vec![IoCommand::SetFanMode(FanMode::Cool)]
        );
    }

    #[test]
    fn changing_fan_mode_clears_pending_custom_curve_edit() {
        let mut app = online();
        app.apply_fan_state(fan_state("custom", true));
        app.tab = Tab::Performance;
        let t0 = Instant::now();
        app.handle_ui(UiAction::SetFanPoint(0, 20), t0);
        assert!(app.pending_debounce());
        assert_eq!(
            app.handle_ui(UiAction::SetFanMode(FanMode::Quiet), t0),
            vec![IoCommand::SetFanMode(FanMode::Quiet)]
        );
        assert!(!app.pending_debounce());
        assert!(app.tick(t0 + DEBOUNCE * 2).is_empty());
        assert_eq!(app.fan_mode, FanMode::Quiet);
    }

    #[test]
    fn tick_flushes_only_the_debounce_that_is_due() {
        let mut app = online();
        app.apply_fan_state(fan_state("custom", true));
        app.apply_tuning_state(tuning_state(true, true, true, true));
        app.tab = Tab::Performance;
        let t0 = Instant::now();
        app.handle_ui(UiAction::SetFlat(20), t0);
        // Fan edit is later, so at t0 + DEBOUNCE only TDP is due.
        app.handle_ui(
            UiAction::SetFanPoint(0, 20),
            t0 + Duration::from_millis(100),
        );
        // GPU edit is even later.
        app.handle_ui(
            UiAction::NudgeGpuClock(100),
            t0 + Duration::from_millis(200),
        );
        let cmds = app.tick(t0 + DEBOUNCE);
        assert_eq!(
            cmds,
            vec![
                IoCommand::SetTdp(20),
                IoCommand::SavePreset(PresetDto {
                    name: "Custom".into(),
                    spl: 20,
                    sppt: 20,
                    fppt: 20,
                    profile: "balanced".into(),
                }),
            ]
        );
        assert!(app.pending_debounce());
        assert!(
            app.tick(t0 + DEBOUNCE + Duration::from_millis(50))
                .is_empty()
        );
        let cmds = app.tick(t0 + Duration::from_millis(600));
        assert_eq!(
            cmds,
            vec![IoCommand::SetCustomFanCurve(app.fan_custom.to_vec())]
        );
        assert!(app.pending_debounce());
        let cmds = app.tick(t0 + Duration::from_millis(700));
        assert_eq!(cmds, vec![IoCommand::SetGpuClock(1600)]);
        assert!(!app.pending_debounce());
    }

    #[test]
    fn fan_unavailable_is_muted() {
        let mut app = online();
        app.apply_fan_state(fan_state("auto", false));
        let now = Instant::now();
        assert!(
            app.handle_ui(UiAction::SetFanMode(FanMode::Quiet), now)
                .is_empty()
        );
        assert!(
            app.notice
                .as_deref()
                .is_some_and(|n| n.to_ascii_lowercase().contains("fan"))
        );
        assert_eq!(app.fan_mode, FanMode::Auto);
    }

    #[test]
    fn ac_policy_toggle_and_preset_cycles() {
        let mut app = online();
        app.apply_ac_policy(AcPolicyDto {
            enabled: false,
            ac_preset: String::new(),
            battery_preset: String::new(),
            on_ac: 1,
        });
        app.tab = Tab::Power;
        let t0 = Instant::now();
        app.selected_row = app
            .row_list()
            .iter()
            .position(|row| *row == Row::AcPolicy)
            .unwrap();
        assert_eq!(
            app.handle_nav(NavAction::Enter, false, t0),
            vec![IoCommand::SetAcPolicy {
                enabled: true,
                ac_preset: String::new(),
                battery_preset: String::new(),
            }]
        );

        app.selected_row = app
            .row_list()
            .iter()
            .position(|row| *row == Row::AcPreset)
            .unwrap();
        assert_eq!(
            app.handle_nav(NavAction::Right, false, t0),
            vec![IoCommand::SetAcPolicy {
                enabled: true,
                ac_preset: "Silent".into(),
                battery_preset: String::new(),
            }]
        );
        app.selected_row = app
            .row_list()
            .iter()
            .position(|row| *row == Row::BatteryPreset)
            .unwrap();
        assert_eq!(
            app.handle_nav(NavAction::Left, false, t0),
            vec![IoCommand::SetAcPolicy {
                enabled: true,
                ac_preset: "Silent".into(),
                battery_preset: "Custom".into(),
            }]
        );
        assert_eq!(
            app.handle_ui(UiAction::SetAcEnabled(false), t0),
            vec![IoCommand::SetAcPolicy {
                enabled: false,
                ac_preset: "Silent".into(),
                battery_preset: "Custom".into(),
            }]
        );
        assert_eq!(
            app.handle_ui(UiAction::CycleAcPreset(true, 1), t0),
            vec![IoCommand::SetAcPolicy {
                enabled: false,
                ac_preset: "Turbo".into(),
                battery_preset: "Custom".into(),
            }]
        );
    }

    #[test]
    fn builtin_presets_lock_tdp_profile_save_and_delete() {
        let mut app = App::new();
        app.apply_daemon_state(DaemonState {
            active_preset: "Performance".into(),
            presets: vec![
                preset("Silent", 10),
                preset("Performance", 15),
                preset("Turbo", 25),
                preset("Custom", 18),
            ],
            ..daemon_state()
        });
        let now = Instant::now();
        assert!(app.is_active_preset_locked());
        assert!(app.is_selected_preset_locked());
        assert!(!app.can_edit_tdp());
        assert!(!app.can_edit_profile());

        // Editing TDP, limits, profile, or deleting built-in presets is refused.
        assert!(app.handle_ui(UiAction::SetFlat(22), now).is_empty());
        assert_eq!(app.watts.spl, 15);
        assert!(app.handle_ui(UiAction::SetLimit(0, 20), now).is_empty());
        assert!(
            app.handle_ui(UiAction::SetProfile(Profile::LowPower), now)
                .is_empty()
        );
        assert!(app.auto_save_target_name().is_none());
        assert!(app.handle_ui(UiAction::DeletePreset, now).is_empty());
        assert!(app.confirm_delete.is_none());
        assert!(app.notice.is_some());

        // Switching to Custom unlocks everything and auto-saves edits on debounce.
        app.apply_daemon_state(DaemonState {
            active_preset: "Custom".into(),
            presets: vec![
                preset("Silent", 10),
                preset("Performance", 15),
                preset("Turbo", 25),
                preset("Custom", 18),
            ],
            ..daemon_state()
        });
        app.selected_preset = 3;
        assert!(!app.is_active_preset_locked());
        assert!(app.can_edit_tdp());
        assert!(app.can_edit_profile());
        assert_eq!(app.auto_save_target_name(), Some("Custom"));
        app.handle_ui(UiAction::SetFlat(21), now);
        assert_eq!(app.watts.spl, 21);
        let cmds = app.tick(now + DEBOUNCE);
        assert_eq!(
            cmds,
            vec![
                IoCommand::SetTdp(21),
                IoCommand::SavePreset(PresetDto {
                    name: "Custom".into(),
                    spl: 21,
                    sppt: 21,
                    fppt: 21,
                    profile: "balanced".into(),
                }),
            ]
        );
    }

    #[test]
    fn reset_default_presets_requires_confirmation_and_cancels_on_other_actions() {
        let mut app = online();
        let now = Instant::now();
        app.tab = Tab::Performance;
        app.selected_row = app
            .row_list()
            .iter()
            .position(|row| *row == Row::ResetPresets)
            .unwrap();
        assert!(app.handle_nav(NavAction::Enter, false, now).is_empty());
        assert!(app.confirm_reset_presets);
        // Moving away cancels the confirmation.
        app.handle_nav(NavAction::Up, false, now);
        assert!(!app.confirm_reset_presets);

        // Two consecutive taps confirm and emit ResetDefaultPresets.
        assert!(app.handle_ui(UiAction::ResetDefaultPresets, now).is_empty());
        assert!(app.confirm_reset_presets);
        assert_eq!(
            app.handle_ui(UiAction::ResetDefaultPresets, now),
            vec![IoCommand::ResetDefaultPresets]
        );
        assert!(!app.confirm_reset_presets);
    }

    #[test]
    fn initial_manual_mode_selects_first_custom_preset_not_silent() {
        let mut app = App::new();
        app.apply_daemon_state(DaemonState {
            active_preset: String::new(),
            presets: vec![
                preset("Silent", 10),
                preset("Performance", 15),
                preset("Turbo", 25),
                preset("Custom", 18),
            ],
            ..daemon_state()
        });
        assert_eq!(app.selected_preset, 3);
        assert_eq!(app.presets[app.selected_preset].name, "Custom");
    }

    #[test]
    fn holding_a_direction_stops_at_the_ends_and_never_cycles_choices() {
        let mut app = App::new();
        let now = Instant::now();
        app.handle_nav(NavAction::Up, true, now);
        assert_eq!(app.selected_row, 0, "holding up does not wrap around");
        for _ in 0..50 {
            app.handle_nav(NavAction::Down, true, now);
        }
        assert_eq!(app.selected_row, app.row_list().len() - 1);
        app.handle_nav(NavAction::Down, false, now);
        assert_eq!(app.selected_row, 0, "a fresh press does");

        app.selected_row = app
            .row_list()
            .iter()
            .position(|row| *row == Row::Tools)
            .expect("quick actions are on the first tab");
        let chosen = app.tool_selected;
        app.handle_nav(NavAction::Right, true, now);
        assert_eq!(app.tool_selected, chosen);
        app.handle_nav(NavAction::Right, false, now);
        assert_ne!(app.tool_selected, chosen);
    }
}
