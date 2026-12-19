//! iced view and message adapter. Pure state transitions live in `state.rs`.

use std::time::Instant;

use deckpanel_core::{BatteryStatus, FAN_MIN_PCT, FanMode, Profile, RGB_PRESET_COLORS};
use deckpanel_ipc::PowerAction;
use iced::{
    Alignment, Border, Color, Element, Length, Shadow, Task, Theme,
    widget::{
        button, column, container, operation::snap_to, row, scrollable, slider, space, text,
        toggler,
    },
};

use crate::{
    i18n::Lang,
    io::{self, IoHandle},
    message::Message,
    quick::{RadioState, Rotation, VrrPolicy},
    runtime,
    screen::ScreenPref,
    state::{
        App, GamepadStatus, IoCommand, MAX_PRESETS, NavAction, Row as StateRow, Tab, UiAction,
    },
};

const BG: Color = Color::from_rgb8(15, 17, 22);
const CARD: Color = Color::from_rgb8(27, 31, 39);
const CARD_HI: Color = Color::from_rgb8(34, 39, 49);
const BORDER_COLOR: Color = Color::from_rgb8(52, 58, 72);
const ACCENT: Color = Color::from_rgb8(53, 132, 228);
const ACCENT_DIM: Color = Color::from_rgb8(33, 71, 122);
const TEXT_COLOR: Color = Color::from_rgb8(237, 241, 247);
const MUTED_COLOR: Color = Color::from_rgb8(154, 163, 181);
const DANGER: Color = Color::from_rgb8(165, 60, 60);
const WARN_BG: Color = Color::from_rgb8(64, 49, 21);
const OK: Color = Color::from_rgb8(72, 180, 110);

pub struct Ui {
    pub app: App,
    pub io: Option<IoHandle>,
    pub shutdown_sent: bool,
    daemon_shutdown_complete: bool,
    quick_shutdown_complete: bool,
}

impl Default for Ui {
    fn default() -> Self {
        Self::new()
    }
}

impl Ui {
    pub fn new() -> Self {
        let mut app = App::new();
        if let Some(config) = runtime::try_get() {
            app.lang = config.lang;
            app.connectors = config.connectors.clone();
            app.screen = config.screen.clone();
            app.power_allowed =
                runtime::power_actions_allowed(config.use_session_bus, &config.sysfs_root);
        }
        Self {
            app,
            io: None,
            shutdown_sent: false,
            daemon_shutdown_complete: false,
            quick_shutdown_complete: false,
        }
    }
}

impl Drop for Ui {
    fn drop(&mut self) {
        // Never block surface teardown; `main` waits for the quick worker to
        // stop before the process exits.
        if let Some(io) = &self.io {
            if !self.shutdown_sent {
                io.send(IoCommand::Shutdown);
            }
            io.request_quick_shutdown();
        } else {
            // Keep the handle in the runtime slot so `main` can wait for it.
            let quick = runtime::try_get()
                .and_then(|config| config.quick.lock().ok().and_then(|slot| slot.clone()));
            if let Some(quick) = quick {
                quick.request_shutdown();
            }
        }
    }
}

pub fn subscription(_ui: &Ui) -> iced::Subscription<Message> {
    iced::Subscription::batch([
        io::subscription(),
        iced::event::listen_with(map_key_event),
        iced::window::close_requests().map(|_| Message::RemoteClose),
    ])
}

fn map_key_event(
    event: iced::Event,
    _status: iced::event::Status,
    _window: iced::window::Id,
) -> Option<Message> {
    let iced::Event::Keyboard(iced::keyboard::Event::KeyPressed { key, repeat, .. }) = event else {
        return None;
    };
    use iced::keyboard::{Key, key::Named};
    let action = match key.as_ref() {
        Key::Named(Named::ArrowUp) => NavAction::Up,
        Key::Named(Named::ArrowDown) => NavAction::Down,
        Key::Named(Named::ArrowLeft) => NavAction::Left,
        Key::Named(Named::ArrowRight) => NavAction::Right,
        Key::Named(Named::Enter) => NavAction::Enter,
        Key::Named(Named::Escape) => NavAction::Close,
        Key::Named(Named::PageUp) => NavAction::PrevTab,
        Key::Named(Named::PageDown) | Key::Named(Named::Tab) => NavAction::NextTab,
        Key::Character("[") => NavAction::PrevTab,
        Key::Character("]") => NavAction::NextTab,
        _ => return None,
    };
    Some(Message::Key(action, repeat))
}

pub fn update(ui: &mut Ui, message: Message) -> Task<Message> {
    let now = Instant::now();
    match message {
        Message::Ui(action) => {
            let rescroll = matches!(
                action,
                UiAction::ToggleExpand
                    | UiAction::SelectTab(_)
                    | UiAction::SetFanMode(_)
                    | UiAction::SetGpuMode(_)
            );
            let commands = ui.app.handle_ui(action, now);
            let task = apply_commands(ui, commands);
            arm_tick(ui);
            if rescroll {
                Task::batch([task, scroll_to_focus(ui)])
            } else {
                task
            }
        }
        Message::Key(action, repeat) => navigate(ui, action, repeat, now),
        Message::Pad(action) => navigate(ui, action, false, now),
        Message::DebounceTick => {
            let commands = ui.app.tick(now);
            apply_commands(ui, commands)
        }
        Message::IoReady(handle) => {
            ui.io = Some(handle);
            if let Some(io) = &ui.io {
                io.send(IoCommand::RefreshState);
            }
            Task::none()
        }
        Message::DaemonState(state) => {
            ui.app.apply_daemon_state(state);
            Task::none()
        }
        Message::FanState(state) => {
            ui.app.apply_fan_state(state);
            Task::none()
        }
        Message::AcPolicy(policy) => {
            ui.app.apply_ac_policy(policy);
            Task::none()
        }
        Message::TuningState(state) => {
            ui.app.apply_tuning_state(state);
            Task::none()
        }
        Message::RgbState(state) => {
            ui.app.apply_rgb_state(state);
            Task::none()
        }
        Message::FirmwareState(state) => {
            ui.app.apply_firmware_state(state);
            Task::none()
        }
        Message::InputMode(mode) => {
            ui.app.apply_input_mode(mode);
            Task::none()
        }
        Message::DaemonError(error) => {
            ui.app.set_daemon_error(error);
            Task::none()
        }
        Message::DaemonNotice(notice) => {
            ui.app.set_quick_notice(notice);
            Task::none()
        }
        Message::Telemetry(telemetry) => {
            ui.app.apply_telemetry(telemetry);
            Task::none()
        }
        Message::UPowerBattery(reading) => {
            ui.app.apply_upower_battery(reading);
            Task::none()
        }
        Message::QuickState(state) => {
            ui.app.apply_quick_state(state, now);
            Task::none()
        }
        Message::QuickNotice(notice) => {
            ui.app.set_quick_notice(notice);
            Task::none()
        }
        Message::QuickShutdownComplete => {
            ui.quick_shutdown_complete = true;
            maybe_exit(ui)
        }
        Message::InputReady(result) => {
            let commands = ui.app.handle_input_ready(result);
            apply_commands(ui, commands)
        }
        Message::PowerInhibitors {
            request_id,
            inhibitors,
            pacman_locked,
        } => {
            ui.app
                .apply_power_inhibitors(request_id, inhibitors, pacman_locked, now);
            Task::none()
        }
        Message::PowerInhibitorError { request_id, error } => {
            ui.app.set_power_inhibitor_error(request_id, error, now);
            Task::none()
        }
        Message::PowerDone => {
            ui.app.power_done();
            fast_close(ui)
        }
        Message::PowerError(error) => {
            ui.app.set_power_error(error);
            Task::none()
        }
        Message::SystemSleep => fast_close(ui),
        Message::RemoteClose => {
            let commands = ui.app.request_close();
            apply_commands(ui, commands)
        }
        Message::ShutdownComplete => {
            ui.daemon_shutdown_complete = true;
            maybe_exit(ui)
        }
        _ => Task::none(),
    }
}

const SCROLL_ID: &str = "panel";

fn navigate(ui: &mut Ui, action: NavAction, repeat: bool, now: Instant) -> Task<Message> {
    let rows = ui.app.row_list().len();
    let tab = ui.app.tab;
    let commands = ui.app.handle_nav(action, repeat, now);
    let task = apply_commands(ui, commands);
    if matches!(action, NavAction::Left | NavAction::Right) {
        arm_tick(ui);
    }
    if matches!(
        action,
        NavAction::Up | NavAction::Down | NavAction::PrevTab | NavAction::NextTab
    ) || rows != ui.app.row_list().len()
        || tab != ui.app.tab
    {
        Task::batch([task, scroll_to_focus(ui)])
    } else {
        task
    }
}

fn arm_tick(ui: &Ui) {
    if ui.app.pending_debounce()
        && let Some(io) = &ui.io
    {
        io.arm_tick();
    }
}

fn scroll_to_focus(ui: &Ui) -> Task<Message> {
    let offset = scrollable::RelativeOffset {
        x: 0.0,
        y: ui.app.focus_fraction(),
    };
    // The no-op message makes the new offset get drawn right away.
    snap_to(SCROLL_ID, offset).chain(Task::done(Message::Redraw))
}

fn maybe_exit(ui: &Ui) -> Task<Message> {
    if ui.daemon_shutdown_complete && ui.quick_shutdown_complete {
        iced::exit()
    } else {
        Task::none()
    }
}

/// Closes the panel surface right away (suspend or successful power action)
/// without waiting for daemon/quick shutdown handshakes; `main` reaps helpers.
fn fast_close(ui: &mut Ui) -> Task<Message> {
    let commands = ui.app.request_close();
    let _ = apply_commands(ui, commands);
    iced::exit()
}

fn apply_commands(ui: &mut Ui, commands: Vec<IoCommand>) -> Task<Message> {
    let mut exit_now = false;
    for command in commands {
        match command {
            IoCommand::Quick(command) => {
                if let Some(io) = &ui.io {
                    io.send_quick(command);
                }
            }
            IoCommand::Shutdown => {
                if let Some(action) = ui.app.post_close_action.take() {
                    runtime::set_post_close_action(action);
                }
                if ui.shutdown_sent {
                    continue;
                }
                if let Some(io) = &ui.io {
                    ui.shutdown_sent = true;
                    // The daemon releases intercept and the quick worker flushes
                    // its final brightness/volume write before the app exits.
                    io.send(IoCommand::Shutdown);
                    io.request_quick_shutdown();
                } else {
                    exit_now = true;
                }
            }
            command => {
                if let Some(io) = &ui.io {
                    io.send(command);
                }
            }
        }
    }
    if exit_now { iced::exit() } else { Task::none() }
}

pub fn layer_style(_ui: &Ui, _theme: &Theme) -> iced::theme::Style {
    iced::theme::Style {
        background_color: Color::TRANSPARENT,
        text_color: TEXT_COLOR,
    }
}

type El<'a> = Element<'a, Message>;

#[derive(Clone, Copy)]
enum ButtonKind {
    Primary,
    Secondary,
    Selected,
    Danger,
    Ghost,
}

fn shade(color: Color, factor: f32) -> Color {
    Color::from_rgb(
        (color.r * factor).clamp(0.0, 1.0),
        (color.g * factor).clamp(0.0, 1.0),
        (color.b * factor).clamp(0.0, 1.0),
    )
}

fn button_style(
    kind: ButtonKind,
    enabled: bool,
) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_theme, status| {
        let base = match kind {
            ButtonKind::Primary => ACCENT,
            ButtonKind::Secondary => Color::from_rgb8(43, 49, 62),
            ButtonKind::Selected => ACCENT_DIM,
            ButtonKind::Danger => DANGER,
            ButtonKind::Ghost => CARD_HI,
        };
        let background = if !enabled {
            Color::from_rgb8(30, 34, 42)
        } else {
            match status {
                button::Status::Hovered => shade(base, 1.18),
                button::Status::Pressed => shade(base, 0.82),
                _ => base,
            }
        };
        let border_color = if !enabled {
            BORDER_COLOR
        } else if matches!(kind, ButtonKind::Selected) {
            ACCENT
        } else {
            shade(base, 1.25)
        };
        button::Style {
            background: Some(background.into()),
            text_color: if enabled { TEXT_COLOR } else { MUTED_COLOR },
            border: Border {
                color: border_color,
                width: 1.0,
                radius: 10.0.into(),
            },
            shadow: Shadow::default(),
            snap: true,
        }
    }
}

fn action_button_sized<'a>(
    label: impl Into<String>,
    message: Message,
    kind: ButtonKind,
    enabled: bool,
    width: Length,
    font_size: f32,
    padding: [f32; 2],
) -> iced::widget::Button<'a, Message> {
    let label = text(label.into())
        .size(font_size)
        .wrapping(iced::widget::text::Wrapping::None)
        .color(if enabled { TEXT_COLOR } else { MUTED_COLOR });
    let mut widget = button(label)
        .width(width)
        .height(48)
        .padding(padding)
        .style(button_style(kind, enabled));
    if enabled {
        widget = widget.on_press(message);
    }
    widget
}

fn action_button<'a>(
    label: impl Into<String>,
    message: Message,
    kind: ButtonKind,
    enabled: bool,
    width: Length,
) -> iced::widget::Button<'a, Message> {
    action_button_sized(label, message, kind, enabled, width, 17.0, [8.0, 12.0])
}

fn card<'a>(content: impl Into<El<'a>>, highlighted: bool) -> El<'a> {
    container(content)
        .width(Length::Fill)
        .padding(12)
        .style(move |_theme| container::Style {
            background: Some((if highlighted { CARD_HI } else { CARD }).into()),
            border: Border {
                color: if highlighted { ACCENT } else { BORDER_COLOR },
                width: if highlighted { 2.0 } else { 1.0 },
                radius: 12.0.into(),
            },
            text_color: Some(TEXT_COLOR),
            ..container::Style::default()
        })
        .into()
}

fn section_title<'a>(title: &'a str, trailing: String) -> El<'a> {
    row![
        text(title).size(16).color(MUTED_COLOR),
        space().width(Length::Fill),
        text(trailing).size(13).color(MUTED_COLOR),
    ]
    .align_y(Alignment::Center)
    .into()
}

fn header(app: &App) -> El<'_> {
    let s = app.lang.strings();
    let (status_color, status_text) = if app.daemon_online {
        (OK, s.daemon_online)
    } else {
        (DANGER, s.daemon_offline)
    };
    row![
        column![
            text("DeckPanel").size(26).color(TEXT_COLOR),
            text(status_text).size(13).color(status_color),
        ]
        .spacing(2),
        space().width(Length::Fill),
        action_button(
            "↻",
            Message::Ui(UiAction::Refresh),
            ButtonKind::Ghost,
            true,
            Length::Fixed(48.0),
        ),
        action_button(
            "✕",
            Message::RemoteClose,
            ButtonKind::Danger,
            true,
            Length::Fixed(48.0),
        ),
    ]
    .spacing(8)
    .align_y(Alignment::Center)
    .into()
}

fn brightness_section(app: &App) -> El<'_> {
    let s = app.lang.strings();
    let highlighted = app.current_row() == StateRow::Brightness;
    let content: El<'_> = match app.brightness {
        Some(percent) => {
            let percent = percent.clamp(1, 100);
            let head = row![
                text(s.brightness).size(16).color(MUTED_COLOR),
                space().width(Length::Fill),
                text(format!("{percent}%")).size(20).color(TEXT_COLOR),
            ]
            .align_y(Alignment::Center);
            let bar = slider(1..=100u8, percent, |value| {
                Message::Ui(UiAction::SetBrightness(value))
            })
            .step(1u8)
            .width(Length::Fill);
            column![head, bar].spacing(8).into()
        }
        None => column![
            text(s.brightness).size(16).color(MUTED_COLOR),
            text(s.no_backlight).size(14).color(MUTED_COLOR),
        ]
        .spacing(6)
        .into(),
    };
    card(content, highlighted)
}

fn volume_section(app: &App) -> El<'_> {
    let s = app.lang.strings();
    let highlighted = app.current_row() == StateRow::Volume;
    let content: El<'_> = match app.volume {
        Some(percent) => {
            let percent = percent.min(100);
            let trailing = if app.volume_muted {
                app.lang.muted_percent(percent)
            } else {
                format!("{percent}%")
            };
            let head = row![
                text(s.volume).size(16).color(MUTED_COLOR),
                space().width(Length::Fill),
                text(trailing).size(20).color(TEXT_COLOR),
            ]
            .align_y(Alignment::Center);
            let bar = slider(0..=100u8, percent, |value| {
                Message::Ui(UiAction::SetVolume(value))
            })
            .step(1u8)
            .width(Length::Fill);
            let mute = action_button(
                if app.volume_muted { s.unmute } else { s.mute },
                Message::Ui(UiAction::ToggleMute),
                if app.volume_muted {
                    ButtonKind::Selected
                } else {
                    ButtonKind::Secondary
                },
                true,
                Length::Fixed(122.0),
            );
            column![head, row![bar, mute].spacing(10).align_y(Alignment::Center)]
                .spacing(8)
                .into()
        }
        None => column![
            text(s.volume).size(16).color(MUTED_COLOR),
            text(s.no_audio).size(14).color(MUTED_COLOR),
        ]
        .spacing(6)
        .into(),
    };
    card(content, highlighted)
}

fn truncate_label(name: &str, max_chars: usize) -> String {
    if name.chars().count() <= max_chars {
        name.to_owned()
    } else {
        let mut short: String = name.chars().take(max_chars.saturating_sub(1)).collect();
        short.push('…');
        short
    }
}

fn audio_output_section(app: &App) -> El<'_> {
    let s = app.lang.strings();
    let highlighted = app.current_row() == StateRow::AudioOutput;
    let content: El<'_> = match app.current_audio_output() {
        Some(output) => {
            let switchable = app.audio_outputs.len() > 1;
            let label = truncate_label(&output.name, 26);
            column![
                text(s.audio_output).size(16).color(MUTED_COLOR),
                row![
                    action_button(
                        "<",
                        Message::Ui(UiAction::CycleAudioOutput(-1)),
                        ButtonKind::Secondary,
                        switchable,
                        Length::Fixed(48.0),
                    ),
                    action_button_sized(
                        label,
                        Message::Ui(UiAction::CycleAudioOutput(1)),
                        ButtonKind::Secondary,
                        switchable,
                        Length::Fill,
                        14.0,
                        [8.0, 8.0],
                    ),
                    action_button(
                        ">",
                        Message::Ui(UiAction::CycleAudioOutput(1)),
                        ButtonKind::Secondary,
                        switchable,
                        Length::Fixed(48.0),
                    ),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            ]
            .spacing(8)
            .into()
        }
        None => column![
            text(s.audio_output).size(16).color(MUTED_COLOR),
            text(s.no_audio).size(14).color(MUTED_COLOR),
        ]
        .spacing(6)
        .into(),
    };
    card(content, highlighted)
}

fn mic_section(app: &App) -> El<'_> {
    let s = app.lang.strings();
    let highlighted = app.current_row() == StateRow::MicMute;
    let (status, color, enabled, toggled) = match app.mic_muted {
        None => (s.no_mic, MUTED_COLOR, false, false),
        Some(true) => (s.mic_muted, MUTED_COLOR, true, false),
        Some(false) => (s.mic_active, OK, true, true),
    };
    let switch = toggler(toggled)
        .size(30)
        .on_toggle_maybe(enabled.then_some(move |value: bool| {
            Message::Ui(UiAction::SetMicMute(!value))
        }))
        .style(toggler_style);
    let content: El<'_> = row![
        column![
            text(s.mic).size(16).color(MUTED_COLOR),
            text(status).size(14).color(color),
        ]
        .spacing(4),
        space().width(Length::Fill),
        switch,
    ]
    .align_y(Alignment::Center)
    .into();
    card(content, highlighted)
}

fn refresh_rate_section(app: &App) -> El<'_> {
    let s = app.lang.strings();
    let highlighted = app.current_row() == StateRow::RefreshRate;
    let locked = app.display_busy(Instant::now());
    let content: El<'_> = if app.display.available {
        let output = if app.display.output.is_empty() {
            s.display_unknown.to_owned()
        } else {
            app.lang.display_named(&app.display.output)
        };
        let buttons: Vec<El<'_>> = [60u32, 120]
            .into_iter()
            .map(|hz| {
                let selected = app.display.is_current_hz(hz);
                let enabled = app.display.hz_available(hz) && !locked;
                action_button(
                    format!("{hz} Hz"),
                    Message::Ui(UiAction::SetRefreshRate(hz)),
                    if selected {
                        ButtonKind::Selected
                    } else {
                        ButtonKind::Secondary
                    },
                    enabled,
                    Length::Fill,
                )
                .into()
            })
            .collect();
        column![
            text(app.lang.refresh_rate_heading(&output))
                .size(16)
                .color(MUTED_COLOR),
            row(buttons).spacing(8).width(Length::Fill),
        ]
        .spacing(8)
        .into()
    } else {
        column![
            text(s.refresh_rate).size(16).color(MUTED_COLOR),
            text(s.unsupported).size(14).color(MUTED_COLOR),
        ]
        .spacing(6)
        .into()
    };
    card(content, highlighted)
}

fn vrr_section(app: &App) -> El<'_> {
    let s = app.lang.strings();
    let highlighted = app.current_row() == StateRow::Vrr;
    let locked = app.display_busy(Instant::now());
    let content: El<'_> = if app.display.available && app.display.vrr_supported {
        let buttons: Vec<El<'_>> = VrrPolicy::ALL
            .into_iter()
            .map(|policy| {
                let selected = app.display.vrr == Some(policy);
                action_button(
                    policy.label(app.lang),
                    Message::Ui(UiAction::SetVrr(policy)),
                    if selected {
                        ButtonKind::Selected
                    } else {
                        ButtonKind::Secondary
                    },
                    !locked,
                    Length::Fill,
                )
                .into()
            })
            .collect();
        column![
            text(s.vrr).size(16).color(MUTED_COLOR),
            row(buttons).spacing(8).width(Length::Fill),
        ]
        .spacing(8)
        .into()
    } else {
        column![
            text(s.vrr).size(16).color(MUTED_COLOR),
            text(s.unsupported).size(14).color(MUTED_COLOR),
        ]
        .spacing(6)
        .into()
    };
    card(content, highlighted)
}

fn rotation_section(app: &App) -> El<'_> {
    let s = app.lang.strings();
    let focused = app.current_row() == StateRow::Rotation;
    let locked = app.display_busy(Instant::now());
    let content: El<'_> = if app.display.available && app.display.rotation.is_some() {
        let buttons: Vec<El<'_>> = Rotation::ALL
            .into_iter()
            .map(|rotation| {
                let selected = app.display.rotation == Some(rotation);
                action_button_sized(
                    rotation.label(app.lang),
                    Message::Ui(UiAction::SetRotation(rotation)),
                    if selected {
                        ButtonKind::Selected
                    } else {
                        ButtonKind::Secondary
                    },
                    !locked,
                    Length::Fill,
                    14.0,
                    [8.0, 4.0],
                )
                .into()
            })
            .collect();
        column![
            text(s.rotation).size(16).color(MUTED_COLOR),
            row(buttons).spacing(8).width(Length::Fill),
        ]
        .spacing(8)
        .into()
    } else {
        column![
            text(s.rotation).size(16).color(MUTED_COLOR),
            text(s.unsupported).size(14).color(MUTED_COLOR),
        ]
        .spacing(6)
        .into()
    };
    card(content, focused)
}

fn rotation_confirm_section(app: &App) -> El<'_> {
    let s = app.lang.strings();
    let highlighted = app.current_row() == StateRow::RotationConfirm;
    let content = column![
        text(s.rotation_confirm_title).size(16).color(TEXT_COLOR),
        text(s.rotation_confirm_hint).size(13).color(MUTED_COLOR),
        action_button(
            s.confirm,
            Message::Ui(UiAction::ConfirmRotation),
            ButtonKind::Primary,
            true,
            Length::Fill,
        ),
    ]
    .spacing(8);
    card(content, highlighted)
}

fn input_mode_section(app: &App) -> El<'_> {
    let s = app.lang.strings();
    let highlighted = app.current_row() == StateRow::InputMode;
    let enabled = app.daemon_online && app.input_mode_available;
    let trailing = if !app.input_mode_available {
        s.unsupported.to_owned()
    } else if app.input_mouse_mode {
        s.input_mouse.to_owned()
    } else {
        s.input_gamepad.to_owned()
    };
    let gamepad_kind = if app.input_mouse_mode {
        ButtonKind::Secondary
    } else {
        ButtonKind::Selected
    };
    let mouse_kind = if app.input_mouse_mode {
        ButtonKind::Selected
    } else {
        ButtonKind::Secondary
    };
    let content = column![
        section_title(s.input_mode, trailing),
        row![
            action_button(
                s.input_gamepad,
                Message::Ui(UiAction::SetInputMode(false)),
                gamepad_kind,
                enabled,
                Length::Fill,
            ),
            action_button(
                s.input_mouse,
                Message::Ui(UiAction::SetInputMode(true)),
                mouse_kind,
                enabled,
                Length::Fill,
            ),
        ]
        .spacing(8)
        .width(Length::Fill),
        text(s.input_armoury_hint).size(13).color(MUTED_COLOR),
    ]
    .spacing(8);
    card(content, highlighted)
}

fn mangohud_section(app: &App) -> El<'_> {
    let s = app.lang.strings();
    let highlighted = app.current_row() == StateRow::MangoHud;
    let status = if !app.mangohud_available {
        s.mangohud_missing
    } else if app.mangohud_visible {
        s.mangohud_shown
    } else {
        s.mangohud_hidden
    };
    let switch = toggler(app.mangohud_visible)
        .size(30)
        .on_toggle_maybe(
            app.mangohud_available
                .then_some(|value: bool| Message::Ui(UiAction::SetMangoHudVisible(value))),
        )
        .style(toggler_style);
    let content = column![
        row![
            column![
                text("MangoHud").size(16).color(MUTED_COLOR),
                text(status).size(14).color(if !app.mangohud_available {
                    MUTED_COLOR
                } else if app.mangohud_visible {
                    OK
                } else {
                    TEXT_COLOR
                }),
            ]
            .spacing(4),
            space().width(Length::Fill),
            switch,
        ]
        .align_y(Alignment::Center),
        text(s.mangohud_hint).size(13).color(MUTED_COLOR),
    ]
    .spacing(6);
    card(content, highlighted)
}

fn tools_section(app: &App) -> El<'_> {
    let s = app.lang.strings();
    let highlighted = app.current_row() == StateRow::Tools;
    let selected_tool = app.current_row() == StateRow::Tools;
    let content = row![
        action_button(
            s.virtual_keyboard,
            Message::Ui(UiAction::OpenVirtualKeyboard),
            if selected_tool && app.tool_selected == 0 {
                ButtonKind::Selected
            } else {
                ButtonKind::Secondary
            },
            true,
            Length::Fill,
        ),
        action_button(
            s.screenshot,
            Message::Ui(UiAction::TakeScreenshot),
            if selected_tool && app.tool_selected == 1 {
                ButtonKind::Selected
            } else {
                ButtonKind::Secondary
            },
            true,
            Length::Fill,
        ),
    ]
    .spacing(8)
    .width(Length::Fill);
    card(column![text(s.tools).size(16).color(MUTED_COLOR), content].spacing(8), highlighted)
}

fn radio_status(lang: Lang, state: RadioState) -> String {
    let s = lang.strings();
    if !state.available {
        s.unavailable.to_owned()
    } else if state.busy {
        s.working.to_owned()
    } else if state.hardware_blocked {
        s.hardware_blocked.to_owned()
    } else if state.enabled {
        s.on.to_owned()
    } else if state.soft_blocked {
        s.soft_blocked.to_owned()
    } else {
        s.off.to_owned()
    }
}

fn toggler_style(_theme: &Theme, status: toggler::Status) -> toggler::Style {
    let (toggled, disabled) = match status {
        toggler::Status::Active { is_toggled } | toggler::Status::Hovered { is_toggled } => {
            (is_toggled, false)
        }
        toggler::Status::Disabled { is_toggled } => (is_toggled, true),
    };
    let track = if disabled {
        Color::from_rgb8(38, 43, 53)
    } else if toggled {
        ACCENT
    } else {
        BORDER_COLOR
    };
    let knob = if disabled {
        MUTED_COLOR
    } else if toggled {
        TEXT_COLOR
    } else {
        Color::from_rgb8(205, 212, 223)
    };
    toggler::Style {
        background: track.into(),
        background_border_width: 1.0,
        background_border_color: track,
        foreground: knob.into(),
        foreground_border_width: 0.0,
        foreground_border_color: knob,
        text_color: Some(if disabled { MUTED_COLOR } else { TEXT_COLOR }),
        border_radius: Some(15.0.into()),
        padding_ratio: 0.15,
    }
}

fn radio_section<'a>(
    lang: Lang,
    title: &'a str,
    state: RadioState,
    highlighted: bool,
    on_toggle: impl Fn(bool) -> UiAction + 'a,
) -> El<'a> {
    let status = radio_status(lang, state);
    let status_color = if !state.available || state.hardware_blocked {
        MUTED_COLOR
    } else if state.enabled {
        OK
    } else {
        TEXT_COLOR
    };
    let enabled = state.available && !state.hardware_blocked && !state.busy;
    let switch = toggler(state.enabled)
        .size(30)
        .on_toggle_maybe(enabled.then_some(move |value: bool| Message::Ui(on_toggle(value))))
        .style(toggler_style);
    let content = row![
        column![
            text(title).size(16).color(MUTED_COLOR),
            text(status).size(14).color(status_color),
        ]
        .spacing(4),
        space().width(Length::Fill),
        switch,
    ]
    .align_y(Alignment::Center);
    card(content, highlighted)
}

fn wifi_section(app: &App) -> El<'_> {
    radio_section(
        app.lang,
        "Wi-Fi",
        app.wifi,
        app.current_row() == StateRow::Wifi,
        UiAction::SetWifi,
    )
}

fn bluetooth_section(app: &App) -> El<'_> {
    radio_section(
        app.lang,
        "Bluetooth",
        app.bluetooth,
        app.current_row() == StateRow::Bluetooth,
        UiAction::SetBluetooth,
    )
}

fn preset_button_label(name: &str, spl: u32, active: bool) -> String {
    let name = truncate_label(name, 12);
    if active {
        format!("{name} • {spl} W")
    } else {
        format!("{name}  {spl} W")
    }
}

fn preset_section(app: &App) -> El<'_> {
    let s = app.lang.strings();
    let highlighted = app.current_row() == StateRow::Preset;
    let mut items: Vec<El<'_>> = Vec::new();
    if app.presets.is_empty() {
        items.push(text(s.no_presets).size(15).color(MUTED_COLOR).into());
    }
    for (index, preset) in app.presets.iter().enumerate() {
        let selected = index == app.selected_preset;
        let active = preset.name == app.active_preset;
        let label = preset_button_label(&preset.name, preset.spl, active);
        let kind = if selected {
            ButtonKind::Selected
        } else {
            ButtonKind::Secondary
        };
        let widget = action_button_sized(
            label,
            Message::Ui(UiAction::ApplyPreset(index)),
            kind,
            app.daemon_online,
            Length::Fill,
            14.0,
            [8.0, 4.0],
        );
        let wrapper = container(widget)
            .width(Length::Fill)
            .padding(0)
            .style(move |_theme| container::Style {
                border: Border {
                    color: if active { OK } else { Color::TRANSPARENT },
                    width: if active { 2.0 } else { 0.0 },
                    radius: 12.0.into(),
                },
                ..container::Style::default()
            });
        items.push(wrapper.into());
    }
    let mut grid: Vec<El<'_>> = Vec::new();
    let mut items = items.into_iter();
    while let Some(first) = items.next() {
        let second = items
            .next()
            .unwrap_or_else(|| space().width(Length::Fill).into());
        grid.push(row![first, second].spacing(8).into());
    }
    let list = column(grid).spacing(8).width(Length::Fill);
    let counter = format!(
        "{}/{}",
        if app.presets.is_empty() {
            0
        } else {
            app.selected_preset.min(app.presets.len() - 1) + 1
        },
        app.presets.len()
    );
    let content = column![section_title(s.presets, counter), list].spacing(8);
    card(content, highlighted)
}

fn tdp_section(app: &App) -> El<'_> {
    let s = app.lang.strings();
    let current_row = app.current_row();
    let highlighted = current_row == StateRow::Tdp;
    let editable = app.can_edit_tdp();
    let (lo, hi) = app.flat_bounds();

    let head = row![
        text("TDP").size(16).color(MUTED_COLOR),
        space().width(Length::Fill),
        text(format!("{} W", app.watts.spl))
            .size(26)
            .color(TEXT_COLOR),
    ]
    .align_y(Alignment::Center);

    let mut controls: Vec<El<'_>> = Vec::new();
    if editable && lo < hi {
        let value = app.flat_value();
        controls.push(
            row![
                action_button(
                    "−",
                    Message::Ui(UiAction::NudgeFlat(-1)),
                    ButtonKind::Secondary,
                    editable,
                    Length::Fixed(52.0),
                ),
                slider(lo..=hi, value, |value| Message::Ui(UiAction::SetFlat(
                    value
                )))
                .step(1u32)
                .width(Length::Fill),
                action_button(
                    "+",
                    Message::Ui(UiAction::NudgeFlat(1)),
                    ButtonKind::Secondary,
                    editable,
                    Length::Fixed(52.0),
                ),
            ]
            .spacing(10)
            .align_y(Alignment::Center)
            .into(),
        );
    } else if !app.daemon_online {
        controls.push(
            text(s.wait_daemon_tdp)
                .size(14)
                .color(MUTED_COLOR)
                .into(),
        );
    } else {
        controls.push(
            text(app.lang.tdp_range(lo, hi))
                .size(14)
                .color(MUTED_COLOR)
                .into(),
        );
    }

    let expand_label = if app.tdp_expanded {
        s.tdp_collapse
    } else {
        s.tdp_expand
    };
    controls.push(
        action_button(
            expand_label,
            Message::Ui(UiAction::ToggleExpand),
            ButtonKind::Ghost,
            true,
            Length::Fill,
        )
        .into(),
    );

    if app.tdp_expanded {
        let values = [app.watts.spl, app.watts.sppt, app.watts.fppt];
        for (index, name) in ["SPL", "SPPT", "FPPT"].into_iter().enumerate() {
            let limit_highlighted = matches!(
                (index, current_row),
                (0, StateRow::Spl) | (1, StateRow::Sppt) | (2, StateRow::Fppt)
            );
            let (min, max) = app.limit_range(index);
            let current = values[index];
            let limit_head = row![
                text(name).size(15).color(MUTED_COLOR),
                text(format!("{} W", current)).size(18).color(TEXT_COLOR),
                space().width(Length::Fill),
                text(format!("{}–{} W", min, max))
                    .size(13)
                    .color(MUTED_COLOR),
            ]
            .spacing(8)
            .align_y(Alignment::Center);
            let mut lines: Vec<El<'_>> = vec![limit_head.into()];
            if editable && min < max {
                lines.push(
                    row![
                        action_button(
                            "−",
                            Message::Ui(UiAction::NudgeLimit(index, -1)),
                            ButtonKind::Secondary,
                            editable,
                            Length::Fixed(46.0),
                        ),
                        slider(min..=max, current.clamp(min, max), move |value| {
                            Message::Ui(UiAction::SetLimit(index, value))
                        })
                        .step(1u32)
                        .width(Length::Fill),
                        action_button(
                            "+",
                            Message::Ui(UiAction::NudgeLimit(index, 1)),
                            ButtonKind::Secondary,
                            editable,
                            Length::Fixed(46.0),
                        ),
                    ]
                    .spacing(8)
                    .align_y(Alignment::Center)
                    .into(),
                );
            }
            let inner = container(column(lines).spacing(6))
                .width(Length::Fill)
                .padding(8)
                .style(move |_theme| container::Style {
                    border: Border {
                        color: if limit_highlighted {
                            ACCENT_DIM
                        } else {
                            Color::TRANSPARENT
                        },
                        width: 1.0,
                        radius: 8.0.into(),
                    },
                    ..container::Style::default()
                });
            controls.push(inner.into());
        }
    }

    let content = column![head, column(controls).spacing(8)].spacing(10);
    card(content, highlighted)
}

fn profile_section(app: &App) -> El<'_> {
    let s = app.lang.strings();
    let highlighted = app.current_row() == StateRow::Profile;
    let buttons: Vec<El<'_>> = Profile::ALL
        .into_iter()
        .map(|profile| {
            let label = match profile {
                Profile::LowPower => s.profile_low_power,
                Profile::Balanced => s.profile_balanced,
                Profile::Performance => s.profile_performance,
            };
            let kind = if app.profile == profile {
                ButtonKind::Selected
            } else {
                ButtonKind::Secondary
            };
            action_button_sized(
                label,
                Message::Ui(UiAction::SetProfile(profile)),
                kind,
                app.daemon_online,
                Length::Fill,
                14.0,
                [8.0, 4.0],
            )
            .into()
        })
        .collect();
    let content = column![
        section_title(s.profile_title, app.profile.as_str().to_owned()),
        row(buttons).spacing(8).width(Length::Fill),
    ]
    .spacing(8);
    card(content, highlighted)
}

fn cpu_boost_section(app: &App) -> El<'_> {
    let s = app.lang.strings();
    let highlighted = app.current_row() == StateRow::CpuBoost;
    let enabled = app.daemon_online && app.cpu_boost_supported;
    let status = if !app.cpu_boost_supported {
        s.unsupported
    } else if app.cpu_boost {
        s.on
    } else {
        s.off
    };
    let status_color = if enabled && app.cpu_boost {
        OK
    } else if app.cpu_boost_supported {
        TEXT_COLOR
    } else {
        MUTED_COLOR
    };
    let switch = toggler(app.cpu_boost)
        .size(30)
        .on_toggle_maybe(enabled.then_some(|value: bool| Message::Ui(UiAction::SetCpuBoost(value))))
        .style(toggler_style);
    let content = row![
        column![
            text(s.cpu_boost).size(16).color(MUTED_COLOR),
            text(status).size(14).color(status_color),
        ]
        .spacing(4),
        space().width(Length::Fill),
        switch,
    ]
    .align_y(Alignment::Center);
    card(content, highlighted)
}

fn gpu_clock_section(app: &App) -> El<'_> {
    let s = app.lang.strings();
    let current_row = app.current_row();
    let highlighted = matches!(current_row, StateRow::GpuClock | StateRow::GpuClockValue);
    let enabled = app.daemon_online && app.gpu_supported;
    let (min, max) = app.gpu_clock_bounds();
    let trailing = if !app.gpu_supported {
        s.unsupported.to_owned()
    } else if app.gpu_manual {
        format!("{} MHz", app.gpu_clock_mhz)
    } else {
        s.auto.to_owned()
    };
    let selected_lock = app.selected_gpu_lock();
    let auto_kind = if selected_lock {
        ButtonKind::Secondary
    } else {
        ButtonKind::Selected
    };
    let lock_kind = if selected_lock {
        ButtonKind::Selected
    } else {
        ButtonKind::Secondary
    };
    let mut lines: Vec<El<'_>> = vec![
        section_title(s.gpu_clock, trailing),
        row![
            action_button(
                s.auto,
                Message::Ui(UiAction::SetGpuMode(false)),
                auto_kind,
                enabled,
                Length::Fill,
            ),
            action_button(
                s.gpu_lock,
                Message::Ui(UiAction::SetGpuMode(true)),
                lock_kind,
                enabled,
                Length::Fill,
            ),
        ]
        .spacing(8)
        .width(Length::Fill)
        .into(),
    ];
    if !app.gpu_supported {
        lines.push(
            text(s.gpu_unsupported)
                .size(14)
                .color(MUTED_COLOR)
                .into(),
        );
    } else if app.gpu_manual && max > 0 && min < max {
        let value = app.gpu_clock_mhz.clamp(min, max);
        lines.push(
            row![
                text(format!("{value} MHz")).size(18).color(TEXT_COLOR),
                space().width(Length::Fill),
                text(format!("{min}–{max} MHz")).size(13).color(MUTED_COLOR),
            ]
            .spacing(8)
            .align_y(Alignment::Center)
            .into(),
        );
        let value_focused = current_row == StateRow::GpuClockValue;
        let slider_row = row![
            action_button_sized(
                "−100",
                Message::Ui(UiAction::NudgeGpuClock(-100)),
                ButtonKind::Secondary,
                enabled,
                Length::Fixed(60.0),
                14.0,
                [8.0, 4.0],
            ),
            slider(min..=max, value, |value| Message::Ui(
                UiAction::SetGpuClock(value)
            ))
            .step(50u32)
            .width(Length::Fill),
            action_button_sized(
                "+100",
                Message::Ui(UiAction::NudgeGpuClock(100)),
                ButtonKind::Secondary,
                enabled,
                Length::Fixed(60.0),
                14.0,
                [8.0, 4.0],
            ),
        ]
        .spacing(8)
        .align_y(Alignment::Center);
        let slider_focus = container(slider_row)
            .width(Length::Fill)
            .padding(4)
            .style(move |_theme| container::Style {
                border: Border {
                    color: if value_focused {
                        ACCENT
                    } else {
                        Color::TRANSPARENT
                    },
                    width: if value_focused { 2.0 } else { 0.0 },
                    radius: 10.0.into(),
                },
                ..container::Style::default()
            });
        lines.push(slider_focus.into());
    }
    card(column(lines).spacing(8), highlighted)
}

fn fan_mode_label(lang: Lang, mode: FanMode) -> &'static str {
    let s = lang.strings();
    match mode {
        FanMode::Auto => s.fan_mode_auto,
        FanMode::Quiet => s.fan_mode_quiet,
        FanMode::Cool => s.fan_mode_cool,
        FanMode::Custom => s.fan_mode_custom,
    }
}

fn fan_mode_section(app: &App) -> El<'_> {
    let s = app.lang.strings();
    let highlighted = app.current_row() == StateRow::FanMode;
    let enabled = app.daemon_online && app.fan_available;
    let trailing = if app.fan_available {
        fan_mode_label(app.lang, app.fan_mode).to_owned()
    } else {
        s.unsupported.to_owned()
    };
    let selected_mode = app.selected_fan_mode();
    let mut lines: Vec<El<'_>> = vec![section_title(s.fan_curve, trailing)];
    if !app.fan_available {
        lines.push(
            text(s.fan_unsupported)
                .size(14)
                .color(MUTED_COLOR)
                .into(),
        );
    } else {
        let buttons: Vec<El<'_>> = FanMode::ALL
            .into_iter()
            .map(|mode| {
                let kind = if selected_mode == mode {
                    ButtonKind::Selected
                } else {
                    ButtonKind::Secondary
                };
                action_button_sized(
                    fan_mode_label(app.lang, mode),
                    Message::Ui(UiAction::SetFanMode(mode)),
                    kind,
                    enabled,
                    Length::Fill,
                    14.0,
                    [8.0, 4.0],
                )
                .into()
            })
            .collect();
        lines.push(row(buttons).spacing(6).width(Length::Fill).into());
    }
    card(column(lines).spacing(8), highlighted)
}

fn fan_chip<'a>(index: usize, point: (u8, u8), selected: bool, enabled: bool) -> El<'a> {
    let content = column![
        text(format!("{}°C", point.0)).size(11).color(MUTED_COLOR),
        text(format!("{}%", point.1)).size(14).color(TEXT_COLOR),
    ]
    .align_x(Alignment::Center)
    .spacing(2);
    let kind = if selected {
        ButtonKind::Selected
    } else {
        ButtonKind::Secondary
    };
    let mut widget = button(content)
        .width(Length::Fill)
        .height(56)
        .padding([4, 2])
        .style(button_style(kind, enabled));
    if enabled {
        widget = widget.on_press(Message::Ui(UiAction::SelectFanPoint(index)));
    }
    widget.into()
}

fn fan_curve_section(app: &App) -> El<'_> {
    let s = app.lang.strings();
    let highlighted = app.current_row() == StateRow::FanCurve;
    let selected = app.fan_selected_point.min(7);
    let editable = app.daemon_online && app.fan_available;
    let chips: Vec<El<'_>> = (0..8)
        .map(|index| fan_chip(index, app.fan_custom[index], index == selected, editable))
        .collect();
    let (temp, pct) = app.fan_custom[selected];
    let hint = if app.fan_editing {
        text(s.fan_edit_active).size(13).color(ACCENT)
    } else {
        text(s.fan_edit_hint).size(13).color(MUTED_COLOR)
    };
    let head = row![
        text(app.lang.fan_point_status(selected + 1, temp, pct))
            .size(14)
            .color(TEXT_COLOR),
        space().width(Length::Fill),
        hint,
    ]
    .align_y(Alignment::Center);
    let bar = slider(FAN_MIN_PCT..=100u8, pct, move |value| {
        Message::Ui(UiAction::SetFanPoint(selected, value))
    })
    .step(5u8)
    .width(Length::Fill);
    let content = column![
        section_title(s.fan_custom_title, s.fan_custom_hint.to_owned()),
        row(chips).spacing(4).width(Length::Fill),
        head,
        bar,
    ]
    .spacing(8);
    card(content, highlighted)
}

fn ac_preset_label(lang: Lang, name: &str) -> String {
    if name.is_empty() {
        lang.strings().ac_unchanged.to_owned()
    } else {
        name.to_owned()
    }
}

fn ac_policy_section(app: &App) -> El<'_> {
    let s = app.lang.strings();
    let enabled = app.daemon_online;
    let policy_highlighted = app.current_row() == StateRow::AcPolicy;
    let source = match app.ac_on {
        1 => s.ac_source_ac,
        0 => s.ac_source_battery,
        _ => s.ac_source_unknown,
    };
    let switch = toggler(app.ac_enabled)
        .size(30)
        .on_toggle_maybe(
            enabled.then_some(|value: bool| Message::Ui(UiAction::SetAcEnabled(value))),
        )
        .style(toggler_style);
    let policy_card = card(
        row![
            column![
                text(s.ac_policy_title).size(16).color(MUTED_COLOR),
                text(source).size(14).color(TEXT_COLOR),
            ]
            .spacing(4),
            space().width(Length::Fill),
            switch,
        ]
        .align_y(Alignment::Center),
        policy_highlighted,
    );
    let ac_label = truncate_label(
        &app.lang
            .when_on_ac(&ac_preset_label(app.lang, &app.ac_preset)),
        32,
    );
    let battery_label = truncate_label(
        &app.lang
            .when_on_battery(&ac_preset_label(app.lang, &app.battery_preset)),
        32,
    );
    let ac_card = card(
        action_button_sized(
            ac_label,
            Message::Ui(UiAction::CycleAcPreset(true, 1)),
            ButtonKind::Secondary,
            enabled,
            Length::Fill,
            14.0,
            [8.0, 8.0],
        ),
        app.current_row() == StateRow::AcPreset,
    );
    let battery_card = card(
        action_button_sized(
            battery_label,
            Message::Ui(UiAction::CycleAcPreset(false, 1)),
            ButtonKind::Secondary,
            enabled,
            Length::Fill,
            14.0,
            [8.0, 8.0],
        ),
        app.current_row() == StateRow::BatteryPreset,
    );
    column![policy_card, ac_card, battery_card]
        .spacing(8)
        .into()
}

fn rgb_color_label(lang: Lang, color: u32) -> &'static str {
    let s = lang.strings();
    match color & 0x00FF_FFFF {
        0xFF_FF_FF => s.rgb_color_white,
        0xFF_00_00 => s.rgb_color_red,
        0x00_FF_00 => s.rgb_color_green,
        0x00_00_FF => s.rgb_color_blue,
        0x80_00_FF => s.rgb_color_purple,
        0xFF_80_00 => s.rgb_color_yellow,
        _ => s.rgb_color_other,
    }
}

fn rgb_section(app: &App) -> El<'_> {
    let s = app.lang.strings();
    let highlighted = app.current_row() == StateRow::Rgb;
    let content: El<'_> = if !app.rgb_available {
        column![
            text(s.rgb_title).size(16).color(MUTED_COLOR),
            text(if app.daemon_online {
                s.rgb_missing
            } else {
                s.wait_daemon
            })
            .size(14)
            .color(MUTED_COLOR),
        ]
        .spacing(6)
        .into()
    } else {
        let enabled = app.daemon_online;
        let status = if app.rgb_enabled { s.on } else { s.off };
        let switch = toggler(app.rgb_enabled)
            .size(30)
            .on_toggle_maybe(
                enabled.then_some(|value: bool| Message::Ui(UiAction::SetRgbEnabled(value))),
            )
            .style(toggler_style);
        row![
            column![
                text(s.rgb_title).size(16).color(MUTED_COLOR),
                text(status)
                    .size(14)
                    .color(if app.rgb_enabled { OK } else { TEXT_COLOR }),
            ]
            .spacing(4),
            space().width(Length::Fill),
            switch,
        ]
        .align_y(Alignment::Center)
        .into()
    };
    card(content, highlighted)
}

fn rgb_effect_section(app: &App) -> El<'_> {
    let s = app.lang.strings();
    let highlighted = app.current_row() == StateRow::RgbEffect;
    let enabled = app.daemon_online && app.rgb_available;
    let mut rows: Vec<El<'_>> = Vec::new();
    for (index, pair) in s.rgb_effects.chunks(2).enumerate() {
        let buttons: Vec<El<'_>> = pair
            .iter()
            .enumerate()
            .map(|(offset, label)| {
                let effect = (index * 2 + offset) as u8;
                action_button_sized(
                    *label,
                    Message::Ui(UiAction::SetRgbEffect(effect)),
                    if app.rgb_effect == effect {
                        ButtonKind::Selected
                    } else {
                        ButtonKind::Secondary
                    },
                    enabled,
                    Length::Fill,
                    14.0,
                    [8.0, 4.0],
                )
                .into()
            })
            .collect();
        rows.push(row(buttons).spacing(8).width(Length::Fill).into());
    }
    let mut content = column![
        text(s.rgb_effect_title).size(16).color(MUTED_COLOR),
        column(rows).spacing(8),
    ]
    .spacing(8);
    if app.rgb_effect == 3 {
        content = content.push(text(s.rgb_battery_hint).size(13).color(MUTED_COLOR));
    }
    card(El::from(content), highlighted)
}

fn rgb_color_section(app: &App) -> El<'_> {
    let s = app.lang.strings();
    let highlighted = app.current_row() == StateRow::RgbColor;
    let enabled = app.daemon_online && app.rgb_available;
    let mut rows: Vec<El<'_>> = Vec::new();
    for chunk in RGB_PRESET_COLORS.chunks(3) {
        let buttons: Vec<El<'_>> = chunk
            .iter()
            .map(|color| {
                let selected = app.rgb_color == *color;
                action_button_sized(
                    rgb_color_label(app.lang, *color),
                    Message::Ui(UiAction::SetRgbColor(*color)),
                    if selected {
                        ButtonKind::Selected
                    } else {
                        ButtonKind::Secondary
                    },
                    enabled,
                    Length::Fill,
                    14.0,
                    [8.0, 4.0],
                )
                .into()
            })
            .collect();
        rows.push(row(buttons).spacing(8).width(Length::Fill).into());
    }
    let content = column![
        section_title(
            s.rgb_color_title,
            rgb_color_label(app.lang, app.rgb_color).to_owned(),
        ),
        column(rows).spacing(8),
    ]
    .spacing(8);
    card(content, highlighted)
}

fn rgb_brightness_section(app: &App) -> El<'_> {
    let s = app.lang.strings();
    let highlighted = app.current_row() == StateRow::RgbBrightness;
    let percent = app.rgb_brightness.clamp(1, 100);
    let head = row![
        text(s.rgb_brightness).size(16).color(MUTED_COLOR),
        space().width(Length::Fill),
        text(format!("{percent}%")).size(20).color(TEXT_COLOR),
    ]
    .align_y(Alignment::Center);
    let bar = slider(1..=100u8, percent, |value| {
        Message::Ui(UiAction::SetRgbBrightness(value))
    })
    .step(1u8)
    .width(Length::Fill);
    card(column![head, bar].spacing(8), highlighted)
}

fn firmware_section<'a>(
    lang: Lang,
    title: &'a str,
    supported: bool,
    value: bool,
    daemon_online: bool,
    highlighted: bool,
    action: impl Fn(bool) -> UiAction + 'a,
) -> El<'a> {
    let s = lang.strings();
    let enabled = daemon_online && supported;
    let status = if !supported {
        s.unsupported
    } else if value {
        s.on
    } else {
        s.off
    };
    let status_color = if !supported {
        MUTED_COLOR
    } else if value {
        OK
    } else {
        TEXT_COLOR
    };
    let switch = toggler(value)
        .size(30)
        .on_toggle_maybe(enabled.then_some(move |next: bool| Message::Ui(action(next))))
        .style(toggler_style);
    let content = row![
        column![
            text(title).size(16).color(MUTED_COLOR),
            text(status).size(14).color(status_color),
        ]
        .spacing(4),
        space().width(Length::Fill),
        switch,
    ]
    .align_y(Alignment::Center);
    card(content, highlighted)
}

fn boot_sound_section(app: &App) -> El<'_> {
    firmware_section(
        app.lang,
        app.lang.strings().boot_sound,
        app.boot_sound_supported,
        app.boot_sound,
        app.daemon_online,
        app.current_row() == StateRow::BootSound,
        UiAction::SetBootSound,
    )
}

fn mcu_powersave_section(app: &App) -> El<'_> {
    firmware_section(
        app.lang,
        app.lang.strings().mcu_powersave,
        app.mcu_powersave_supported,
        app.mcu_powersave,
        app.daemon_online,
        app.current_row() == StateRow::McuPowersave,
        UiAction::SetMcuPowersave,
    )
}

fn charge_section(app: &App) -> El<'_> {
    let s = app.lang.strings();
    let highlighted = app.current_row() == StateRow::Charge;
    let supported = app.charge_limit != 0;
    let enabled = app.daemon_online && supported;

    let body: El<'_> = if !supported && app.daemon_online {
        text(s.charge_unsupported)
            .size(14)
            .color(MUTED_COLOR)
            .into()
    } else {
        let buttons: Vec<El<'_>> = crate::state::CHARGE_OPTIONS
            .into_iter()
            .map(|percent| {
                let kind = if app.charge_limit == percent {
                    ButtonKind::Selected
                } else {
                    ButtonKind::Secondary
                };
                action_button(
                    format!("{percent}%"),
                    Message::Ui(UiAction::SetCharge(percent)),
                    kind,
                    enabled,
                    Length::Fill,
                )
                .into()
            })
            .collect();
        row(buttons).spacing(8).width(Length::Fill).into()
    };

    let content = column![
        section_title(
            s.charge_limit,
            if supported {
                format!("{}%", app.charge_limit)
            } else {
                "—".to_owned()
            }
        ),
        body,
    ]
    .spacing(8);
    card(content, highlighted)
}

fn actions_section(app: &App) -> El<'_> {
    let s = app.lang.strings();
    let save_row = app.current_row() == StateRow::SavePreset;
    let actions_focused = app.current_row() == StateRow::PresetActions;
    let add_row = actions_focused && app.preset_action_selected == 0;
    let delete_row = actions_focused && app.preset_action_selected == 1;

    let selected_name = app
        .presets
        .get(app.selected_preset)
        .map(|preset| preset.name.clone())
        .unwrap_or_else(|| "—".to_owned());
    let save_enabled = app.daemon_online && !app.presets.is_empty();
    let save = card(
        column![
            text(app.lang.selected_preset(&selected_name))
                .size(13)
                .color(MUTED_COLOR),
            action_button(
                s.save_to_preset,
                Message::Ui(UiAction::SavePreset),
                ButtonKind::Primary,
                save_enabled,
                Length::Fill,
            ),
        ]
        .spacing(6),
        save_row,
    );

    let add_enabled = app.daemon_online && app.presets.len() < MAX_PRESETS;
    let add = card(
        action_button(
            s.add_preset,
            Message::Ui(UiAction::AddPreset),
            ButtonKind::Secondary,
            add_enabled,
            Length::Fill,
        ),
        add_row,
    );
    let delete_enabled = app.daemon_online && app.presets.len() > 1;
    let delete = card(
        action_button_sized(
            if app.confirm_delete.is_some() {
                s.delete_preset_confirm
            } else {
                s.delete_preset
            },
            Message::Ui(UiAction::DeletePreset),
            ButtonKind::Danger,
            delete_enabled,
            Length::Fill,
            14.0,
            [8.0, 12.0],
        ),
        delete_row,
    );
    column![save, row![add, delete].spacing(8)]
        .spacing(8)
        .into()
}

fn metric_card<'a>(label: &'a str, value: String) -> El<'a> {
    container(
        column![
            text(label).size(13).color(MUTED_COLOR),
            text(value).size(20).color(TEXT_COLOR),
        ]
        .spacing(4),
    )
    .width(Length::Fill)
    .padding(10)
    .style(|_theme| container::Style {
        background: Some(CARD.into()),
        border: Border {
            color: BORDER_COLOR,
            width: 1.0,
            radius: 10.0.into(),
        },
        ..container::Style::default()
    })
    .into()
}

fn fmt_watts(value: Option<f32>) -> String {
    value.map_or_else(|| "—".to_owned(), |watts| format!("{watts:.1} W"))
}

fn fmt_temp(value: Option<f32>) -> String {
    value.map_or_else(|| "—".to_owned(), |temp| format!("{temp:.0} °C"))
}

fn battery_status_label(lang: Lang, status: BatteryStatus) -> &'static str {
    let s = lang.strings();
    match status {
        BatteryStatus::Charging => s.battery_charging,
        BatteryStatus::Discharging => s.battery_discharging,
        BatteryStatus::Full => s.battery_full,
        BatteryStatus::NotCharging => s.battery_not_charging,
    }
}

fn fmt_battery(app: &App) -> String {
    let Some(percent) = app.telemetry.battery_percent else {
        return "—".to_owned();
    };
    let mut parts = vec![format!("{percent}%")];
    if let Some(status) = app.battery_status() {
        parts.push(battery_status_label(app.lang, status).to_owned());
    } else if app.telemetry.on_ac == Some(true) {
        parts.push("AC".to_owned());
    }
    if let Some(secs) = app.battery_time_secs() {
        parts.push(app.lang.format_battery_time(secs));
    }
    parts.join(" • ")
}

fn fmt_fan(app: &App) -> String {
    if app.telemetry.fan_rpm.is_empty() {
        return "—".to_owned();
    }
    let rpms = app
        .telemetry
        .fan_rpm
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join("/");
    format!("{rpms} rpm")
}

fn screen_section(app: &App) -> El<'_> {
    let s = app.lang.strings();
    let highlighted = app.current_row() == StateRow::Screen;
    let buttons: Vec<El<'_>> = app
        .screen_options()
        .into_iter()
        .map(|option| {
            let label = match &option {
                ScreenPref::Handheld => s.screen_handheld.to_owned(),
                ScreenPref::Active => s.screen_active.to_owned(),
                ScreenPref::Named(name) => truncate_label(name, 16),
            };
            let kind = if app.screen == option {
                ButtonKind::Selected
            } else {
                ButtonKind::Secondary
            };
            action_button_sized(
                label,
                Message::Ui(UiAction::SetScreen(option)),
                kind,
                true,
                Length::Fill,
                14.0,
                [8.0, 4.0],
            )
            .into()
        })
        .collect();
    let content = column![
        section_title(s.screen_title, s.screen_hint.to_owned()),
        row(buttons).spacing(8).width(Length::Fill),
    ]
    .spacing(8);
    card(content, highlighted)
}

fn power_label(lang: Lang, action: PowerAction) -> &'static str {
    let s = lang.strings();
    match action {
        PowerAction::Suspend => s.power_suspend,
        PowerAction::Reboot => s.power_reboot,
        PowerAction::PowerOff => s.power_off,
    }
}

fn power_section(app: &App) -> El<'_> {
    let s = app.lang.strings();
    let highlighted = app.current_row() == StateRow::Power;
    let enabled = app.daemon_online && app.power_allowed && !app.power_busy;
    let buttons: Vec<El<'_>> = PowerAction::ALL
        .into_iter()
        .map(|action| {
            let kind = if app.power_choice == action {
                ButtonKind::Selected
            } else {
                ButtonKind::Secondary
            };
            action_button_sized(
                power_label(app.lang, action),
                Message::Ui(UiAction::PowerPress(action)),
                kind,
                enabled,
                Length::Fill,
                14.0,
                [8.0, 4.0],
            )
            .into()
        })
        .collect();
    let now = Instant::now();
    let mut body: Vec<El<'_>> = vec![
        section_title(s.power_title, power_label(app.lang, app.power_choice).to_owned()),
        row(buttons).spacing(8).width(Length::Fill).into(),
    ];
    if let Some(error) = &app.power_error {
        body.push(status_banner(
            app.lang.power_error(error),
            Color::from_rgb8(66, 28, 28),
        ));
    }
    if let Some(action) = app.power_confirmation(now) {
        body.push(
            text(app.lang.power_confirm(power_label(app.lang, action)))
                .size(14)
                .color(TEXT_COLOR)
                .into(),
        );
        for line in app.power_inhibitor_lines(now) {
            body.push(text(format!("• {line}")).size(13).color(MUTED_COLOR).into());
        }
    }
    if app.power_updating(now) {
        let warning = match app.power_choice {
            PowerAction::Suspend => s.power_updating_suspend,
            PowerAction::Reboot => s.power_updating_reboot,
            PowerAction::PowerOff => s.power_updating_off,
        };
        body.push(status_banner(
            warning.to_owned(),
            Color::from_rgb8(66, 28, 28),
        ));
    }
    card(column(body).spacing(8), highlighted)
}

fn telemetry_section(app: &App) -> El<'_> {
    let s = app.lang.strings();
    let trailing = if app.telemetry_seen {
        s.telemetry_interval.to_owned()
    } else {
        s.telemetry_reading.to_owned()
    };
    let content = column![
        section_title(s.telemetry_title, trailing),
        row![
            metric_card(s.metric_power, fmt_watts(app.telemetry.apu_watts)),
            metric_card(s.metric_temp, fmt_temp(app.telemetry.temp_c)),
        ]
        .spacing(8),
        row![
            metric_card(s.metric_battery, fmt_battery(app)),
            metric_card(s.metric_fan, fmt_fan(app)),
        ]
        .spacing(8),
    ]
    .spacing(8);
    card(content, false)
}

fn status_banner<'a>(message: String, background: Color) -> El<'a> {
    container(text(message).size(14).color(TEXT_COLOR))
        .width(Length::Fill)
        .padding(10)
        .style(move |_theme| container::Style {
            background: Some(background.into()),
            border: Border {
                color: BORDER_COLOR,
                width: 1.0,
                radius: 10.0.into(),
            },
            ..container::Style::default()
        })
        .into()
}

fn summary_line(app: &App) -> String {
    let battery = app
        .telemetry
        .battery_percent
        .map_or_else(|| "—".to_owned(), |percent| format!("{percent}%"));
    let watts = fmt_watts(app.telemetry.apu_watts);
    let temp = fmt_temp(app.telemetry.temp_c);
    let fan = if app.telemetry.fan_rpm.is_empty() {
        "—".to_owned()
    } else {
        let rpms = app
            .telemetry
            .fan_rpm
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join("/");
        format!("{rpms} RPM")
    };
    let mut parts = vec![battery];
    if let Some(secs) = app.battery_time_secs() {
        parts.push(app.lang.format_battery_time(secs));
    }
    parts.extend([watts, temp, fan]);
    parts.join(" • ")
}

fn summary_bar(app: &App) -> El<'_> {
    container(
        text(summary_line(app))
            .size(14)
            .color(TEXT_COLOR)
            .wrapping(iced::widget::text::Wrapping::None),
    )
    .width(Length::Fill)
    .padding([7, 12])
    .style(|_theme| container::Style {
        background: Some(CARD.into()),
        border: Border {
            color: BORDER_COLOR,
            width: 1.0,
            radius: 10.0.into(),
        },
        ..container::Style::default()
    })
    .into()
}

fn tab_bar(app: &App) -> El<'_> {
    let buttons: Vec<El<'_>> = Tab::ALL
        .into_iter()
        .map(|tab| {
            let kind = if app.tab == tab {
                ButtonKind::Selected
            } else {
                ButtonKind::Secondary
            };
            action_button_sized(
                tab.label(app.lang),
                Message::Ui(UiAction::SelectTab(tab)),
                kind,
                true,
                Length::Fill,
                14.0,
                [8.0, 4.0],
            )
            .into()
        })
        .collect();
    row(buttons).spacing(8).width(Length::Fill).into()
}

fn footer(app: &App) -> El<'_> {
    let s = app.lang.strings();
    let gamepad = match &app.gamepad_status {
        GamepadStatus::Pending => s.gamepad_pending.to_owned(),
        GamepadStatus::Ready => s.gamepad_ready.to_owned(),
        GamepadStatus::Unavailable(reason) => app.lang.gamepad_unavailable(reason),
    };
    column![
        text(gamepad).size(13).color(MUTED_COLOR),
        text(s.footer_controls).size(13).color(MUTED_COLOR),
    ]
    .spacing(4)
    .into()
}

pub fn view(ui: &Ui) -> El<'_> {
    let app = &ui.app;
    let s = app.lang.strings();
    let mut items: Vec<El<'_>> = Vec::new();

    if let Some(error) = &app.daemon_error {
        items.push(status_banner(
            app.lang.daemon_offline_error(error),
            Color::from_rgb8(66, 28, 28),
        ));
    } else if !app.daemon_online {
        items.push(status_banner(s.daemon_connecting.to_owned(), WARN_BG));
    }
    if let Some(notice) = &app.notice {
        items.push(status_banner(notice.clone(), WARN_BG));
    }
    match app.tab {
        Tab::Quick => {
            items.push(brightness_section(app));
            items.push(volume_section(app));
            items.push(audio_output_section(app));
            items.push(mic_section(app));
            items.push(refresh_rate_section(app));
            items.push(vrr_section(app));
            items.push(rotation_section(app));
            if app.display.rotation_pending {
                items.push(rotation_confirm_section(app));
            }
            items.push(wifi_section(app));
            items.push(bluetooth_section(app));
            items.push(input_mode_section(app));
            items.push(mangohud_section(app));
            items.push(tools_section(app));
        }
        Tab::Performance => {
            items.push(preset_section(app));
            items.push(tdp_section(app));
            items.push(profile_section(app));
            items.push(cpu_boost_section(app));
            items.push(gpu_clock_section(app));
            items.push(fan_mode_section(app));
            if app.fan_mode == FanMode::Custom && app.fan_available {
                items.push(fan_curve_section(app));
            }
            items.push(actions_section(app));
        }
        Tab::System => {
            items.push(charge_section(app));
            items.push(ac_policy_section(app));
            items.push(screen_section(app));
            items.push(rgb_section(app));
            if app.rgb_available {
                items.push(rgb_effect_section(app));
                if app.rgb_effect_uses_color() {
                    items.push(rgb_color_section(app));
                }
                items.push(rgb_brightness_section(app));
            }
            items.push(boot_sound_section(app));
            items.push(mcu_powersave_section(app));
            items.push(power_section(app));
            items.push(telemetry_section(app));
        }
    }
    items.push(footer(app));

    let mut top_items: Vec<El<'_>> = vec![header(app), summary_bar(app)];
    if let Some((percent, severe)) = app.weak_battery() {
        let title = if severe {
            s.battery_critical
        } else {
            s.battery_low
        };
        let time = app
            .battery_time_secs()
            .map(|secs| app.lang.weak_battery_time(secs))
            .unwrap_or_default();
        let background = if severe {
            Color::from_rgb8(66, 28, 28)
        } else {
            WARN_BG
        };
        top_items.push(status_banner(
            format!("{title}: {percent}%{time}"),
            background,
        ));
    }
    top_items.push(tab_bar(app));
    let top = column(top_items)
        .spacing(10)
        .padding([16, 16])
        .width(Length::Fill);
    let content = column(items)
        .spacing(12)
        .padding([0, 16])
        .width(Length::Fill);
    let scrolling = scrollable(content)
        .id(SCROLL_ID)
        .width(Length::Fill)
        .height(Length::Fill);
    let layout = column![top, scrolling]
        .width(Length::Fill)
        .height(Length::Fill);
    container(layout)
        .width(Length::Fill)
        .height(Length::Fill)
        .style(|_theme| container::Style {
            background: Some(BG.into()),
            text_color: Some(TEXT_COLOR),
            ..container::Style::default()
        })
        .into()
}

fn window_title(_ui: &Ui) -> String {
    "DeckPanel".to_owned()
}

fn app_theme(_ui: &Ui) -> Theme {
    Theme::Dark
}

/// Floating-window entry point.
pub fn run_floating() -> Result<(), String> {
    iced::application(Ui::new, update, view)
        .title(window_title)
        .theme(app_theme)
        .subscription(subscription)
        .window(iced::window::Settings {
            size: iced::Size::new(crate::state::PANEL_WIDTH, 860.0),
            resizable: false,
            decorations: true,
            exit_on_close_request: false,
            ..iced::window::Settings::default()
        })
        .run()
        .map_err(|error| error.to_string())
}

/// Layer-shell entry point for Wayland compositors other than GNOME.
pub fn run_layer_shell(target: Option<String>) -> Result<(), String> {
    use iced_layershell::{
        reexport::{Anchor, KeyboardInteractivity, Layer},
        settings::{LayerShellSettings, Settings, StartMode},
    };

    iced_layershell::application(Ui::new, "deckpanel-ui", update, view)
        .style(layer_style)
        .subscription(subscription)
        .settings(Settings {
            layer_settings: LayerShellSettings {
                anchor: Anchor::Right | Anchor::Top | Anchor::Bottom,
                layer: Layer::Overlay,
                exclusive_zone: 0,
                size: Some((crate::state::PANEL_WIDTH as u32, 0)),
                margin: (0, 0, 0, 0),
                keyboard_interactivity: KeyboardInteractivity::Exclusive,
                start_mode: target.map_or(StartMode::Active, StartMode::TargetScreen),
                events_transparent: false,
            },
            ..Settings::default()
        })
        .run()
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn daemon_notice_shows_message_without_marking_daemon_offline() {
        let mut ui = Ui::new();
        ui.app.apply_daemon_state(deckpanel_ipc::State {
            limits: vec![],
            profile: "balanced".into(),
            charge_limit: 0,
            presets: vec![],
            active_preset: String::new(),
        });
        let _ = update(
            &mut ui,
            Message::DaemonNotice("fan curve not supported".into()),
        );
        assert!(ui.app.daemon_online);
        assert_eq!(ui.app.notice.as_deref(), Some("fan curve not supported"));
    }

    #[test]
    fn power_error_keeps_the_panel_open() {
        let mut ui = Ui::new();
        let _ = update(&mut ui, Message::PowerError("update in progress".into()));
        assert!(!ui.app.closing);
        assert_eq!(ui.app.power_error.as_deref(), Some("update in progress"));
    }

    #[test]
    fn power_done_closes_the_panel_and_clears_busy() {
        let mut ui = Ui::new();
        ui.app.power_busy = true;
        let _ = update(&mut ui, Message::PowerDone);
        assert!(ui.app.closing);
        assert!(!ui.app.power_busy);
    }

    #[test]
    fn system_sleep_closes_the_panel_immediately() {
        let mut ui = Ui::new();
        let _ = update(&mut ui, Message::SystemSleep);
        assert!(ui.app.closing);
    }

    #[test]
    fn summary_and_battery_card_show_valid_time_only() {
        let mut app = App::new();
        app.apply_telemetry(deckpanel_core::Telemetry {
            apu_watts: Some(9.3),
            temp_c: Some(54.0),
            battery_percent: Some(79),
            battery_watts: Some(8.0),
            battery_status: Some(BatteryStatus::Discharging),
            battery_time_secs: Some(8100),
            fan_rpm: vec![3200],
            ..deckpanel_core::Telemetry::default()
        });
        assert_eq!(
            summary_line(&app),
            "79% • ~2h15m • 9.3 W • 54 °C • 3200 RPM"
        );
        assert_eq!(fmt_battery(&app), "79% • Discharging • ~2h15m");

        // Vietnamese keeps the localized wording and duration units.
        app.lang = Lang::Vi;
        assert_eq!(
            summary_line(&app),
            "79% • ~2g15p • 9.3 W • 54 °C • 3200 RPM"
        );
        assert_eq!(fmt_battery(&app), "79% • Đang xả • ~2g15p");
        app.lang = Lang::En;

        // UPower's bogus estimate must not appear anywhere.
        app.apply_upower_battery(Some(deckpanel_core::BatteryReading {
            status: Some(BatteryStatus::Discharging),
            time_secs: Some(5_332_560),
            watts: Some(0.015),
        }));
        assert_eq!(summary_line(&app), "79% • 9.3 W • 54 °C • 3200 RPM");
        assert_eq!(fmt_battery(&app), "79% • Discharging");
    }

    #[test]
    fn localized_labels_switch_between_en_and_vi() {
        assert_eq!(Tab::Performance.label(Lang::En), "Performance");
        assert_eq!(Tab::Performance.label(Lang::Vi), "Hiệu năng");
        assert_eq!(power_label(Lang::En, PowerAction::PowerOff), "Power off");
        assert_eq!(power_label(Lang::Vi, PowerAction::PowerOff), "Tắt máy");
        assert_eq!(fan_mode_label(Lang::En, FanMode::Custom), "Custom");
        assert_eq!(fan_mode_label(Lang::Vi, FanMode::Custom), "Tuỳ chỉnh");
        assert_eq!(rgb_color_label(Lang::En, 0xFF_80_00), "Yellow");
        assert_eq!(rgb_color_label(Lang::Vi, 0xFF_80_00), "Vàng");
    }

    #[test]
    fn tools_action_closes_panel_and_records_post_close_action() {
        let mut ui = Ui::new();
        let _ = update(&mut ui, Message::Ui(UiAction::OpenVirtualKeyboard));
        assert!(ui.app.closing);
        assert_eq!(
            runtime::take_post_close_action(),
            Some(runtime::PostCloseAction::VirtualKeyboard)
        );
        assert_eq!(runtime::take_post_close_action(), None);

        let mut ui = Ui::new();
        let _ = update(&mut ui, Message::Ui(UiAction::TakeScreenshot));
        assert!(ui.app.closing);
        assert_eq!(
            runtime::take_post_close_action(),
            Some(runtime::PostCloseAction::Screenshot)
        );
    }

    #[test]
    fn preset_button_label_fits_two_columns() {
        assert_eq!(
            preset_button_label("Hiệu năng tối đa", 25, true),
            "Hiệu năng t… • 25 W"
        );
        assert_eq!(preset_button_label("25W", 25, false), "25W  25 W");
        assert!(preset_button_label("abcdefghijklmnop", 30, true)
            .starts_with("abcdefghijk… • 30 W"));
    }

    #[test]
    fn summary_line_shows_the_telemetry_on_one_line() {
        let mut ui = Ui::new();
        ui.app.apply_telemetry(deckpanel_core::Telemetry {
            apu_watts: Some(9.3),
            temp_c: Some(54.0),
            battery_percent: Some(79),
            fan_rpm: vec![3200],
            ..deckpanel_core::Telemetry::default()
        });
        assert_eq!(summary_line(&ui.app), "79% • 9.3 W • 54 °C • 3200 RPM");
        let empty = App::new();
        assert_eq!(summary_line(&empty), "— • — • — • —");
    }
}
