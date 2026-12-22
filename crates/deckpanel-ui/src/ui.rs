//! iced view and message adapter for Direction A ("Floating Glass Blade").
//! Pure state transitions live in `state.rs`; design tokens live in `theme.rs`.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use deckpanel_core::{
    BatteryStatus, CHARGE_LIMIT_RANGE, FAN_MIN_PCT, FanMode, Profile, RGB_BATTERY_BLUE,
    RGB_BATTERY_GREEN, RGB_BATTERY_YELLOW, RGB_PRESET_COLORS, is_builtin_preset,
};
use deckpanel_ipc::{InputMode, PowerAction};
use iced::{
    Alignment, Color, Element, Font, Length, Padding, Task, Theme, font,
    widget::{
        button, column, container,
        operation::{scroll_to, snap_to},
        row, scrollable, slider, space, stack, text,
    },
};

use crate::{
    anim::{SmoothScroll, Spring, TouchRect, lerp_color},
    backdrop::BackdropImage,
    glass::{self, Area, GlassScene, GlassShape, Material, Reveal},
    i18n::Lang,
    icons::{self, Icon},
    io::{self, IoHandle},
    layer_host::{self, BladeRegions},
    message::{Message, RenderCaps},
    quick::{RadioState, Rotation, VrrPolicy},
    runtime,
    screen::ScreenPref,
    state::{
        App, CHARGE_STEP, GamepadStatus, IoCommand, MAX_PRESETS, NavAction, Row as StateRow, Tab,
        UiAction,
    },
    surface::{self, Fade, Glass, Group, Mark, Slide},
    theme::{self, BannerKind, ButtonKind},
};

const FONT_MEDIUM: Font = Font {
    weight: font::Weight::Medium,
    ..Font::DEFAULT
};
const FONT_SEMIBOLD: Font = Font {
    weight: font::Weight::Semibold,
    ..Font::DEFAULT
};
const FONT_BOLD: Font = Font {
    weight: font::Weight::Bold,
    ..Font::DEFAULT
};
const FONT_EXTRABOLD: Font = Font {
    weight: font::Weight::ExtraBold,
    ..Font::DEFAULT
};

const SWITCH_COUNT: usize = 8;

fn switch_index(icon: Icon) -> Option<usize> {
    match icon {
        Icon::Mic => Some(0),
        Icon::Wifi => Some(1),
        Icon::Bluetooth => Some(2),
        Icon::Cpu => Some(3),
        Icon::Bolt => Some(4),
        Icon::Rgb => Some(5),
        Icon::Volume => Some(6),
        Icon::Battery => Some(7),
        _ => None,
    }
}

fn tab_index(tab: Tab) -> f32 {
    Tab::ALL.iter().position(|t| *t == tab).unwrap_or(0) as f32
}

#[derive(Clone, Copy)]
struct ViewFx {
    is_gpu: bool,
    blur_active: bool,
    focus_t: f32,
    switches: [f32; SWITCH_COUNT],
}

impl Default for ViewFx {
    fn default() -> Self {
        Self {
            is_gpu: false,
            blur_active: false,
            focus_t: 1.0,
            switches: [0.0; SWITCH_COUNT],
        }
    }
}

std::thread_local! {
    static VIEW_FX: std::cell::Cell<ViewFx> = std::cell::Cell::new(ViewFx::default());
}

/// What the glass widgets of the view being built need to know.
#[derive(Clone, Copy, Default)]
struct GlassView {
    /// Bumps on every message so groups look for a moved mark.
    revision: u64,
    /// Last gamepad or keyboard activation.
    activated: Option<Instant>,
    /// Identity of the next highlight group.
    scope: u64,
}

std::thread_local! {
    static GLASS_VIEW: std::cell::Cell<GlassView> = std::cell::Cell::new(GlassView::default());
}

fn glass_view() -> GlassView {
    GLASS_VIEW.with(std::cell::Cell::get)
}

fn next_scope() -> u64 {
    let mut view = glass_view();
    view.scope += 1;
    GLASS_VIEW.with(|cell| cell.set(view));
    view.scope
}

/// A highlight gliding between the children marked `mark`.
fn highlight_group<'a>(content: El<'a>, mark: Mark, material: Material, scope: u64) -> El<'a> {
    Group::new(
        content,
        mark,
        glass_view().revision,
        material,
    )
    .scope(scope)
    .into()
}

/// The button an in-card gamepad cursor sits on: a highlight with shader glass,
/// the selected look without.
fn cursor_kind(cursor: bool) -> ButtonKind {
    if cursor && !theme::shader_glass() {
        ButtonKind::Selected
    } else {
        ButtonKind::Secondary
    }
}

fn current_fx() -> ViewFx {
    VIEW_FX.with(std::cell::Cell::get)
}

pub struct UiAnim {
    pub is_gpu: bool,
    pub blur_available: bool,
    /// Slides the blades in from the screen edge and back.
    pub reveal: Reveal,
    /// Opacity of the page: it dissolves in, in place, after a tab change.
    pub page_fade: Spring,
    pub tab_indicator: Spring,
    pub focus_pulse: Spring,
    pub switches: [Spring; SWITCH_COUNT],
    pub scroll: SmoothScroll,
    pub scroll_bounds: Option<TouchRect>,
    last_frame: Option<Instant>,
    initialized_switches: bool,
}

impl UiAnim {
    fn new(is_gpu: bool) -> Self {
        Self {
            is_gpu,
            blur_available: false,
            reveal: if is_gpu { Reveal::hidden() } else { Reveal::shown() },
            page_fade: Spring::new(1.0, 22.0, 1.0),
            tab_indicator: Spring::blade(0.0),
            focus_pulse: Spring::snappy(1.0),
            switches: [Spring::snappy(0.0); SWITCH_COUNT],
            scroll: SmoothScroll::new(),
            scroll_bounds: None,
            last_frame: None,
            initialized_switches: false,
        }
    }

    fn sync_switch_targets(&mut self, app: &App) {
        let states = [
            app.mic_muted == Some(false),
            app.wifi.enabled,
            app.bluetooth.enabled,
            app.cpu_boost,
            app.ac_enabled,
            app.rgb_enabled,
            app.boot_sound,
            app.mcu_powersave,
        ];
        if !self.initialized_switches {
            for (spring, &on) in self.switches.iter_mut().zip(&states) {
                spring.snap_to(if on { 1.0 } else { 0.0 });
            }
            self.initialized_switches = true;
            return;
        }
        for (spring, &on) in self.switches.iter_mut().zip(&states) {
            spring.set_target(if on { 1.0 } else { 0.0 });
        }
    }

    fn on_tab_changed(&mut self, tab: Tab) {
        self.tab_indicator.set_target(tab_index(tab));
        if self.is_gpu && glass::motion_enabled() {
            self.page_fade.snap_to(0.0);
            self.page_fade.set_target(1.0);
        }
        // The cursor and scroll position start over: nothing on the new page
        // moves until the user does.
        self.focus_pulse.snap_to(1.0);
        self.scroll.jump_to(0.0);
    }

    fn on_focus_changed(&mut self) {
        self.focus_pulse.snap_to(0.25);
        self.focus_pulse.set_target(1.0);
    }

    pub fn is_animating(&self) -> bool {
        self.reveal.is_animating()
            || !self.page_fade.is_settled()
            || !self.tab_indicator.is_settled()
            || !self.focus_pulse.is_settled()
            || self.switches.iter().any(|s| !s.is_settled())
            || self.scroll.is_animating()
    }

    fn step(&mut self, now: Instant, ready: bool) -> bool {
        let dt = self
            .last_frame
            .map_or(1.0 / 60.0, |prev| {
                now.saturating_duration_since(prev).as_secs_f32()
            })
            .clamp(0.0, 0.05);
        self.last_frame = Some(now);
        let dt = glass::motion_dt(dt);

        self.reveal.step(dt, ready);
        let mut active = self.reveal.is_animating();
        active |= self.page_fade.step(dt);
        active |= self.tab_indicator.step(dt);
        active |= self.focus_pulse.step(dt);
        for sw in &mut self.switches {
            active |= sw.step(dt);
        }
        let scroll_moved = self.scroll.step(dt);
        if !active && !scroll_moved {
            self.last_frame = None;
        }
        scroll_moved
    }

    fn fx(&self) -> ViewFx {
        let mut switches = [0.0; SWITCH_COUNT];
        for (dst, src) in switches.iter_mut().zip(&self.switches) {
            *dst = src.value;
        }
        ViewFx {
            is_gpu: self.is_gpu,
            blur_active: self.is_gpu && self.blur_available,
            focus_t: self.focus_pulse.value.clamp(0.0, 1.0),
            switches,
        }
    }

    fn slide_px(&self) -> f32 {
        if self.is_gpu {
            self.reveal.away() * theme::LAYER_SURFACE_WIDTH as f32
        } else {
            0.0
        }
    }
}

pub struct Ui {
    pub app: App,
    pub io: Option<IoHandle>,
    pub shutdown_sent: bool,
    pub anim: UiAnim,
    pub layer_shell_mode: bool,
    backdrop: Option<Arc<BackdropImage>>,
    capture_started: bool,
    /// Counts messages; see `GlassView::revision`.
    revision: u64,
    activated: Option<Instant>,
    surface_w: f32,
    surface_h: f32,
    daemon_shutdown_complete: bool,
    quick_shutdown_complete: bool,
    /// Brightness, volume and radios are known.
    quick_known: bool,
    /// The daemon is taking noticeably long to answer.
    slow_connect: bool,
    /// The blades are out of sight, or need not slide.
    slid_out: bool,
}

impl Default for Ui {
    fn default() -> Self {
        Self::new()
    }
}

impl Ui {
    pub fn new() -> Self {
        Self::new_with_gpu(false)
    }

    pub fn new_layer_shell() -> Self {
        Self::new_with_gpu(layer_host::prefers_gpu_backend())
    }

    fn new_with_gpu(is_gpu: bool) -> Self {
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
            anim: UiAnim::new(is_gpu),
            layer_shell_mode: false,
            backdrop: None,
            capture_started: false,
            revision: 0,
            activated: None,
            surface_w: 0.0,
            surface_h: 0.0,
            daemon_shutdown_complete: false,
            quick_shutdown_complete: false,
            quick_known: false,
            slow_connect: false,
            slid_out: false,
        }
    }

    /// Everything shown at a glance is there, so the panel can slide in finished.
    fn is_ready(&self) -> bool {
        (self.backdrop.is_some() || crate::backdrop::unavailable())
            && (self.app.daemon_online || self.app.daemon_error.is_some())
            && self.quick_known
    }

    pub fn blade_regions(&self) -> BladeRegions {
        let pad = if self.anim.is_gpu {
            theme::SCREEN_MARGIN as i32
        } else {
            0
        };
        BladeRegions {
            slide_x: self.anim.slide_px().round() as i32,
            pad_top: pad,
            pad_right: pad,
            pad_bottom: pad,
            is_gpu: self.anim.is_gpu,
            // With a picture of what is behind, the shader does all the frosting.
            blur: self.backdrop.is_none() && !self.anim.reveal.is_waiting(),
        }
    }

    pub fn scroll_bounds(&self) -> Option<TouchRect> {
        self.anim.scroll_bounds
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

fn subscription(ui: &Ui) -> iced::Subscription<Message> {
    let mapper = if ui.layer_shell_mode {
        map_ui_event_layer_shell
    } else {
        map_ui_event
    };
    let mut subs = vec![
        io::subscription(),
        iced::event::listen_with(mapper),
        iced::window::close_requests().map(|_| Message::RemoteClose),
        iced::Subscription::run(crate::backdrop::backdrop_stream).map(Message::Backdrop),
    ];
    // On floating mode (`winit`), use iced's frame subscription only while animating.
    // On layer-shell mode, `layer_host` drives `AnimTick` directly on its refresh clock.
    if ui.anim.is_animating() && !ui.layer_shell_mode {
        subs.push(iced::window::frames().map(Message::AnimTick));
    }
    iced::Subscription::batch(subs)
}

fn map_ui_event_common(
    event: iced::Event,
    status: iced::event::Status,
    include_touch: bool,
) -> Option<Message> {
    match event {
        iced::Event::Keyboard(iced::keyboard::Event::KeyPressed { key, repeat, .. }) => {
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
        iced::Event::Mouse(iced::mouse::Event::WheelScrolled { delta }) => {
            if status == iced::event::Status::Captured {
                return None;
            }
            let dy = match delta {
                iced::mouse::ScrollDelta::Lines { y, .. } => -y * 64.0,
                iced::mouse::ScrollDelta::Pixels { y, .. } => -y,
            };
            if dy.abs() > 0.1 {
                Some(Message::WheelScroll(dy))
            } else {
                None
            }
        }
        iced::Event::Touch(touch_ev)
            if include_touch && status != iced::event::Status::Captured =>
        {
            match touch_ev {
                iced::touch::Event::FingerPressed { position, .. } => {
                    Some(Message::TouchDown(position.y, Instant::now()))
                }
                iced::touch::Event::FingerMoved { position, .. } => {
                    Some(Message::TouchMove(position.y, Instant::now()))
                }
                iced::touch::Event::FingerLifted { .. } => Some(Message::TouchUp(Instant::now())),
                iced::touch::Event::FingerLost { .. } => Some(Message::TouchCancel),
            }
        }
        _ => None,
    }
}

fn map_ui_event(
    event: iced::Event,
    status: iced::event::Status,
    _window: iced::window::Id,
) -> Option<Message> {
    map_ui_event_common(event, status, true)
}

fn map_ui_event_layer_shell(
    event: iced::Event,
    status: iced::event::Status,
    _window: iced::window::Id,
) -> Option<Message> {
    map_ui_event_common(event, status, false)
}

pub fn update(ui: &mut Ui, message: Message) -> Task<Message> {
    let now = Instant::now();
    ui.revision = ui.revision.wrapping_add(1);
    if ui.anim.reveal.is_leaving()
        && matches!(
            message,
            Message::Ui(_) | Message::Key(..) | Message::Pad(_) | Message::PadHeld(_)
        )
    {
        return Task::none();
    }
    match message {
        Message::Ui(action) => {
            let prev_tab = ui.app.tab;
            let rescroll = matches!(
                action,
                UiAction::ToggleExpand
                    | UiAction::SelectTab(_)
                    | UiAction::SetFanMode(_)
                    | UiAction::SetGpuMode(_)
            );
            let commands = ui.app.handle_ui(action, now);
            ui.anim.sync_switch_targets(&ui.app);
            if ui.app.tab != prev_tab {
                let task = apply_commands(ui, commands);
                arm_tick(ui);
                return Task::batch([task, open_tab(ui)]);
            }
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
        Message::PadHeld(action) => navigate(ui, action, true, now),
        Message::AnimTick(frame_now) => {
            let ready = ui.is_ready();
            let scroll_moved = ui.anim.step(frame_now, ready);
            if ui.anim.reveal.is_gone() && !ui.slid_out {
                ui.slid_out = true;
                return maybe_exit(ui);
            }
            if scroll_moved {
                scroll_to(
                    SCROLL_ID,
                    scrollable::AbsoluteOffset {
                        x: Some(0.0),
                        y: Some(ui.anim.scroll.current),
                    },
                )
            } else {
                Task::none()
            }
        }
        Message::Scrolled(viewport) => {
            let offset = viewport.absolute_offset();
            let content = viewport.content_bounds().height;
            let bounds = viewport.bounds();
            ui.anim.scroll_bounds = Some(TouchRect {
                x: bounds.x,
                y: bounds.y,
                width: bounds.width,
                height: bounds.height,
            });
            ui.anim
                .scroll
                .sync_viewport(offset.y, content, bounds.height);
            Task::none()
        }
        Message::WheelScroll(dy) => {
            ui.anim.scroll.wheel(dy);
            scroll_to(
                SCROLL_ID,
                scrollable::AbsoluteOffset {
                    x: Some(0.0),
                    y: Some(ui.anim.scroll.current),
                },
            )
        }
        Message::TouchDown(y, at) => {
            ui.anim.scroll.touch_down(y, at);
            Task::none()
        }
        Message::TouchMove(y, at) => {
            if ui.anim.scroll.touch_move(y, at) {
                scroll_to(
                    SCROLL_ID,
                    scrollable::AbsoluteOffset {
                        x: Some(0.0),
                        y: Some(ui.anim.scroll.current),
                    },
                )
            } else {
                Task::none()
            }
        }
        Message::TouchUp(at) => {
            ui.anim.scroll.touch_up(at);
            Task::none()
        }
        Message::TouchCancel => {
            ui.anim.scroll.touch_cancel();
            Task::none()
        }
        Message::RenderCaps(RenderCaps {
            is_gpu,
            blur_available,
            surface_w,
            surface_h,
        }) => {
            ui.anim.is_gpu = is_gpu;
            ui.anim.blur_available = is_gpu && blur_available;
            ui.surface_w = surface_w;
            ui.surface_h = surface_h;
            if is_gpu && !ui.capture_started && surface_w > 1.0 && surface_h > 1.0 {
                ui.capture_started = true;
                crate::backdrop::spawn_surface_capture(
                    surface_w,
                    surface_h,
                    crate::backdrop::SurfaceAnchor::RightFullHeight,
                    "DECKPANEL_NO_CAPTURE",
                );
            }
            if !is_gpu {
                ui.anim.reveal = Reveal::shown();
            }
            Task::none()
        }
        Message::Backdrop(image) => {
            glass::adapt_tone(image.mean_luma);
            ui.backdrop = Some(image);
            Task::none()
        }
        Message::DebounceTick => {
            let commands = ui.app.tick(now);
            apply_commands(ui, commands)
        }
        Message::IoReady(handle) => {
            ui.io = Some(handle);
            if let Some(io) = &ui.io {
                io.send(IoCommand::RefreshState);
            }
            after(CONNECT_PATIENCE, Message::SlowConnect)
        }
        Message::SlowConnect => {
            ui.slow_connect = true;
            Task::none()
        }
        Message::LeaveDeadline => {
            ui.slid_out = true;
            maybe_exit(ui)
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
            ui.anim.sync_switch_targets(&ui.app);
            Task::none()
        }
        Message::TuningState(state) => {
            ui.app.apply_tuning_state(state);
            ui.anim.sync_switch_targets(&ui.app);
            Task::none()
        }
        Message::RgbState(state) => {
            ui.app.apply_rgb_state(state);
            ui.anim.sync_switch_targets(&ui.app);
            Task::none()
        }
        Message::FirmwareState(state) => {
            ui.app.apply_firmware_state(state);
            ui.anim.sync_switch_targets(&ui.app);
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
            if ui.app.wants_ac_state_refresh(now) {
                apply_commands(ui, vec![IoCommand::RefreshState])
            } else {
                Task::none()
            }
        }
        Message::UPowerBattery(reading) => {
            ui.app.apply_upower_battery(reading);
            Task::none()
        }
        Message::QuickState(state) => {
            ui.app.apply_quick_state(state, now);
            ui.quick_known = true;
            ui.anim.sync_switch_targets(&ui.app);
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
    }
}

const SCROLL_ID: &str = "panel";
/// "Connecting" is only worth a banner when it takes this long.
const CONNECT_PATIENCE: Duration = Duration::from_millis(600);
/// Sliding out is over after this long even if the screen shows no more frames.
const LEAVE_DEADLINE: Duration = Duration::from_millis(400);

fn after(delay: Duration, message: Message) -> Task<Message> {
    let (tx, rx) = futures_channel::oneshot::channel();
    std::thread::spawn(move || {
        std::thread::sleep(delay);
        let _ = tx.send(());
    });
    Task::perform(rx, move |_| message)
}

fn navigate(ui: &mut Ui, action: NavAction, repeat: bool, now: Instant) -> Task<Message> {
    let rows = ui.app.row_list().len();
    let prev_row = ui.app.selected_row;
    let tab = ui.app.tab;
    if action == NavAction::Enter && !repeat {
        ui.activated = Some(now);
    }
    let commands = ui.app.handle_nav(action, repeat, now);
    ui.anim.sync_switch_targets(&ui.app);
    if tab != ui.app.tab {
        let task = apply_commands(ui, commands);
        return Task::batch([task, open_tab(ui)]);
    }
    if prev_row != ui.app.selected_row {
        ui.anim.on_focus_changed();
    }
    let task = apply_commands(ui, commands);
    if matches!(action, NavAction::Left | NavAction::Right) {
        arm_tick(ui);
    }
    if matches!(action, NavAction::Up | NavAction::Down) || rows != ui.app.row_list().len()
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

/// Shows a newly chosen tab from its top, at rest.
fn open_tab(ui: &mut Ui) -> Task<Message> {
    ui.anim.on_tab_changed(ui.app.tab);
    // A press meant for the previous tab must not play on this one.
    ui.activated = None;
    snap_to(SCROLL_ID, scrollable::RelativeOffset { x: 0.0, y: 0.0 })
}

fn scroll_to_focus(ui: &mut Ui) -> Task<Message> {
    let max_y = ui.anim.scroll.max_offset();
    if max_y > 1.0 {
        let target_y = (ui.app.focus_fraction() * max_y).clamp(0.0, max_y);
        ui.anim.scroll.scroll_to(target_y);
        Task::none()
    } else {
        // Viewport bounds not yet reported; fall back to a relative snap once.
        let offset = scrollable::RelativeOffset {
            x: 0.0,
            y: ui.app.focus_fraction(),
        };
        snap_to(SCROLL_ID, offset)
    }
}

fn maybe_exit(ui: &Ui) -> Task<Message> {
    if ui.daemon_shutdown_complete && ui.quick_shutdown_complete && ui.slid_out {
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
    let mut task = Task::none();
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
                    // Meanwhile the blades slide out.
                    let slides = ui.layer_shell_mode && ui.anim.is_gpu;
                    ui.slid_out = !(ui.anim.reveal.leave() && slides);
                    if !ui.slid_out {
                        task = after(LEAVE_DEADLINE, Message::LeaveDeadline);
                    }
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
    if exit_now { iced::exit() } else { task }
}

pub fn layer_style(_ui: &Ui, _theme: &Theme) -> iced::theme::Style {
    iced::theme::Style {
        background_color: Color::TRANSPARENT,
        text_color: theme::ink(theme::TEXT_PRIMARY),
    }
}

type El<'a> = Element<'a, Message>;

// ---------------------------------------------------------------------------
// Reusable UI primitives (Style 1: Optical Liquid Glass)
// ---------------------------------------------------------------------------

fn card_head<'a>(
    kind: Icon,
    icon_color: Color,
    title: &'a str,
    trailing: Option<El<'a>>,
) -> El<'a> {
    let mut r = row![
        icons::icon(kind, theme::CARD_ICON_SIZE, icon_color),
        text(title)
            .size(13.5)
            .font(FONT_SEMIBOLD)
            .color(theme::ink(theme::TEXT_PRIMARY)),
        space().width(Length::Fill),
    ]
    .spacing(8)
    .align_y(Alignment::Center);
    if let Some(trail) = trailing {
        r = r.push(trail);
    }
    r.into()
}

/// Mode C (Hybrid Depth): soft smoked veil over unfocused cards so the focused
/// card lifts cleanly while unfocused wells keep their airy Liquid Glass clarity.
fn card_dim_veil<'a>() -> El<'a> {
    PassiveOverlay::new(
        container(space())
            .width(Length::Fill)
            .height(Length::Fill)
            .style(|_theme| container::Style {
                background: Some(theme::rgba(6, 8, 14, 0.05).into()),
                border: iced::border::rounded(theme::RADIUS_CARD),
                ..container::Style::default()
            }),
    )
    .into()
}

fn segmented_track<'a>(content: impl Into<El<'a>>) -> El<'a> {
    let track: El<'a> = container(content)
        .width(Length::Fill)
        .padding(3.0)
        .style(theme::segmented_track_style)
        .into();
    if !theme::shader_glass() {
        return track;
    }
    highlight_group(
        track,
        Mark::Selected,
        Material::selected(glass::tone()),
        next_scope(),
    )
}

fn segmented_row<'a>(buttons: Vec<El<'a>>) -> El<'a> {
    segmented_track(row(buttons).spacing(theme::SEG_GAP).width(Length::Fill))
}

fn segmented_two_col<'a>(mut items: Vec<El<'a>>) -> El<'a> {
    let mut rows: Vec<El<'a>> = Vec::new();
    let mut iter = items.drain(..);
    while let Some(first) = iter.next() {
        let second = iter
            .next()
            .unwrap_or_else(|| space().width(Length::Fill).into());
        rows.push(
            row![first, second]
                .spacing(theme::SEG_GAP)
                .width(Length::Fill)
                .into(),
        );
    }
    segmented_track(column(rows).spacing(theme::SEG_GAP).width(Length::Fill))
}

fn segmented_three_col<'a>(items: Vec<El<'a>>) -> El<'a> {
    let mut rows: Vec<El<'a>> = Vec::new();
    let mut iter = items.into_iter();
    while let Some(first) = iter.next() {
        let second = iter
            .next()
            .unwrap_or_else(|| space().width(Length::Fill).into());
        let third = iter
            .next()
            .unwrap_or_else(|| space().width(Length::Fill).into());
        rows.push(
            row![first, second, third]
                .spacing(theme::SEG_GAP)
                .width(Length::Fill)
                .into(),
        );
    }
    segmented_track(column(rows).spacing(theme::SEG_GAP).width(Length::Fill))
}

fn card_padded<'a>(content: impl Into<El<'a>>, focused: bool, pad: Padding) -> El<'a> {
    let fx = current_fx();
    let t = if focused { fx.focus_t } else { 0.0 };
    let base: El<'a> = container(content)
        .width(Length::Fill)
        .padding(pad)
        .style(theme::card_style_animated(t, fx.is_gpu))
        .into();
    if theme::shader_glass() {
        return card_glass(base, focused, false);
    }
    if focused {
        stack![
            base,
            PassiveOverlay::new(icons::card_focus_rim(theme::RADIUS_CARD, t)),
        ]
        .width(Length::Fill)
        .into()
    } else {
        stack![base, card_dim_veil()].width(Length::Fill).into()
    }
}

fn card_glass<'a>(base: El<'a>, focused: bool, pressable: bool) -> El<'a> {
    Glass::new(base, theme::RADIUS_CARD)
        .material(Material::card(glass::tone()))
        .pressable(pressable)
        .mark(Mark::Focus, focused)
        .activated(glass_view().activated.filter(|_| focused))
        .into()
}

fn card<'a>(content: impl Into<El<'a>>, focused: bool) -> El<'a> {
    card_padded(content, focused, theme::CARD_PAD)
}

fn card_button_padded<'a>(
    content: impl Into<El<'a>>,
    focused: bool,
    pad: Padding,
    on_press: Message,
) -> El<'a> {
    let fx = current_fx();
    let t = if focused { fx.focus_t } else { 0.0 };
    let base: El<'a> = button(content)
        .width(Length::Fill)
        .padding(pad)
        .style(theme::card_button_style(t, fx.is_gpu))
        .on_press(on_press)
        .into();
    if theme::shader_glass() {
        return card_glass(base, focused, true);
    }
    if focused {
        stack![
            base,
            PassiveOverlay::new(icons::card_focus_rim(theme::RADIUS_CARD, t)),
        ]
        .width(Length::Fill)
        .into()
    } else {
        stack![base, card_dim_veil()].width(Length::Fill).into()
    }
}

fn sub_card<'a>(content: impl Into<El<'a>>, focused: bool) -> El<'a> {
    let base: El<'a> = container(content)
        .width(Length::Fill)
        .padding(theme::SUB_CARD_PAD)
        .style(theme::sub_card_style(focused))
        .into();
    if !theme::shader_glass() {
        return base;
    }
    Glass::new(base, theme::RADIUS_SUB_CARD)
        .material(Material::key_quiet(glass::tone()))
        .cursor(focused)
        .into()
}

fn pill_button_content<'a>(
    content: impl Into<El<'a>>,
    message: Message,
    kind: ButtonKind,
    enabled: bool,
    active_ring: bool,
    width: Length,
    padding: [f32; 2],
) -> Glass<'a, Message> {
    let mut widget = button(
        container(content)
            .width(Length::Fill)
            .center_x(Length::Fill)
            .center_y(Length::Fill),
    )
    .width(width)
    .height(Length::Fixed(theme::TOUCH_HEIGHT))
    .padding(padding)
    .style(theme::pill_button_style(kind, enabled, active_ring));
    if enabled {
        widget = widget.on_press(message);
    }
    let radius = theme::TOUCH_HEIGHT * 0.5;
    let surface = Glass::new(widget, radius);
    if !theme::shader_glass() {
        return surface;
    }
    let tone = glass::tone();
    let material = match kind {
        ButtonKind::Primary => Some(Material::crystal(tone)),
        ButtonKind::Secondary | ButtonKind::Ghost | ButtonKind::Danger => Some(Material::key(tone)),
        // Painted by the track's highlight.
        ButtonKind::Segment | ButtonKind::Selected => None,
    };
    let surface = match material {
        Some(material) if enabled => surface.material(material),
        Some(material) => surface.material(material.faded(0.5)),
        None => surface.flash(Material::touch(tone)),
    };
    surface
        .pressable(enabled)
        // Under the cursor the focus highlight stands in for the selection one.
        .mark(Mark::Selected, kind == ButtonKind::Selected && !active_ring)
        .cursor(active_ring)
        .activated(glass_view().activated.filter(|_| active_ring))
}

fn pill_button<'a>(
    label: impl Into<String>,
    message: Message,
    kind: ButtonKind,
    enabled: bool,
    width: Length,
) -> Glass<'a, Message> {
    pill_button_sized(
        label,
        message,
        kind,
        enabled,
        false,
        width,
        13.0,
        [6.0, 10.0],
    )
}

#[allow(clippy::too_many_arguments)]
fn pill_button_sized<'a>(
    label: impl Into<String>,
    message: Message,
    kind: ButtonKind,
    enabled: bool,
    active_ring: bool,
    width: Length,
    font_size: f32,
    padding: [f32; 2],
) -> Glass<'a, Message> {
    let txt = text(label.into())
        .size(font_size)
        .font(FONT_BOLD)
        .align_x(Alignment::Center)
        .wrapping(iced::widget::text::Wrapping::Word)
        .color(theme::button_text_color(kind, enabled));
    pill_button_content(txt, message, kind, enabled, active_ring, width, padding)
}

fn m3_switch<'a>(t: f32, enabled: bool) -> El<'a> {
    let t = t.clamp(0.0, 1.0);
    // Pure achromatic Liquid Glass switch: frosted crystal white + dark obsidian dot when ON.
    let track_bg = if !enabled {
        theme::ink(theme::rgba(255, 255, 255, 0.06))
    } else {
        lerp_color(theme::ink(theme::GLASS_TRACK), theme::ink(theme::CRYSTAL), t)
    };
    let track_border = if !enabled {
        theme::ink(theme::rgba(255, 255, 255, 0.08))
    } else {
        lerp_color(
            theme::ink(theme::rgba(255, 255, 255, 0.16)),
            theme::ink(theme::rgba(255, 255, 255, 0.96)),
            t,
        )
    };
    let knob_color = if !enabled {
        theme::ink(theme::rgba(255, 255, 255, 0.42))
    } else {
        lerp_color(theme::ink(theme::rgba(255, 255, 255, 0.72)), theme::on_crystal(), t)
    };
    let inset = 3.0;
    let travel = (theme::SWITCH_TRACK_W - inset * 2.0 - theme::SWITCH_KNOB_SIZE).max(0.0);
    let knob_left = inset + travel * t;
    let knob_top = ((theme::SWITCH_TRACK_H - theme::SWITCH_KNOB_SIZE) * 0.5).max(0.0);
    let knob = container(space())
        .width(Length::Fixed(theme::SWITCH_KNOB_SIZE))
        .height(Length::Fixed(theme::SWITCH_KNOB_SIZE))
        .style(move |_theme| container::Style {
            background: Some(knob_color.into()),
            border: iced::border::rounded(theme::RADIUS_FULL),
            shadow: iced::Shadow::default(),
            ..container::Style::default()
        });
    let track = container(container(knob).padding(Padding {
        top: knob_top,
        right: 0.0,
        bottom: 0.0,
        left: knob_left,
    }))
    .width(Length::Fixed(theme::SWITCH_TRACK_W))
    .height(Length::Fixed(theme::SWITCH_TRACK_H))
    .style(move |_theme| container::Style {
        background: Some(track_bg.into()),
        border: iced::Border {
            color: track_border,
            width: 1.0,
            radius: theme::RADIUS_FULL.into(),
        },
        shadow: iced::Shadow::default(),
        ..container::Style::default()
    });
    container(track)
        .width(Length::Fixed(theme::SWITCH_TRACK_W))
        .height(Length::Fixed(theme::TOUCH_HEIGHT))
        .center_x(Length::Fixed(theme::SWITCH_TRACK_W))
        .center_y(Length::Fixed(theme::TOUCH_HEIGHT))
        .into()
}

/// Pure visual overlay wrapper that guarantees zero pointer/touch/event
/// interception (used for the directional specular glass bevel rim).
struct PassiveOverlay<'a, Msg> {
    inner: Element<'a, Msg>,
}

impl<'a, Msg> PassiveOverlay<'a, Msg> {
    fn new(inner: impl Into<Element<'a, Msg>>) -> Self {
        Self {
            inner: inner.into(),
        }
    }
}

impl<Msg> iced_core::Widget<Msg, Theme, iced_renderer::Renderer> for PassiveOverlay<'_, Msg> {
    fn tag(&self) -> iced_core::widget::tree::Tag {
        self.inner.as_widget().tag()
    }

    fn state(&self) -> iced_core::widget::tree::State {
        self.inner.as_widget().state()
    }

    fn children(&self) -> Vec<iced_core::widget::Tree> {
        vec![iced_core::widget::Tree::new(&self.inner)]
    }

    fn diff(&self, tree: &mut iced_core::widget::Tree) {
        tree.diff_children(std::slice::from_ref(&self.inner));
    }

    fn size(&self) -> iced::Size<Length> {
        self.inner.as_widget().size()
    }

    fn layout(
        &mut self,
        tree: &mut iced_core::widget::Tree,
        renderer: &iced_renderer::Renderer,
        limits: &iced_core::layout::Limits,
    ) -> iced_core::layout::Node {
        self.inner
            .as_widget_mut()
            .layout(&mut tree.children[0], renderer, limits)
    }

    fn mouse_interaction(
        &self,
        _tree: &iced_core::widget::Tree,
        _layout: iced_core::Layout<'_>,
        _cursor: iced_core::mouse::Cursor,
        _viewport: &iced::Rectangle,
        _renderer: &iced_renderer::Renderer,
    ) -> iced_core::mouse::Interaction {
        iced_core::mouse::Interaction::None
    }

    fn draw(
        &self,
        tree: &iced_core::widget::Tree,
        renderer: &mut iced_renderer::Renderer,
        theme: &Theme,
        style: &iced_core::renderer::Style,
        layout: iced_core::Layout<'_>,
        cursor: iced_core::mouse::Cursor,
        viewport: &iced::Rectangle,
    ) {
        self.inner.as_widget().draw(
            &tree.children[0],
            renderer,
            theme,
            style,
            layout,
            cursor,
            viewport,
        );
    }
}

impl<'a, Msg: 'a> From<PassiveOverlay<'a, Msg>> for Element<'a, Msg> {
    fn from(overlay: PassiveOverlay<'a, Msg>) -> Self {
        Element::new(overlay)
    }
}

// ---------------------------------------------------------------------------
// Slider touch guard (prevents panel scrolling when dragging a slider)
// ---------------------------------------------------------------------------

std::thread_local! {
    static SLIDER_TOUCH_PRESS: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

pub fn clear_slider_touch_press() {
    SLIDER_TOUCH_PRESS.with(|c| c.set(None));
}

pub fn take_slider_touch_press(finger_id: u64) -> bool {
    SLIDER_TOUCH_PRESS.with(|c| {
        if c.get() == Some(finger_id) {
            c.set(None);
            true
        } else {
            false
        }
    })
}

struct TouchSliderGuard<'a, Msg> {
    inner: Element<'a, Msg>,
}

impl<'a, Msg> TouchSliderGuard<'a, Msg> {
    fn new(inner: impl Into<Element<'a, Msg>>) -> Self {
        Self {
            inner: inner.into(),
        }
    }
}

impl<Msg> iced_core::Widget<Msg, Theme, iced_renderer::Renderer> for TouchSliderGuard<'_, Msg> {
    fn tag(&self) -> iced_core::widget::tree::Tag {
        self.inner.as_widget().tag()
    }

    fn state(&self) -> iced_core::widget::tree::State {
        self.inner.as_widget().state()
    }

    fn children(&self) -> Vec<iced_core::widget::Tree> {
        vec![iced_core::widget::Tree::new(&self.inner)]
    }

    fn diff(&self, tree: &mut iced_core::widget::Tree) {
        tree.diff_children(std::slice::from_ref(&self.inner));
    }

    fn size(&self) -> iced::Size<Length> {
        self.inner.as_widget().size()
    }

    fn layout(
        &mut self,
        tree: &mut iced_core::widget::Tree,
        renderer: &iced_renderer::Renderer,
        limits: &iced_core::layout::Limits,
    ) -> iced_core::layout::Node {
        self.inner
            .as_widget_mut()
            .layout(&mut tree.children[0], renderer, limits)
    }

    fn operate(
        &mut self,
        tree: &mut iced_core::widget::Tree,
        layout: iced_core::Layout<'_>,
        renderer: &iced_renderer::Renderer,
        operation: &mut dyn iced_core::widget::Operation,
    ) {
        self.inner
            .as_widget_mut()
            .operate(&mut tree.children[0], layout, renderer, operation);
    }

    fn update(
        &mut self,
        tree: &mut iced_core::widget::Tree,
        event: &iced_core::Event,
        layout: iced_core::Layout<'_>,
        cursor: iced_core::mouse::Cursor,
        renderer: &iced_renderer::Renderer,
        clipboard: &mut dyn iced_core::Clipboard,
        shell: &mut iced_core::Shell<'_, Msg>,
        viewport: &iced::Rectangle,
    ) {
        if let iced_core::Event::Touch(iced_core::touch::Event::FingerPressed { id, .. }) = event
            && cursor.is_over(layout.bounds())
        {
            SLIDER_TOUCH_PRESS.with(|c| c.set(Some(id.0)));
        }
        self.inner.as_widget_mut().update(
            &mut tree.children[0],
            event,
            layout,
            cursor,
            renderer,
            clipboard,
            shell,
            viewport,
        );
    }

    fn mouse_interaction(
        &self,
        tree: &iced_core::widget::Tree,
        layout: iced_core::Layout<'_>,
        cursor: iced_core::mouse::Cursor,
        viewport: &iced::Rectangle,
        renderer: &iced_renderer::Renderer,
    ) -> iced_core::mouse::Interaction {
        self.inner.as_widget().mouse_interaction(
            &tree.children[0],
            layout,
            cursor,
            viewport,
            renderer,
        )
    }

    fn draw(
        &self,
        tree: &iced_core::widget::Tree,
        renderer: &mut iced_renderer::Renderer,
        theme: &Theme,
        style: &iced_core::renderer::Style,
        layout: iced_core::Layout<'_>,
        cursor: iced_core::mouse::Cursor,
        viewport: &iced::Rectangle,
    ) {
        self.inner.as_widget().draw(
            &tree.children[0],
            renderer,
            theme,
            style,
            layout,
            cursor,
            viewport,
        );
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut iced_core::widget::Tree,
        layout: iced_core::Layout<'b>,
        renderer: &iced_renderer::Renderer,
        viewport: &iced::Rectangle,
        translation: iced::Vector,
    ) -> Option<iced_core::overlay::Element<'b, Msg, Theme, iced_renderer::Renderer>> {
        self.inner.as_widget_mut().overlay(
            &mut tree.children[0],
            layout,
            renderer,
            viewport,
            translation,
        )
    }
}

impl<'a, Msg: 'a> From<TouchSliderGuard<'a, Msg>> for Element<'a, Msg> {
    fn from(guard: TouchSliderGuard<'a, Msg>) -> Self {
        Element::new(guard)
    }
}

fn liquid_slider_u8<'a>(
    min: u8,
    max: u8,
    value: u8,
    step: u8,
    enabled: bool,
    on_change: impl Fn(u8) -> Message + 'a,
) -> El<'a> {
    let clamped = value.clamp(min, max);
    let span = f32::from(max.saturating_sub(min)).max(1.0);
    let fraction = f32::from(clamped.saturating_sub(min)) / span;
    let fill = icons::liquid_fill_bar(fraction, enabled, glass_view().scope >> 16);
    if !enabled || min >= max {
        return fill;
    }
    let input = slider(min..=max, clamped, on_change)
        .step(step)
        .width(Length::Fill)
        .height(theme::SLIDER_HEIGHT)
        .style(theme::transparent_slider_style);
    stack![fill, TouchSliderGuard::new(input)]
        .width(Length::Fill)
        .into()
}

fn liquid_slider_u32<'a>(
    min: u32,
    max: u32,
    value: u32,
    step: u32,
    enabled: bool,
    on_change: impl Fn(u32) -> Message + 'a,
) -> El<'a> {
    let clamped = value.clamp(min, max);
    let span = (max.saturating_sub(min) as f32).max(1.0);
    let fraction = clamped.saturating_sub(min) as f32 / span;
    let fill = icons::liquid_fill_bar(fraction, enabled, glass_view().scope >> 16);
    if !enabled || min >= max {
        return fill;
    }
    let input = slider(min..=max, clamped, on_change)
        .step(step)
        .width(Length::Fill)
        .height(theme::SLIDER_HEIGHT)
        .style(theme::transparent_slider_style);
    stack![fill, TouchSliderGuard::new(input)]
        .width(Length::Fill)
        .into()
}

fn status_banner<'a>(message: String, kind: BannerKind) -> El<'a> {
    container(
        text(message)
            .size(12.5)
            .font(FONT_SEMIBOLD)
            .color(theme::ink(theme::TEXT_PRIMARY))
            .wrapping(iced::widget::text::Wrapping::Word),
    )
    .width(Length::Fill)
    .padding([10.0, 13.0])
    .style(theme::banner_style(kind))
    .into()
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

fn value_text<'a>(val: impl Into<String>, size: f32, color: Color) -> El<'a> {
    text(val.into())
        .size(size)
        .font(FONT_EXTRABOLD)
        .color(color)
        .wrapping(iced::widget::text::Wrapping::None)
        .into()
}

fn muted_value<'a>(val: impl Into<String>) -> El<'a> {
    text(val.into())
        .size(12.5)
        .font(FONT_BOLD)
        .color(theme::ink(theme::TEXT_SECONDARY))
        .wrapping(iced::widget::text::Wrapping::None)
        .into()
}

// ---------------------------------------------------------------------------
// Vertical navigation rail (detached left capsule)
// ---------------------------------------------------------------------------

fn bumper_hint<'a>(label: &'static str) -> El<'a> {
    container(
        text(label)
            .size(10)
            .font(FONT_BOLD)
            .color(theme::ink(theme::TEXT_MUTED))
            .wrapping(iced::widget::text::Wrapping::None),
    )
    .height(Length::Fixed(theme::BUMPER_HINT_H))
    .padding([0.0, 8.0])
    .align_y(Alignment::Center)
    .style(theme::bumper_hint_style)
    .into()
}

fn rail_tab_icon(tab: Tab) -> Icon {
    match tab {
        Tab::Quick => Icon::Bolt,
        Tab::Performance => Icon::Gauge,
        Tab::Media => Icon::Display,
        Tab::Rgb => Icon::Rgb,
        Tab::Power => Icon::Power,
        Tab::System => Icon::Settings,
    }
}

fn rail_key<'a>(button: El<'a>, shader_active: bool) -> El<'a> {
    if !shader_active {
        return button;
    }
    Glass::new(button, theme::RAIL_ICON_BTN_SIZE * 0.5)
        .material(Material::key_quiet(glass::tone()))
        .pressable(true)
        .into()
}

fn section_header<'a>(label: &'a str) -> El<'a> {
    container(
        text(label)
            .size(11.0)
            .font(FONT_BOLD)
            .color(theme::ink(theme::TEXT_SECONDARY))
            .wrapping(iced::widget::text::Wrapping::None),
    )
    .padding(Padding {
        top: 4.0,
        right: 4.0,
        bottom: 0.0,
        left: 4.0,
    })
    .into()
}

fn nav_rail(app: &App, tab_indicator_pos: f32, shader_active: bool) -> El<'_> {
    let fx = current_fx();
    let tab_buttons: Vec<El<'_>> = Tab::ALL
        .into_iter()
        .map(|tab| {
            let active = app.tab == tab;
            let icon_color = if active {
                theme::ink(theme::TEXT_PRIMARY)
            } else {
                theme::ink(theme::TEXT_SECONDARY)
            };
            let content = column![
                icons::icon(rail_tab_icon(tab), theme::RAIL_ICON_SIZE, icon_color),
                text(tab.rail_label(app.lang))
                    .size(10)
                    .font(FONT_BOLD)
                    .align_x(Alignment::Center)
                    .color(icon_color)
                    .wrapping(iced::widget::text::Wrapping::None),
            ]
            .spacing(5)
            .align_x(Alignment::Center);
            // Active highlight pill is rendered in the sliding indicator layer below.
            let tab_button = button(
                container(content)
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .center_x(Length::Fill)
                    .center_y(Length::Fill),
            )
            .width(Length::Fill)
            .height(Length::Fixed(theme::RAIL_TAB_HEIGHT))
            .padding([4.0, 2.0])
            .clip(true)
            .style(move |_theme, status| {
                let hovered = matches!(status, button::Status::Hovered);
                let (bg, border_color, width) = if !shader_active && !active && hovered {
                    (theme::ink(theme::GLASS_PILL), theme::ink(theme::RIM_CARD), 1.0)
                } else {
                    (Color::TRANSPARENT, Color::TRANSPARENT, 0.0)
                };
                button::Style {
                    background: Some(bg.into()),
                    text_color: if active || hovered {
                        theme::ink(theme::TEXT_PRIMARY)
                    } else {
                        theme::ink(theme::TEXT_SECONDARY)
                    },
                    border: iced::Border {
                        color: border_color,
                        width,
                        radius: theme::RADIUS_RAIL_TAB.into(),
                    },
                    shadow: iced::Shadow::default(),
                    snap: true,
                }
            })
            .on_press(Message::Ui(UiAction::SelectTab(tab)));
            if !shader_active {
                return tab_button.into();
            }
            Glass::new(tab_button, theme::RADIUS_RAIL_TAB)
                .flash(Material::touch(glass::tone()))
                .pressable(true)
                .mark(Mark::Selected, active)
                .into()
        })
        .collect();

    let max_tab = (Tab::ALL.len().saturating_sub(1)) as f32;
    let indicator_top =
        (tab_indicator_pos.clamp(0.0, max_tab)) * (theme::RAIL_TAB_HEIGHT + theme::RAIL_GAP);
    let indicator_shadow = theme::focus_shadow(fx.is_gpu);
    let indicator_layer: El<'_> = container(
        container(space())
            .width(Length::Fill)
            .height(Length::Fixed(theme::RAIL_TAB_HEIGHT))
            .style(move |_theme| container::Style {
                background: Some(theme::glass_lens_bg(false)),
                border: iced::Border {
                    color: theme::RIM_LENS,
                    width: 1.0,
                    radius: theme::RADIUS_RAIL_TAB.into(),
                },
                shadow: indicator_shadow,
                ..container::Style::default()
            }),
    )
    .width(Length::Fill)
    .padding(Padding {
        top: indicator_top,
        right: 0.0,
        bottom: 0.0,
        left: 0.0,
    })
    .into();
    let tab_stack: El<'_> = if shader_active {
        // The active tab's glass glides between the tabs.
        highlight_group(
            column(tab_buttons)
                .spacing(theme::RAIL_GAP)
                .width(Length::Fill)
                .into(),
            Mark::Selected,
            Material::selected(glass::tone()),
            0,
        )
    } else {
        stack![
            column(tab_buttons)
                .spacing(theme::RAIL_GAP)
                .width(Length::Fill),
        ]
        .push_under(indicator_layer)
        .into()
    };

    let refresh_btn = button(
        container(icons::icon(Icon::Refresh, 17.0, theme::ink(theme::TEXT_SECONDARY)))
            .center_x(Length::Fill)
            .center_y(Length::Fill),
    )
    .width(Length::Fixed(theme::RAIL_ICON_BTN_SIZE))
    .height(Length::Fixed(theme::RAIL_ICON_BTN_SIZE))
    .padding(0)
    .style(theme::rail_icon_btn_style(false))
    .on_press(Message::Ui(UiAction::Refresh));
    let refresh_btn = rail_key(refresh_btn.into(), shader_active);

    let close_btn = button(
        container(icons::icon(Icon::Close, 17.0, theme::ink(theme::TEXT_SECONDARY)))
            .center_x(Length::Fill)
            .center_y(Length::Fill),
    )
    .width(Length::Fixed(theme::RAIL_ICON_BTN_SIZE))
    .height(Length::Fixed(theme::RAIL_ICON_BTN_SIZE))
    .padding(0)
    .style(theme::rail_icon_btn_style(true))
    .on_press(Message::RemoteClose);
    let close_btn = rail_key(close_btn.into(), shader_active);

    let rail_inner = container(
        column![
            bumper_hint("LB"),
            tab_stack,
            bumper_hint("RB"),
            space().height(Length::Fill),
            refresh_btn,
            close_btn,
        ]
        .spacing(theme::RAIL_GAP)
        .align_x(Alignment::Center)
        .padding([theme::RAIL_PAD_V, theme::RAIL_PAD_H])
        .width(Length::Fill)
        .height(Length::Fill),
    )
    .width(Length::Fill)
    .height(Length::Fill)
    .style(move |theme: &Theme| {
        if shader_active {
            theme::rail_inner_shader_style(theme)
        } else {
            theme::rail_inner_style(fx.blur_active)(theme)
        }
    });

    let rail_layered: El<'_> = if shader_active {
        rail_inner.into()
    } else {
        stack![
            rail_inner,
            PassiveOverlay::new(icons::glass_specular_rim(theme::RADIUS_RAIL)),
        ]
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
    };

    container(rail_layered)
        .width(Length::Fixed(theme::RAIL_WIDTH))
        .height(Length::Fill)
        .style(theme::rim_style(theme::RADIUS_RAIL, fx.is_gpu))
        .into()
}

// ---------------------------------------------------------------------------
// Sheet header & telemetry strip
// ---------------------------------------------------------------------------

fn vertical_divider<'a>() -> El<'a> {
    container(space())
        .width(Length::Fixed(1.0))
        .height(Length::Fixed(28.0))
        .style(theme::divider_style)
        .into()
}

fn tele_cell<'a>(label: &'a str, value: String, portion: u16) -> El<'a> {
    container(
        column![
            text(label.to_uppercase())
                .size(9.5)
                .font(FONT_BOLD)
                .color(theme::ink(theme::TEXT_MUTED))
                .wrapping(iced::widget::text::Wrapping::None),
            text(value)
                .size(13.0)
                .font(FONT_BOLD)
                .color(theme::ink(theme::TEXT_PRIMARY))
                .wrapping(iced::widget::text::Wrapping::None),
        ]
        .spacing(2),
    )
    .width(Length::FillPortion(portion))
    .padding([2.0, 4.0])
    .clip(true)
    .into()
}

fn blade_header(app: &App, slow_connect: bool) -> El<'_> {
    let s = app.lang.strings();
    // Silence means it works: the status only shows when something is wrong.
    let status_color = theme::ink(theme::DANGER);
    let daemon_status: El<'_> = if app.daemon_online || !(slow_connect || app.daemon_error.is_some()) {
        space().into()
    } else {
        row![
            container(space())
                .width(Length::Fixed(6.0))
                .height(Length::Fixed(6.0))
                .style(theme::dot_style(status_color)),
            text(s.daemon_offline)
                .size(11.0)
                .font(FONT_MEDIUM)
                .color(status_color)
                .wrapping(iced::widget::text::Wrapping::None),
        ]
        .spacing(6)
        .align_y(Alignment::Center)
        .into()
    };

    let header_top = row![
        row![
            text("DeckPanel")
                .size(17.0)
                .font(FONT_BOLD)
                .color(theme::ink(theme::TEXT_PRIMARY))
                .wrapping(iced::widget::text::Wrapping::None),
            text(app.tab.label(app.lang))
                .size(12.5)
                .font(FONT_MEDIUM)
                .color(theme::ink(theme::TEXT_MUTED))
                .wrapping(iced::widget::text::Wrapping::None),
        ]
        .spacing(8)
        .align_y(Alignment::End),
        space().width(Length::Fill),
        daemon_status,
    ]
    .align_y(Alignment::Center);

    let bat_chip_val = match (app.telemetry.battery_percent, app.battery_time_secs()) {
        (Some(p), Some(secs)) => format!("{p}% · {}", app.lang.format_battery_time(secs)),
        (Some(p), None) => format!("{p}%"),
        (None, _) => "—".to_owned(),
    };
    let fan_chip_val = if app.telemetry.fan_rpm.is_empty() {
        "—".to_owned()
    } else {
        app.telemetry
            .fan_rpm
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join("/")
    };
    let strip = row![
        tele_cell(s.metric_battery, bat_chip_val, 14),
        vertical_divider(),
        tele_cell(s.metric_power, fmt_watts(app.telemetry.apu_watts), 10),
        vertical_divider(),
        tele_cell(s.metric_temp, fmt_temp(app.telemetry.temp_c), 9),
        vertical_divider(),
        tele_cell(s.metric_fan, fan_chip_val, 11),
    ]
    .spacing(8)
    .align_y(Alignment::Center)
    .width(Length::Fill);

    column![header_top, strip]
        .spacing(10)
        .padding(theme::HEADER_PAD)
        .width(Length::Fill)
        .into()
}

fn horizontal_divider<'a>() -> El<'a> {
    container(space())
        .width(Length::Fill)
        .height(Length::Fixed(1.0))
        .style(theme::divider_style)
        .into()
}

// ---------------------------------------------------------------------------
// Quick tab sections
// ---------------------------------------------------------------------------

fn brightness_section(app: &App) -> El<'_> {
    let s = app.lang.strings();
    let focused = app.current_row() == StateRow::Brightness;
    let content: El<'_> = match app.brightness {
        Some(percent) => {
            let percent = percent.clamp(1, 100);
            column![
                card_head(
                    Icon::Sun,
                    theme::ink(theme::TEXT_SECONDARY),
                    s.brightness,
                    Some(value_text(format!("{percent}%"), 14.0, theme::ink(theme::TEXT_PRIMARY))),
                ),
                liquid_slider_u8(1, 100, percent, 1, true, |value| {
                    Message::Ui(UiAction::SetBrightness(value))
                }),
            ]
            .spacing(8)
            .into()
        }
        None => column![
            card_head(Icon::Sun, theme::ink(theme::TEXT_MUTED), s.brightness, None),
            text(s.no_backlight).size(12.5).color(theme::ink(theme::TEXT_SECONDARY)),
        ]
        .spacing(6)
        .into(),
    };
    card(content, focused)
}

fn volume_section(app: &App) -> El<'_> {
    let s = app.lang.strings();
    let focused = app.current_row() == StateRow::Volume;
    let content: El<'_> = match app.volume {
        Some(percent) => {
            let percent = percent.min(100);
            let trailing = if app.volume_muted {
                app.lang.muted_percent(percent)
            } else {
                format!("{percent}%")
            };
            let mute = pill_button(
                if app.volume_muted { s.unmute } else { s.mute },
                Message::Ui(UiAction::ToggleMute),
                if app.volume_muted {
                    ButtonKind::Selected
                } else {
                    ButtonKind::Secondary
                },
                true,
                Length::Fixed(110.0),
            );
            column![
                card_head(
                    Icon::Volume,
                    theme::ink(theme::TEXT_SECONDARY),
                    s.volume,
                    Some(value_text(trailing, 14.0, theme::ink(theme::TEXT_PRIMARY))),
                ),
                row![
                    liquid_slider_u8(0, 100, percent, 1, true, |value| {
                        Message::Ui(UiAction::SetVolume(value))
                    }),
                    mute,
                ]
                .spacing(theme::CONTROL_GAP)
                .align_y(Alignment::Center),
            ]
            .spacing(10)
            .into()
        }
        None => column![
            card_head(Icon::Volume, theme::ink(theme::TEXT_MUTED), s.volume, None),
            text(s.no_audio).size(12.5).color(theme::ink(theme::TEXT_SECONDARY)),
        ]
        .spacing(6)
        .into(),
    };
    card(content, focused)
}

fn audio_output_section(app: &App) -> El<'_> {
    let s = app.lang.strings();
    let focused = app.current_row() == StateRow::AudioOutput;
    let content: El<'_> = match app.current_audio_output() {
        Some(output) => {
            let switchable = app.audio_outputs.len() > 1;
            let label = truncate_label(&output.name, 34);
            column![
                card_head(Icon::Speaker, theme::ink(theme::TEXT_SECONDARY), s.audio_output, None),
                row![
                    pill_button_sized(
                        "‹",
                        Message::Ui(UiAction::CycleAudioOutput(-1)),
                        ButtonKind::Secondary,
                        switchable,
                        false,
                        Length::Fixed(theme::STEP_BTN_WIDTH),
                        18.0,
                        [0.0, 0.0],
                    ),
                    pill_button_sized(
                        label,
                        Message::Ui(UiAction::CycleAudioOutput(1)),
                        ButtonKind::Secondary,
                        switchable,
                        false,
                        Length::Fill,
                        13.0,
                        [6.0, 10.0],
                    ),
                    pill_button_sized(
                        "›",
                        Message::Ui(UiAction::CycleAudioOutput(1)),
                        ButtonKind::Secondary,
                        switchable,
                        false,
                        Length::Fixed(theme::STEP_BTN_WIDTH),
                        18.0,
                        [0.0, 0.0],
                    ),
                ]
                .spacing(theme::CONTROL_GAP)
                .align_y(Alignment::Center),
            ]
            .spacing(10)
            .into()
        }
        None => column![
            card_head(Icon::Speaker, theme::ink(theme::TEXT_MUTED), s.audio_output, None),
            text(s.no_audio).size(12.5).color(theme::ink(theme::TEXT_SECONDARY)),
        ]
        .spacing(6)
        .into(),
    };
    card(content, focused)
}

struct ToggleCard<'a> {
    icon: Icon,
    icon_color: Color,
    title: &'a str,
    status: String,
    status_color: Color,
    toggled: bool,
    enabled: bool,
    focused: bool,
    on_press: Option<Message>,
    note: Option<&'a str>,
}

fn toggle_card(spec: ToggleCard<'_>) -> El<'_> {
    let top = row![
        icons::icon(spec.icon, theme::CARD_ICON_SIZE, spec.icon_color),
        column![
            text(spec.title)
                .size(13.5)
                .font(FONT_SEMIBOLD)
                .color(theme::ink(theme::TEXT_PRIMARY)),
            text(spec.status)
                .size(11.5)
                .font(FONT_MEDIUM)
                .color(spec.status_color),
        ]
        .spacing(1)
        .width(Length::Fill),
        m3_switch(
            match switch_index(spec.icon) {
                Some(idx) => current_fx().switches[idx],
                None =>
                    if spec.toggled {
                        1.0
                    } else {
                        0.0
                    },
            },
            spec.enabled,
        ),
    ]
    .spacing(10)
    .align_y(Alignment::Center);
    let body: El<'_> = match spec.note {
        Some(n) => column![
            top,
            text(n)
                .size(12)
                .color(theme::ink(theme::TEXT_SECONDARY))
                .wrapping(iced::widget::text::Wrapping::Word),
        ]
        .spacing(6)
        .into(),
        None => top.into(),
    };
    if spec.enabled
        && let Some(msg) = spec.on_press
    {
        card_button_padded(body, spec.focused, theme::CARD_PAD_COMPACT, msg)
    } else {
        card_padded(body, spec.focused, theme::CARD_PAD_COMPACT)
    }
}

fn mic_section(app: &App) -> El<'_> {
    let s = app.lang.strings();
    let focused = app.current_row() == StateRow::MicMute;
    let (status, color, enabled, toggled) = match app.mic_muted {
        None => (s.no_mic, theme::ink(theme::TEXT_MUTED), false, false),
        Some(true) => (s.mic_muted, theme::ink(theme::TEXT_SECONDARY), true, false),
        Some(false) => (s.mic_active, theme::ink(theme::OK), true, true),
    };
    toggle_card(ToggleCard {
        icon: Icon::Mic,
        icon_color: if enabled {
            theme::ink(theme::TEXT_SECONDARY)
        } else {
            theme::ink(theme::TEXT_MUTED)
        },
        title: s.mic,
        status: status.to_owned(),
        status_color: color,
        toggled,
        enabled,
        focused,
        on_press: enabled.then_some(Message::Ui(UiAction::SetMicMute(toggled))),
        note: None,
    })
}

fn refresh_rate_section(app: &App) -> El<'_> {
    let s = app.lang.strings();
    let focused = app.current_row() == StateRow::RefreshRate;
    let locked = app.display_busy(Instant::now());
    let content: El<'_> = if app.display.available {
        let output = if app.display.output.is_empty() {
            s.display_unknown.to_owned()
        } else {
            app.display.output.clone()
        };
        let buttons: Vec<El<'_>> = [60u32, 120]
            .into_iter()
            .map(|hz| {
                let selected = app.display.is_current_hz(hz);
                let enabled = app.display.hz_available(hz) && !locked;
                pill_button(
                    format!("{hz} Hz"),
                    Message::Ui(UiAction::SetRefreshRate(hz)),
                    if selected {
                        ButtonKind::Selected
                    } else {
                        ButtonKind::Segment
                    },
                    enabled,
                    Length::Fill,
                )
                .into()
            })
            .collect();
        column![
            card_head(
                Icon::Display,
                theme::ink(theme::TEXT_SECONDARY),
                s.refresh_rate,
                Some(muted_value(output)),
            ),
            segmented_row(buttons),
        ]
        .spacing(9)
        .into()
    } else {
        column![
            card_head(Icon::Display, theme::ink(theme::TEXT_MUTED), s.refresh_rate, None),
            text(s.unsupported).size(12.5).color(theme::ink(theme::TEXT_SECONDARY)),
        ]
        .spacing(6)
        .into()
    };
    card(content, focused)
}

fn vrr_section(app: &App) -> El<'_> {
    let s = app.lang.strings();
    let focused = app.current_row() == StateRow::Vrr;
    let locked = app.display_busy(Instant::now());
    let content: El<'_> = if app.display.available && app.display.vrr_supported {
        let buttons: Vec<El<'_>> = VrrPolicy::ALL
            .into_iter()
            .map(|policy| {
                let selected = app.display.vrr == Some(policy);
                pill_button(
                    policy.label(app.lang),
                    Message::Ui(UiAction::SetVrr(policy)),
                    if selected {
                        ButtonKind::Selected
                    } else {
                        ButtonKind::Segment
                    },
                    !locked,
                    Length::Fill,
                )
                .into()
            })
            .collect();
        column![
            card_head(Icon::Display, theme::ink(theme::TEXT_SECONDARY), s.vrr, None),
            segmented_row(buttons),
        ]
        .spacing(9)
        .into()
    } else {
        column![
            card_head(Icon::Display, theme::ink(theme::TEXT_MUTED), s.vrr, None),
            text(s.unsupported).size(12.5).color(theme::ink(theme::TEXT_SECONDARY)),
        ]
        .spacing(6)
        .into()
    };
    card(content, focused)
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
                pill_button(
                    rotation.label(app.lang),
                    Message::Ui(UiAction::SetRotation(rotation)),
                    if selected {
                        ButtonKind::Selected
                    } else {
                        ButtonKind::Segment
                    },
                    !locked,
                    Length::Fill,
                )
                .into()
            })
            .collect();
        column![
            card_head(Icon::Rotate, theme::ink(theme::TEXT_SECONDARY), s.rotation, None),
            segmented_two_col(buttons),
        ]
        .spacing(9)
        .into()
    } else {
        column![
            card_head(Icon::Rotate, theme::ink(theme::TEXT_MUTED), s.rotation, None),
            text(s.unsupported).size(12.5).color(theme::ink(theme::TEXT_SECONDARY)),
        ]
        .spacing(6)
        .into()
    };
    card(content, focused)
}

fn rotation_confirm_section(app: &App) -> El<'_> {
    let s = app.lang.strings();
    let focused = app.current_row() == StateRow::RotationConfirm;
    let banner = container(
        column![
            text(s.rotation_confirm_title)
                .size(14)
                .font(FONT_BOLD)
                .color(theme::ink(theme::TEXT_PRIMARY)),
            text(s.rotation_confirm_hint)
                .size(12)
                .color(theme::ink(theme::TEXT_SECONDARY)),
            pill_button(
                s.confirm,
                Message::Ui(UiAction::ConfirmRotation),
                ButtonKind::Primary,
                true,
                Length::Fill,
            ),
        ]
        .spacing(8),
    )
    .width(Length::Fill)
    .padding(12)
    .style(theme::banner_style(BannerKind::Warn));
    card(banner, focused)
}

fn input_mode_label(lang: Lang, mode: InputMode) -> &'static str {
    let s = lang.strings();
    match mode {
        InputMode::Gamepad => s.input_gamepad,
        InputMode::Mouse => s.input_mouse,
        InputMode::Deck => s.input_deck,
    }
}

fn input_mode_section(app: &App) -> El<'_> {
    let s = app.lang.strings();
    let focused = app.current_row() == StateRow::InputMode;
    let enabled = app.daemon_online && app.input_mode_available;
    let trailing = if !app.input_mode_available {
        s.unsupported
    } else {
        input_mode_label(app.lang, app.input_mode)
    };
    let buttons: Vec<El<'_>> = InputMode::ALL
        .into_iter()
        .map(|mode| {
            pill_button(
                input_mode_label(app.lang, mode),
                Message::Ui(UiAction::SetInputMode(mode)),
                if app.input_mode == mode {
                    ButtonKind::Selected
                } else {
                    ButtonKind::Segment
                },
                enabled,
                Length::Fill,
            )
            .into()
        })
        .collect();
    let content = column![
        card_head(
            Icon::Gamepad,
            theme::ink(theme::TEXT_SECONDARY),
            s.input_mode,
            Some(muted_value(trailing)),
        ),
        segmented_row(buttons),
        text(s.input_armoury_hint)
            .size(11.5)
            .color(theme::ink(theme::TEXT_MUTED))
            .wrapping(iced::widget::text::Wrapping::Word),
    ]
    .spacing(9);
    card(content, focused)
}

fn quick_actions_section(app: &App) -> El<'_> {
    let s = app.lang.strings();
    let focused = app.current_row() == StateRow::Tools;
    let fps_enabled = app.daemon_online;
    let content = column![
        card_head(Icon::Hud, theme::ink(theme::TEXT_SECONDARY), s.quick_actions, None),
        row![
            pill_button_sized(
                s.steam_fps_short,
                Message::Ui(UiAction::ToggleSteamFps),
                cursor_kind(focused && app.tool_selected == 0),
                fps_enabled,
                false,
                Length::Fill,
                13.0,
                [6.0, 8.0],
            )
            .cursor(focused && app.tool_selected == 0)
            .activated(glass_view().activated.filter(|_| focused && app.tool_selected == 0)),
            pill_button_sized(
                s.virtual_keyboard,
                Message::Ui(UiAction::OpenVirtualKeyboard),
                cursor_kind(focused && app.tool_selected == 1),
                true,
                false,
                Length::Fill,
                13.0,
                [6.0, 8.0],
            )
            .cursor(focused && app.tool_selected == 1)
            .activated(glass_view().activated.filter(|_| focused && app.tool_selected == 1)),
            pill_button_sized(
                s.screenshot,
                Message::Ui(UiAction::TakeScreenshot),
                cursor_kind(focused && app.tool_selected == 2),
                true,
                false,
                Length::Fill,
                13.0,
                [6.0, 8.0],
            )
            .cursor(focused && app.tool_selected == 2)
            .activated(glass_view().activated.filter(|_| focused && app.tool_selected == 2)),
        ]
        .spacing(theme::CONTROL_GAP)
        .width(Length::Fill),
    ]
    .spacing(10);
    card(content, focused)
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

fn radio_section<'a>(
    lang: Lang,
    kind: Icon,
    title: &'a str,
    state: RadioState,
    focused: bool,
    on_toggle: impl Fn(bool) -> UiAction,
) -> El<'a> {
    let status = radio_status(lang, state);
    let status_color = if !state.available || state.hardware_blocked {
        theme::ink(theme::TEXT_MUTED)
    } else if state.enabled {
        theme::ink(theme::OK)
    } else {
        theme::ink(theme::TEXT_SECONDARY)
    };
    let enabled = state.available && !state.hardware_blocked && !state.busy;
    toggle_card(ToggleCard {
        icon: kind,
        icon_color: if enabled {
            theme::ink(theme::TEXT_SECONDARY)
        } else {
            theme::ink(theme::TEXT_MUTED)
        },
        title,
        status,
        status_color,
        toggled: state.enabled,
        enabled,
        focused,
        on_press: enabled.then_some(Message::Ui(on_toggle(!state.enabled))),
        note: None,
    })
}

fn wifi_section(app: &App) -> El<'_> {
    radio_section(
        app.lang,
        Icon::Wifi,
        "Wi-Fi",
        app.wifi,
        app.current_row() == StateRow::Wifi,
        UiAction::SetWifi,
    )
}

fn bluetooth_section(app: &App) -> El<'_> {
    radio_section(
        app.lang,
        Icon::Bluetooth,
        "Bluetooth",
        app.bluetooth,
        app.current_row() == StateRow::Bluetooth,
        UiAction::SetBluetooth,
    )
}

// ---------------------------------------------------------------------------
// Performance tab sections
// ---------------------------------------------------------------------------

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
    let focused = app.current_row() == StateRow::Preset;
    let body: El<'_> = if app.presets.is_empty() {
        text(s.no_presets)
            .size(13)
            .color(theme::ink(theme::TEXT_SECONDARY))
            .into()
    } else {
        let items: Vec<El<'_>> = app
            .presets
            .iter()
            .enumerate()
            .map(|(index, preset)| {
                let selected = index == app.selected_preset;
                let active = preset.name == app.active_preset;
                let locked = is_builtin_preset(&preset.name);
                let label = preset_button_label(&preset.name, preset.spl, active);
                let text_color = if active {
                    theme::ink(theme::TEXT_PRIMARY)
                } else {
                    theme::ink(theme::TEXT_SECONDARY)
                };
                let pill_inner: El<'_> = if locked {
                    row![
                        icons::icon(Icon::Lock, 12.0, text_color),
                        text(label)
                            .size(13.0)
                            .font(FONT_BOLD)
                            .wrapping(iced::widget::text::Wrapping::None),
                    ]
                    .spacing(5)
                    .align_y(Alignment::Center)
                    .into()
                } else {
                    text(label)
                        .size(13.0)
                        .font(FONT_BOLD)
                        .wrapping(iced::widget::text::Wrapping::None)
                        .into()
                };
                pill_button_content(
                    pill_inner,
                    Message::Ui(UiAction::ApplyPreset(index)),
                    if active {
                        ButtonKind::Selected
                    } else {
                        ButtonKind::Segment
                    },
                    app.daemon_online,
                    (active && !theme::shader_glass()) || (focused && selected),
                    Length::Fill,
                    [6.0, 8.0],
                )
                .into()
            })
            .collect();
        segmented_two_col(items)
    };
    let counter = format!(
        "{}/{}",
        if app.presets.is_empty() {
            0
        } else {
            app.selected_preset.min(app.presets.len() - 1) + 1
        },
        app.presets.len()
    );
    let trailing = if app.auto_save_target_name().is_some() {
        format!("{} • {counter}", s.preset_auto_save)
    } else {
        counter
    };
    card(
        column![
            card_head(
                Icon::Bolt,
                theme::ink(theme::TEXT_SECONDARY),
                s.presets,
                Some(muted_value(trailing)),
            ),
            body,
        ]
        .spacing(9),
        focused,
    )
}

fn tdp_section(app: &App) -> El<'_> {
    let s = app.lang.strings();
    let current_row = app.current_row();
    let card_focused = matches!(
        current_row,
        StateRow::Tdp | StateRow::Spl | StateRow::Sppt | StateRow::Fppt
    );
    let editable = app.can_edit_tdp();
    let (lo, hi) = app.flat_bounds();

    let head = card_head(
        Icon::Bolt,
        theme::ink(theme::TEXT_SECONDARY),
        "TDP",
        Some(value_text(
            format!("{} W", app.watts.spl),
            18.0,
            theme::ink(theme::TEXT_PRIMARY),
        )),
    );

    let locked = app.is_active_preset_locked();
    let mut controls: Vec<El<'_>> = Vec::new();
    if locked {
        controls.push(
            row![
                icons::icon(Icon::Lock, 13.0, theme::ink(theme::WARN)),
                text(app.lang.preset_locked_edit_hint(&app.active_preset))
                    .size(12)
                    .color(theme::ink(theme::WARN))
                    .wrapping(iced::widget::text::Wrapping::Word),
            ]
            .spacing(6)
            .align_y(Alignment::Center)
            .into(),
        );
    }
    if app.daemon_online && app.limits_known && lo < hi {
        let value = app.flat_value();
        controls.push(
            row![
                pill_button_sized(
                    "−",
                    Message::Ui(UiAction::NudgeFlat(-1)),
                    ButtonKind::Secondary,
                    editable,
                    false,
                    Length::Fixed(theme::STEP_BTN_WIDTH),
                    17.0,
                    [0.0, 0.0],
                ),
                liquid_slider_u32(lo, hi, value, 1, editable, |value| {
                    Message::Ui(UiAction::SetFlat(value))
                }),
                pill_button_sized(
                    "+",
                    Message::Ui(UiAction::NudgeFlat(1)),
                    ButtonKind::Secondary,
                    editable,
                    false,
                    Length::Fixed(theme::STEP_BTN_WIDTH),
                    17.0,
                    [0.0, 0.0],
                ),
            ]
            .spacing(theme::CONTROL_GAP)
            .align_y(Alignment::Center)
            .into(),
        );
    } else if !app.daemon_online {
        controls.push(
            text(s.wait_daemon_tdp)
                .size(12.5)
                .color(theme::ink(theme::TEXT_SECONDARY))
                .into(),
        );
    } else {
        controls.push(
            text(app.lang.tdp_range(lo, hi))
                .size(12.5)
                .color(theme::ink(theme::TEXT_SECONDARY))
                .into(),
        );
    }

    let expand_label = if app.tdp_expanded {
        s.tdp_collapse
    } else {
        s.tdp_expand
    };
    controls.push(
        pill_button(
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
            let limit_focused = matches!(
                (index, current_row),
                (0, StateRow::Spl) | (1, StateRow::Sppt) | (2, StateRow::Fppt)
            );
            let (min, max) = app.limit_range(index);
            let current = values[index];
            let limit_head = row![
                text(format!("{name} · {current} W"))
                    .size(13.5)
                    .font(FONT_BOLD)
                    .color(theme::ink(theme::TEXT_PRIMARY)),
                space().width(Length::Fill),
                muted_value(format!("{min}–{max} W")),
            ]
            .align_y(Alignment::Center);
            let mut lines: Vec<El<'_>> = vec![limit_head.into()];
            if app.daemon_online && app.limits_known && min < max {
                lines.push(
                    row![
                        pill_button_sized(
                            "−",
                            Message::Ui(UiAction::NudgeLimit(index, -1)),
                            ButtonKind::Secondary,
                            editable,
                            false,
                            Length::Fixed(theme::STEP_BTN_WIDTH),
                            16.0,
                            [0.0, 0.0],
                        ),
                        liquid_slider_u32(min, max, current, 1, editable, move |value| {
                            Message::Ui(UiAction::SetLimit(index, value))
                        }),
                        pill_button_sized(
                            "+",
                            Message::Ui(UiAction::NudgeLimit(index, 1)),
                            ButtonKind::Secondary,
                            editable,
                            false,
                            Length::Fixed(theme::STEP_BTN_WIDTH),
                            16.0,
                            [0.0, 0.0],
                        ),
                    ]
                    .spacing(theme::CONTROL_GAP)
                    .align_y(Alignment::Center)
                    .into(),
                );
            }
            controls.push(sub_card(column(lines).spacing(8), limit_focused));
        }
    }

    card(
        column![head, column(controls).spacing(theme::CONTROL_GAP)].spacing(10),
        card_focused,
    )
}

fn profile_label(lang: Lang, profile: Profile) -> &'static str {
    let s = lang.strings();
    match profile {
        Profile::LowPower => s.profile_low_power,
        Profile::Balanced => s.profile_balanced,
        Profile::Performance => s.profile_performance,
    }
}

fn profile_section(app: &App) -> El<'_> {
    let s = app.lang.strings();
    let focused = app.current_row() == StateRow::Profile;
    let editable = app.can_edit_profile();
    let buttons: Vec<El<'_>> = Profile::ALL
        .into_iter()
        .map(|profile| {
            pill_button(
                profile_label(app.lang, profile),
                Message::Ui(UiAction::SetProfile(profile)),
                if app.profile == profile {
                    ButtonKind::Selected
                } else {
                    ButtonKind::Segment
                },
                editable,
                Length::Fill,
            )
            .into()
        })
        .collect();
    card(
        column![
            card_head(
                Icon::Gauge,
                theme::ink(theme::TEXT_SECONDARY),
                s.profile_title,
                Some(muted_value(profile_label(app.lang, app.profile))),
            ),
            segmented_row(buttons),
        ]
        .spacing(9),
        focused,
    )
}

fn cpu_boost_section(app: &App) -> El<'_> {
    let s = app.lang.strings();
    let focused = app.current_row() == StateRow::CpuBoost;
    let enabled = app.daemon_online && app.cpu_boost_supported;
    let (status, color) = if !app.cpu_boost_supported {
        (s.unsupported, theme::ink(theme::TEXT_MUTED))
    } else if app.cpu_boost {
        (s.on, theme::ink(theme::OK))
    } else {
        (s.off, theme::ink(theme::TEXT_SECONDARY))
    };
    toggle_card(ToggleCard {
        icon: Icon::Cpu,
        icon_color: if app.cpu_boost_supported {
            theme::ink(theme::TEXT_SECONDARY)
        } else {
            theme::ink(theme::TEXT_MUTED)
        },
        title: s.cpu_boost,
        status: status.to_owned(),
        status_color: color,
        toggled: app.cpu_boost,
        enabled,
        focused,
        on_press: enabled.then_some(Message::Ui(UiAction::SetCpuBoost(!app.cpu_boost))),
        note: None,
    })
}

fn gpu_clock_section(app: &App) -> El<'_> {
    let s = app.lang.strings();
    let current_row = app.current_row();
    let card_focused = matches!(current_row, StateRow::GpuClock | StateRow::GpuClockValue);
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
    let mut lines: Vec<El<'_>> = vec![
        card_head(
            Icon::Cpu,
            if app.gpu_supported {
                theme::ink(theme::TEXT_SECONDARY)
            } else {
                theme::ink(theme::TEXT_MUTED)
            },
            s.gpu_clock,
            Some(muted_value(trailing)),
        ),
        segmented_row(vec![
            pill_button(
                s.auto,
                Message::Ui(UiAction::SetGpuMode(false)),
                if selected_lock {
                    ButtonKind::Segment
                } else {
                    ButtonKind::Selected
                },
                enabled,
                Length::Fill,
            )
            .into(),
            pill_button(
                s.gpu_lock,
                Message::Ui(UiAction::SetGpuMode(true)),
                if selected_lock {
                    ButtonKind::Selected
                } else {
                    ButtonKind::Segment
                },
                enabled,
                Length::Fill,
            )
            .into(),
        ]),
    ];
    if !app.gpu_supported {
        lines.push(
            text(s.gpu_unsupported)
                .size(12.5)
                .color(theme::ink(theme::TEXT_SECONDARY))
                .into(),
        );
    } else if app.gpu_manual && max > 0 && min < max {
        let value = app.gpu_clock_mhz.clamp(min, max);
        let value_focused = current_row == StateRow::GpuClockValue;
        let sub = column![
            row![
                text(format!("{value} MHz"))
                    .size(14)
                    .font(FONT_BOLD)
                    .color(theme::ink(theme::TEXT_PRIMARY)),
                space().width(Length::Fill),
                muted_value(format!("{min}–{max} MHz")),
            ]
            .align_y(Alignment::Center),
            row![
                pill_button_sized(
                    "−100",
                    Message::Ui(UiAction::NudgeGpuClock(-100)),
                    ButtonKind::Secondary,
                    enabled,
                    false,
                    Length::Fixed(theme::STEP_WIDE_WIDTH),
                    12.5,
                    [0.0, 4.0],
                ),
                liquid_slider_u32(min, max, value, 50, enabled, |value| {
                    Message::Ui(UiAction::SetGpuClock(value))
                }),
                pill_button_sized(
                    "+100",
                    Message::Ui(UiAction::NudgeGpuClock(100)),
                    ButtonKind::Secondary,
                    enabled,
                    false,
                    Length::Fixed(theme::STEP_WIDE_WIDTH),
                    12.5,
                    [0.0, 4.0],
                ),
            ]
            .spacing(theme::CONTROL_GAP)
            .align_y(Alignment::Center),
        ]
        .spacing(8);
        lines.push(sub_card(sub, value_focused));
    }
    card(column(lines).spacing(10), card_focused)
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
    let focused = app.current_row() == StateRow::FanMode;
    let enabled = app.daemon_online && app.fan_available;
    let trailing = if app.fan_available {
        fan_mode_label(app.lang, app.fan_mode)
    } else {
        s.unsupported
    };
    let selected_mode = app.selected_fan_mode();
    let mut lines: Vec<El<'_>> = vec![card_head(
        Icon::Fan,
        if app.fan_available {
            theme::ink(theme::TEXT_SECONDARY)
        } else {
            theme::ink(theme::TEXT_MUTED)
        },
        s.fan_curve,
        Some(muted_value(trailing)),
    )];
    if !app.fan_available {
        lines.push(
            text(s.fan_unsupported)
                .size(12.5)
                .color(theme::ink(theme::TEXT_SECONDARY))
                .into(),
        );
    } else {
        let buttons: Vec<El<'_>> = FanMode::ALL
            .into_iter()
            .map(|mode| {
                pill_button(
                    fan_mode_label(app.lang, mode),
                    Message::Ui(UiAction::SetFanMode(mode)),
                    if selected_mode == mode {
                        ButtonKind::Selected
                    } else {
                        ButtonKind::Segment
                    },
                    enabled,
                    Length::Fill,
                )
                .into()
            })
            .collect();
        lines.push(segmented_two_col(buttons));
    }
    card(column(lines).spacing(10), focused)
}

fn fan_chip<'a>(index: usize, point: (u8, u8), selected: bool, enabled: bool) -> El<'a> {
    let content = column![
        text(format!("{}°C", point.0))
            .size(10.5)
            .font(FONT_SEMIBOLD)
            .color(theme::ink(theme::TEXT_SECONDARY))
            .wrapping(iced::widget::text::Wrapping::None),
        text(format!("{}%", point.1))
            .size(13)
            .font(FONT_EXTRABOLD)
            .color(theme::ink(theme::TEXT_PRIMARY))
            .wrapping(iced::widget::text::Wrapping::None),
    ]
    .align_x(Alignment::Center)
    .spacing(1);
    let mut widget = button(
        container(content)
            .width(Length::Fill)
            .height(Length::Fill)
            .center_x(Length::Fill)
            .center_y(Length::Fill),
    )
    .width(Length::Fill)
    .height(Length::Fixed(46.0))
    .padding([2.0, 2.0])
    .style(theme::fan_chip_style(selected, enabled));
    if enabled {
        widget = widget.on_press(Message::Ui(UiAction::SelectFanPoint(index)));
    }
    if !theme::shader_glass() {
        return widget.into();
    }
    Glass::new(widget, theme::RADIUS_FAN_CHIP)
        .material(Material::key_quiet(glass::tone()))
        .pressable(enabled)
        .mark(Mark::Selected, selected && enabled)
        .into()
}

fn fan_curve_section(app: &App) -> El<'_> {
    let s = app.lang.strings();
    let focused = app.current_row() == StateRow::FanCurve;
    let selected = app.fan_selected_point.min(7);
    let editable = app.daemon_online && app.fan_available;
    let (temp, pct) = app.fan_custom[selected];
    let hint_color = if app.fan_editing {
        theme::ink(theme::TEXT_PRIMARY)
    } else {
        theme::ink(theme::TEXT_SECONDARY)
    };
    let hint_text = if app.fan_editing {
        s.fan_edit_active
    } else {
        s.fan_edit_hint
    };

    let row1: Vec<El<'_>> = (0..4)
        .map(|i| fan_chip(i, app.fan_custom[i], i == selected, editable))
        .collect();
    let row2: Vec<El<'_>> = (4..8)
        .map(|i| fan_chip(i, app.fan_custom[i], i == selected, editable))
        .collect();

    let content = column![
        row![
            text(s.fan_custom_title)
                .size(14)
                .font(FONT_BOLD)
                .color(theme::ink(theme::TEXT_PRIMARY)),
            space().width(Length::Fill),
            text(hint_text)
                .size(12)
                .font(FONT_BOLD)
                .color(hint_color)
                .wrapping(iced::widget::text::Wrapping::None),
        ]
        .align_y(Alignment::Center),
        icons::fan_curve_graph(app.fan_custom, selected),
        column![
            row(row1).spacing(6).width(Length::Fill),
            row(row2).spacing(6).width(Length::Fill),
        ]
        .spacing(6),
        row![
            text(app.lang.fan_point_status(selected + 1, temp, pct))
                .size(13)
                .font(FONT_BOLD)
                .color(theme::ink(theme::TEXT_PRIMARY)),
            space().width(Length::Fill),
            muted_value(s.fan_custom_hint),
        ]
        .align_y(Alignment::Center),
        liquid_slider_u8(FAN_MIN_PCT, 100, pct, 5, editable, move |value| {
            Message::Ui(UiAction::SetFanPoint(selected, value))
        }),
    ]
    .spacing(10);
    card(content, focused)
}

fn actions_section(app: &App) -> El<'_> {
    let s = app.lang.strings();
    let actions_focused = app.current_row() == StateRow::PresetActions;
    let reset_focused = app.current_row() == StateRow::ResetPresets;

    let selected_locked = app.is_selected_preset_locked();
    let add_enabled = app.daemon_online && app.presets.len() < MAX_PRESETS;
    let delete_enabled = app.daemon_online && app.presets.len() > 1 && !selected_locked;
    let preset_actions = card(
        row![
            pill_button(
                s.add_preset,
                Message::Ui(UiAction::AddPreset),
                cursor_kind(actions_focused && app.preset_action_selected == 0),
                add_enabled,
                Length::Fill,
            )
            .cursor(actions_focused && app.preset_action_selected == 0)
            .activated(
                glass_view()
                    .activated
                    .filter(|_| actions_focused && app.preset_action_selected == 0),
            ),
            pill_button_sized(
                if app.confirm_delete.is_some() {
                    s.delete_preset_confirm
                } else {
                    s.delete_preset
                },
                Message::Ui(UiAction::DeletePreset),
                ButtonKind::Danger,
                delete_enabled,
                actions_focused && app.preset_action_selected == 1,
                Length::Fill,
                13.0,
                [6.0, 8.0],
            ),
        ]
        .spacing(theme::CONTROL_GAP)
        .width(Length::Fill),
        actions_focused,
    );

    let reset_card = card(
        column![
            card_head(
                Icon::Refresh,
                if app.confirm_reset_presets {
                    theme::ink(theme::WARN)
                } else {
                    theme::ink(theme::TEXT_SECONDARY)
                },
                s.reset_presets_title,
                None,
            ),
            text(s.reset_presets_hint)
                .size(11.5)
                .color(theme::ink(theme::TEXT_SECONDARY))
                .wrapping(iced::widget::text::Wrapping::Word),
            pill_button_sized(
                if app.confirm_reset_presets {
                    s.reset_presets_confirm
                } else {
                    s.reset_presets_action
                },
                Message::Ui(UiAction::ResetDefaultPresets),
                if app.confirm_reset_presets {
                    ButtonKind::Danger
                } else {
                    ButtonKind::Secondary
                },
                app.daemon_online,
                reset_focused,
                Length::Fill,
                13.0,
                [6.0, 10.0],
            ),
        ]
        .spacing(8),
        reset_focused,
    );

    column![preset_actions, reset_card]
        .spacing(theme::CARD_GAP)
        .into()
}

// ---------------------------------------------------------------------------
// System tab sections
// ---------------------------------------------------------------------------

fn charge_section(app: &App) -> El<'_> {
    let s = app.lang.strings();
    let focused = app.current_row() == StateRow::Charge;
    let supported = app.charge_limit != 0;
    let enabled = app.daemon_online && supported;
    let percent = app
        .charge_limit
        .clamp(*CHARGE_LIMIT_RANGE.start(), *CHARGE_LIMIT_RANGE.end());
    let body: El<'_> = if !supported && app.daemon_online {
        text(s.charge_unsupported)
            .size(12.5)
            .color(theme::ink(theme::TEXT_SECONDARY))
            .into()
    } else {
        liquid_slider_u8(
            *CHARGE_LIMIT_RANGE.start(),
            *CHARGE_LIMIT_RANGE.end(),
            percent,
            CHARGE_STEP,
            enabled,
            |value| Message::Ui(UiAction::SetCharge(value)),
        )
    };
    let trailing = if supported {
        format!("{}%", app.charge_limit)
    } else {
        "—".to_owned()
    };
    card(
        column![
            card_head(
                Icon::Battery,
                if supported {
                    theme::ink(theme::TEXT_SECONDARY)
                } else {
                    theme::ink(theme::TEXT_MUTED)
                },
                s.charge_limit,
                Some(value_text(trailing, 15.0, theme::ink(theme::TEXT_PRIMARY))),
            ),
            body,
        ]
        .spacing(10),
        focused,
    )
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
    let source = match app.ac_on {
        1 => s.ac_source_ac,
        0 => s.ac_source_battery,
        _ => s.ac_source_unknown,
    };
    let policy_card = toggle_card(ToggleCard {
        icon: Icon::Bolt,
        icon_color: if enabled {
            theme::ink(theme::TEXT_SECONDARY)
        } else {
            theme::ink(theme::TEXT_MUTED)
        },
        title: s.ac_policy_title,
        status: source.to_owned(),
        status_color: theme::ink(theme::TEXT_SECONDARY),
        toggled: app.ac_enabled,
        enabled,
        focused: app.current_row() == StateRow::AcPolicy,
        on_press: enabled.then_some(Message::Ui(UiAction::SetAcEnabled(!app.ac_enabled))),
        note: None,
    });
    let ac_value = ac_preset_label(app.lang, &app.ac_preset);
    let ac_label = truncate_label(&app.lang.when_on_ac(&ac_value), 36);
    let ac_card = card(
        column![
            row![
                text(s.ac_source_ac)
                    .size(14)
                    .font(FONT_BOLD)
                    .color(theme::ink(theme::TEXT_PRIMARY)),
                space().width(Length::Fill),
                muted_value(ac_value),
            ]
            .align_y(Alignment::Center),
            pill_button(
                ac_label,
                Message::Ui(UiAction::CycleAcPreset(true, 1)),
                ButtonKind::Secondary,
                enabled,
                Length::Fill,
            ),
        ]
        .spacing(8),
        app.current_row() == StateRow::AcPreset,
    );
    let bat_value = ac_preset_label(app.lang, &app.battery_preset);
    let bat_label = truncate_label(&app.lang.when_on_battery(&bat_value), 36);
    let battery_card = card(
        column![
            row![
                text(s.ac_source_battery)
                    .size(14)
                    .font(FONT_BOLD)
                    .color(theme::ink(theme::TEXT_PRIMARY)),
                space().width(Length::Fill),
                muted_value(bat_value),
            ]
            .align_y(Alignment::Center),
            pill_button(
                bat_label,
                Message::Ui(UiAction::CycleAcPreset(false, 1)),
                ButtonKind::Secondary,
                enabled,
                Length::Fill,
            ),
        ]
        .spacing(8),
        app.current_row() == StateRow::BatteryPreset,
    );
    column![policy_card, ac_card, battery_card]
        .spacing(theme::CARD_GAP)
        .into()
}

fn screen_section(app: &App) -> El<'_> {
    let s = app.lang.strings();
    let focused = app.current_row() == StateRow::Screen;
    let options = app.screen_options();
    let buttons: Vec<El<'_>> = options
        .iter()
        .map(|option| {
            let label = match option {
                ScreenPref::Handheld => s.screen_handheld.to_owned(),
                ScreenPref::Active => s.screen_active.to_owned(),
                ScreenPref::Named(name) => truncate_label(name, 16),
            };
            pill_button(
                label,
                Message::Ui(UiAction::SetScreen(option.clone())),
                if app.screen == *option {
                    ButtonKind::Selected
                } else {
                    ButtonKind::Segment
                },
                true,
                Length::Fill,
            )
            .into()
        })
        .collect();
    let grid: El<'_> = if buttons.len() <= 3 {
        segmented_row(buttons)
    } else {
        segmented_two_col(buttons)
    };
    card(
        column![
            card_head(
                Icon::Display,
                theme::ink(theme::TEXT_SECONDARY),
                s.screen_title,
                Some(muted_value(s.screen_hint)),
            ),
            grid,
        ]
        .spacing(9),
        focused,
    )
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

fn u32_to_color(hex: u32) -> Color {
    Color::from_rgb8(
        ((hex >> 16) & 0xFF) as u8,
        ((hex >> 8) & 0xFF) as u8,
        (hex & 0xFF) as u8,
    )
}

fn rgb_section(app: &App) -> El<'_> {
    let s = app.lang.strings();
    let focused = app.current_row() == StateRow::Rgb;
    if !app.rgb_available {
        return card(
            column![
                card_head(Icon::Rgb, theme::ink(theme::TEXT_MUTED), s.rgb_title, None),
                text(if app.daemon_online {
                    s.rgb_missing
                } else {
                    s.wait_daemon
                })
                .size(12.5)
                .color(theme::ink(theme::TEXT_SECONDARY)),
            ]
            .spacing(6),
            focused,
        );
    }
    let enabled = app.daemon_online;
    let ring_color = if app.rgb_enabled {
        u32_to_color(app.rgb_color)
    } else {
        theme::ink(theme::TEXT_MUTED)
    };
    toggle_card(ToggleCard {
        icon: Icon::Rgb,
        icon_color: ring_color,
        title: s.rgb_title,
        status: if app.rgb_enabled { s.on } else { s.off }.to_owned(),
        status_color: if app.rgb_enabled {
            theme::ink(theme::OK)
        } else {
            theme::ink(theme::TEXT_SECONDARY)
        },
        toggled: app.rgb_enabled,
        enabled,
        focused,
        on_press: enabled.then_some(Message::Ui(UiAction::SetRgbEnabled(!app.rgb_enabled))),
        note: None,
    })
}

fn rgb_effect_section(app: &App) -> El<'_> {
    let s = app.lang.strings();
    let focused = app.current_row() == StateRow::RgbEffect;
    let enabled = app.daemon_online && app.rgb_available;
    let buttons: Vec<El<'_>> = s
        .rgb_effects
        .iter()
        .enumerate()
        .map(|(idx, label)| {
            let effect = idx as u8;
            pill_button(
                *label,
                Message::Ui(UiAction::SetRgbEffect(effect)),
                if app.rgb_effect == effect {
                    ButtonKind::Selected
                } else {
                    ButtonKind::Segment
                },
                enabled,
                Length::Fill,
            )
            .into()
        })
        .collect();
    let mut content = column![
        text(s.rgb_effect_title)
            .size(13.5)
            .font(FONT_SEMIBOLD)
            .color(theme::ink(theme::TEXT_PRIMARY)),
        segmented_two_col(buttons),
    ]
    .spacing(9);
    if app.rgb_effect_is_battery() {
        let levels = app.rgb_battery_levels();
        content = content.push(
            text(
                app.lang
                    .rgb_battery_summary(levels.green_at, levels.blue_at, levels.yellow_at),
            )
            .size(12)
            .color(theme::ink(theme::TEXT_SECONDARY))
            .wrapping(iced::widget::text::Wrapping::Word),
        );
    }
    card(content, focused)
}

fn rgb_color_section(app: &App) -> El<'_> {
    let s = app.lang.strings();
    let focused = app.current_row() == StateRow::RgbColor;
    let enabled = app.daemon_online && app.rgb_available;
    let buttons: Vec<El<'_>> = RGB_PRESET_COLORS
        .iter()
        .map(|&color| {
            let selected = app.rgb_color == color;
            let kind = if selected {
                ButtonKind::Selected
            } else {
                ButtonKind::Segment
            };
            let content = row![
                container(space())
                    .width(Length::Fixed(12.0))
                    .height(Length::Fixed(12.0))
                    .style(theme::swatch_style(u32_to_color(color))),
                text(rgb_color_label(app.lang, color))
                    .size(12.5)
                    .font(FONT_SEMIBOLD)
                    .color(theme::button_text_color(kind, enabled))
                    .wrapping(iced::widget::text::Wrapping::None),
            ]
            .spacing(6)
            .align_y(Alignment::Center);
            pill_button_content(
                content,
                Message::Ui(UiAction::SetRgbColor(color)),
                kind,
                enabled,
                false,
                Length::Fill,
                [6.0, 6.0],
            )
            .into()
        })
        .collect();
    card(
        column![
            row![
                text(s.rgb_color_title)
                    .size(13.5)
                    .font(FONT_SEMIBOLD)
                    .color(theme::ink(theme::TEXT_PRIMARY)),
                space().width(Length::Fill),
                muted_value(rgb_color_label(app.lang, app.rgb_color)),
            ]
            .align_y(Alignment::Center),
            segmented_three_col(buttons),
        ]
        .spacing(9),
        focused,
    )
}

fn rgb_battery_level_section(app: &App, channel: u8) -> El<'_> {
    let s = app.lang.strings();
    let levels = app.rgb_battery_levels();
    let enabled = app.daemon_online && app.rgb_available;
    let (row, color_label, color, value, min, max, action): (
        StateRow,
        &str,
        u32,
        u8,
        u8,
        u8,
        fn(u8) -> UiAction,
    ) = match channel {
        0 => (
            StateRow::RgbBatteryGreen,
            s.rgb_color_green,
            RGB_BATTERY_GREEN,
            levels.green_at,
            levels.blue_at + 1,
            100,
            UiAction::SetRgbBatteryGreen,
        ),
        1 => (
            StateRow::RgbBatteryBlue,
            s.rgb_color_blue,
            RGB_BATTERY_BLUE,
            levels.blue_at,
            levels.yellow_at + 1,
            levels.green_at - 1,
            UiAction::SetRgbBatteryBlue,
        ),
        _ => (
            StateRow::RgbBatteryYellow,
            s.rgb_color_yellow,
            RGB_BATTERY_YELLOW,
            levels.yellow_at,
            1,
            levels.blue_at - 1,
            UiAction::SetRgbBatteryYellow,
        ),
    };
    let focused = app.current_row() == row;
    card(
        column![
            row![
                row![
                    container(space())
                        .width(Length::Fixed(12.0))
                        .height(Length::Fixed(12.0))
                        .style(theme::swatch_style(u32_to_color(color))),
                    text(color_label)
                        .size(14)
                        .font(FONT_BOLD)
                        .color(theme::ink(theme::TEXT_PRIMARY)),
                ]
                .spacing(6)
                .align_y(Alignment::Center),
                space().width(Length::Fill),
                value_text(format!("≥ {value}%"), 15.0, theme::ink(theme::TEXT_PRIMARY)),
            ]
            .align_y(Alignment::Center),
            liquid_slider_u8(min, max, value, 1, enabled, move |next| {
                Message::Ui(action(next))
            }),
        ]
        .spacing(10),
        focused,
    )
}

fn rgb_brightness_section(app: &App) -> El<'_> {
    let s = app.lang.strings();
    let focused = app.current_row() == StateRow::RgbBrightness;
    let percent = app.rgb_brightness.clamp(1, 100);
    card(
        column![
            row![
                text(s.rgb_brightness)
                    .size(14)
                    .font(FONT_BOLD)
                    .color(theme::ink(theme::TEXT_PRIMARY)),
                space().width(Length::Fill),
                value_text(format!("{percent}%"), 15.0, theme::ink(theme::TEXT_PRIMARY)),
            ]
            .align_y(Alignment::Center),
            liquid_slider_u8(
                1,
                100,
                percent,
                1,
                app.daemon_online && app.rgb_available,
                |value| { Message::Ui(UiAction::SetRgbBrightness(value)) }
            ),
        ]
        .spacing(10),
        focused,
    )
}

#[allow(clippy::too_many_arguments)]
fn firmware_section<'a>(
    lang: Lang,
    kind: Icon,
    title: &'a str,
    supported: bool,
    value: bool,
    daemon_online: bool,
    focused: bool,
    action: impl Fn(bool) -> UiAction,
) -> El<'a> {
    let s = lang.strings();
    let enabled = daemon_online && supported;
    let (status, color) = if !supported {
        (s.unsupported, theme::ink(theme::TEXT_MUTED))
    } else if value {
        (s.on, theme::ink(theme::OK))
    } else {
        (s.off, theme::ink(theme::TEXT_SECONDARY))
    };
    toggle_card(ToggleCard {
        icon: kind,
        icon_color: if supported {
            theme::ink(theme::TEXT_SECONDARY)
        } else {
            theme::ink(theme::TEXT_MUTED)
        },
        title,
        status: status.to_owned(),
        status_color: color,
        toggled: value,
        enabled,
        focused,
        on_press: enabled.then_some(Message::Ui(action(!value))),
        note: None,
    })
}

fn boot_sound_section(app: &App) -> El<'_> {
    firmware_section(
        app.lang,
        Icon::Volume,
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
        Icon::Battery,
        app.lang.strings().mcu_powersave,
        app.mcu_powersave_supported,
        app.mcu_powersave,
        app.daemon_online,
        app.current_row() == StateRow::McuPowersave,
        UiAction::SetMcuPowersave,
    )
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
    let focused = app.current_row() == StateRow::Power;
    let enabled = app.daemon_online && app.power_allowed && !app.power_busy;
    let buttons: Vec<El<'_>> = PowerAction::ALL
        .into_iter()
        .map(|action| {
            let selected = app.power_choice == action;
            let kind = if action == PowerAction::PowerOff {
                ButtonKind::Danger
            } else if selected {
                ButtonKind::Selected
            } else {
                ButtonKind::Segment
            };
            pill_button_sized(
                power_label(app.lang, action),
                Message::Ui(UiAction::PowerPress(action)),
                kind,
                enabled,
                selected && action == PowerAction::PowerOff,
                Length::Fill,
                12.5,
                [6.0, 6.0],
            )
            .into()
        })
        .collect();
    let now = Instant::now();
    let mut body: Vec<El<'_>> = vec![
        card_head(
            Icon::Power,
            theme::ink(theme::DANGER),
            s.power_title,
            Some(muted_value(power_label(app.lang, app.power_choice))),
        ),
        segmented_row(buttons),
    ];
    if let Some(error) = &app.power_error {
        body.push(status_banner(
            app.lang.power_error(error),
            BannerKind::Danger,
        ));
    }
    if let Some(action) = app.power_confirmation(now) {
        let mut warn_lines: Vec<El<'_>> = vec![
            text(app.lang.power_confirm(power_label(app.lang, action)))
                .size(13)
                .font(FONT_BOLD)
                .color(theme::ink(theme::TEXT_PRIMARY))
                .into(),
        ];
        for line in app.power_inhibitor_lines(now) {
            warn_lines.push(
                text(format!("• {line}"))
                    .size(12)
                    .color(theme::ink(theme::TEXT_SECONDARY))
                    .into(),
            );
        }
        body.push(
            container(column(warn_lines).spacing(4))
                .width(Length::Fill)
                .padding([10.0, 13.0])
                .style(theme::banner_style(BannerKind::Danger))
                .into(),
        );
    }
    if app.power_updating(now) {
        let warning = match app.power_choice {
            PowerAction::Suspend => s.power_updating_suspend,
            PowerAction::Reboot => s.power_updating_reboot,
            PowerAction::PowerOff => s.power_updating_off,
        };
        body.push(status_banner(warning.to_owned(), BannerKind::Danger));
    }
    card(column(body).spacing(10), focused)
}

fn metric_tile<'a>(label: &'a str, value: String) -> El<'a> {
    container(
        column![
            text(label)
                .size(11.5)
                .font(FONT_SEMIBOLD)
                .color(theme::ink(theme::TEXT_SECONDARY)),
            text(value)
                .size(14.5)
                .font(FONT_EXTRABOLD)
                .color(theme::ink(theme::TEXT_PRIMARY))
                .wrapping(iced::widget::text::Wrapping::Word),
        ]
        .spacing(3),
    )
    .width(Length::Fill)
    .padding([10.0, 12.0])
    .style(theme::metric_tile_style)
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

#[cfg(test)]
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

fn telemetry_section(app: &App) -> El<'_> {
    let s = app.lang.strings();
    let trailing = if app.telemetry_seen {
        s.telemetry_interval
    } else {
        s.telemetry_reading
    };
    let content = column![
        row![
            text(s.telemetry_title)
                .size(14.5)
                .font(FONT_BOLD)
                .color(theme::ink(theme::TEXT_PRIMARY)),
            space().width(Length::Fill),
            muted_value(trailing),
        ]
        .align_y(Alignment::Center),
        row![
            metric_tile(s.metric_power, fmt_watts(app.telemetry.apu_watts)),
            metric_tile(s.metric_temp, fmt_temp(app.telemetry.temp_c)),
        ]
        .spacing(theme::CONTROL_GAP),
        row![
            metric_tile(s.metric_battery, fmt_battery(app)),
            metric_tile(s.metric_fan, fmt_fan(app)),
        ]
        .spacing(theme::CONTROL_GAP),
    ]
    .spacing(10);
    card(content, false)
}

// ---------------------------------------------------------------------------
// Sheet footer
// ---------------------------------------------------------------------------

const FOOTER_STATUS_MAX_CHARS: usize = 60;

fn dynamic_footer_hint(app: &App) -> &'static str {
    let s = app.lang.strings();
    match app.current_row() {
        StateRow::Brightness
        | StateRow::RgbBrightness
        | StateRow::RgbBatteryGreen
        | StateRow::RgbBatteryBlue
        | StateRow::RgbBatteryYellow
        | StateRow::Charge => s.hint_slider_pct,
        StateRow::Volume => s.hint_volume,
        StateRow::Tdp => {
            if app.is_active_preset_locked() {
                s.hint_tdp_locked
            } else {
                s.hint_tdp
            }
        }
        StateRow::Spl | StateRow::Sppt | StateRow::Fppt => s.hint_watts,
        StateRow::GpuClockValue => s.hint_gpu_clock,
        StateRow::FanCurve => {
            if app.fan_editing {
                s.hint_fan_edit
            } else {
                s.hint_fan_point
            }
        }
        StateRow::Wifi
        | StateRow::Bluetooth
        | StateRow::MicMute
        | StateRow::CpuBoost
        | StateRow::Rgb
        | StateRow::BootSound
        | StateRow::McuPowersave
        | StateRow::AcPolicy => s.hint_toggle,
        StateRow::Tools | StateRow::PresetActions | StateRow::RotationConfirm => s.hint_action,
        StateRow::Power => s.hint_power,
        StateRow::ResetPresets => s.hint_reset,
        StateRow::Preset
        | StateRow::Profile
        | StateRow::InputMode
        | StateRow::RefreshRate
        | StateRow::Vrr
        | StateRow::Rotation
        | StateRow::Screen
        | StateRow::AudioOutput
        | StateRow::GpuClock
        | StateRow::FanMode
        | StateRow::RgbEffect
        | StateRow::RgbColor
        | StateRow::AcPreset
        | StateRow::BatteryPreset => s.hint_switch,
    }
}

/// What is wrong with the gamepad, if anything: a working one needs no words.
fn gamepad_problem(lang: Lang, status: &GamepadStatus) -> Option<String> {
    match status {
        GamepadStatus::Unavailable(reason) => Some(truncate_label(
            &lang.gamepad_unavailable(reason),
            FOOTER_STATUS_MAX_CHARS,
        )),
        GamepadStatus::Pending | GamepadStatus::Ready => None,
    }
}

/// Splits a hint into the buttons it names and what they do.
fn hint_parts(part: &str) -> (Option<&str>, &str) {
    let (key, action) = part.split_once(' ').unwrap_or((part, ""));
    let is_key = matches!(key, "A" | "B" | "LB/RB") || key.chars().all(|c| "←→↑↓".contains(c));
    if is_key { (Some(key), action) } else { (None, part) }
}

fn hint_chip<'a>(part: &'a str) -> El<'a> {
    let (key, action) = hint_parts(part);
    let mut chip = row![].spacing(5).align_y(Alignment::Center);
    if let Some(key) = key {
        let ink = theme::ink(theme::TEXT_SECONDARY);
        let badge: El<'a> = match key {
            "←→" | "↑↓" => icons::arrow_pair(key == "↑↓", ink),
            key => text(key)
                .size(10.5)
                .font(FONT_SEMIBOLD)
                .color(ink)
                .wrapping(iced::widget::text::Wrapping::None)
                .into(),
        };
        chip = chip.push(
            container(badge)
                .height(Length::Fixed(17.0))
                .align_y(Alignment::Center)
                .padding([0.0, 5.0])
                .style(theme::bumper_hint_style),
        );
    }
    chip.push(
        text(action)
            .size(11.0)
            .font(FONT_MEDIUM)
            .color(theme::ink(theme::TEXT_SECONDARY))
            .wrapping(iced::widget::text::Wrapping::None),
    )
    .into()
}

fn blade_footer(app: &App) -> El<'_> {
    let chips = dynamic_footer_hint(app).split("•").map(|part| hint_chip(part.trim()));
    let hints = row(chips).spacing(12).align_y(Alignment::Center).wrap().vertical_spacing(4);
    let mut content = column![].spacing(5).padding(theme::FOOTER_PAD).width(Length::Fill);
    if let Some(problem) = gamepad_problem(app.lang, &app.gamepad_status) {
        let color = theme::ink(theme::WARN);
        content = content.push(
            row![
                container(space())
                    .width(Length::Fixed(6.0))
                    .height(Length::Fixed(6.0))
                    .style(theme::dot_style(color)),
                text(problem)
                    .size(11.0)
                    .font(FONT_MEDIUM)
                    .color(color)
                    .wrapping(iced::widget::text::Wrapping::None),
            ]
            .spacing(6)
            .align_y(Alignment::Center),
        );
    }
    content.push(hints).into()
}

// ---------------------------------------------------------------------------
// Top-level view
// ---------------------------------------------------------------------------

pub fn view(ui: &Ui) -> El<'_> {
    let fx = ui.anim.fx();
    VIEW_FX.with(|cell| cell.set(fx));
    let shader_active = fx.is_gpu;
    theme::set_shader_glass(shader_active);
    surface::set_backdrop(ui.backdrop.clone());
    GLASS_VIEW.with(|cell| {
        cell.set(GlassView {
            revision: ui.revision,
            activated: ui.activated,
            // Groups of different tabs never share a highlight.
            scope: (ui.app.tab as u64 + 1) << 16,
        });
    });
    let glass_scene = build_glass_scene(ui, shader_active);

    let app = &ui.app;
    let s = app.lang.strings();
    let mut items: Vec<El<'_>> = Vec::new();
    let page_fade = ui.anim.page_fade.value.clamp(0.0, 1.0);
    surface::set_fade(page_fade);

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
        items.push(status_banner(
            format!("{title}: {percent}%{time}"),
            if severe {
                BannerKind::Danger
            } else {
                BannerKind::Warn
            },
        ));
    }
    if let Some(error) = &app.daemon_error {
        items.push(status_banner(
            app.lang.daemon_offline_error(error),
            BannerKind::Danger,
        ));
    } else if !app.daemon_online && ui.slow_connect {
        items.push(status_banner(
            s.daemon_connecting.to_owned(),
            BannerKind::Warn,
        ));
    }
    if let Some(notice) = &app.notice {
        items.push(status_banner(notice.clone(), BannerKind::Warn));
    }

    match app.tab {
        Tab::Quick => {
            items.push(section_header(s.sec_control));
            items.push(input_mode_section(app));
            items.push(quick_actions_section(app));
            items.push(section_header(s.sec_essentials));
            items.push(brightness_section(app));
            items.push(volume_section(app));
            items.push(section_header(s.sec_wireless));
            items.push(wifi_section(app));
            items.push(bluetooth_section(app));
        }
        Tab::Performance => {
            items.push(section_header(s.sec_presets));
            items.push(preset_section(app));
            items.push(section_header(s.sec_power_thermal));
            items.push(tdp_section(app));
            items.push(profile_section(app));
            items.push(cpu_boost_section(app));
            items.push(gpu_clock_section(app));
            items.push(fan_mode_section(app));
            if app.fan_mode == FanMode::Custom && app.fan_available {
                items.push(fan_curve_section(app));
            }
            items.push(section_header(s.sec_custom_presets));
            items.push(actions_section(app));
        }
        Tab::Media => {
            items.push(section_header(s.sec_display));
            items.push(refresh_rate_section(app));
            items.push(vrr_section(app));
            items.push(rotation_section(app));
            if app.display.rotation_pending {
                items.push(rotation_confirm_section(app));
            }
            items.push(screen_section(app));
            items.push(section_header(s.sec_audio));
            items.push(audio_output_section(app));
            items.push(mic_section(app));
        }
        Tab::Rgb => {
            items.push(rgb_section(app));
            if app.rgb_available && app.rgb_enabled {
                items.push(rgb_effect_section(app));
                if app.rgb_effect_uses_color() {
                    items.push(rgb_color_section(app));
                } else if app.rgb_effect_is_battery() {
                    items.push(rgb_battery_level_section(app, 0));
                    items.push(rgb_battery_level_section(app, 1));
                    items.push(rgb_battery_level_section(app, 2));
                }
                items.push(rgb_brightness_section(app));
            }
        }
        Tab::Power => {
            items.push(section_header(s.sec_session));
            items.push(power_section(app));
            items.push(section_header(s.sec_battery));
            items.push(charge_section(app));
            items.push(ac_policy_section(app));
        }
        Tab::System => {
            items.push(section_header(s.sec_hardware));
            items.push(boot_sound_section(app));
            items.push(mcu_powersave_section(app));
            items.push(section_header(s.sec_telemetry));
            items.push(telemetry_section(app));
        }
    }

    let has_many_items = items.len() >= 6;
    let scroll_content = column(items)
        .spacing(theme::CARD_GAP)
        .padding(theme::SCROLL_PAD)
        .width(Length::Fill);

    let scroll_content: El<'_> = if shader_active {
        highlight_group(
            scroll_content.into(),
            Mark::Focus,
            Material::halo(glass::tone()),
            (app.tab as u64 + 1) << 16,
        )
    } else {
        scroll_content.into()
    };

    surface::set_fade(1.0);

    let scrolling = scrollable(Fade::new(scroll_content, page_fade))
        .id(SCROLL_ID)
        .width(Length::Fill)
        .height(Length::Fill)
        .on_scroll(Message::Scrolled)
        .style(theme::scrollable_style)
        .direction(scrollable::Direction::Vertical(
            scrollable::Scrollbar::new().width(5.0).scroller_width(5.0),
        ));

    // Soft top/bottom edge fades when scrolled content overflows.
    let top_fade = ui.anim.scroll.top_fade();
    let bot_fade = if ui.anim.scroll.viewport_height <= 0.0 && has_many_items {
        1.0
    } else {
        ui.anim.scroll.bottom_fade()
    };
    let fade_stack: El<'_> = {
        let mut layers: Vec<El<'_>> = vec![scrolling.into()];
        if top_fade > 0.02 {
            layers.push(
                container(space())
                    .width(Length::Fill)
                    .height(Length::Fixed(18.0))
                    .style(theme::edge_fade_style(true, top_fade, fx.blur_active))
                    .into(),
            );
        }
        if bot_fade > 0.02 {
            layers.push(
                container(
                    container(space())
                        .width(Length::Fill)
                        .height(Length::Fixed(22.0))
                        .style(theme::edge_fade_style(false, bot_fade, fx.blur_active)),
                )
                .width(Length::Fill)
                .height(Length::Fill)
                .align_y(Alignment::End)
                .into(),
            );
        }
        stack(layers)
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    };

    let sheet_inner = container(
        column![
            blade_header(app, ui.slow_connect),
            horizontal_divider(),
            fade_stack,
            horizontal_divider(),
            blade_footer(app),
        ]
        .width(Length::Fill)
        .height(Length::Fill),
    )
    .width(Length::Fill)
    .height(Length::Fill)
    .style(move |theme: &Theme| {
        if shader_active {
            theme::sheet_inner_shader_style(theme)
        } else {
            theme::sheet_inner_style(fx.blur_active)(theme)
        }
    });

    let sheet_layered: El<'_> = if shader_active {
        sheet_inner.into()
    } else {
        stack![
            sheet_inner,
            PassiveOverlay::new(icons::glass_specular_rim(theme::RADIUS_SHEET)),
        ]
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
    };

    let sheet = container(sheet_layered)
        .width(Length::Fill)
        .max_width(theme::SHEET_WIDTH)
        .height(Length::Fill)
        .style(theme::rim_style(theme::RADIUS_SHEET, fx.is_gpu));

    let rail = nav_rail(app, ui.anim.tab_indicator.value, shader_active);
    VIEW_FX.with(|cell| cell.set(ViewFx::default()));

    let dock = row![rail, sheet]
        .spacing(theme::BLADE_GAP)
        .width(Length::Fixed(theme::PANEL_WIDTH))
        .height(Length::Fill);

    let outer_pad = if fx.is_gpu {
        Padding {
            top: theme::SHADOW_PAD_TOP,
            right: theme::SHADOW_PAD_RIGHT,
            bottom: theme::SHADOW_PAD_BOTTOM,
            left: theme::SHADOW_PAD_LEFT,
        }
    } else {
        Padding::ZERO
    };

    let root: El<'_> = container(dock)
        .width(Length::Fill)
        .height(Length::Fill)
        .padding(outer_pad)
        .align_x(Alignment::End)
        .style(|_theme| container::Style {
            background: None,
            text_color: Some(theme::ink(theme::TEXT_PRIMARY)),
            ..container::Style::default()
        })
        .into();

    if shader_active {
        let surface = stack![glass::glass_layer::<Message>(glass_scene), root]
            .width(Length::Fill)
            .height(Length::Fill);
        Slide::new(surface, iced::Vector::new(ui.anim.slide_px(), 0.0)).into()
    } else {
        root
    }
}

fn build_glass_scene(ui: &Ui, shader_active: bool) -> GlassScene {
    let w = if ui.surface_w > 1.0 {
        ui.surface_w
    } else {
        theme::LAYER_SURFACE_WIDTH as f32
    };
    let h = if ui.surface_h > 1.0 {
        ui.surface_h
    } else {
        720.0
    };
    let mut scene = GlassScene::new();
    scene.backdrop = ui.backdrop.clone();
    if !shader_active {
        return scene;
    }

    // Laid out at rest; the whole surface slides.
    let regions = BladeRegions { slide_x: 0, ..ui.blade_regions() };
    let (rail, sheet) = regions.rects(w.round().max(1.0) as u32, h.round().max(1.0) as u32);
    let panel = Material {
        shadow: 0.30,
        shadow_soft: 20.0,
        shadow_dy: 8.0,
        ..Material::panel(glass::tone())
    };
    for (rect, radius) in [(rail, theme::RADIUS_RAIL), (sheet, theme::RADIUS_SHEET)] {
        let area = Area::new(
            rect.x as f32,
            rect.y as f32,
            (rect.w as f32).max(1.0),
            (rect.h as f32).max(1.0),
        );
        scene.push(GlassShape::new(area, radius, panel));
    }
    scene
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
        .style(layer_style)
        .subscription(subscription)
        .window(iced::window::Settings {
            size: iced::Size::new(theme::PANEL_WIDTH, 720.0),
            resizable: true,
            decorations: true,
            transparent: true,
            exit_on_close_request: false,
            ..iced::window::Settings::default()
        })
        .run()
        .map_err(|error| error.to_string())
}

/// Layer-shell entry point for Wayland compositors other than GNOME.
pub fn run_layer_shell(target: Option<String>) -> Result<(), String> {
    layer_host::run(layer_host::HostConfig {
        namespace: "deckpanel-ui",
        target_screen: target,
        boot: || {
            let mut ui = Ui::new_layer_shell();
            ui.layer_shell_mode = true;
            ui
        },
        update,
        view,
        subscription,
        style: layer_style,
        regions: Ui::blade_regions,
        scroll_bounds: Ui::scroll_bounds,
        is_animating: |ui: &Ui| ui.anim.is_animating(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changing_tab_leaves_the_new_page_at_rest() {
        let mut ui = Ui::new_with_gpu(true);
        ui.anim.scroll.sync_viewport(0.0, 1200.0, 400.0);
        let _ = update(&mut ui, Message::Pad(NavAction::Down));
        let _ = update(&mut ui, Message::Pad(NavAction::Enter));
        ui.anim.scroll.jump_to(300.0);
        let _ = update(&mut ui, Message::Pad(NavAction::NextTab));
        assert_eq!(ui.app.selected_row, 0);
        assert_eq!(ui.anim.scroll.current, 0.0);
        assert!(!ui.anim.scroll.is_animating());
        assert!(ui.anim.focus_pulse.is_settled());
        assert!(ui.activated.is_none(), "no press carries over");
        assert!(!ui.anim.tab_indicator.is_settled(), "only the rail moves");
        assert!(!ui.anim.page_fade.is_settled(), "the page dissolves in");
    }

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
        assert_eq!(Tab::Performance.rail_label(Lang::En), "Perf");
        assert_eq!(Tab::Performance.rail_label(Lang::Vi), "H.năng");
        assert_eq!(Tab::System.rail_label(Lang::Vi), "H.thống");
        assert_eq!(profile_label(Lang::En, Profile::LowPower), "Low Power");
        assert_eq!(profile_label(Lang::Vi, Profile::LowPower), "Tiết kiệm");
        assert_eq!(profile_label(Lang::Vi, Profile::Balanced), "Cân bằng");
        assert_eq!(profile_label(Lang::Vi, Profile::Performance), "Hiệu năng");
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
        assert!(
            preset_button_label("abcdefghijklmnop", 30, true).starts_with("abcdefghijk… • 30 W")
        );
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

    #[test]
    fn map_ui_event_ignores_captured_wheel_and_touch_events() {
        let win = iced::window::Id::unique();
        let wheel = iced::Event::Mouse(iced::mouse::Event::WheelScrolled {
            delta: iced::mouse::ScrollDelta::Lines { x: 0.0, y: -1.0 },
        });
        assert!(map_ui_event(wheel.clone(), iced::event::Status::Captured, win).is_none());
        assert!(matches!(
            map_ui_event(wheel.clone(), iced::event::Status::Ignored, win),
            Some(Message::WheelScroll(dy)) if dy > 0.0
        ));
        assert!(
            map_ui_event_layer_shell(wheel.clone(), iced::event::Status::Captured, win).is_none()
        );
        assert!(matches!(
            map_ui_event_layer_shell(wheel, iced::event::Status::Ignored, win),
            Some(Message::WheelScroll(dy)) if dy > 0.0
        ));

        let touch = iced::Event::Touch(iced::touch::Event::FingerMoved {
            id: iced::touch::Finger(1),
            position: iced::Point::new(200.0, 200.0),
        });
        assert!(map_ui_event(touch.clone(), iced::event::Status::Captured, win).is_none());
        assert!(matches!(
            map_ui_event(touch.clone(), iced::event::Status::Ignored, win),
            Some(Message::TouchMove(200.0, _))
        ));
        // Layer-shell owns touch classification in layer_host (never via subscription).
        assert!(map_ui_event_layer_shell(touch, iced::event::Status::Ignored, win).is_none());
    }

    #[test]
    fn cpu_fallback_disables_blur_and_slide_padding() {
        let mut ui = Ui::new();
        let _ = update(
            &mut ui,
            Message::RenderCaps(RenderCaps {
                is_gpu: false,
                blur_available: true,
                surface_w: 612.0,
                surface_h: 720.0,
            }),
        );
        assert!(!ui.anim.is_gpu);
        assert!(!ui.anim.blur_available);
        assert!(!ui.anim.fx().blur_active);
        assert_eq!(ui.anim.slide_px(), 0.0);
        assert_eq!(ui.blade_regions().slide_x, 0);
        assert!(!ui.anim.is_animating());
    }

    #[test]
    fn panel_slides_in_only_once_it_has_something_to_show() {
        let mut ui = Ui::new_with_gpu(true);
        ui.backdrop = Some(Arc::new(BackdropImage {
            id: 0,
            width: 1,
            height: 1,
            mip_levels: vec![vec![0; 4]],
            mip_dims: vec![(1, 1)],
            mean_luma: 0.0,
        }));
        let mut now = Instant::now();
        let mut frame = |ui: &mut Ui| {
            now += Duration::from_millis(8);
            let _ = update(ui, Message::AnimTick(now));
        };
        for _ in 0..5 {
            frame(&mut ui);
        }
        assert!(ui.anim.reveal.is_waiting(), "the daemon has not answered yet");
        assert!(ui.blade_regions().slide_x > theme::PANEL_WIDTH as i32);
        ui.app.set_daemon_error("offline".into());
        ui.quick_known = true;
        for _ in 0..80 {
            frame(&mut ui);
        }
        assert_eq!(ui.blade_regions().slide_x, 0);
        assert!(!ui.blade_regions().blur, "the shader frosts the picture itself");
    }

    #[test]
    fn closing_waits_for_both_the_workers_and_the_slide() {
        let mut ui = Ui::new_with_gpu(true);
        ui.daemon_shutdown_complete = true;
        ui.quick_shutdown_complete = true;
        assert_eq!(maybe_exit(&ui).units(), 0);
        let _ = update(&mut ui, Message::LeaveDeadline);
        assert!(ui.slid_out);
        assert_eq!(maybe_exit(&ui).units(), 1);
    }

    #[test]
    fn hints_name_their_buttons() {
        assert_eq!(hint_parts("←→ ±5%"), (Some("←→"), "±5%"));
        assert_eq!(hint_parts("LB/RB tabs"), (Some("LB/RB"), "tabs"));
        assert_eq!(hint_parts("A confirm (×2)"), (Some("A"), "confirm (×2)"));
        assert_eq!(hint_parts("Preset locked"), (None, "Preset locked"));
    }

    #[test]
    fn contrast_tokens_meet_minimum_alpha_targets() {
        for c in [
            theme::SHELL_BLUR_TOP,
            theme::SHELL_BLUR_MID,
            theme::SHELL_BLUR_BOT,
            theme::RAIL_BLUR_TOP,
            theme::RAIL_BLUR_BOT,
        ] {
            assert!(
                (0.45..=0.62).contains(&c.a),
                "blur surface alpha out of Style 1 optical glass range: {}",
                c.a
            );
        }
        for c in [
            theme::SHELL_TOP,
            theme::SHELL_MID,
            theme::SHELL_BOT,
            theme::RAIL_TOP,
            theme::RAIL_BOT,
        ] {
            assert!(
                (0.82..=0.92).contains(&c.a),
                "non-blur fallback alpha out of high-contrast range: {}",
                c.a
            );
        }
        const {
            assert!(theme::TEXT_MUTED.a >= 0.799);
            assert!(theme::TEXT_SECONDARY.a >= 0.879);
        }
    }

    #[test]
    fn nav_rail_builds_for_all_three_tabs() {
        for tab in Tab::ALL {
            let mut app = App::new();
            app.tab = tab;
            let _rail = nav_rail(&app, tab_index(tab), false);
        }
    }

    #[test]
    fn floating_ui_defaults_to_cpu_without_shadow_apron() {
        let ui = Ui::new();
        assert!(!ui.anim.is_gpu);
        let reg = ui.blade_regions();
        assert!(!reg.is_gpu);
        assert_eq!((reg.pad_top, reg.pad_right, reg.pad_bottom), (0, 0, 0));
    }

    #[test]
    fn footer_only_reports_gamepad_problems_and_truncates_them() {
        let status = GamepadStatus::Unavailable(
            "org.freedesktop.DBus.Error.ServiceUnknown: The name org.shadowblip.InputPlumber was not provided".to_owned(),
        );
        let msg = gamepad_problem(Lang::En, &status).expect("a problem to report");
        assert!(msg.chars().count() <= FOOTER_STATUS_MAX_CHARS);
        assert!(msg.ends_with('…'));
        assert_eq!(gamepad_problem(Lang::En, &GamepadStatus::Ready), None);
    }

    #[test]
    fn danger_button_active_ring_uses_strong_fill_and_bright_2px_border() {
        use iced::widget::button::Status;
        let dark = Theme::Dark;
        let inactive =
            theme::pill_button_style(ButtonKind::Danger, true, false)(&dark, Status::Active);
        let active =
            theme::pill_button_style(ButtonKind::Danger, true, true)(&dark, Status::Active);
        assert_eq!(active.background, Some(theme::DANGER_SOFT_ACTIVE.into()));
        assert_eq!(active.border.width, 2.0);
        assert_eq!(active.border.color, theme::DANGER_BORDER_ACTIVE);
        assert!(active.border.color.a > inactive.border.color.a);
    }
}
