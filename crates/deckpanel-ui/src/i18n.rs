//! Typed internationalization table for `deckpanel-ui`.
//!
//! Adding a language means adding a variant to [`Lang`] and a full [`Strings`]
//! constant; missing fields or match arms fail to compile.

/// Supported UI languages.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Lang {
    #[default]
    En,
    Vi,
}

impl Lang {
    /// Parses `en` or `vi` (case-insensitive, trimmed).
    pub fn parse(value: &str) -> Result<Self, String> {
        match value.trim().to_ascii_lowercase().as_str() {
            "en" => Ok(Self::En),
            "vi" => Ok(Self::Vi),
            other => Err(format!("invalid language: {other} (use en|vi)")),
        }
    }

    pub const fn strings(self) -> &'static Strings {
        match self {
            Self::En => &EN,
            Self::Vi => &VI,
        }
    }

    /// Formats a battery estimate such as `~2h15m` / `~2g15p`.
    pub fn format_battery_time(self, secs: u64) -> String {
        let minutes = secs / 60;
        let hours = minutes / 60;
        let rem = minutes % 60;
        match self {
            Self::En => {
                if hours > 0 {
                    format!("~{hours}h{rem}m")
                } else {
                    format!("~{rem}m")
                }
            }
            Self::Vi => {
                if hours > 0 {
                    format!("~{hours}g{rem}p")
                } else {
                    format!("~{rem}p")
                }
            }
        }
    }

    pub fn muted_percent(self, percent: u8) -> String {
        match self {
            Self::En => format!("Muted • {percent}%"),
            Self::Vi => format!("Tắt tiếng • {percent}%"),
        }
    }

    pub fn tdp_range(self, lo: u32, hi: u32) -> String {
        match self {
            Self::En => format!("TDP range {lo}–{hi} W"),
            Self::Vi => format!("Dải TDP {lo}–{hi} W"),
        }
    }

    pub fn fan_point_status(self, point_one_based: usize, temp: u8, pct: u8) -> String {
        match self {
            Self::En => format!("Point {point_one_based}/8 • {temp}°C • {pct}%"),
            Self::Vi => format!("Mốc {point_one_based}/8 • {temp}°C • {pct}%"),
        }
    }

    pub fn when_on_ac(self, preset: &str) -> String {
        match self {
            Self::En => format!("On AC: {preset}"),
            Self::Vi => format!("Khi cắm sạc: {preset}"),
        }
    }

    pub fn when_on_battery(self, preset: &str) -> String {
        match self {
            Self::En => format!("On battery: {preset}"),
            Self::Vi => format!("Khi dùng pin: {preset}"),
        }
    }

    pub fn rgb_battery_summary(self, green_at: u8, blue_at: u8, yellow_at: u8) -> String {
        let s = self.strings();
        format!(
            "{} ≥{}% • {} ≥{}% • {} ≥{}% • {} <{}%",
            s.rgb_color_green,
            green_at,
            s.rgb_color_blue,
            blue_at,
            s.rgb_color_yellow,
            yellow_at,
            s.rgb_color_red,
            yellow_at
        )
    }

    pub fn preset_locked_edit_hint(self, name: &str) -> String {
        match self {
            Self::En => format!("Locked by {name} • Select Custom to edit"),
            Self::Vi => format!("Đang khoá theo {name} • Chọn Custom để chỉnh"),
        }
    }

    pub fn power_error(self, error: &str) -> String {
        match self {
            Self::En => format!("Power action failed: {error}"),
            Self::Vi => format!("Không thể thực hiện lệnh nguồn: {error}"),
        }
    }

    pub fn power_confirm(self, action_label: &str) -> String {
        match self {
            Self::En => format!("Press again to {action_label}"),
            Self::Vi => format!("Bấm lần nữa để {action_label}"),
        }
    }

    pub fn daemon_offline_error(self, error: &str) -> String {
        match self {
            Self::En => format!("Daemon offline: {error}"),
            Self::Vi => format!("Daemon chưa chạy: {error}"),
        }
    }

    pub fn gamepad_unavailable(self, reason: &str) -> String {
        match self {
            Self::En => format!("Gamepad: unavailable ({reason})"),
            Self::Vi => format!("Tay cầm: không khả dụng ({reason})"),
        }
    }

    pub fn weak_battery_time(self, secs: u64) -> String {
        let formatted = self.format_battery_time(secs);
        match self {
            Self::En => format!(" — {formatted} left"),
            Self::Vi => format!(" — còn {formatted}"),
        }
    }

    pub fn notice_refresh_rate(self, error: &str) -> String {
        match self {
            Self::En => format!("Refresh rate: {error}"),
            Self::Vi => format!("Tần số quét: {error}"),
        }
    }

    pub fn notice_rotation(self, error: &str) -> String {
        match self {
            Self::En => format!("Rotation: {error}"),
            Self::Vi => format!("Xoay màn hình: {error}"),
        }
    }

    pub fn notice_rotation_revert_failed(self, error: &str) -> String {
        match self {
            Self::En => format!("Could not revert rotation: {error}"),
            Self::Vi => format!("Không trả lại được hướng màn hình: {error}"),
        }
    }

    pub fn notice_audio_output(self, error: &str) -> String {
        match self {
            Self::En => format!("Audio output: {error}"),
            Self::Vi => format!("Đầu ra âm thanh: {error}"),
        }
    }

    pub fn notice_hardware_blocked(self, radio_label: &str) -> String {
        match self {
            Self::En => format!("{radio_label} is hardware-blocked"),
            Self::Vi => format!("{radio_label} đang bị khoá phần cứng"),
        }
    }

    pub fn notice_brightness_write(self, error: &str) -> String {
        match self {
            Self::En => format!("Brightness: write failed ({error})"),
            Self::Vi => format!("Độ sáng: không ghi được ({error})"),
        }
    }

    pub fn notice_volume_write(self, error: &str) -> String {
        match self {
            Self::En => format!("Volume: write failed ({error})"),
            Self::Vi => format!("Âm lượng: không ghi được ({error})"),
        }
    }

    pub fn notice_mute_write(self, error: &str) -> String {
        match self {
            Self::En => format!("Mute: write failed ({error})"),
            Self::Vi => format!("Tắt tiếng: không ghi được ({error})"),
        }
    }
}

/// Resolves the UI language from `--lang` and `DECKPANEL_LANG`.
///
/// Precedence: explicit CLI flag, then `DECKPANEL_LANG`, then English.
/// System locale variables (`LANG`, `LC_ALL`, etc.) are intentionally ignored.
pub fn resolve_lang(cli_lang: Option<Lang>, env: &dyn Fn(&str) -> Option<String>) -> Lang {
    if let Some(lang) = cli_lang {
        return lang;
    }
    if let Some(value) = env("DECKPANEL_LANG")
        && !value.trim().is_empty()
        && let Ok(lang) = Lang::parse(&value)
    {
        return lang;
    }
    Lang::En
}

pub struct Strings {
    // Tabs
    pub tab_quick: &'static str,
    pub tab_performance: &'static str,
    pub tab_media: &'static str,
    pub tab_rgb: &'static str,
    pub tab_power: &'static str,
    pub tab_system: &'static str,
    pub rail_quick: &'static str,
    pub rail_performance: &'static str,
    pub rail_media: &'static str,
    pub rail_rgb: &'static str,
    pub rail_power: &'static str,
    pub rail_system: &'static str,

    // Section headers
    pub sec_control: &'static str,
    pub sec_essentials: &'static str,
    pub sec_wireless: &'static str,
    pub sec_presets: &'static str,
    pub sec_power_thermal: &'static str,
    pub sec_custom_presets: &'static str,
    pub sec_display: &'static str,
    pub sec_audio: &'static str,
    pub sec_session: &'static str,
    pub sec_battery: &'static str,
    pub sec_hardware: &'static str,
    pub sec_telemetry: &'static str,

    // Header and status banners
    pub daemon_online: &'static str,
    pub daemon_offline: &'static str,
    pub daemon_connecting: &'static str,
    pub wait_daemon: &'static str,

    // Common states
    pub on: &'static str,
    pub off: &'static str,
    pub auto: &'static str,
    pub unsupported: &'static str,
    pub unavailable: &'static str,
    pub working: &'static str,
    pub hardware_blocked: &'static str,
    pub soft_blocked: &'static str,

    // Quick tab: brightness, audio, mic
    pub brightness: &'static str,
    pub no_backlight: &'static str,
    pub volume: &'static str,
    pub mute: &'static str,
    pub unmute: &'static str,
    pub no_audio: &'static str,
    pub audio_output: &'static str,
    pub mic: &'static str,
    pub no_mic: &'static str,
    pub mic_muted: &'static str,
    pub mic_active: &'static str,

    // Quick tab: display
    pub display_unknown: &'static str,
    pub refresh_rate: &'static str,
    pub vrr: &'static str,
    pub vrr_never: &'static str,
    pub vrr_auto: &'static str,
    pub vrr_always: &'static str,
    pub rotation: &'static str,
    pub rotation_normal: &'static str,
    pub rotation_left: &'static str,
    pub rotation_inverted: &'static str,
    pub rotation_right: &'static str,
    pub rotation_confirm_title: &'static str,
    pub rotation_confirm_hint: &'static str,
    pub confirm: &'static str,

    // Quick tab: input mode, quick actions
    pub input_mode: &'static str,
    pub input_gamepad: &'static str,
    pub input_mouse: &'static str,
    pub input_deck: &'static str,
    pub input_armoury_hint: &'static str,
    pub quick_actions: &'static str,
    pub steam_fps_short: &'static str,
    pub virtual_keyboard: &'static str,
    pub screenshot: &'static str,

    // Performance tab: presets, TDP, profile, tuning, fan
    pub presets: &'static str,
    pub no_presets: &'static str,
    pub wait_daemon_tdp: &'static str,
    pub tdp_collapse: &'static str,
    pub tdp_expand: &'static str,
    pub profile_title: &'static str,
    pub profile_low_power: &'static str,
    pub profile_balanced: &'static str,
    pub profile_performance: &'static str,
    pub cpu_boost: &'static str,
    pub gpu_clock: &'static str,
    pub gpu_lock: &'static str,
    pub gpu_unsupported: &'static str,
    pub fan_curve: &'static str,
    pub fan_unsupported: &'static str,
    pub fan_mode_auto: &'static str,
    pub fan_mode_quiet: &'static str,
    pub fan_mode_cool: &'static str,
    pub fan_mode_custom: &'static str,
    pub fan_edit_active: &'static str,
    pub fan_edit_hint: &'static str,
    pub fan_custom_title: &'static str,
    pub fan_custom_hint: &'static str,
    pub add_preset: &'static str,
    pub delete_preset: &'static str,
    pub delete_preset_confirm: &'static str,
    pub preset_auto_save: &'static str,
    pub reset_presets_title: &'static str,
    pub reset_presets_hint: &'static str,
    pub reset_presets_action: &'static str,
    pub reset_presets_confirm: &'static str,

    // System tab: charge, AC policy, screen, RGB, firmware, power, telemetry
    pub charge_limit: &'static str,
    pub charge_unsupported: &'static str,
    pub ac_unchanged: &'static str,
    pub ac_source_ac: &'static str,
    pub ac_source_battery: &'static str,
    pub ac_source_unknown: &'static str,
    pub ac_policy_title: &'static str,
    pub rgb_title: &'static str,
    pub rgb_missing: &'static str,
    pub rgb_effect_title: &'static str,
    pub rgb_effects: [&'static str; 4],
    pub rgb_color_title: &'static str,
    pub rgb_color_white: &'static str,
    pub rgb_color_red: &'static str,
    pub rgb_color_green: &'static str,
    pub rgb_color_blue: &'static str,
    pub rgb_color_purple: &'static str,
    pub rgb_color_yellow: &'static str,
    pub rgb_color_other: &'static str,
    pub rgb_brightness: &'static str,
    pub boot_sound: &'static str,
    pub mcu_powersave: &'static str,
    pub screen_title: &'static str,
    pub screen_hint: &'static str,
    pub screen_handheld: &'static str,
    pub screen_active: &'static str,
    pub power_title: &'static str,
    pub power_suspend: &'static str,
    pub power_reboot: &'static str,
    pub power_off: &'static str,
    pub power_updating_suspend: &'static str,
    pub power_updating_reboot: &'static str,
    pub power_updating_off: &'static str,
    pub telemetry_title: &'static str,
    pub telemetry_interval: &'static str,
    pub telemetry_reading: &'static str,
    pub metric_power: &'static str,
    pub metric_temp: &'static str,
    pub metric_battery: &'static str,
    pub metric_fan: &'static str,
    pub battery_charging: &'static str,
    pub battery_discharging: &'static str,
    pub battery_full: &'static str,
    pub battery_not_charging: &'static str,

    // Footer and battery banner
    pub gamepad_pending: &'static str,
    pub gamepad_ready: &'static str,
    pub hint_switch: &'static str,
    pub hint_toggle: &'static str,
    pub hint_slider_pct: &'static str,
    pub hint_volume: &'static str,
    pub hint_tdp: &'static str,
    pub hint_tdp_locked: &'static str,
    pub hint_watts: &'static str,
    pub hint_gpu_clock: &'static str,
    pub hint_fan_point: &'static str,
    pub hint_fan_edit: &'static str,
    pub hint_action: &'static str,
    pub hint_power: &'static str,
    pub hint_reset: &'static str,
    pub battery_low: &'static str,
    pub battery_critical: &'static str,

    // Notices emitted by state.rs and quick worker
    pub warn_daemon_offline: &'static str,
    pub warn_fan_unsupported: &'static str,
    pub warn_cpu_boost_unsupported: &'static str,
    pub warn_gpu_unsupported: &'static str,
    pub warn_gpu_range_unreadable: &'static str,
    pub warn_rgb_missing: &'static str,
    pub warn_boot_sound_unsupported: &'static str,
    pub warn_mcu_powersave_unsupported: &'static str,
    pub warn_input_mode_unsupported: &'static str,
    pub warn_power_blocked_fake_sysfs: &'static str,
    pub warn_rotation_unsupported: &'static str,
    pub warn_wifi_hardware_blocked: &'static str,
    pub warn_bluetooth_hardware_blocked: &'static str,
    pub warn_tdp_limits_unknown: &'static str,
    pub warn_charge_unsupported: &'static str,
    pub warn_max_presets: &'static str,
    pub warn_delete_last_preset: &'static str,
    pub warn_preset_locked: &'static str,
    pub notice_rotation_reverted: &'static str,
}

const EN: Strings = Strings {
    tab_quick: "Quick",
    tab_performance: "Performance",
    tab_media: "Display & Audio",
    tab_rgb: "Lighting",
    tab_power: "Power & Battery",
    tab_system: "System",
    rail_quick: "Quick",
    rail_performance: "Perf",
    rail_media: "Media",
    rail_rgb: "RGB",
    rail_power: "Power",
    rail_system: "System",

    sec_control: "CONTROL",
    sec_essentials: "BRIGHTNESS & VOLUME",
    sec_wireless: "WIRELESS",
    sec_presets: "POWER PRESETS",
    sec_power_thermal: "TDP & THERMAL",
    sec_custom_presets: "CUSTOM PRESETS",
    sec_display: "DISPLAY",
    sec_audio: "AUDIO",
    sec_session: "SESSION",
    sec_battery: "BATTERY",
    sec_hardware: "HARDWARE",
    sec_telemetry: "LIVE METRICS",

    daemon_online: "Daemon running",
    daemon_offline: "Daemon offline",
    daemon_connecting: "Connecting to daemon...",
    wait_daemon: "Waiting for daemon",

    on: "On",
    off: "Off",
    auto: "Auto",
    unsupported: "Unsupported",
    unavailable: "Unavailable",
    working: "Working…",
    hardware_blocked: "Hardware blocked",
    soft_blocked: "Off (soft blocked)",

    brightness: "Brightness",
    no_backlight: "No backlight",
    volume: "Volume",
    mute: "Mute",
    unmute: "Unmute",
    no_audio: "No audio",
    audio_output: "Audio output",
    mic: "Microphone",
    no_mic: "No microphone",
    mic_muted: "Muted",
    mic_active: "Active",

    display_unknown: "Unknown display",
    refresh_rate: "Refresh rate",
    vrr: "VRR",
    vrr_never: "Off",
    vrr_auto: "Auto",
    vrr_always: "Always",
    rotation: "Rotation",
    rotation_normal: "Normal",
    rotation_left: "Left",
    rotation_inverted: "Inverted",
    rotation_right: "Right",
    rotation_confirm_title: "Keep new rotation?",
    rotation_confirm_hint: "Reverts in 10 seconds if unconfirmed",
    confirm: "Confirm",

    input_mode: "Controller mode",
    input_gamepad: "Xbox 360",
    input_mouse: "Mouse + KB",
    input_deck: "Steam Deck",
    input_armoury_hint: "Armoury Crate still opens panel",
    quick_actions: "Quick actions",
    steam_fps_short: "FPS (F10)",
    virtual_keyboard: "Keyboard",
    screenshot: "Screenshot",

    presets: "Preset",
    no_presets: "No presets",
    wait_daemon_tdp: "Waiting for daemon to adjust TDP",
    tdp_collapse: "Hide SPL/SPPT/FPPT",
    tdp_expand: "Show SPL/SPPT/FPPT",
    profile_title: "Power profile",
    profile_low_power: "Low Power",
    profile_balanced: "Balanced",
    profile_performance: "Performance",
    cpu_boost: "CPU Boost",
    gpu_clock: "GPU clock lock",
    gpu_lock: "Lock clock",
    gpu_unsupported: "GPU clock lock not supported",
    fan_curve: "Fan curve",
    fan_unsupported: "Fan curve not supported",
    fan_mode_auto: "Auto",
    fan_mode_quiet: "Quiet",
    fan_mode_cool: "Cool",
    fan_mode_custom: "Custom",
    fan_edit_active: "Editing • B to exit",
    fan_edit_hint: "A to edit",
    fan_custom_title: "Custom 8 points",
    fan_custom_hint: "drag to adjust %",
    add_preset: "Add custom",
    delete_preset: "Delete preset",
    delete_preset_confirm: "Press again",
    preset_auto_save: "Auto-save",
    reset_presets_title: "Restore default presets",
    reset_presets_hint: "Resets Silent (10W), Performance (15W), Turbo (25W) and Custom (18W) to defaults.",
    reset_presets_action: "Restore defaults",
    reset_presets_confirm: "Press again to restore",

    charge_limit: "Charge limit",
    charge_unsupported: "Charge limit not supported",
    ac_unchanged: "Unchanged",
    ac_source_ac: "On AC power",
    ac_source_battery: "On battery",
    ac_source_unknown: "Unknown source",
    ac_policy_title: "Auto-switch preset on power",
    rgb_title: "RGB rings",
    rgb_missing: "No RGB LED",
    rgb_effect_title: "LED effect",
    rgb_effects: ["Static", "Breathing", "Rainbow", "Battery %"],
    rgb_color_title: "RGB color",
    rgb_color_white: "White",
    rgb_color_red: "Red",
    rgb_color_green: "Green",
    rgb_color_blue: "Blue",
    rgb_color_purple: "Purple",
    rgb_color_yellow: "Yellow",
    rgb_color_other: "Color",
    rgb_brightness: "RGB brightness",
    boot_sound: "Boot sound",
    mcu_powersave: "MCU power save",
    screen_title: "Panel display",
    screen_hint: "next launch",
    screen_handheld: "Built-in",
    screen_active: "Active",
    power_title: "Power",
    power_suspend: "Sleep",
    power_reboot: "Reboot",
    power_off: "Power off",
    power_updating_suspend: "Updating: sleep works, but avoid it",
    power_updating_reboot: "Updating: cannot reboot",
    power_updating_off: "Updating: cannot power off",
    telemetry_title: "Telemetry",
    telemetry_interval: "1 s interval",
    telemetry_reading: "Reading...",
    metric_power: "Power",
    metric_temp: "Temp",
    metric_battery: "Battery",
    metric_fan: "Fan",
    battery_charging: "Charging",
    battery_discharging: "Discharging",
    battery_full: "Full",
    battery_not_charging: "Not charging",

    gamepad_pending: "Gamepad: detecting",
    gamepad_ready: "Gamepad: ready",
    hint_switch: "←→ switch  •  ↑↓ move  •  LB/RB tabs  •  B close",
    hint_toggle: "A toggle  •  ↑↓ move  •  LB/RB tabs  •  B close",
    hint_slider_pct: "←→ ±5%  •  ↑↓ move  •  LB/RB tabs  •  B close",
    hint_volume: "←→ ±5%  •  A mute  •  ↑↓ move  •  B close",
    hint_tdp: "←→ ±1W (auto-saves)  •  A SPL/SPPT  •  B close",
    hint_tdp_locked: "Preset locked  •  ↑ select Custom to edit  •  B close",
    hint_watts: "←→ ±1W (auto-saves)  •  ↑↓ move  •  B close",
    hint_gpu_clock: "←→ ±100 MHz  •  ↑↓ move  •  B close",
    hint_fan_point: "←→ pick point  •  A edit speed  •  B close",
    hint_fan_edit: "←→ ±5% speed  •  B done editing",
    hint_action: "←→ choose  •  A run  •  ↑↓ move  •  B close",
    hint_power: "←→ choose  •  A confirm (×2)  •  B close",
    hint_reset: "A restore defaults (×2)  •  ↑↓ move  •  B close",
    battery_low: "Low battery",
    battery_critical: "Critical battery",

    warn_daemon_offline: "Daemon is not running",
    warn_fan_unsupported: "Fan curve not supported",
    warn_cpu_boost_unsupported: "CPU Boost not supported",
    warn_gpu_unsupported: "GPU clock lock not supported",
    warn_gpu_range_unreadable: "Cannot read GPU clock range",
    warn_rgb_missing: "No RGB LED",
    warn_boot_sound_unsupported: "Boot sound not supported",
    warn_mcu_powersave_unsupported: "MCU power save not supported",
    warn_input_mode_unsupported: "Controller mode switching not supported",
    warn_power_blocked_fake_sysfs: "Power actions disabled with test sysfs",
    warn_rotation_unsupported: "Display does not support rotation",
    warn_wifi_hardware_blocked: "Wi-Fi is hardware-blocked",
    warn_bluetooth_hardware_blocked: "Bluetooth is hardware-blocked",
    warn_tdp_limits_unknown: "TDP limits not yet loaded",
    warn_charge_unsupported: "Charge limit not supported",
    warn_max_presets: "Maximum 8 presets",
    warn_delete_last_preset: "Cannot delete the last preset",
    warn_preset_locked: "Built-in preset is locked — select Custom to edit",
    notice_rotation_reverted: "Reverted screen rotation (not confirmed)",
};

const VI: Strings = Strings {
    tab_quick: "Nhanh",
    tab_performance: "Hiệu năng",
    tab_media: "Hiển thị & Âm",
    tab_rgb: "Đèn RGB",
    tab_power: "Nguồn & Pin",
    tab_system: "Hệ thống",
    rail_quick: "Nhanh",
    rail_performance: "H.năng",
    rail_media: "Media",
    rail_rgb: "RGB",
    rail_power: "Nguồn",
    rail_system: "H.thống",

    sec_control: "ĐIỀU KHIỂN",
    sec_essentials: "ĐỘ SÁNG & ÂM LƯỢNG",
    sec_wireless: "KHÔNG DÂY",
    sec_presets: "MỨC ĐIỆN",
    sec_power_thermal: "CÔNG SUẤT & TẢN NHIỆT",
    sec_custom_presets: "QUẢN LÝ PRESET",
    sec_display: "MÀN HÌNH",
    sec_audio: "ÂM THANH",
    sec_session: "NGUỒN MÁY",
    sec_battery: "PIN & SẠC",
    sec_hardware: "PHẦN CỨNG",
    sec_telemetry: "THÔNG SỐ",

    daemon_online: "Daemon đang chạy",
    daemon_offline: "Daemon ngoại tuyến",
    daemon_connecting: "Đang kết nối daemon...",
    wait_daemon: "Chờ daemon",

    on: "Bật",
    off: "Tắt",
    auto: "Tự động",
    unsupported: "Không hỗ trợ",
    unavailable: "Không có",
    working: "Đang xử lý…",
    hardware_blocked: "Bị khoá phần cứng",
    soft_blocked: "Tắt (khoá mềm)",

    brightness: "Độ sáng",
    no_backlight: "Không có đèn nền",
    volume: "Âm lượng",
    mute: "Tắt tiếng",
    unmute: "Bật tiếng",
    no_audio: "Không có âm thanh",
    audio_output: "Đầu ra âm thanh",
    mic: "Micro",
    no_mic: "Không có micro",
    mic_muted: "Đã tắt tiếng",
    mic_active: "Đang bật",

    display_unknown: "Không rõ màn hình",
    refresh_rate: "Tần số quét",
    vrr: "VRR",
    vrr_never: "Tắt",
    vrr_auto: "Tự động",
    vrr_always: "Luôn bật",
    rotation: "Xoay màn hình",
    rotation_normal: "Ngang",
    rotation_left: "Trái",
    rotation_inverted: "Ngược",
    rotation_right: "Phải",
    rotation_confirm_title: "Xoay màn hình mới?",
    rotation_confirm_hint: "Tự trả lại sau 10 giây nếu không xác nhận",
    confirm: "Xác nhận",

    input_mode: "Chế độ tay cầm",
    input_gamepad: "Xbox 360",
    input_mouse: "Chuột + KB",
    input_deck: "Steam Deck",
    input_armoury_hint: "Armoury Crate vẫn mở bảng",
    quick_actions: "Thao tác nhanh",
    steam_fps_short: "FPS (F10)",
    virtual_keyboard: "Bàn phím",
    screenshot: "Chụp màn",

    presets: "Preset",
    no_presets: "Chưa có preset",
    wait_daemon_tdp: "Chờ daemon để chỉnh TDP",
    tdp_collapse: "Thu gọn SPL/SPPT/FPPT",
    tdp_expand: "Chi tiết SPL/SPPT/FPPT",
    profile_title: "Chế độ điện",
    profile_low_power: "Tiết kiệm",
    profile_balanced: "Cân bằng",
    profile_performance: "Hiệu năng",
    cpu_boost: "CPU Boost",
    gpu_clock: "Khoá xung GPU",
    gpu_lock: "Khoá xung",
    gpu_unsupported: "Máy không hỗ trợ khoá xung GPU",
    fan_curve: "Đường cong quạt",
    fan_unsupported: "Máy không hỗ trợ đường cong quạt",
    fan_mode_auto: "Tự động",
    fan_mode_quiet: "Yên tĩnh",
    fan_mode_cool: "Mát",
    fan_mode_custom: "Tuỳ chỉnh",
    fan_edit_active: "Đang chỉnh mốc • B để thoát",
    fan_edit_hint: "A để chỉnh mốc",
    fan_custom_title: "Tuỳ chỉnh 8 mốc",
    fan_custom_hint: "kéo để đổi %",
    add_preset: "Thêm custom",
    delete_preset: "Xoá preset",
    delete_preset_confirm: "Bấm lại để xoá",
    preset_auto_save: "Tự động lưu",
    reset_presets_title: "Khôi phục mức điện mặc định",
    reset_presets_hint: "Khôi phục Silent (10W), Performance (15W), Turbo (25W) và Custom (18W) về mặc định.",
    reset_presets_action: "Khôi phục mặc định",
    reset_presets_confirm: "Bấm lại để khôi phục",

    charge_limit: "Giới hạn sạc",
    charge_unsupported: "Máy không hỗ trợ giới hạn sạc",
    ac_unchanged: "Không đổi",
    ac_source_ac: "Đang cắm sạc",
    ac_source_battery: "Đang dùng pin",
    ac_source_unknown: "Không rõ nguồn",
    ac_policy_title: "Tự đổi preset theo nguồn điện",
    rgb_title: "Đèn RGB",
    rgb_missing: "Không có LED RGB",
    rgb_effect_title: "Hiệu ứng đèn",
    rgb_effects: ["Tĩnh", "Thở", "Cầu vồng", "Theo % pin"],
    rgb_color_title: "Màu RGB",
    rgb_color_white: "Trắng",
    rgb_color_red: "Đỏ",
    rgb_color_green: "Xanh lá",
    rgb_color_blue: "Xanh dương",
    rgb_color_purple: "Tím",
    rgb_color_yellow: "Vàng",
    rgb_color_other: "Màu",
    rgb_brightness: "Độ sáng RGB",
    boot_sound: "Âm thanh khởi động",
    mcu_powersave: "Tiết kiệm nguồn MCU",
    screen_title: "Màn hình mở bảng",
    screen_hint: "từ lần mở sau",
    screen_handheld: "Màn máy",
    screen_active: "Đang dùng",
    power_title: "Nguồn",
    power_suspend: "Ngủ",
    power_reboot: "Khởi động lại",
    power_off: "Tắt máy",
    power_updating_suspend: "Đang cập nhật: ngủ vẫn được nhưng nên tránh",
    power_updating_reboot: "Đang cập nhật: không thể khởi động lại",
    power_updating_off: "Đang cập nhật: không thể tắt máy",
    telemetry_title: "Thông số",
    telemetry_interval: "1 giây/lần",
    telemetry_reading: "Đang đọc...",
    metric_power: "Công suất",
    metric_temp: "Nhiệt độ",
    metric_battery: "Pin",
    metric_fan: "Quạt",
    battery_charging: "Đang sạc",
    battery_discharging: "Đang xả",
    battery_full: "Đã đầy",
    battery_not_charging: "Không sạc",

    gamepad_pending: "Tay cầm: đang dò",
    gamepad_ready: "Tay cầm: sẵn sàng",
    hint_switch: "←→ đổi ngay  •  ↑↓ di chuyển  •  LB/RB tab  •  B đóng",
    hint_toggle: "A bật/tắt  •  ↑↓ di chuyển  •  LB/RB tab  •  B đóng",
    hint_slider_pct: "←→ ±5%  •  ↑↓ di chuyển  •  LB/RB tab  •  B đóng",
    hint_volume: "←→ ±5%  •  A tắt tiếng  •  ↑↓ di chuyển  •  B đóng",
    hint_tdp: "←→ ±1W (tự lưu)  •  A SPL/SPPT  •  B đóng",
    hint_tdp_locked: "Preset đang khoá  •  ↑ chọn Custom để chỉnh  •  B đóng",
    hint_watts: "←→ ±1W (tự lưu)  •  ↑↓ di chuyển  •  B đóng",
    hint_gpu_clock: "←→ ±100 MHz  •  ↑↓ di chuyển  •  B đóng",
    hint_fan_point: "←→ chọn mốc  •  A sửa tốc độ  •  B đóng",
    hint_fan_edit: "←→ ±5% quạt  •  B xong",
    hint_action: "←→ chọn  •  A chạy  •  ↑↓ di chuyển  •  B đóng",
    hint_power: "←→ chọn  •  A xác nhận (×2)  •  B đóng",
    hint_reset: "A khôi phục mặc định (×2)  •  ↑↓ di chuyển  •  B đóng",
    battery_low: "Pin yếu",
    battery_critical: "Pin rất yếu",

    warn_daemon_offline: "Daemon chưa chạy",
    warn_fan_unsupported: "Không hỗ trợ đường cong quạt",
    warn_cpu_boost_unsupported: "Không hỗ trợ CPU Boost",
    warn_gpu_unsupported: "Không hỗ trợ khoá xung GPU",
    warn_gpu_range_unreadable: "Không đọc được dải xung GPU",
    warn_rgb_missing: "Không có LED RGB",
    warn_boot_sound_unsupported: "Không hỗ trợ âm thanh khởi động",
    warn_mcu_powersave_unsupported: "Không hỗ trợ tiết kiệm nguồn MCU",
    warn_input_mode_unsupported: "Không hỗ trợ đổi chế độ tay cầm",
    warn_power_blocked_fake_sysfs: "Không gửi lệnh nguồn khi dùng sysfs thử",
    warn_rotation_unsupported: "Màn hình này không hỗ trợ xoay",
    warn_wifi_hardware_blocked: "Wi-Fi đang bị khoá phần cứng",
    warn_bluetooth_hardware_blocked: "Bluetooth đang bị khoá phần cứng",
    warn_tdp_limits_unknown: "Chưa đọc được giới hạn TDP",
    warn_charge_unsupported: "Không hỗ trợ giới hạn sạc",
    warn_max_presets: "Tối đa 8 preset",
    warn_delete_last_preset: "Không thể xoá preset cuối cùng",
    warn_preset_locked: "Mức điện cơ bản đã khoá — chọn Custom để chỉnh",
    notice_rotation_reverted: "Đã trả lại hướng màn hình cũ do không xác nhận",
};

#[cfg(test)]
mod tests {
    use super::*;

    fn env_from(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> + use<> {
        let map: std::collections::HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        move |key| map.get(key).cloned()
    }

    #[test]
    fn parse_accepts_en_and_vi_case_insensitively() {
        assert_eq!(Lang::parse("en"), Ok(Lang::En));
        assert_eq!(Lang::parse("EN"), Ok(Lang::En));
        assert_eq!(Lang::parse(" vi "), Ok(Lang::Vi));
        assert!(Lang::parse("fr").is_err());
        assert!(Lang::parse("").is_err());
    }

    #[test]
    fn resolve_defaults_to_english_and_ignores_system_locale() {
        let env = env_from(&[
            ("LANG", "vi_VN.UTF-8"),
            ("LC_ALL", "vi_VN.UTF-8"),
            ("LC_MESSAGES", "vi_VN.UTF-8"),
        ]);
        assert_eq!(resolve_lang(None, &env), Lang::En);
    }

    #[test]
    fn resolve_uses_deckpanel_lang_env_var() {
        let vi = env_from(&[("DECKPANEL_LANG", "vi")]);
        assert_eq!(resolve_lang(None, &vi), Lang::Vi);
        let en = env_from(&[("DECKPANEL_LANG", "en")]);
        assert_eq!(resolve_lang(None, &en), Lang::En);
        let invalid = env_from(&[("DECKPANEL_LANG", "xx")]);
        assert_eq!(resolve_lang(None, &invalid), Lang::En);
        let empty = env_from(&[("DECKPANEL_LANG", "  ")]);
        assert_eq!(resolve_lang(None, &empty), Lang::En);
    }

    #[test]
    fn resolve_cli_flag_overrides_env_var() {
        let vi = env_from(&[("DECKPANEL_LANG", "vi")]);
        assert_eq!(resolve_lang(Some(Lang::En), &vi), Lang::En);
        let en = env_from(&[("DECKPANEL_LANG", "en")]);
        assert_eq!(resolve_lang(Some(Lang::Vi), &en), Lang::Vi);
        let bad = env_from(&[("DECKPANEL_LANG", "invalid")]);
        assert_eq!(resolve_lang(Some(Lang::Vi), &bad), Lang::Vi);
    }

    #[test]
    fn battery_time_is_localized() {
        assert_eq!(Lang::En.format_battery_time(8100), "~2h15m");
        assert_eq!(Lang::En.format_battery_time(2700), "~45m");
        assert_eq!(Lang::Vi.format_battery_time(8100), "~2g15p");
        assert_eq!(Lang::Vi.format_battery_time(2700), "~45p");
    }
}
