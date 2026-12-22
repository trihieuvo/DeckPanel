//! Minimal single-surface `wlr-layer-shell` host built directly on `layershellev`
//! and `iced_renderer::fallback` (`wgpu` first, automatic `tiny-skia` fallback).
//!
//! Why not `iced_layershell::application`?
//! - We need direct access to the surface's `wl_surface` and Wayland globals to
//!   bind `ext_background_effect_manager_v1` (KDE Plasma 6.8 blur protocol) and
//!   set exact rounded-rect blur & input regions covering the two detached blades.
//! - We need to know whether `wgpu` or `tiny-skia` actually initialized so
//!   shadows and transparent shadow aprons are enabled only on `wgpu`.
//! - We skip spawning `smithay-clipboard` (DeckPanel has no text input) and only
//!   request animation frames while a spring or inertial scroll is active.

use std::{
    collections::HashSet,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context as TaskContext, Poll},
    time::Instant,
};

use iced_core::{
    Color, Event as IcedEvent, Point, Size, clipboard as core_clipboard, keyboard, mouse, touch,
    widget::operation,
    window::{Event as IcedWindowEvent, Id as IcedId, RedrawRequest},
};
use iced_futures::Runtime;
use iced_graphics::{Compositor as _, Shell, Viewport};
use iced_program::{Instance, Program as IcedProgram};
use iced_runtime::{Action, user_interface};
use layershellev::{
    LayerShellEvent, RefreshRequest, ReturnData, StartMode, WindowState, WindowWrapper,
    calloop::channel::{Sender, channel},
    id::Id as LayerShellId,
    keyboard::{Key as LKey, KeyLocation, ModifiersState},
    reexport::{
        Anchor, KeyboardInteractivity, Layer,
        wp_cursor_shape_device_v1::{Shape, ShapeName},
        wp_viewport::WpViewport,
    },
    xkb_keyboard::ElementState,
};
use wayland_client::{
    Connection, Proxy, QueueHandle, WEnum,
    backend::{
        Backend, ObjectData, ObjectId,
        protocol::{Argument, Message as WlMessage},
    },
    globals::GlobalList,
    protocol::{
        wl_compositor::WlCompositor, wl_pointer::ButtonState, wl_region::WlRegion, wl_registry,
        wl_surface::WlSurface,
    },
};
use wayland_protocols::ext::background_effect::v1::client::{
    ext_background_effect_manager_v1::{self, Capability, ExtBackgroundEffectManagerV1},
    ext_background_effect_surface_v1::ExtBackgroundEffectSurfaceV1,
};

use crate::{
    anim::{TouchDecision, TouchGestureTracker, TouchRect},
    message::RenderCaps,
    theme,
};

/// Optional geometry hook supplied by the UI so Wayland blur/input regions follow
/// the two detached blades accurately (including during entrance slide-in).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BladeRegions {
    /// Horizontal slide offset in logical pixels (0 when settled).
    pub slide_x: i32,
    /// Padding around the visible blades inside the layer surface.
    pub pad_top: i32,
    pub pad_right: i32,
    pub pad_bottom: i32,
    /// Whether the surface has rounded-corner shadow aprons (wgpu mode).
    pub is_gpu: bool,
    /// Ask the compositor to blur behind the blades.
    pub blur: bool,
}

impl BladeRegions {
    pub fn rects(self, surface_w: u32, surface_h: u32) -> (RoundedRect, RoundedRect) {
        let w = surface_w as i32;
        let h = (surface_h as i32 - self.pad_top - self.pad_bottom).max(0);
        let sheet_w = theme::SHEET_WIDTH as i32;
        let rail_w = theme::RAIL_WIDTH as i32;
        let gap = theme::BLADE_GAP as i32;
        let sheet_x = w - self.pad_right - sheet_w + self.slide_x;
        let rail_x = sheet_x - gap - rail_w;
        let y = self.pad_top;
        let rail = RoundedRect {
            x: rail_x,
            y,
            w: rail_w,
            h,
            r: theme::RADIUS_RAIL as i32,
        };
        let sheet = RoundedRect {
            x: sheet_x,
            y,
            w: sheet_w,
            h,
            r: theme::RADIUS_SHEET as i32,
        };
        (rail, sheet)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RoundedRect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub r: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Strip {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

/// Decomposes a rounded rectangle into horizontal 1px strips around corners plus
/// one solid central band, clipped to `[0, clip_w) x [0, clip_h)`.
pub fn rounded_rect_strips(rect: RoundedRect, clip_w: i32, clip_h: i32) -> Vec<Strip> {
    if rect.w <= 0 || rect.h <= 0 || clip_w <= 0 || clip_h <= 0 {
        return Vec::new();
    }
    let r = rect.r.max(0).min(rect.w / 2).min(rect.h / 2);
    let mut strips = Vec::with_capacity((r as usize) * 2 + 1);

    let push_clipped = |out: &mut Vec<Strip>, x: i32, y: i32, w: i32, h: i32| {
        let x0 = x.max(0);
        let y0 = y.max(0);
        let x1 = (x + w).min(clip_w);
        let y1 = (y + h).min(clip_h);
        if x1 > x0 && y1 > y0 {
            out.push(Strip {
                x: x0,
                y: y0,
                w: x1 - x0,
                h: y1 - y0,
            });
        }
    };

    if r == 0 {
        push_clipped(&mut strips, rect.x, rect.y, rect.w, rect.h);
        return strips;
    }

    // Center body spanning full width.
    let mid_h = rect.h - r * 2;
    if mid_h > 0 {
        push_clipped(&mut strips, rect.x, rect.y + r, rect.w, mid_h);
    }

    // Top and bottom rounded caps (mirror-symmetric).
    let rf = r as f32;
    let r2 = rf * rf;
    for dy in 0..r {
        // Sample at the outer pixel edge to stay comfortably inside the visual rim.
        let dist_y = rf - (dy as f32 + 0.5);
        let chord = (r2 - dist_y * dist_y).max(0.0).sqrt();
        let inset = (rf - chord).ceil() as i32;
        let sw = rect.w - inset * 2;
        if sw > 0 {
            push_clipped(&mut strips, rect.x + inset, rect.y + dy, sw, 1);
            push_clipped(
                &mut strips,
                rect.x + inset,
                rect.y + rect.h - 1 - dy,
                sw,
                1,
            );
        }
    }

    strips
}

/// Approximate header/footer heights used only before the scrollable reports
/// its exact layout bounds via `on_scroll`.
const FALLBACK_HEADER_H: f32 = 122.0;
const FALLBACK_FOOTER_H: f32 = 62.0;

/// Computes a fallback logical scroll viewport rect matching the sheet body.
pub fn scroll_rect_fallback(regions: BladeRegions, surface_w: u32, surface_h: u32) -> TouchRect {
    let (_, sheet) = regions.rects(surface_w, surface_h);
    let top = sheet.y as f32 + FALLBACK_HEADER_H;
    let bottom = (sheet.y + sheet.h) as f32 - FALLBACK_FOOTER_H;
    TouchRect {
        x: sheet.x as f32,
        y: top,
        width: sheet.w.max(0) as f32,
        height: (bottom - top).max(0.0),
    }
}

/// Maps `layershellev` axis scroll payloads into an iced wheel event.
///
/// Note: `layershellev` already divides `value120` by `120` (and passes raw
/// `AxisDiscrete` step counts), so `discrete` must not be divided again.
/// Zero-delta `AxisStop` / `AxisSource` events are ignored.
fn map_axis_scroll(
    horizontal_abs: f64,
    vertical_abs: f64,
    horizontal_discrete: i32,
    vertical_discrete: i32,
) -> Option<mouse::ScrollDelta> {
    if vertical_abs == 0.0
        && horizontal_abs == 0.0
        && vertical_discrete == 0
        && horizontal_discrete == 0
    {
        return None;
    }
    if vertical_abs != 0.0 || horizontal_abs != 0.0 {
        Some(mouse::ScrollDelta::Pixels {
            x: -(horizontal_abs as f32),
            y: -(vertical_abs as f32),
        })
    } else {
        Some(mouse::ScrollDelta::Lines {
            x: -(horizontal_discrete as f32),
            y: -(vertical_discrete as f32),
        })
    }
}

/// Tracks currently held keys to compute `repeat` because `layershellev`
/// always emits `repeat = false` on key-repeat timer events.
#[derive(Debug, Default)]
struct KeyRepeatTracker {
    pressed: HashSet<keyboard::Key>,
}

impl KeyRepeatTracker {
    fn on_press(&mut self, key: &keyboard::Key, hinted_repeat: bool) -> bool {
        let already_down = !self.pressed.insert(key.clone());
        hinted_repeat || already_down
    }

    fn on_release(&mut self, key: &keyboard::Key) {
        self.pressed.remove(key);
    }

    fn clear(&mut self) {
        self.pressed.clear();
    }
}

/// Computes the surface-level geometry matching the active renderer backend.
pub fn initial_surface_layout(prefers_gpu: bool) -> (u32, (i32, i32, i32, i32)) {
    if prefers_gpu {
        // Shadow apron already occupies the 24px margin on top/right/bottom.
        (theme::LAYER_SURFACE_WIDTH, (0, 0, 0, 0))
    } else {
        (
            theme::PANEL_WIDTH as u32,
            (theme::LAYER_MARGIN, theme::LAYER_MARGIN, theme::LAYER_MARGIN, 0),
        )
    }
}

/// Computes `(physical_size, effective_scale)` for the layer surface.
/// Uses `round` when `wp_viewporter` supports fractional scales; otherwise
/// falls back to the nearest integer buffer scale (`>= 1`).
fn compute_viewport_metrics(
    width: u32,
    height: u32,
    scale: f64,
    has_viewport: bool,
) -> (Size<u32>, f64) {
    if has_viewport {
        let physical = Size::new(
            (width as f64 * scale).round().max(1.0) as u32,
            (height as f64 * scale).round().max(1.0) as u32,
        );
        (physical, scale)
    } else {
        let int_scale = scale.round().max(1.0) as u32;
        let physical = Size::new(
            width.saturating_mul(int_scale).max(1),
            height.saturating_mul(int_scale).max(1),
        );
        (physical, int_scale as f64)
    }
}

pub fn prefers_gpu_backend() -> bool {
    match std::env::var("ICED_BACKEND") {
        Ok(val) => {
            let trimmed = val.trim();
            !(trimmed.eq_ignore_ascii_case("tiny-skia")
                || trimmed.eq_ignore_ascii_case("tiny_skia"))
        }
        Err(_) => true,
    }
}

// ---------------------------------------------------------------------------
// Wayland blur helper (ext_background_effect_manager_v1)
// ---------------------------------------------------------------------------

struct BlurManagerData {
    capability_blur: Arc<AtomicBool>,
}

impl ObjectData for BlurManagerData {
    fn event(
        self: Arc<Self>,
        _backend: &Backend,
        msg: WlMessage<ObjectId, std::os::unix::io::OwnedFd>,
    ) -> Option<Arc<dyn ObjectData>> {
        // ext_background_effect_manager_v1::capabilities (opcode 0, arg 0: uint bitfield)
        if msg.opcode == 0
            && let Some(Argument::Uint(flags)) = msg.args.first()
        {
            let supported = Capability::from_bits_truncate(*flags).contains(Capability::Blur);
            self.capability_blur.store(supported, Ordering::Relaxed);
        }
        None
    }

    fn destroyed(&self, _object_id: ObjectId) {}
}

struct NoopObjectData;

impl ObjectData for NoopObjectData {
    fn event(
        self: Arc<Self>,
        _backend: &Backend,
        _msg: WlMessage<ObjectId, std::os::unix::io::OwnedFd>,
    ) -> Option<Arc<dyn ObjectData>> {
        None
    }

    fn destroyed(&self, _object_id: ObjectId) {}
}

struct WaylandEffects {
    compositor: WlCompositor,
    qh: QueueHandle<WindowState<IcedId>>,
    blur_manager: Option<ExtBackgroundEffectManagerV1>,
    blur_capability: Arc<AtomicBool>,
    blur_surface: Option<ExtBackgroundEffectSurfaceV1>,
    last_region_key: Option<(u32, u32, BladeRegions, bool)>,
    last_reported_blur: Option<bool>,
}

impl WaylandEffects {
    fn bind(
        globals: &GlobalList,
        qh: &QueueHandle<WindowState<IcedId>>,
        compositor: WlCompositor,
    ) -> Self {
        let blur_capability = Arc::new(AtomicBool::new(false));
        let mut manager: Option<ExtBackgroundEffectManagerV1> = None;

        // Find `ext_background_effect_manager_v1` in the compositor's global list.
        let found = globals.contents().with_list(|list| {
            list.iter()
                .find(|g| g.interface == "ext_background_effect_manager_v1" && g.version >= 1)
                .map(|g| (g.name, g.version.min(1)))
        });

        if let Some((name, version)) = found {
            let registry = globals.registry();
            let req = wl_registry::Request::Bind {
                name,
                id: (ExtBackgroundEffectManagerV1::interface(), version),
            };
            let data = Arc::new(BlurManagerData {
                capability_blur: blur_capability.clone(),
            });
            match registry.send_constructor::<ExtBackgroundEffectManagerV1>(req, data) {
                Ok(m) => {
                    manager = Some(m);
                }
                Err(err) => {
                    eprintln!("deckpanel-ui: failed to bind ext_background_effect_manager_v1: {err}");
                }
            }
        }

        Self {
            compositor,
            qh: qh.clone(),
            blur_manager: manager,
            blur_capability,
            blur_surface: None,
            last_region_key: None,
            last_reported_blur: None,
        }
    }

    fn blur_available(&self) -> bool {
        self.blur_manager.is_some() && self.blur_capability.load(Ordering::Relaxed)
    }

    fn ensure_blur_surface(&mut self, wl_surface: &WlSurface) {
        if self.blur_surface.is_some() {
            return;
        }
        let Some(manager) = &self.blur_manager else {
            return;
        };
        let req = ext_background_effect_manager_v1::Request::GetBackgroundEffect {
            surface: wl_surface.clone(),
        };
        match manager.send_constructor::<ExtBackgroundEffectSurfaceV1>(req, Arc::new(NoopObjectData))
        {
            Ok(effect) => {
                self.blur_surface = Some(effect);
            }
            Err(err) => {
                eprintln!("deckpanel-ui: failed to create background effect surface: {err}");
            }
        }
    }

    fn apply_regions(
        &mut self,
        wl_surface: &WlSurface,
        surface_w: u32,
        surface_h: u32,
        regions: BladeRegions,
    ) {
        // Software tiny-skia/softbuffer uses Xrgb8888 (opaque): never request blur.
        let blur_on = self.blur_available() && regions.is_gpu && regions.blur;
        let key = (surface_w, surface_h, regions, blur_on);
        if self.last_region_key == Some(key) {
            return;
        }
        self.last_region_key = Some(key);

        let (rail, sheet) = regions.rects(surface_w, surface_h);
        let cw = surface_w as i32;
        let ch = surface_h as i32;

        // Input region: exact two blade rectangles so clicks on shadow/gap pass through.
        let input_region: WlRegion = self.compositor.create_region(&self.qh, ());
        for rect in [rail, sheet] {
            let x0 = rect.x.max(0);
            let y0 = rect.y.max(0);
            let x1 = (rect.x + rect.w).min(cw);
            let y1 = (rect.y + rect.h).min(ch);
            if x1 > x0 && y1 > y0 {
                input_region.add(x0, y0, x1 - x0, y1 - y0);
            }
        }
        wl_surface.set_input_region(Some(&input_region));
        input_region.destroy();

        // Blur region: precise rounded-rect strips behind both detached capsules.
        if self.blur_manager.is_some() {
            self.ensure_blur_surface(wl_surface);
            if let Some(effect) = &self.blur_surface {
                if blur_on {
                    let blur_region: WlRegion = self.compositor.create_region(&self.qh, ());
                    for strip in rounded_rect_strips(rail, cw, ch)
                        .into_iter()
                        .chain(rounded_rect_strips(sheet, cw, ch))
                    {
                        blur_region.add(strip.x, strip.y, strip.w, strip.h);
                    }
                    effect.set_blur_region(Some(&blur_region));
                    blur_region.destroy();
                } else {
                    effect.set_blur_region(None);
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Iced runtime plumbing (no clipboard thread)
// ---------------------------------------------------------------------------

struct NoopClipboard;

impl core_clipboard::Clipboard for NoopClipboard {
    fn read(&self, _kind: core_clipboard::Kind) -> Option<String> {
        None
    }

    fn write(&mut self, _kind: core_clipboard::Kind, _contents: String) {}
}

struct LayerProxy<T: Send + 'static> {
    sender: Sender<T>,
}

impl<T: Send + 'static> Clone for LayerProxy<T> {
    fn clone(&self) -> Self {
        Self {
            sender: self.sender.clone(),
        }
    }
}

impl iced_graphics::shell::Notifier for LayerProxy<Action<crate::message::Message>> {
    fn request_redraw(&self) {
        let _ = self.sender.send(Action::Reload);
    }

    fn invalidate_layout(&self) {
        let _ = self.sender.send(Action::Reload);
    }
}

impl<T: Send + 'static> iced_futures::futures::Sink<T> for LayerProxy<T> {
    type Error = iced_futures::futures::channel::mpsc::SendError;

    fn poll_ready(
        self: Pin<&mut Self>,
        _cx: &mut TaskContext<'_>,
    ) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn start_send(self: Pin<&mut Self>, item: T) -> Result<(), Self::Error> {
        let _ = self.sender.send(item);
        Ok(())
    }

    fn poll_flush(
        self: Pin<&mut Self>,
        _cx: &mut TaskContext<'_>,
    ) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn poll_close(
        self: Pin<&mut Self>,
        _cx: &mut TaskContext<'_>,
    ) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }
}

type LayerRenderer = iced_renderer::Renderer;
type LayerCompositor = <LayerRenderer as iced_graphics::compositor::Default>::Compositor;

pub struct HostConfig<S, U, V, Sub, R, SB, A, Style> {
    pub namespace: &'static str,
    pub target_screen: Option<String>,
    pub boot: fn() -> S,
    pub update: U,
    pub view: V,
    pub subscription: Sub,
    pub style: Style,
    pub regions: R,
    pub scroll_bounds: SB,
    pub is_animating: A,
}

struct BridgeProgram<S, U, V, Sub, Style, R, SB, A> {
    boot: fn() -> S,
    update: U,
    view: V,
    subscription: Sub,
    style: Style,
    regions: R,
    scroll_bounds: SB,
    is_animating: A,
    last_regions: Arc<std::sync::Mutex<BladeRegions>>,
    last_scroll_bounds: Arc<std::sync::Mutex<Option<TouchRect>>>,
    animating_flag: Arc<AtomicBool>,
}

impl<S, U, V, Sub, Style, R, SB, A> IcedProgram for BridgeProgram<S, U, V, Sub, Style, R, SB, A>
where
    S: 'static,
    U: Fn(&mut S, crate::message::Message) -> iced::Task<crate::message::Message> + 'static,
    V: for<'a> Fn(&'a S) -> iced::Element<'a, crate::message::Message> + 'static,
    Sub: Fn(&S) -> iced::Subscription<crate::message::Message> + 'static,
    Style: Fn(&S, &iced::Theme) -> iced::theme::Style + 'static,
    R: Fn(&S) -> BladeRegions + 'static,
    SB: Fn(&S) -> Option<TouchRect> + 'static,
    A: Fn(&S) -> bool + 'static,
{
    type State = S;
    type Message = crate::message::Message;
    type Theme = iced::Theme;
    type Renderer = LayerRenderer;
    type Executor = iced_futures::backend::default::Executor;

    fn name() -> &'static str {
        "deckpanel-ui"
    }

    fn boot(&self) -> (Self::State, iced::Task<Self::Message>) {
        let s = (self.boot)();
        if let Ok(mut slot) = self.last_regions.lock() {
            *slot = (self.regions)(&s);
        }
        if let Ok(mut slot) = self.last_scroll_bounds.lock() {
            *slot = (self.scroll_bounds)(&s);
        }
        self.animating_flag
            .store((self.is_animating)(&s), Ordering::Relaxed);
        (s, iced::Task::none())
    }

    fn settings(&self) -> iced_core::Settings {
        iced_core::Settings::default()
    }

    fn window(&self) -> Option<iced::window::Settings> {
        None
    }

    fn update(
        &self,
        state: &mut Self::State,
        message: Self::Message,
    ) -> iced::Task<Self::Message> {
        let task = (self.update)(state, message);
        if let Ok(mut slot) = self.last_regions.lock() {
            *slot = (self.regions)(state);
        }
        if let Ok(mut slot) = self.last_scroll_bounds.lock() {
            *slot = (self.scroll_bounds)(state);
        }
        self.animating_flag
            .store((self.is_animating)(state), Ordering::Relaxed);
        task
    }

    fn view<'a>(
        &self,
        state: &'a Self::State,
        _window: IcedId,
    ) -> iced::Element<'a, Self::Message, Self::Theme, Self::Renderer> {
        (self.view)(state)
    }

    fn theme(&self, _state: &Self::State, _window: IcedId) -> Option<Self::Theme> {
        Some(iced::Theme::Dark)
    }

    fn style(&self, state: &Self::State, theme: &Self::Theme) -> iced_core::theme::Style {
        (self.style)(state, theme)
    }

    fn subscription(&self, state: &Self::State) -> iced::Subscription<Self::Message> {
        (self.subscription)(state)
    }
}

type HostAction = Action<crate::message::Message>;
type HostRuntime<E> = Runtime<E, LayerProxy<HostAction>, HostAction>;

struct HostContext<P>
where
    P: IcedProgram<Message = crate::message::Message, Renderer = LayerRenderer, Theme = iced::Theme>
        + 'static,
{
    application: Instance<P>,
    runtime: HostRuntime<P::Executor>,
    proxy: LayerProxy<HostAction>,
    compositor_settings: iced_graphics::Settings,
    compositor: Option<LayerCompositor>,
    renderer: Option<LayerRenderer>,
    surface: Option<<LayerCompositor as iced_graphics::Compositor>::Surface>,
    wpviewport: Option<WpViewport>,
    last_buffer_scale: Option<i32>,
    iced_id: IcedId,
    layer_id: Option<LayerShellId>,
    window_size: Size<u32>,
    scale_factor: f64,
    cached_surface_dims: Option<(Size<u32>, f32)>,
    viewport: Viewport,
    ui_cache: Option<user_interface::Cache>,
    cursor_pos: Option<Point>,
    mouse_on_surface: bool,
    active_touches: HashSet<u64>,
    modifiers: ModifiersState,
    mouse_interaction: mouse::Interaction,
    effects: Option<WaylandEffects>,
    iced_events: Vec<IcedEvent>,
    messages: Vec<P::Message>,
    last_regions: Arc<std::sync::Mutex<BladeRegions>>,
    last_scroll_bounds: Arc<std::sync::Mutex<Option<TouchRect>>>,
    animating_flag: Arc<AtomicBool>,
    key_repeat: KeyRepeatTracker,
    touch_tracker: TouchGestureTracker,
    is_gpu: bool,
    configured_layout_for_gpu: bool,
    last_reported_size: Option<(u32, u32)>,
    init_failed: bool,
}

impl<P> HostContext<P>
where
    P: IcedProgram<Message = crate::message::Message, Renderer = LayerRenderer, Theme = iced::Theme>
        + 'static,
{
    fn sync_viewport(&mut self, width: u32, height: u32, scale: f64, wl_surface: &WlSurface) {
        self.window_size = Size::new(width, height);
        let has_viewport = self.wpviewport.is_some();
        let (physical, eff_scale) = compute_viewport_metrics(width, height, scale, has_viewport);
        self.scale_factor = eff_scale;
        self.viewport = Viewport::with_physical_size(physical, eff_scale as f32);
        if let Some(vp) = &self.wpviewport {
            vp.set_destination(width as i32, height as i32);
        } else {
            let int_scale = eff_scale as i32;
            if self.last_buffer_scale != Some(int_scale) && wl_surface.version() >= 3 {
                self.last_buffer_scale = Some(int_scale);
                wl_surface.set_buffer_scale(int_scale);
            }
        }
    }

    fn scroll_rect(&self) -> TouchRect {
        if let Ok(slot) = self.last_scroll_bounds.lock()
            && let Some(rect) = *slot
        {
            return rect;
        }
        let regions = self.last_regions.lock().map(|g| *g).unwrap_or(BladeRegions {
            slide_x: 0,
            blur: false,
            pad_top: 0,
            pad_right: 0,
            pad_bottom: 0,
            is_gpu: self.is_gpu,
        });
        scroll_rect_fallback(regions, self.window_size.width, self.window_size.height)
    }

    fn report_render_caps(&mut self, force: bool) {
        let blur = self.is_gpu
            && self
                .effects
                .as_ref()
                .is_some_and(WaylandEffects::blur_available);
        let logical = self.viewport.logical_size();
        let size_key = (logical.width.round() as u32, logical.height.round() as u32);
        let blur_changed = self
            .effects
            .as_ref()
            .is_some_and(|e| e.last_reported_blur != Some(blur));
        let size_changed = self.last_reported_size != Some(size_key);
        if force || blur_changed || size_changed {
            if let Some(effects) = &mut self.effects {
                effects.last_reported_blur = Some(blur);
            }
            self.last_reported_size = Some(size_key);
            self.messages.push(crate::message::Message::RenderCaps(RenderCaps {
                is_gpu: self.is_gpu,
                blur_available: blur,
                surface_w: logical.width.max(1.0),
                surface_h: logical.height.max(1.0),
            }));
        }
    }

    fn build_ui<'a>(
        renderer: &mut LayerRenderer,
        application: &'a Instance<P>,
        cache: user_interface::Cache,
        logical_size: Size<f32>,
        iced_id: IcedId,
    ) -> user_interface::UserInterface<'a, P::Message, P::Theme, LayerRenderer> {
        user_interface::UserInterface::build(
            application.view(iced_id),
            logical_size,
            cache,
            renderer,
        )
    }

    fn run_update(&mut self, ev: &mut WindowState<IcedId>) -> bool {
        if self.messages.is_empty() {
            return false;
        }
        let mut changed = false;
        for msg in self.messages.drain(..) {
            changed = true;
            let task = self.runtime.enter(|| self.application.update(msg));
            if let Some(stream) = iced_runtime::task::into_stream(task) {
                self.runtime.run(stream);
            }
        }
        if changed {
            let sub = self.runtime.enter(|| self.application.subscription());
            let recipes = iced_futures::subscription::into_recipes(sub.map(Action::Output));
            self.runtime.track(recipes);
            ev.request_refresh_all(RefreshRequest::NextFrame);
        }
        changed
    }

    fn handle_action(
        &mut self,
        ev: &mut WindowState<IcedId>,
        action: Action<P::Message>,
        should_exit: &mut bool,
    ) {
        match action {
            Action::Output(msg) => {
                self.messages.push(msg);
            }
            Action::Widget(op) => {
                let Some(renderer) = &mut self.renderer else {
                    return;
                };
                let cache = self.ui_cache.take().unwrap_or_default();
                let mut ui = Self::build_ui(
                    renderer,
                    &self.application,
                    cache,
                    self.viewport.logical_size(),
                    self.iced_id,
                );
                let mut current = Some(op);
                while let Some(mut next_op) = current.take() {
                    ui.operate(renderer, next_op.as_mut());
                    match next_op.finish() {
                        operation::Outcome::None | operation::Outcome::Some(()) => {}
                        operation::Outcome::Chain(chained) => current = Some(chained),
                    }
                }
                self.ui_cache = Some(ui.into_cache());
                ev.request_refresh_all(RefreshRequest::NextFrame);
            }
            Action::Window(win_action) => {
                if matches!(win_action, iced_runtime::window::Action::Close(_)) {
                    *should_exit = true;
                }
            }
            Action::LoadFont { bytes, channel } => {
                if let Some(comp) = &mut self.compositor {
                    comp.load_font(bytes);
                    let _ = channel.send(Ok(()));
                }
            }
            Action::Exit => {
                *should_exit = true;
            }
            Action::Reload => {
                ev.request_refresh_all(RefreshRequest::NextFrame);
            }
            Action::System(_) | Action::Clipboard(_) | Action::Image(_) => {}
        }
    }

    fn handle_refresh(&mut self, ev: &mut WindowState<IcedId>, lid: LayerShellId) {
        // Advance animations right before drawing so intervening input events
        // never consume an AnimTick with dt≈0.
        if self.animating_flag.load(Ordering::Relaxed) {
            self.messages
                .push(crate::message::Message::AnimTick(Instant::now()));
        }
        // Flush any queued messages (e.g. AnimTick, RenderCaps) before drawing.
        self.run_update(ev);

        let Some(ls_win) = ev.get_unit_with_id(lid) else {
            return;
        };
        let (width, height) = ls_win.get_size();
        let scale = ls_win.scale_float();
        if width == 0 || height == 0 || scale <= 0.0 || !scale.is_finite() {
            return;
        }
        let wl_surface = ls_win.get_wlsurface().clone();
        let ls_wrapper = ls_win.gen_wrapper();

        if self.layer_id.is_none() {
            self.layer_id = Some(lid);
            self.wpviewport = ls_win.gen_wrapper().viewport.clone();
            // If we tried wgpu layout but actually fell back to tiny-skia, shrink the
            // surface apron and restore the 24px compositor margin before presenting.
            if self.configured_layout_for_gpu && !self.is_gpu {
                self.configured_layout_for_gpu = false;
                let (w, margin) = initial_surface_layout(false);
                ls_win.set_margin(margin);
                ls_win.set_size((w, 0));
                wl_surface.commit();
                return;
            }
        }

        self.sync_viewport(width, height, scale, &wl_surface);
        self.report_render_caps(false);
        self.run_update(ev);

        let Some(comp) = self.compositor.as_mut() else {
            return;
        };
        let Some(renderer) = self.renderer.as_mut() else {
            return;
        };
        if self.surface.is_none() {
            let physical = self.viewport.physical_size();
            self.surface = Some(comp.create_surface(Arc::new(ls_wrapper), physical.width, physical.height));
            self.cached_surface_dims = Some((physical, self.viewport.scale_factor()));
        }
        let Some(surface) = self.surface.as_mut() else {
            return;
        };

        let physical = self.viewport.physical_size();
        if self.cached_surface_dims != Some((physical, self.viewport.scale_factor())) {
            self.cached_surface_dims = Some((physical, self.viewport.scale_factor()));
            comp.configure_surface(surface, physical.width, physical.height);
        }

        let cursor = if ev.is_mouse_surface(lid) || !self.active_touches.is_empty() {
            self.cursor_pos
                .map(mouse::Cursor::Available)
                .unwrap_or(mouse::Cursor::Unavailable)
        } else {
            mouse::Cursor::Unavailable
        };

        let theme = self
            .application
            .theme(self.iced_id)
            .unwrap_or(iced::Theme::Dark);
        let style = self.application.style(&theme);

        // Apply Wayland input + rounded blur regions for this frame before commit.
        let region_spec = self.last_regions.lock().map(|g| *g).unwrap_or(BladeRegions {
            slide_x: 0,
            blur: false,
            pad_top: 0,
            pad_right: 0,
            pad_bottom: 0,
            is_gpu: self.is_gpu,
        });
        if let Some(effects) = &mut self.effects {
            effects.apply_regions(&wl_surface, width, height, region_spec);
        }

        let cache = self.ui_cache.take().unwrap_or_default();
        let mut ui = Self::build_ui(
            renderer,
            &self.application,
            cache,
            self.viewport.logical_size(),
            self.iced_id,
        );

        let events = [IcedEvent::Window(IcedWindowEvent::RedrawRequested(
            Instant::now(),
        ))];
        let (ui_state, statuses) =
            ui.update(&events, cursor, renderer, &mut NoopClipboard, &mut self.messages);
        for (idx, event) in events.into_iter().enumerate() {
            let status = statuses
                .get(idx)
                .copied()
                .unwrap_or(iced_core::event::Status::Ignored);
            self.runtime
                .broadcast(iced_futures::subscription::Event::Interaction {
                    window: self.iced_id,
                    event,
                    status,
                });
        }
        ui.draw(
            renderer,
            &theme,
            &iced_core::renderer::Style {
                text_color: style.text_color,
            },
            cursor,
        );
        self.ui_cache = Some(ui.into_cache());

        // Handle redraw request emitted by widgets/subscriptions (only when animating).
        let (redraw_req, mouse_interaction) = match ui_state {
            user_interface::State::Updated {
                redraw_request,
                mouse_interaction,
                ..
            } => (redraw_request, mouse_interaction),
            user_interface::State::Outdated => (RedrawRequest::NextFrame, self.mouse_interaction),
        };
        match redraw_req {
            RedrawRequest::NextFrame => ev.request_refresh(lid, RefreshRequest::NextFrame),
            RedrawRequest::At(at) => ev.request_refresh(lid, RefreshRequest::At(at)),
            RedrawRequest::Wait => {}
        }

        if mouse_interaction != self.mouse_interaction {
            self.mouse_interaction = mouse_interaction;
            let shape = cursor_shape_name(mouse_interaction).to_owned();
            for pointer in ev.get_pointers() {
                ev.append_return_data(ReturnData::RequestSetCursorShape((shape.clone(), pointer)));
            }
        }

        let present_result = comp.present(
            renderer,
            surface,
            &self.viewport,
            Color::TRANSPARENT,
            || ev.request_next_present(lid),
        );
        if let Err(err) = present_result {
            match err {
                iced_graphics::compositor::SurfaceError::Outdated
                | iced_graphics::compositor::SurfaceError::Lost => {
                    self.cached_surface_dims = None;
                    ev.request_refresh(lid, RefreshRequest::NextFrame);
                }
                other => {
                    eprintln!("deckpanel-ui: present error: {other:?}");
                }
            }
        }

        // Flush any widget messages emitted during this frame.
        if !self.messages.is_empty() {
            self.run_update(ev);
        }

        // Request the next compositor refresh only while a spring or inertial
        // scroll is active; when settled, zero frames are requested.
        if self.animating_flag.load(Ordering::Relaxed) {
            ev.request_refresh(lid, RefreshRequest::NextFrame);
        }
    }

    fn handle_normal_dispatch(&mut self, ev: &mut WindowState<IcedId>) {
        // Check dynamic compositor blur capability changes (e.g. toggling KWin blur).
        self.report_render_caps(false);

        if !self.iced_events.is_empty() {
            let events: Vec<IcedEvent> = std::mem::take(&mut self.iced_events);
            let scroll_rect = self.scroll_rect();
            let cursor_in_scroll = self
                .cursor_pos
                .is_some_and(|p| scroll_rect.contains(p.x, p.y));
            if let Some(renderer) = self.renderer.as_mut() {
                let cursor = self
                    .cursor_pos
                    .map(mouse::Cursor::Available)
                    .unwrap_or(mouse::Cursor::Unavailable);
                let cache = self.ui_cache.take().unwrap_or_default();
                let mut ui = Self::build_ui(
                    renderer,
                    &self.application,
                    cache,
                    self.viewport.logical_size(),
                    self.iced_id,
                );

                let mut need_next_frame = false;
                let mut earliest_at: Option<Instant> = None;
                let mut latest_interaction = self.mouse_interaction;

                let mut record_state = |ui_state: user_interface::State| match ui_state {
                    user_interface::State::Outdated => {
                        need_next_frame = true;
                    }
                    user_interface::State::Updated {
                        redraw_request,
                        mouse_interaction,
                        ..
                    } => {
                        latest_interaction = mouse_interaction;
                        match redraw_request {
                            RedrawRequest::NextFrame => need_next_frame = true,
                            RedrawRequest::At(at) => {
                                earliest_at = Some(match earliest_at {
                                    Some(prev) => prev.min(at),
                                    None => at,
                                });
                            }
                            RedrawRequest::Wait => {}
                        }
                    }
                };

                for event in events {
                    match event {
                        IcedEvent::Touch(touch::Event::FingerPressed { id, position }) => {
                            let touch_cursor = mouse::Cursor::Available(position);
                            crate::ui::clear_slider_touch_press();
                            let (ui_state, _) = ui.update(
                                std::slice::from_ref(&event),
                                touch_cursor,
                                renderer,
                                &mut NoopClipboard,
                                &mut self.messages,
                            );
                            record_state(ui_state);
                            let on_slider = crate::ui::take_slider_touch_press(id.0);
                            let in_scroll = scroll_rect.contains(position.x, position.y);
                            self.touch_tracker
                                .on_press(id.0, position.x, position.y, in_scroll, on_slider);
                        }
                        IcedEvent::Touch(touch::Event::FingerMoved { id, position }) => {
                            let touch_cursor = mouse::Cursor::Available(position);
                            match self.touch_tracker.on_move(id.0, position.x, position.y) {
                                TouchDecision::Passthrough => {
                                    let (ui_state, _) = ui.update(
                                        std::slice::from_ref(&event),
                                        touch_cursor,
                                        renderer,
                                        &mut NoopClipboard,
                                        &mut self.messages,
                                    );
                                    record_state(ui_state);
                                }
                                TouchDecision::Swallow => {}
                                TouchDecision::StartScroll {
                                    finger_id,
                                    cancel_x,
                                    cancel_y,
                                    start_y,
                                    current_y,
                                } => {
                                    let cancel_ev = IcedEvent::Touch(touch::Event::FingerLost {
                                        id: touch::Finger(finger_id),
                                        position: Point::new(cancel_x, cancel_y),
                                    });
                                    let (ui_state, _) = ui.update(
                                        &[cancel_ev],
                                        touch_cursor,
                                        renderer,
                                        &mut NoopClipboard,
                                        &mut self.messages,
                                    );
                                    record_state(ui_state);
                                    let now = Instant::now();
                                    self.messages
                                        .push(crate::message::Message::TouchDown(start_y, now));
                                    self.messages
                                        .push(crate::message::Message::TouchMove(current_y, now));
                                }
                                TouchDecision::CancelOnly {
                                    finger_id,
                                    cancel_x,
                                    cancel_y,
                                } => {
                                    let cancel_ev = IcedEvent::Touch(touch::Event::FingerLost {
                                        id: touch::Finger(finger_id),
                                        position: Point::new(cancel_x, cancel_y),
                                    });
                                    let (ui_state, _) = ui.update(
                                        &[cancel_ev],
                                        touch_cursor,
                                        renderer,
                                        &mut NoopClipboard,
                                        &mut self.messages,
                                    );
                                    record_state(ui_state);
                                }
                                TouchDecision::ScrollMove { y } => {
                                    self.messages
                                        .push(crate::message::Message::TouchMove(y, Instant::now()));
                                }
                                TouchDecision::ScrollEnd { .. } => {}
                            }
                        }
                        IcedEvent::Touch(touch::Event::FingerLifted { id, position })
                        | IcedEvent::Touch(touch::Event::FingerLost { id, position }) => {
                            let touch_cursor = mouse::Cursor::Available(position);
                            let is_cancel = matches!(
                                event,
                                IcedEvent::Touch(touch::Event::FingerLost { .. })
                            );
                            match self.touch_tracker.on_release(id.0, is_cancel) {
                                TouchDecision::Passthrough => {
                                    let (ui_state, _) = ui.update(
                                        std::slice::from_ref(&event),
                                        touch_cursor,
                                        renderer,
                                        &mut NoopClipboard,
                                        &mut self.messages,
                                    );
                                    record_state(ui_state);
                                }
                                TouchDecision::ScrollEnd { cancel } => {
                                    if cancel {
                                        self.messages.push(crate::message::Message::TouchCancel);
                                    } else {
                                        self.messages
                                            .push(crate::message::Message::TouchUp(Instant::now()));
                                    }
                                }
                                _ => {}
                            }
                            self.active_touches.remove(&id.0);
                            let has_mouse = self.mouse_on_surface
                                || self.layer_id.is_some_and(|lid| ev.is_mouse_surface(lid));
                            if self.active_touches.is_empty() && !has_mouse {
                                self.cursor_pos = None;
                            }
                        }
                        other => {
                            let is_wheel = matches!(
                                other,
                                IcedEvent::Mouse(mouse::Event::WheelScrolled { .. })
                            );
                            let (ui_state, statuses) = ui.update(
                                std::slice::from_ref(&other),
                                cursor,
                                renderer,
                                &mut NoopClipboard,
                                &mut self.messages,
                            );
                            record_state(ui_state);
                            let status = statuses
                                .first()
                                .copied()
                                .unwrap_or(iced_core::event::Status::Ignored);
                            if !is_wheel || cursor_in_scroll {
                                self.runtime.broadcast(
                                    iced_futures::subscription::Event::Interaction {
                                        window: self.iced_id,
                                        event: other,
                                        status,
                                    },
                                );
                            }
                        }
                    }
                }

                self.ui_cache = Some(ui.into_cache());

                if let Some(lid) = self.layer_id {
                    if need_next_frame {
                        ev.request_refresh(lid, RefreshRequest::NextFrame);
                    } else if let Some(at) = earliest_at {
                        ev.request_refresh(lid, RefreshRequest::At(at));
                    }
                    if latest_interaction != self.mouse_interaction {
                        self.mouse_interaction = latest_interaction;
                        let shape = cursor_shape_name(latest_interaction).to_owned();
                        for pointer in ev.get_pointers() {
                            ev.append_return_data(ReturnData::RequestSetCursorShape((
                                shape.clone(),
                                pointer,
                            )));
                        }
                    }
                }
            }
        }

        self.run_update(ev);
    }

    fn handle_window_message(&mut self, msg: &layershellev::DispatchMessage) {
        use layershellev::DispatchMessage as DM;

        let Some(event) = (match msg {
            DM::MouseLeave => {
                self.mouse_on_surface = false;
                if self.active_touches.is_empty() {
                    self.cursor_pos = None;
                }
                Some(IcedEvent::Mouse(mouse::Event::CursorLeft))
            }
            DM::MouseEnter {
                surface_x,
                surface_y,
                ..
            } => {
                self.mouse_on_surface = true;
                self.cursor_pos = Some(Point::new(*surface_x as f32, *surface_y as f32));
                Some(IcedEvent::Mouse(mouse::Event::CursorEntered))
            }
            DM::MouseMotion {
                surface_x,
                surface_y,
                ..
            } => {
                let pos = Point::new(*surface_x as f32, *surface_y as f32);
                self.mouse_on_surface = true;
                self.cursor_pos = Some(pos);
                Some(IcedEvent::Mouse(mouse::Event::CursorMoved { position: pos }))
            }
            DM::MouseButton { state, button, .. } => {
                let btn = match *button {
                    272 => mouse::Button::Left,
                    273 => mouse::Button::Right,
                    274 => mouse::Button::Middle,
                    275 => mouse::Button::Back,
                    276 => mouse::Button::Forward,
                    other => mouse::Button::Other(other as u16),
                };
                match state {
                    WEnum::Value(ButtonState::Pressed) => {
                        Some(IcedEvent::Mouse(mouse::Event::ButtonPressed(btn)))
                    }
                    WEnum::Value(ButtonState::Released) => {
                        Some(IcedEvent::Mouse(mouse::Event::ButtonReleased(btn)))
                    }
                    _ => None,
                }
            }
            DM::Axis {
                horizontal,
                vertical,
                ..
            } => map_axis_scroll(
                horizontal.absolute,
                vertical.absolute,
                horizontal.discrete,
                vertical.discrete,
            )
            .map(|delta| IcedEvent::Mouse(mouse::Event::WheelScrolled { delta })),
            DM::TouchDown { id, x, y, .. } => {
                let pos = Point::new(*x as f32, *y as f32);
                self.active_touches.insert(*id as u64);
                self.cursor_pos = Some(pos);
                Some(IcedEvent::Touch(touch::Event::FingerPressed {
                    id: touch::Finger(*id as u64),
                    position: pos,
                }))
            }
            DM::TouchMotion { id, x, y, .. } => {
                let pos = Point::new(*x as f32, *y as f32);
                self.active_touches.insert(*id as u64);
                self.cursor_pos = Some(pos);
                Some(IcedEvent::Touch(touch::Event::FingerMoved {
                    id: touch::Finger(*id as u64),
                    position: pos,
                }))
            }
            DM::TouchUp { id, x, y, .. } => {
                let pos = Point::new(*x as f32, *y as f32);
                Some(IcedEvent::Touch(touch::Event::FingerLifted {
                    id: touch::Finger(*id as u64),
                    position: pos,
                }))
            }
            DM::TouchCancel { id, x, y } => {
                let pos = Point::new(*x as f32, *y as f32);
                Some(IcedEvent::Touch(touch::Event::FingerLost {
                    id: touch::Finger(*id as u64),
                    position: pos,
                }))
            }
            DM::ModifiersChanged(m) => {
                self.modifiers = *m;
                Some(IcedEvent::Keyboard(keyboard::Event::ModifiersChanged(
                    map_modifiers(*m),
                )))
            }
            DM::KeyboardInput { event, .. } => {
                let key = map_key(&event.logical_key);
                let modified_key = key.clone();
                let modifiers = map_modifiers(self.modifiers);
                let location = match event.location {
                    KeyLocation::Standard => keyboard::Location::Standard,
                    KeyLocation::Left => keyboard::Location::Left,
                    KeyLocation::Right => keyboard::Location::Right,
                    KeyLocation::Numpad => keyboard::Location::Numpad,
                };
                match event.state {
                    ElementState::Pressed => {
                        let repeat = self.key_repeat.on_press(&key, event.repeat);
                        Some(IcedEvent::Keyboard(keyboard::Event::KeyPressed {
                            key: key.clone(),
                            modified_key,
                            physical_key: keyboard::key::Physical::Unidentified(
                                keyboard::key::NativeCode::Unidentified,
                            ),
                            location,
                            modifiers,
                            text: event
                                .text_with_all_modifiers
                                .as_deref()
                                .map(iced_core::SmolStr::new),
                            repeat,
                        }))
                    }
                    ElementState::Released => {
                        self.key_repeat.on_release(&key);
                        Some(IcedEvent::Keyboard(keyboard::Event::KeyReleased {
                            key,
                            modified_key,
                            physical_key: keyboard::key::Physical::Unidentified(
                                keyboard::key::NativeCode::Unidentified,
                            ),
                            location,
                            modifiers,
                        }))
                    }
                }
            }
            DM::PreferredScale { scale_float, .. } => {
                self.scale_factor = *scale_float;
                None
            }
            DM::Focused(_) => {
                self.key_repeat.clear();
                Some(IcedEvent::Window(IcedWindowEvent::Focused))
            }
            DM::Unfocus => {
                self.key_repeat.clear();
                self.active_touches.clear();
                self.mouse_on_surface = false;
                self.cursor_pos = None;
                if self.touch_tracker.is_scrolling() {
                    self.messages.push(crate::message::Message::TouchCancel);
                }
                self.touch_tracker.reset();
                Some(IcedEvent::Window(IcedWindowEvent::Unfocused))
            }
            _ => None,
        }) else {
            return;
        };

        self.iced_events.push(event);
    }

    fn init_compositor(
        &mut self,
        window: Arc<WindowWrapper>,
        display: layershellev::DisplayWrapper,
    ) -> Result<(), String> {
        let shell = Shell::new(self.proxy.clone());
        let settings = self.compositor_settings;
        let compositor = self
            .runtime
            .block_on(LayerCompositor::new(settings, display, window, shell))
            .map_err(|err| {
                format!("cannot create iced compositor (neither wgpu nor tiny-skia): {err}")
            })?;
        let info = compositor.information();
        let is_gpu = info.backend != "tiny-skia";
        self.is_gpu = is_gpu;
        self.renderer = Some(compositor.create_renderer());
        self.compositor = Some(compositor);
        self.report_render_caps(true);
        Ok(())
    }
}

pub fn run<S, U, V, Sub, R, SB, A, Style>(
    cfg: HostConfig<S, U, V, Sub, R, SB, A, Style>,
) -> Result<(), String>
where
    S: 'static,
    U: Fn(&mut S, crate::message::Message) -> iced::Task<crate::message::Message> + 'static,
    V: for<'a> Fn(&'a S) -> iced::Element<'a, crate::message::Message> + 'static,
    Sub: Fn(&S) -> iced::Subscription<crate::message::Message> + 'static,
    Style: Fn(&S, &iced::Theme) -> iced::theme::Style + 'static,
    R: Fn(&S) -> BladeRegions + 'static,
    SB: Fn(&S) -> Option<TouchRect> + 'static,
    A: Fn(&S) -> bool + 'static,
{
    let (sender, receiver) = channel::<Action<crate::message::Message>>();
    let proxy = LayerProxy { sender };
    let executor = iced_futures::backend::default::Executor::new()
        .map_err(|err| format!("failed to create executor: {err}"))?;
    let mut runtime: HostRuntime<iced_futures::backend::default::Executor> =
        Runtime::new(executor, proxy.clone());

    let prefers_gpu = prefers_gpu_backend();
    let (init_width, init_margin) = initial_surface_layout(prefers_gpu);

    let last_regions = Arc::new(std::sync::Mutex::new(BladeRegions {
        slide_x: 0,
        blur: false,
        pad_top: if prefers_gpu {
            theme::SCREEN_MARGIN as i32
        } else {
            0
        },
        pad_right: if prefers_gpu {
            theme::SCREEN_MARGIN as i32
        } else {
            0
        },
        pad_bottom: if prefers_gpu {
            theme::SCREEN_MARGIN as i32
        } else {
            0
        },
        is_gpu: prefers_gpu,
    }));

    let last_scroll_bounds = Arc::new(std::sync::Mutex::new(None));
    let animating_flag = Arc::new(AtomicBool::new(false));
    let program = BridgeProgram {
        boot: cfg.boot,
        update: cfg.update,
        view: cfg.view,
        subscription: cfg.subscription,
        style: cfg.style,
        regions: cfg.regions,
        scroll_bounds: cfg.scroll_bounds,
        is_animating: cfg.is_animating,
        last_regions: last_regions.clone(),
        last_scroll_bounds: last_scroll_bounds.clone(),
        animating_flag: animating_flag.clone(),
    };
    let (application, task) = runtime.enter(|| Instance::new(program));
    if let Some(stream) = iced_runtime::task::into_stream(task) {
        runtime.run(stream);
    }
    runtime.track(iced_futures::subscription::into_recipes(
        runtime.enter(|| application.subscription().map(Action::Output)),
    ));
    // The backdrop must be captured from the screen that hosts the panel.
    if let Some(name) = &cfg.target_screen {
        crate::backdrop::set_output_name(name);
    }
    if prefers_gpu_backend() {
        crate::backdrop::prefetch("DECKPANEL_NO_CAPTURE");
    }
    let start_mode = cfg
        .target_screen
        .map_or(StartMode::Active, StartMode::TargetScreen);

    let connection = Connection::connect_to_env()
        .map_err(|err| format!("failed to connect to Wayland display: {err}"))?;

    let ev: WindowState<IcedId> = WindowState::new(cfg.namespace)
        .with_start_mode(start_mode)
        .with_use_display_handle(true)
        .with_events_transparent(false)
        .with_option_size(Some((init_width, 0)))
        .with_layer(Layer::Overlay)
        .with_anchor(Anchor::Right | Anchor::Top | Anchor::Bottom)
        .with_exclusive_zone(0)
        .with_margin(init_margin)
        .with_keyboard_interacivity(KeyboardInteractivity::Exclusive)
        .with_connection(Some(layershellev::WithConnection::Value(connection)))
        .build()
        .map_err(|err| format!("failed to create layer-shell surface: {err}"))?;

    let compositor_settings = iced_graphics::Settings {
        default_font: iced::Font::DEFAULT,
        default_text_size: iced::Pixels(16.0),
        antialiasing: None,
        vsync: true,
    };

    let mut ctx = HostContext {
        application,
        runtime,
        proxy,
        compositor_settings,
        compositor: None,
        renderer: None,
        surface: None,
        wpviewport: None,
        last_buffer_scale: None,
        iced_id: IcedId::unique(),
        layer_id: None,
        window_size: Size::new(init_width, 0),
        scale_factor: 1.0,
        cached_surface_dims: None,
        viewport: Viewport::with_physical_size(Size::new(init_width, 1), 1.0),
        ui_cache: None,
        cursor_pos: None,
        mouse_on_surface: false,
        active_touches: HashSet::new(),
        modifiers: ModifiersState::default(),
        mouse_interaction: mouse::Interaction::None,
        effects: None,
        iced_events: Vec::new(),
        messages: Vec::new(),
        last_regions,
        last_scroll_bounds,
        animating_flag,
        key_repeat: KeyRepeatTracker::default(),
        touch_tracker: TouchGestureTracker::new(),
        is_gpu: prefers_gpu,
        configured_layout_for_gpu: prefers_gpu,
        last_reported_size: None,
        init_failed: false,
    };

    let init_error: Arc<std::sync::Mutex<Option<String>>> = Arc::new(std::sync::Mutex::new(None));
    let init_error_cb = init_error.clone();

    let loop_result = ev.running_with_proxy(receiver, move |event, ev, lid| {
        let mut ret = ReturnData::None;
        let mut should_exit = ctx.init_failed;

        match event {
            LayerShellEvent::InitRequest => {
                ret = ReturnData::RequestBind;
            }
            LayerShellEvent::BindProvide(globals, qh) => {
                match globals.bind::<WlCompositor, _, _>(qh, 1..=1, ()) {
                    Ok(compositor) => {
                        ctx.effects = Some(WaylandEffects::bind(globals, qh, compositor));
                    }
                    Err(err) => {
                        if let Ok(mut slot) = init_error_cb.lock() {
                            *slot = Some(format!("could not bind wl_compositor: {err}"));
                        }
                        ctx.init_failed = true;
                        should_exit = true;
                    }
                }
            }
            LayerShellEvent::RequestMessages(ref msg) => {
                if ctx.init_failed {
                    should_exit = true;
                } else if matches!(msg, layershellev::DispatchMessage::RequestRefresh { .. }) {
                    // Initialize compositor using the runtime executor (parks properly
                    // instead of busy-spinning on a noop waker).
                    if ctx.compositor.is_none()
                        && let Some(ls_win) = lid.and_then(|id| ev.get_unit_with_id(id))
                    {
                        let wrapper = Arc::new(ls_win.gen_wrapper());
                        let display = ev.display_wrapper();
                        match ctx.init_compositor(wrapper, display) {
                            Ok(()) => {
                                if let Some(id) = lid {
                                    ctx.handle_refresh(ev, id);
                                }
                            }
                            Err(err) => {
                                if let Ok(mut slot) = init_error_cb.lock() {
                                    *slot = Some(err);
                                }
                                ctx.init_failed = true;
                                should_exit = true;
                            }
                        }
                    } else if let Some(id) = lid {
                        ctx.handle_refresh(ev, id);
                    }
                } else if matches!(msg, layershellev::DispatchMessage::Closed) {
                    should_exit = true;
                } else {
                    ctx.handle_window_message(msg);
                }
            }
            LayerShellEvent::UserEvent(action) if !ctx.init_failed => {
                ctx.handle_action(ev, action, &mut should_exit);
            }
            LayerShellEvent::NormalDispatch if !ctx.init_failed => {
                ctx.handle_normal_dispatch(ev);
            }
            _ => {}
        }

        if should_exit {
            ReturnData::RequestExit
        } else {
            ret
        }
    });
    if let Some(err) = init_error.lock().ok().and_then(|mut slot| slot.take()) {
        return Err(err);
    }
    loop_result.map_err(|err| format!("layer-shell event loop error: {err}"))
}

fn map_modifiers(m: ModifiersState) -> keyboard::Modifiers {
    let mut out = keyboard::Modifiers::empty();
    if m.shift_key() {
        out |= keyboard::Modifiers::SHIFT;
    }
    if m.control_key() {
        out |= keyboard::Modifiers::CTRL;
    }
    if m.alt_key() {
        out |= keyboard::Modifiers::ALT;
    }
    if m.meta_key() {
        out |= keyboard::Modifiers::LOGO;
    }
    out
}

fn map_key(key: &LKey) -> keyboard::Key {
    use keyboard::key::Named;
    match key {
        LKey::Named(n) => {
            use layershellev::keyboard::NamedKey as NK;
            let named = match n {
                NK::ArrowUp => Named::ArrowUp,
                NK::ArrowDown => Named::ArrowDown,
                NK::ArrowLeft => Named::ArrowLeft,
                NK::ArrowRight => Named::ArrowRight,
                NK::Enter => Named::Enter,
                NK::Escape => Named::Escape,
                NK::PageUp => Named::PageUp,
                NK::PageDown => Named::PageDown,
                NK::Tab => Named::Tab,
                NK::Backspace => Named::Backspace,
                NK::Home => Named::Home,
                NK::End => Named::End,
                _ => return keyboard::Key::Unidentified,
            };
            keyboard::Key::Named(named)
        }
        LKey::Character(s) => keyboard::Key::Character(s.as_str().into()),
        _ => keyboard::Key::Unidentified,
    }
}

fn cursor_shape_name(interaction: mouse::Interaction) -> &'static str {
    use mouse::Interaction;
    match interaction {
        Interaction::Pointer => Shape::Pointer.name(),
        Interaction::Text => Shape::Text.name(),
        Interaction::Grab => Shape::Grab.name(),
        Interaction::Grabbing => Shape::Grabbing.name(),
        Interaction::NotAllowed => Shape::NotAllowed.name(),
        Interaction::ResizingHorizontally => Shape::EwResize.name(),
        Interaction::ResizingVertically => Shape::NsResize.name(),
        _ => Shape::Default.name(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounded_rect_strips_stay_inside_bounds_and_match_radius() {
        let rect = RoundedRect {
            x: 36,
            y: 24,
            w: 82,
            h: 672,
            r: 30,
        };
        let strips = rounded_rect_strips(rect, 640, 720);
        assert!(!strips.is_empty());
        for s in &strips {
            assert!(s.x >= rect.x && s.x + s.w <= rect.x + rect.w);
            assert!(s.y >= rect.y && s.y + s.h <= rect.y + rect.h);
            assert!(s.w > 0 && s.h > 0);
        }
        // Top corner strip must be narrower than the middle body strip.
        let top_w = strips.iter().filter(|s| s.y == rect.y).map(|s| s.w).sum::<i32>();
        let mid_w = strips
            .iter()
            .filter(|s| s.y <= rect.y + 300 && s.y + s.h > rect.y + 300)
            .map(|s| s.w)
            .sum::<i32>();
        assert!(top_w > 0 && top_w < mid_w, "top_w={top_w}, mid_w={mid_w}");
    }

    #[test]
    fn blade_regions_keep_24px_visual_margin_with_gpu_apron() {
        let reg = BladeRegions {
            slide_x: 0,
            blur: false,
            pad_top: theme::SCREEN_MARGIN as i32,
            pad_right: theme::SCREEN_MARGIN as i32,
            pad_bottom: theme::SCREEN_MARGIN as i32,
            is_gpu: true,
        };
        let (surf_w, margin) = initial_surface_layout(true);
        assert_eq!(margin, (0, 0, 0, 0));
        let (rail, sheet) = reg.rects(surf_w, 720);
        assert_eq!(rail.y, 24);
        assert_eq!(720 - (rail.y + rail.h), 24);
        assert_eq!(surf_w as i32 - (sheet.x + sheet.w), 24);
        assert_eq!(sheet.x - (rail.x + rail.w), theme::BLADE_GAP as i32);
    }

    #[test]
    fn key_repeat_tracker_detects_held_keys_and_clears_on_release_or_unfocus() {
        let enter = keyboard::Key::Named(keyboard::key::Named::Enter);
        let down = keyboard::Key::Named(keyboard::key::Named::ArrowDown);
        let mut tracker = KeyRepeatTracker::default();

        assert!(!tracker.on_press(&enter, false));
        assert!(tracker.on_press(&enter, false));
        assert!(tracker.on_press(&enter, false));
        assert!(!tracker.on_press(&down, false));
        assert!(tracker.on_press(&down, false));

        tracker.on_release(&enter);
        assert!(!tracker.on_press(&enter, false));
        assert!(tracker.on_press(&down, false));

        tracker.clear();
        assert!(!tracker.on_press(&enter, false));
        assert!(!tracker.on_press(&down, false));
        assert!(tracker.on_press(&enter, true));
    }

    #[test]
    fn axis_scroll_skips_zero_events_and_uses_unscaled_discrete_steps() {
        assert_eq!(map_axis_scroll(0.0, 0.0, 0, 0), None);
        assert_eq!(
            map_axis_scroll(0.0, 0.0, 0, 1),
            Some(mouse::ScrollDelta::Lines { x: 0.0, y: -1.0 })
        );
        assert_eq!(
            map_axis_scroll(0.0, 0.0, -2, 0),
            Some(mouse::ScrollDelta::Lines { x: 2.0, y: 0.0 })
        );
        assert_eq!(
            map_axis_scroll(0.0, 24.0, 0, 1),
            Some(mouse::ScrollDelta::Pixels { x: 0.0, y: -24.0 })
        );
    }

    #[test]
    fn scroll_rect_fallback_excludes_rail_header_and_footer() {
        let reg = BladeRegions {
            slide_x: 0,
            blur: false,
            pad_top: theme::SCREEN_MARGIN as i32,
            pad_right: theme::SCREEN_MARGIN as i32,
            pad_bottom: theme::SCREEN_MARGIN as i32,
            is_gpu: true,
        };
        let (surf_w, _) = initial_surface_layout(true);
        let rect = scroll_rect_fallback(reg, surf_w, 720);
        assert!(!rect.contains(50.0, 360.0)); // rail
        assert!(!rect.contains(rect.x + 100.0, 60.0)); // header
        assert!(!rect.contains(rect.x + 100.0, 680.0)); // footer
        assert!(rect.contains(rect.x + 100.0, 360.0)); // body
    }

    #[test]
    fn compute_viewport_metrics_rounds_fractional_and_snaps_without_viewport() {
        let (phys, scale) = compute_viewport_metrics(629, 721, 1.25, true);
        assert_eq!(phys, Size::new(786, 901));
        assert_eq!(scale, 1.25);

        let (phys_no_vp, scale_no_vp) = compute_viewport_metrics(628, 720, 1.25, false);
        assert_eq!(phys_no_vp, Size::new(628, 720));
        assert_eq!(scale_no_vp, 1.0);

        let (phys_no_vp_2x, scale_no_vp_2x) = compute_viewport_metrics(628, 720, 1.75, false);
        assert_eq!(phys_no_vp_2x, Size::new(1256, 1440));
        assert_eq!(scale_no_vp_2x, 2.0);
    }
}
