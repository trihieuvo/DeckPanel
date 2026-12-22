//! Liquid Glass renderer for Iced 0.14 + `wgpu`, shared verbatim by GlassKey and DeckPanel.
//!
//! Every glass surface is one instance of a single WGSL shader:
//! rounded-rect SDF → bezel refraction → frost → luminance remap ("vibrancy") →
//! tint → rim light → press light → drop shadow.
//!
//! Legibility comes from the luminance remap, not from an opaque veil: whatever
//! lies behind keeps its colour and shape, but its brightness is squeezed into
//! a range that always contrasts with the ink of the current [`Tone`].
//!
//! The bezel bend, rim light and press light follow the optics of bilalgursen/liquid-glass (MIT, Copyright (c) 2026 Bilal Abdullah
//! Gürşen) and its Glisse/Glass-HQ sources, rewritten in WGSL.

use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU32, Ordering},
};

use bytemuck::{Pod, Zeroable};
use iced::{
    Color, Element, Length, Rectangle,
    widget::shader::{Pipeline, Primitive, Program},
};
use iced_renderer::wgpu::wgpu;

use crate::backdrop::BackdropImage;

// ---------------------------------------------------------------------------
// Tone
// ---------------------------------------------------------------------------

/// Which way the glass leans: dark glass with white ink, or light glass with dark ink.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Dark,
    Light,
}

/// Backdrops brighter than this (mean sRGB luma) get light glass.
const LIGHT_ABOVE: f32 = 0.62;

static LIGHT_TONE: AtomicBool = AtomicBool::new(false);

pub fn tone() -> Tone {
    if LIGHT_TONE.load(Ordering::Relaxed) {
        Tone::Light
    } else {
        Tone::Dark
    }
}

/// Picks the tone for a backdrop. `GLASS_TONE=light|dark` overrides the choice.
pub fn adapt_tone(mean_luma: f32) -> Tone {
    let tone = match std::env::var("GLASS_TONE").as_deref() {
        Ok("light") => Tone::Light,
        Ok("dark") => Tone::Dark,
        _ if mean_luma > LIGHT_ABOVE => Tone::Light,
        _ => Tone::Dark,
    };
    LIGHT_TONE.store(tone == Tone::Light, Ordering::Relaxed);
    tone
}

// ---------------------------------------------------------------------------
// Motion
// ---------------------------------------------------------------------------

/// Lightweight damped spring.
#[derive(Debug, Clone, Copy)]
pub struct Spring {
    pub value: f32,
    pub velocity: f32,
    pub target: f32,
    omega: f32,
    zeta: f32,
}

impl Spring {
    pub const fn new(initial: f32, omega: f32, zeta: f32) -> Self {
        Self { value: initial, velocity: 0.0, target: initial, omega, zeta }
    }

    pub fn set_target(&mut self, target: f32) {
        self.target = target;
    }

    /// Changes how quick and how bouncy the spring is, keeping its motion.
    pub fn retune(&mut self, omega: f32, zeta: f32) {
        self.omega = omega;
        self.zeta = zeta;
    }

    pub fn snap_to(&mut self, value: f32) {
        self.value = value;
        self.target = value;
        self.velocity = 0.0;
    }

    pub fn is_settled(&self) -> bool {
        (self.value - self.target).abs() < 0.001 && self.velocity.abs() < 0.005
    }

    /// Steps with sub-stepping; returns true while still moving.
    pub fn step(&mut self, dt_secs: f32) -> bool {
        let dt = dt_secs.clamp(0.0, 0.05);
        if dt <= 0.0 {
            return !self.is_settled();
        }
        let steps = ((dt / 0.004).ceil() as usize).clamp(1, 16);
        let h = dt / steps as f32;
        let k = self.omega * self.omega;
        let c = 2.0 * self.zeta * self.omega;
        for _ in 0..steps {
            let accel = k * (self.target - self.value) - c * self.velocity;
            self.velocity += accel * h;
            self.value += self.velocity * h;
        }
        if self.is_settled() {
            self.value = self.target;
            self.velocity = 0.0;
            false
        } else {
            true
        }
    }
}

/// `GLASS_SLOWMO=8` plays every glass animation eight times slower (for tuning).
pub fn motion_dt(dt: f32) -> f32 {
    static SLOW: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    let slow = *SLOW.get_or_init(|| {
        std::env::var("GLASS_SLOWMO")
            .ok()
            .and_then(|v| v.parse::<f32>().ok())
            .filter(|v| *v >= 1.0)
            .unwrap_or(1.0)
    });
    dt / slow
}

/// False when the desktop's animations are switched off (Plasma's "Animation
/// speed: Instant"). `GLASS_MOTION=0|1` overrides it.
pub fn motion_enabled() -> bool {
    if cfg!(test) {
        return true;
    }
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        if std::env::var_os("GLASS_MOTION").is_some() {
            return crate::backdrop::env_enabled("GLASS_MOTION");
        }
        let config = std::env::var_os("XDG_CONFIG_HOME")
            .map(std::path::PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| std::path::Path::new(&home).join(".config")));
        config
            .and_then(|dir| std::fs::read_to_string(dir.join("kdeglobals")).ok())
            .and_then(|text| animation_factor(&text))
            .is_none_or(|factor| factor > 0.0)
    })
}

/// `AnimationDurationFactor` from the `[KDE]` group of a kdeglobals file.
fn animation_factor(kdeglobals: &str) -> Option<f32> {
    let mut in_kde = false;
    for line in kdeglobals.lines().map(str::trim) {
        if line.starts_with('[') {
            in_kde = line == "[KDE]";
        } else if in_kde
            && let Some((key, value)) = line.split_once('=')
            && key.trim() == "AnimationDurationFactor"
        {
            return value.trim().parse().ok();
        }
    }
    None
}

/// Axis-aligned box in logical px.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Area {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Area {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    pub fn center(self) -> (f32, f32) {
        (self.x + self.w * 0.5, self.y + self.h * 0.5)
    }

    pub fn grow(self, dx: f32, dy: f32) -> Self {
        Self::new(self.x - dx, self.y - dy, self.w + dx * 2.0, self.h + dy * 2.0)
    }

    /// Fraction of `other` covered by `self`, 0..=1.
    #[allow(dead_code)]
    pub fn cover_of(self, other: Area) -> f32 {
        let w = (self.x + self.w).min(other.x + other.w) - self.x.max(other.x);
        let h = (self.y + self.h).min(other.y + other.h) - self.y.max(other.y);
        if w <= 0.0 || h <= 0.0 || other.w <= 0.0 || other.h <= 0.0 {
            0.0
        } else {
            ((w * h) / (other.w * other.h)).min(1.0)
        }
    }
}

/// A highlight that glides between targets: the edges facing the way it goes
/// run ahead and the ones behind catch up, so it stretches a little along its
/// path. Critically damped, so it never overshoots and is there in about 0.2 s:
/// slow enough for the eye to follow at 60 Hz, quick enough not to be waited for.
#[derive(Debug, Clone, Copy)]
pub struct Glide {
    /// Left, top, right, bottom and corner radius.
    edges: [Spring; 5],
    target: Option<(Area, f32)>,
}

const GLIDE_LEAD: f32 = 30.0;
const GLIDE_TRAIL: f32 = 21.0;

impl Default for Glide {
    fn default() -> Self {
        Self::new()
    }
}

impl Glide {
    pub const fn new() -> Self {
        Self { edges: [Spring::new(0.0, GLIDE_LEAD, 1.0); 5], target: None }
    }

    /// Forget the target; the next one is taken without motion.
    pub fn clear(&mut self) {
        self.target = None;
    }

    /// Sends the highlight to `area`. Returns true when the target changed.
    pub fn retarget(&mut self, area: Area, radius: f32) -> bool {
        if self.target == Some((area, radius)) {
            return false;
        }
        let goal = [area.x, area.y, area.x + area.w, area.y + area.h, radius];
        if self.target.is_none() || !motion_enabled() {
            for (edge, v) in self.edges.iter_mut().zip(goal) {
                edge.snap_to(v);
            }
        } else {
            let (cx, cy) = area.center();
            let from = self.area();
            let (fx, fy) = from.center();
            let (dx, dy) = (cx - fx, cy - fy);
            // A very long hop (wrap-around) would sweep across everything in
            // between: come in from just beside the destination instead.
            let reach = (area.h.max(from.h) * 4.5).max(area.w.max(from.w) * 2.6);
            let dist = dx.hypot(dy);
            if dist > reach {
                let keep = area.h * 0.6 / dist;
                let (ox, oy) = (dx * keep, dy * keep);
                for (edge, v) in self.edges.iter_mut().zip([
                    goal[0] - ox,
                    goal[1] - oy,
                    goal[2] - ox,
                    goal[3] - oy,
                    radius,
                ]) {
                    edge.snap_to(v);
                }
            }
            let pace = |ahead: bool| if ahead { GLIDE_LEAD } else { GLIDE_TRAIL };
            let paces = [pace(dx <= 0.0), pace(dy <= 0.0), pace(dx >= 0.0), pace(dy >= 0.0), GLIDE_LEAD];
            for ((edge, v), omega) in self.edges.iter_mut().zip(goal).zip(paces) {
                edge.retune(omega, 1.0);
                edge.set_target(v);
            }
        }
        self.target = Some((area, radius));
        true
    }

    fn area(&self) -> Area {
        let [x0, y0, x1, y1, _] = self.edges.map(|e| e.value);
        Area::new(x0, y0, (x1 - x0).max(1.0), (y1 - y0).max(1.0))
    }

    pub fn is_animating(&self) -> bool {
        self.target.is_some() && self.edges.iter().any(|e| !e.is_settled())
    }

    pub fn step(&mut self, dt: f32) -> bool {
        for edge in &mut self.edges {
            edge.step(dt);
            // A twentieth of a pixel is there already.
            if (edge.value - edge.target).abs() < 0.05 && edge.velocity.abs() < 4.0 {
                edge.snap_to(edge.target);
            }
        }
        self.is_animating()
    }

    /// Where the highlight is this frame, and its corner radius.
    pub fn frame(&self) -> Option<(Area, f32)> {
        self.target?;
        Some((self.area(), self.edges[4].value.max(0.0)))
    }
}

/// Press feedback: the glass swells a touch and lights up from the point that
/// was pressed the moment it is pressed, stays so while held, and settles on
/// release.
#[derive(Debug, Clone, Copy)]
pub struct Pulse {
    swell: Spring,
    glow: f32,
    age: f32,
    held: bool,
}

/// Even the shortest tap is shown for this long.
const PULSE_MIN: f32 = 0.07;
const LIGHT_RISE: f32 = 0.035;
const LIGHT_FADE: f32 = 0.24;

impl Default for Pulse {
    fn default() -> Self {
        Self::tap()
    }
}

impl Pulse {
    /// A press that lasts until [`Pulse::release`].
    pub fn hold() -> Self {
        let mut swell = Spring::new(0.0, 42.0, 0.8);
        swell.set_target(1.0);
        Self { swell, glow: 0.0, age: 0.0, held: true }
    }

    /// A press that lets go by itself.
    pub fn tap() -> Self {
        Self { held: false, ..Self::hold() }
    }

    /// Pressed again while still settling.
    #[allow(dead_code)]
    pub fn press(&mut self) {
        self.swell.retune(42.0, 0.8);
        self.swell.set_target(1.0);
        self.age = 0.0;
        self.held = true;
    }

    pub fn release(&mut self) {
        self.held = false;
    }

    #[allow(dead_code)]
    pub fn is_held(&self) -> bool {
        self.held
    }

    /// False once there is nothing left to show.
    pub fn is_alive(&self) -> bool {
        self.held || self.is_animating()
    }

    /// False while resting, held or gone.
    pub fn is_animating(&self) -> bool {
        !self.swell.is_settled()
            || if self.held { self.glow < 1.0 } else { self.glow > 0.0 || self.age < PULSE_MIN }
    }

    /// Returns true while it still moves.
    pub fn step(&mut self, dt: f32) -> bool {
        let dt = dt.clamp(0.0, 0.05);
        self.age += dt;
        if self.held || self.age < PULSE_MIN {
            self.glow = (self.glow + dt / LIGHT_RISE).min(1.0);
        } else {
            if self.swell.target != 0.0 {
                self.swell.retune(27.0, 0.72);
                self.swell.set_target(0.0);
            }
            self.glow = (self.glow - dt / LIGHT_FADE).max(0.0);
        }
        self.swell.step(dt);
        if !motion_enabled() {
            self.swell.snap_to(self.swell.target);
        }
        self.is_animating()
    }

    /// Extra half-width and half-height in logical px.
    pub fn grow(&self) -> f32 {
        if motion_enabled() { self.swell.value * 2.0 } else { 0.0 }
    }

    /// Press light strength, 0..=1.
    pub fn light(&self) -> f32 {
        self.glow * self.glow * (3.0 - 2.0 * self.glow)
    }
}

/// How long to wait for the picture behind the glass before showing it anyway.
const REVEAL_PATIENCE: f32 = 0.25;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    /// Out of sight until there is something finished to show.
    Waiting,
    Shown,
    Leaving,
}

/// Slides a surface in from the edge it is docked to, and back out.
#[derive(Debug, Clone, Copy)]
pub struct Reveal {
    /// 1 = out of sight, 0 = in place.
    away: Spring,
    waited: f32,
    stage: Stage,
}

impl Reveal {
    pub fn hidden() -> Self {
        Self { away: Spring::new(1.0, 17.0, 1.0), waited: 0.0, stage: Stage::Waiting }
    }

    /// In place at once, for windows that do not slide.
    pub fn shown() -> Self {
        Self { away: Spring::new(0.0, 17.0, 1.0), waited: 0.0, stage: Stage::Shown }
    }

    /// Advances by `dt`; `ready` says that everything worth waiting for is there.
    pub fn step(&mut self, dt: f32, ready: bool) {
        // The first frames also set up the GPU: better a little late than a jump.
        let dt = dt.min(1.0 / 50.0);
        if self.stage == Stage::Waiting {
            self.waited += dt;
            if !ready && self.waited < REVEAL_PATIENCE {
                return;
            }
            self.stage = Stage::Shown;
            self.away.set_target(0.0);
            if !motion_enabled() {
                self.away.snap_to(0.0);
            }
        }
        self.away.step(dt);
    }

    /// Starts sliding out. Returns false when there is nothing to wait for.
    pub fn leave(&mut self) -> bool {
        if self.stage == Stage::Waiting || !motion_enabled() {
            self.away.snap_to(1.0);
        }
        self.stage = Stage::Leaving;
        // Aiming past the edge keeps it from creeping over the last pixels.
        self.away.set_target(1.15);
        self.away.retune(20.0, 1.0);
        !self.is_gone()
    }

    pub fn is_leaving(&self) -> bool {
        self.stage == Stage::Leaving
    }

    pub fn is_gone(&self) -> bool {
        self.is_leaving() && self.away.value >= 0.998
    }

    /// Still out of sight, before sliding in.
    pub fn is_waiting(&self) -> bool {
        self.stage == Stage::Waiting
    }

    pub fn is_animating(&self) -> bool {
        self.stage == Stage::Waiting || (!self.away.is_settled() && !self.is_gone())
    }

    /// 1 = out of sight, 0 = in place.
    pub fn away(&self) -> f32 {
        self.away.value.clamp(0.0, 1.0)
    }
}

// ---------------------------------------------------------------------------
// Materials
// ---------------------------------------------------------------------------

/// Optical recipe of a glass surface. Lengths are logical px; colours sRGB.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Material {
    /// Brightness range what lies behind is remapped into (black → `lo`, white → `hi`).
    pub lo: f32,
    pub hi: f32,
    pub saturation: f32,
    /// Gaussian-like frost radius.
    pub blur: f32,
    pub tint: [f32; 4],
    /// Bezel width; it bends what is behind by the same distance at the very edge.
    pub bevel: f32,
    pub bend: f32,
    pub dispersion: f32,
    /// Rim light strength.
    pub rim: f32,
    pub shadow: f32,
    pub shadow_soft: f32,
    pub shadow_dy: f32,
    pub opacity: f32,
    /// Opacity when there is no backdrop picture (compositor blur or plain window).
    pub fallback_alpha: f32,
    /// Strength of the focus ring, a crisp outline in the tone's ink.
    pub ring: f32,
}

const fn material(lo: f32, hi: f32) -> Material {
    Material {
        lo,
        hi,
        saturation: 0.68,
        blur: 9.0,
        tint: [1.0, 1.0, 1.0, 0.0],
        bevel: 10.0,
        bend: 10.0,
        dispersion: 0.05,
        rim: 0.55,
        shadow: 0.16,
        shadow_soft: 8.0,
        shadow_dy: 3.0,
        opacity: 1.0,
        fallback_alpha: 0.5,
        ring: 0.0,
    }
}

impl Material {
    /// The large sheet everything else floats on.
    pub fn panel(tone: Tone) -> Self {
        let base = match tone {
            Tone::Dark => Material {
                tint: [0.06, 0.07, 0.09, 0.14],
                rim: 0.60,
                fallback_alpha: 0.66,
                ..material(0.06, 0.32)
            },
            Tone::Light => Material {
                tint: [1.0, 1.0, 1.0, 0.10],
                rim: 0.95,
                saturation: 0.92,
                fallback_alpha: 0.70,
                ..material(0.66, 0.88)
            },
        };
        Material { blur: 17.0, bevel: 26.0, bend: 26.0, dispersion: 0.08, shadow: 0.0, ..base }
    }

    /// A clear key or button.
    pub fn key(tone: Tone) -> Self {
        match tone {
            Tone::Dark => Material {
                tint: [1.0, 1.0, 1.0, 0.045],
                rim: 0.50,
                fallback_alpha: 0.16,
                ..material(0.18, 0.43)
            },
            Tone::Light => Material {
                tint: [1.0, 1.0, 1.0, 0.28],
                rim: 1.0,
                saturation: 0.75,
                shadow: 0.13,
                fallback_alpha: 0.55,
                ..material(0.86, 0.97)
            },
        }
    }

    /// A recessed, quieter key (modifiers, navigation).
    pub fn key_quiet(tone: Tone) -> Self {
        match tone {
            Tone::Dark => Material {
                tint: [0.0, 0.0, 0.0, 0.14],
                rim: 0.32,
                fallback_alpha: 0.30,
                ..material(0.11, 0.33)
            },
            Tone::Light => Material {
                tint: [0.55, 0.58, 0.64, 0.14],
                rim: 0.75,
                shadow: 0.10,
                saturation: 0.95,
                fallback_alpha: 0.45,
                ..material(0.74, 0.89)
            },
        }
    }

    /// Solid "crystal": the cursor. Its ink is the opposite of the tone's.
    pub fn crystal(tone: Tone) -> Self {
        match tone {
            Tone::Dark => Material {
                tint: [1.0, 1.0, 1.0, 0.60],
                rim: 1.0,
                saturation: 0.5,
                shadow: 0.32,
                shadow_soft: 12.0,
                shadow_dy: 4.0,
                fallback_alpha: 0.95,
                ..material(0.84, 1.0)
            },
            Tone::Light => Material {
                tint: [0.06, 0.07, 0.09, 0.40],
                rim: 0.80,
                saturation: 0.45,
                shadow: 0.28,
                shadow_soft: 12.0,
                shadow_dy: 4.0,
                fallback_alpha: 0.94,
                ..material(0.15, 0.31)
            },
        }
    }

    /// A card or toolbar pill resting on a panel.
    pub fn card(tone: Tone) -> Self {
        match tone {
            Tone::Dark => Material {
                tint: [1.0, 1.0, 1.0, 0.025],
                rim: 0.42,
                shadow: 0.13,
                fallback_alpha: 0.12,
                ..material(0.13, 0.37)
            },
            Tone::Light => Material {
                tint: [1.0, 1.0, 1.0, 0.22],
                rim: 0.90,
                saturation: 0.8,
                shadow: 0.10,
                fallback_alpha: 0.42,
                ..material(0.81, 0.95)
            },
        }
    }

    /// The chosen option: brighter glass that keeps the tone's own ink.
    pub fn selected(tone: Tone) -> Self {
        match tone {
            Tone::Dark => Material {
                tint: [1.0, 1.0, 1.0, 0.07],
                rim: 1.0,
                shadow: 0.26,
                shadow_soft: 9.0,
                fallback_alpha: 0.24,
                ..material(0.31, 0.52)
            },
            Tone::Light => Material {
                tint: [1.0, 1.0, 1.0, 0.60],
                rim: 1.0,
                saturation: 0.9,
                shadow: 0.22,
                shadow_soft: 9.0,
                fallback_alpha: 0.85,
                ..material(0.90, 1.0)
            },
        }
    }

    /// The gamepad cursor on a card: bright glass with a crisp ring.
    #[allow(dead_code)]
    pub fn halo(tone: Tone) -> Self {
        match tone {
            Tone::Dark => Material {
                tint: [1.0, 1.0, 1.0, 0.05],
                rim: 1.4,
                ring: 0.85,
                shadow: 0.34,
                shadow_soft: 12.0,
                shadow_dy: 4.0,
                fallback_alpha: 0.22,
                ..material(0.21, 0.45)
            },
            Tone::Light => Material {
                tint: [1.0, 1.0, 1.0, 0.45],
                rim: 1.2,
                ring: 0.82,
                saturation: 0.95,
                shadow: 0.26,
                shadow_soft: 12.0,
                shadow_dy: 4.0,
                fallback_alpha: 0.80,
                ..material(0.88, 1.0)
            },
        }
    }

    /// Light alone, for surfaces that only show themselves while pressed.
    #[allow(dead_code)]
    pub fn touch(tone: Tone) -> Self {
        Material { shadow: 0.0, rim: 0.4, ..Self::selected(tone) }
    }

    pub fn tinted(mut self, color: Color, cover: f32) -> Self {
        self.tint = [color.r, color.g, color.b, cover];
        self
    }

    pub fn faded(mut self, opacity: f32) -> Self {
        self.opacity *= opacity.clamp(0.0, 1.0);
        self.shadow *= opacity.clamp(0.0, 1.0);
        self
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GlassShape {
    pub area: Area,
    pub radius: f32,
    pub material: Material,
    /// Press light: (x, y) and strength.
    pub light: Option<(f32, f32, f32)>,
}

impl GlassShape {
    pub fn new(area: Area, radius: f32, material: Material) -> Self {
        let radius = radius.max(0.0).min(area.w * 0.5).min(area.h * 0.5);
        Self { area, radius, material, light: None }
    }

    pub fn light(mut self, x: f32, y: f32, strength: f32) -> Self {
        self.light = (strength > 0.001).then_some((x, y, strength));
        self
    }

    /// Everything this shape paints, shadow included.
    pub fn reach(&self) -> Area {
        let pad = self.material.shadow_soft * 1.6 + self.material.shadow_dy + 2.0;
        self.area.grow(pad, pad)
    }
}

// ---------------------------------------------------------------------------
// GPU side
// ---------------------------------------------------------------------------

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
struct GpuShape {
    rect: [f32; 4],
    tint: [f32; 4],
    g0: [f32; 4],
    g1: [f32; 4],
    g2: [f32; 4],
    g3: [f32; 4],
    g4: [f32; 4],
}

impl GpuShape {
    fn new(s: &GlassShape, ox: f32, oy: f32, has_backdrop: bool) -> Self {
        let m = s.material;
        let half = s.area.w.min(s.area.h) * 0.5;
        let bevel = m.bevel.min(half * 0.72).max(1.0);
        let (lx, ly, strength) = s.light.unwrap_or((0.0, 0.0, 0.0));
        let light_radius = (s.area.w.max(s.area.h) * 0.9).clamp(36.0, 180.0);
        Self {
            rect: [s.area.x + ox, s.area.y + oy, s.area.w, s.area.h],
            tint: m.tint,
            g0: [s.radius, bevel, m.bend.min(bevel), m.dispersion],
            g1: [m.lo, m.hi, m.saturation, m.blur],
            g2: [m.rim, m.shadow, m.shadow_soft, m.shadow_dy],
            g3: [m.ring, m.opacity, strength, light_radius],
            g4: [lx + ox, ly + oy, m.fallback_alpha, if has_backdrop { 1.0 } else { 0.0 }],
        }
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
struct Globals {
    /// xy = logical surface size, z = physical px per logical px.
    view: [f32; 4],
    /// x = backdrop texels per logical px.
    env: [f32; 4],
}

const SHADER: &str = r#"
struct Globals {
    view: vec4<f32>,
    env: vec4<f32>,
};

struct Shape {
    rect: vec4<f32>,
    tint: vec4<f32>,
    g0: vec4<f32>, // radius, bevel, bend, dispersion
    g1: vec4<f32>, // lo, hi, saturation, blur
    g2: vec4<f32>, // rim, shadow, shadow softness, shadow offset
    g3: vec4<f32>, // focus ring, opacity, light strength, light radius
    g4: vec4<f32>, // light x, light y, fallback alpha, has backdrop
};

@group(0) @binding(0) var<uniform> globals: Globals;
@group(0) @binding(1) var<storage, read> shapes: array<Shape>;
@group(0) @binding(2) var backdrop_tex: texture_2d<f32>;
@group(0) @binding(3) var backdrop_sampler: sampler;

struct VSOut {
    @builtin(position) position: vec4<f32>,
    @location(0) pos: vec2<f32>,
    @location(1) @interpolate(flat) idx: u32,
};

@vertex
fn vs_main(@builtin(vertex_index) vi: u32, @builtin(instance_index) ii: u32) -> VSOut {
    let s = shapes[ii];
    var corner = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0), vec2<f32>(1.0, 0.0), vec2<f32>(1.0, 1.0),
        vec2<f32>(0.0, 0.0), vec2<f32>(1.0, 1.0), vec2<f32>(0.0, 1.0),
    );
    let pad = s.g2.z * 1.6 + s.g2.w + 2.0;
    let sp = mix(s.rect.xy - vec2<f32>(pad), s.rect.xy + s.rect.zw + vec2<f32>(pad), corner[vi]);
    let uv = sp / globals.view.xy;
    var out: VSOut;
    out.position = vec4<f32>(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, 0.0, 1.0);
    out.pos = sp;
    out.idx = ii;
    return out;
}

fn sd_box(p: vec2<f32>, center: vec2<f32>, half: vec2<f32>, r: f32) -> f32 {
    let rr = min(r, min(half.x, half.y));
    let q = abs(p - center) - half + vec2<f32>(rr);
    return length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0) - rr;
}

fn shape_sd(s: Shape, p: vec2<f32>) -> f32 {
    return sd_box(p, s.rect.xy + s.rect.zw * 0.5, s.rect.zw * 0.5, s.g0.x);
}

fn luma(c: vec3<f32>) -> f32 {
    return dot(c, vec3<f32>(0.2126, 0.7152, 0.0722));
}

/// What lies behind at surface position `p`, frosted by about `blur` logical px.
fn behind(p: vec2<f32>, blur: f32) -> vec3<f32> {
    let uv = clamp(p / globals.view.xy, vec2<f32>(0.001), vec2<f32>(0.999));
    let texels = blur * globals.env.x;
    let lod = max(log2(max(texels, 1.0)), 0.0);
    let o = vec2<f32>(blur * 0.55) / globals.view.xy;
    var c = textureSampleLevel(backdrop_tex, backdrop_sampler, uv + vec2<f32>(o.x, o.y * 0.35), lod).rgb;
    c += textureSampleLevel(backdrop_tex, backdrop_sampler, uv + vec2<f32>(-o.x, -o.y * 0.35), lod).rgb;
    c += textureSampleLevel(backdrop_tex, backdrop_sampler, uv + vec2<f32>(-o.x * 0.35, o.y), lod).rgb;
    c += textureSampleLevel(backdrop_tex, backdrop_sampler, uv + vec2<f32>(o.x * 0.35, -o.y), lod).rgb;
    return c * 0.25;
}

fn to_linear(c: vec3<f32>) -> vec3<f32> {
    return pow(clamp(c, vec3<f32>(0.0), vec3<f32>(1.0)), vec3<f32>(2.2));
}

@fragment
fn fs_main(in: VSOut) -> @location(0) vec4<f32> {
    let s = shapes[in.idx];
    let p = in.pos;
    let d = shape_sd(s, p);
    let px = 1.0 / max(globals.view.z, 0.5);
    let mask = clamp(0.5 - d / px, 0.0, 1.0);

    var shadow = 0.0;
    if (s.g2.y > 0.0 && mask < 1.0) {
        let soft = max(s.g2.z, 1.0);
        let sd = shape_sd(s, p - vec2<f32>(0.0, s.g2.w));
        shadow = (1.0 - smoothstep(-soft * 0.35, soft * 1.4, sd)) * s.g2.y * (1.0 - mask);
    }
    if (mask <= 0.0) {
        return vec4<f32>(0.0, 0.0, 0.0, shadow);
    }

    // Outward normal of the shape.
    let e = 0.75;
    let grad = vec2<f32>(
        shape_sd(s, p + vec2<f32>(e, 0.0)) - shape_sd(s, p - vec2<f32>(e, 0.0)),
        shape_sd(s, p + vec2<f32>(0.0, e)) - shape_sd(s, p - vec2<f32>(0.0, e)),
    );
    let dir = select(vec2<f32>(0.0, -1.0), normalize(grad), dot(grad, grad) > 1e-8);

    let center = s.rect.xy + s.rect.zw * 0.5;
    let local = p - center;
    let ny = clamp(local.y / max(s.rect.w * 0.5, 1.0), -1.0, 1.0);
    let bevel = s.g0.y;
    let t = clamp(-d / bevel, 0.0, 1.0);
    let lit = s.g1.y > 0.6;
    let has_backdrop = s.g4.w > 0.5;

    var col: vec3<f32>;
    var alpha = 1.0;
    if (has_backdrop) {
        // Rounded bezel: the rim shows what lies further in, fading to nothing at its inner end.
        let pull = s.g0.z * (1.0 - sqrt(max((2.0 - t) * t, 0.0)));
        let at = p - dir * pull;
        let blur = s.g1.w * mix(0.3, 1.0, smoothstep(0.0, 1.0, t));
        col = behind(at, blur);
        if (s.g0.w > 0.0 && pull > 0.6) {
            let split = dir * pull * s.g0.w;
            col.r = behind(at + split, blur).r;
            col.b = behind(at - split, blur).b;
        }
        // Vibrancy: keep the colour, squeeze the brightness into [lo, hi].
        let y = luma(col);
        let mapped = mix(s.g1.x, s.g1.y, y);
        let chroma = (col - vec3<f32>(y)) * s.g1.z;
        col = clamp(vec3<f32>(mapped) + chroma, vec3<f32>(0.0), vec3<f32>(1.0));
        col = mix(col, s.tint.rgb, s.tint.a);
    } else {
        col = mix(vec3<f32>(mix(s.g1.x, s.g1.y, 0.3)), s.tint.rgb, s.tint.a);
        alpha = s.g4.z;
    }

    // Soft reflection along the top, a little shading along the bottom lip.
    let top = 1.0 - smoothstep(-1.0, 0.15, ny);
    col = mix(col, vec3<f32>(1.0), top * select(0.055, 0.10, lit));
    let lip = (1.0 - smoothstep(0.0, bevel, -d)) * clamp(dir.y, 0.0, 1.0);
    col *= 1.0 - lip * 0.09;

    // Rim light: lit from the upper left, echoed lower right; it picks up the
    // colour of what is just outside, as a curved edge mirrors its surroundings.
    if (s.g2.x > 0.0) {
        var rim_col = vec3<f32>(1.0);
        if (has_backdrop && -d < 3.0) {
            let around = behind(p + dir * 16.0, 6.0);
            let hi = max(max(around.r, around.g), around.b);
            let lo = min(min(around.r, around.g), around.b);
            rim_col = mix(rim_col, around / max(hi, 0.001), clamp((hi - lo) * 1.6, 0.0, 0.75));
        }
        let to_light = abs(dir.x + dir.y);
        let width = 1.25 * sqrt(max(1.0, to_light));
        let along = clamp((-d - px * 0.25) / width, 0.0, 1.0);
        let strength = s.g2.x * (0.28 + 0.72 * pow(min(1.0, to_light / 1.15), 2.0));
        let line = strength * (1.0 - pow(along, 1.6));
        col = mix(col, rim_col, clamp(line, 0.0, 1.0));
        // Faint glow just inside the lit edges.
        let glow = (1.0 - smoothstep(0.0, bevel * 0.8, -d)) * min(1.0, to_light) * s.g2.x * 0.07;
        col += rim_col * glow;
        alpha = max(alpha, clamp(line * 0.8, 0.0, 1.0));
    }

    // Focus ring: white on dark glass, ink on light glass.
    if (s.g3.x > 0.0) {
        let ring = (1.0 - smoothstep(2.0 - px, 2.0 + px, -d)) * s.g3.x;
        let ink = select(vec3<f32>(1.0), vec3<f32>(0.08, 0.10, 0.14), lit);
        col = mix(col, ink, ring);
        alpha = max(alpha, ring);
    }

    // Press light.
    if (s.g3.z > 0.0) {
        let fall = max(1.0 - length(p - s.g4.xy) / max(s.g3.w, 1.0), 0.0);
        let white = s.g3.z * (0.12 + fall * 0.88) * select(0.34, 0.5, lit);
        col = mix(col, vec3<f32>(1.0), clamp(white, 0.0, 1.0));
        alpha = max(alpha, white);
    }

    let a = mask * alpha * s.g3.y;
    let out_a = a + shadow * (1.0 - a);
    return vec4<f32>(to_linear(col) * a, out_a);
}
"#;

/// Room for every surface of one frame; later shapes are dropped.
const MAX_SHAPES: u32 = 768;

#[derive(Debug)]
pub struct GlassPrimitive {
    shapes: Arc<Vec<GlassShape>>,
    backdrop: Option<Arc<BackdropImage>>,
    /// Where the primitive's own bounds are in the coordinates of its shapes.
    /// Iced moves the bounds along when it scrolls or translates a widget.
    origin: (f32, f32),
    start: AtomicU32,
    count: AtomicU32,
}

impl GlassPrimitive {
    pub fn new(
        shapes: Arc<Vec<GlassShape>>,
        origin: (f32, f32),
        backdrop: Option<Arc<BackdropImage>>,
    ) -> Self {
        Self { shapes, backdrop, origin, start: AtomicU32::new(0), count: AtomicU32::new(0) }
    }
}

#[derive(Debug)]
pub struct GlassPipeline {
    pipeline: wgpu::RenderPipeline,
    bind_layout: wgpu::BindGroupLayout,
    bind_group: wgpu::BindGroup,
    globals_buf: wgpu::Buffer,
    shapes_buf: wgpu::Buffer,
    backdrop_tex: wgpu::Texture,
    sampler: wgpu::Sampler,
    backdrop_tex_id: Option<u64>,
    used: u32,
    physical: (f32, f32),
}

impl Pipeline for GlassPipeline {
    fn new(device: &wgpu::Device, queue: &wgpu::Queue, format: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("glass.shader"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let buffer_entry = |binding, ty| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
            ty: wgpu::BindingType::Buffer {
                ty,
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        };
        let bind_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("glass.bind_layout"),
            entries: &[
                buffer_entry(0, wgpu::BufferBindingType::Uniform),
                buffer_entry(1, wgpu::BufferBindingType::Storage { read_only: true }),
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("glass.layout"),
            bind_group_layouts: &[&bind_layout],
            push_constant_ranges: &[],
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("glass.pipeline"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview: None,
            cache: None,
        });
        let globals_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("glass.globals"),
            size: std::mem::size_of::<Globals>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let shapes_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("glass.shapes"),
            size: u64::from(MAX_SHAPES) * std::mem::size_of::<GpuShape>() as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("glass.sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::FilterMode::Linear,
            ..wgpu::SamplerDescriptor::default()
        });
        let backdrop_tex = upload(device, queue, None);
        let bind_group = make_bind_group(
            device,
            &bind_layout,
            &globals_buf,
            &shapes_buf,
            &backdrop_tex,
            &sampler,
        );
        Self {
            pipeline,
            bind_layout,
            bind_group,
            globals_buf,
            shapes_buf,
            backdrop_tex,
            sampler,
            backdrop_tex_id: None,
            used: 0,
            physical: (1.0, 1.0),
        }
    }

    fn trim(&mut self) {
        self.used = 0;
    }
}

/// Uploads the backdrop and its pre-blurred mip chain (a 1×1 dummy for `None`).
fn upload(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    image: Option<&BackdropImage>,
) -> wgpu::Texture {
    let dummy = (vec![20u8, 22, 28, 255], (1u32, 1u32));
    let levels: Vec<(&[u8], (u32, u32))> = match image {
        Some(image) => image
            .mip_levels
            .iter()
            .map(Vec::as_slice)
            .zip(image.mip_dims.iter().copied())
            .collect(),
        None => vec![(dummy.0.as_slice(), dummy.1)],
    };
    let (width, height) = levels[0].1;
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("glass.backdrop"),
        size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        mip_level_count: levels.len() as u32,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    for (level, (pixels, (w, h))) in levels.into_iter().enumerate() {
        // `write_texture` needs no row alignment, unlike buffer-to-texture copies.
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: level as u32,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            pixels,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(w * 4),
                rows_per_image: Some(h),
            },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
    }
    texture
}

fn make_bind_group(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    globals_buf: &wgpu::Buffer,
    shapes_buf: &wgpu::Buffer,
    backdrop_tex: &wgpu::Texture,
    sampler: &wgpu::Sampler,
) -> wgpu::BindGroup {
    let view = backdrop_tex.create_view(&wgpu::TextureViewDescriptor::default());
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("glass.bind_group"),
        layout,
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: globals_buf.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 1, resource: shapes_buf.as_entire_binding() },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: wgpu::BindingResource::TextureView(&view),
            },
            wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::Sampler(sampler) },
        ],
    })
}

impl Primitive for GlassPrimitive {
    type Pipeline = GlassPipeline;

    fn prepare(
        &self,
        pipeline: &mut Self::Pipeline,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        bounds: &Rectangle,
        viewport: &iced::widget::shader::Viewport,
    ) {
        let physical = viewport.physical_size();
        let scale = viewport.scale_factor();
        pipeline.physical = (physical.width as f32, physical.height as f32);
        let logical = (
            (physical.width as f32 / scale).max(1.0),
            (physical.height as f32 / scale).max(1.0),
        );

        // One texture serves every primitive; only a new capture replaces it.
        if let Some(image) = self.backdrop.as_ref()
            && pipeline.backdrop_tex_id != Some(image.id)
        {
            pipeline.backdrop_tex = upload(device, queue, Some(image));
            pipeline.backdrop_tex_id = Some(image.id);
            pipeline.bind_group = make_bind_group(
                device,
                &pipeline.bind_layout,
                &pipeline.globals_buf,
                &pipeline.shapes_buf,
                &pipeline.backdrop_tex,
                &pipeline.sampler,
            );
        }
        let texels = self
            .backdrop
            .as_ref()
            .map_or(1.0, |b| b.width as f32 / logical.0);
        let globals = Globals {
            view: [logical.0, logical.1, scale, 0.0],
            env: [texels, 0.0, 0.0, 0.0],
        };
        if self.backdrop.is_some() || pipeline.used == 0 {
            queue.write_buffer(&pipeline.globals_buf, 0, bytemuck::bytes_of(&globals));
        }

        let (ox, oy) = (bounds.x - self.origin.0, bounds.y - self.origin.1);
        let start = pipeline.used;
        let count = (self.shapes.len() as u32).min(MAX_SHAPES - start);
        if count > 0 {
            let gpu: Vec<GpuShape> = self
                .shapes
                .iter()
                .take(count as usize)
                .map(|s| GpuShape::new(s, ox, oy, self.backdrop.is_some()))
                .collect();
            queue.write_buffer(
                &pipeline.shapes_buf,
                u64::from(start) * std::mem::size_of::<GpuShape>() as u64,
                bytemuck::cast_slice(&gpu),
            );
        }
        pipeline.used = start + count;
        self.start.store(start, Ordering::Relaxed);
        self.count.store(count, Ordering::Relaxed);
    }

    fn draw(&self, pipeline: &Self::Pipeline, render_pass: &mut wgpu::RenderPass<'_>) -> bool {
        let start = self.start.load(Ordering::Relaxed);
        let count = self.count.load(Ordering::Relaxed);
        if count > 0 {
            // Draw in surface space; the scissor rect Iced set still clips to the widget.
            render_pass.set_viewport(0.0, 0.0, pipeline.physical.0, pipeline.physical.1, 0.0, 1.0);
            render_pass.set_pipeline(&pipeline.pipeline);
            render_pass.set_bind_group(0, &pipeline.bind_group, &[]);
            render_pass.draw(0..6, start..start + count);
        }
        true
    }
}

#[derive(Debug, Default)]
pub struct GlassScene {
    pub shapes: Vec<GlassShape>,
    pub backdrop: Option<Arc<BackdropImage>>,
}

impl GlassScene {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, shape: GlassShape) {
        self.shapes.push(shape);
    }
}

#[derive(Debug)]
pub struct GlassProgram {
    shapes: Arc<Vec<GlassShape>>,
    backdrop: Option<Arc<BackdropImage>>,
}

impl<Message> Program<Message> for GlassProgram {
    type State = ();
    type Primitive = GlassPrimitive;

    fn draw(
        &self,
        _state: &Self::State,
        _cursor: iced::mouse::Cursor,
        bounds: Rectangle,
    ) -> Self::Primitive {
        GlassPrimitive::new(self.shapes.clone(), (bounds.x, bounds.y), self.backdrop.clone())
    }
}

/// A full-size widget painting a scene laid out in surface coordinates.
pub fn glass_layer<Message: 'static>(scene: GlassScene) -> Element<'static, Message> {
    iced::widget::shader::Shader::new(GlassProgram {
        shapes: Arc::new(scene.shapes),
        backdrop: scene.backdrop,
    })
    .width(Length::Fill)
    .height(Length::Fill)
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs until it rests; returns the seconds that took.
    fn settle(mut step: impl FnMut(f32) -> bool) -> f32 {
        let mut secs = 0.0;
        while step(1.0 / 120.0) && secs < 5.0 {
            secs += 1.0 / 120.0;
        }
        secs
    }

    #[test]
    fn spring_settles_and_overshoots_softly() {
        let mut s = Spring::new(0.0, 18.0, 0.42);
        s.set_target(1.0);
        let mut max = 0.0_f32;
        for _ in 0..120 {
            s.step(1.0 / 60.0);
            max = max.max(s.value);
        }
        assert!((s.value - 1.0).abs() < 0.02);
        assert!(max > 1.0 && max < 1.25, "soft overshoot expected, got {max}");
    }

    #[test]
    fn glide_leads_with_its_front_edge_and_rests_quickly() {
        let mut glide = Glide::new();
        glide.retarget(Area::new(0.0, 0.0, 70.0, 44.0), 12.0);
        assert!(!glide.is_animating(), "the first target is taken at once");
        glide.retarget(Area::new(75.0, 0.0, 70.0, 44.0), 12.0);
        for _ in 0..6 {
            glide.step(1.0 / 120.0);
        }
        let (area, _) = glide.frame().unwrap();
        assert!(area.x > 5.0 && area.x < 70.0);
        assert!(area.w > 74.0 && area.w < 100.0, "stretched along the way, got {}", area.w);
        assert!((area.h - 44.0).abs() < 0.01);
        let mut furthest = 0.0_f32;
        let secs = settle(|dt| {
            let moving = glide.step(dt);
            furthest = furthest.max(glide.frame().unwrap().0.x);
            moving
        });
        assert!(secs < 0.5, "still moving after {secs} s");
        assert!(furthest <= 75.05, "no overshoot, got {furthest}");
        assert_eq!(glide.frame().unwrap().0, Area::new(75.0, 0.0, 70.0, 44.0));
    }

    #[test]
    fn glide_does_not_sweep_across_a_wrap_around() {
        let mut glide = Glide::new();
        glide.retarget(Area::new(900.0, 0.0, 70.0, 44.0), 12.0);
        glide.retarget(Area::new(0.0, 0.0, 70.0, 44.0), 12.0);
        assert!(glide.frame().unwrap().0.x < 60.0);
    }

    #[test]
    fn pulse_answers_at_once_and_holds_until_released() {
        let mut p = Pulse::hold();
        for _ in 0..6 {
            p.step(1.0 / 120.0);
        }
        assert!(p.light() > 0.95, "lit within 50 ms, got {}", p.light());
        settle(|dt| p.step(dt));
        assert!(p.is_alive() && !p.is_animating(), "a held key rests, lit");
        assert!((p.grow() - 2.0).abs() < 0.05);
        p.release();
        let secs = settle(|dt| p.step(dt));
        assert!(secs < 0.6, "still moving after {secs} s");
        assert!(!p.is_alive());
        assert_eq!(p.light(), 0.0);
    }

    #[test]
    fn a_tap_is_seen_and_ends_by_itself() {
        let mut p = Pulse::tap();
        let mut lit = 0.0_f32;
        settle(|dt| {
            let moving = p.step(dt);
            lit = lit.max(p.light());
            moving
        });
        assert!(lit > 0.95 && !p.is_alive());
    }

    #[test]
    fn reveal_waits_slides_in_and_leaves() {
        let mut r = Reveal::hidden();
        r.step(0.016, false);
        assert!(r.away() == 1.0 && r.is_animating(), "nothing shows before it is ready");
        let secs = settle(|dt| {
            r.step(dt, true);
            r.is_animating()
        });
        assert!(r.away() == 0.0 && secs < 0.7, "still sliding in after {secs} s");
        assert!(r.leave());
        let secs = settle(|dt| {
            r.step(dt, true);
            r.is_animating()
        });
        assert!(r.is_gone() && secs < 0.25, "still leaving after {secs} s");
    }

    #[test]
    fn reveal_does_not_wait_forever() {
        let mut r = Reveal::hidden();
        for _ in 0..40 {
            r.step(0.016, false);
        }
        assert!(r.away() < 0.05);
    }

    #[test]
    fn animation_factor_is_read_from_the_kde_group() {
        let text = "[General]\nAnimationDurationFactor=9\n\n[KDE]\nSingleClick=false\nAnimationDurationFactor=0\n";
        assert_eq!(animation_factor(text), Some(0.0));
        assert_eq!(animation_factor("[KDE]\nSingleClick=false\n"), None);
    }

    #[test]
    fn light_and_dark_materials_keep_their_ink_readable() {
        for m in [Material::panel(Tone::Dark), Material::key(Tone::Dark), Material::key_quiet(Tone::Dark)] {
            assert!(m.hi <= 0.48, "white ink needs a ceiling");
        }
        for m in [Material::panel(Tone::Light), Material::key(Tone::Light), Material::key_quiet(Tone::Light)] {
            assert!(m.lo >= 0.55, "dark ink needs a floor");
        }
    }

    #[test]
    fn shape_reaches_over_its_shadow() {
        let shape = GlassShape::new(Area::new(10.0, 20.0, 40.0, 40.0), 99.0, Material::key(Tone::Dark));
        assert_eq!(shape.radius, 20.0);
        let reach = shape.reach();
        assert!(reach.x < 0.0 && reach.y + reach.h > 70.0);
        let gpu = GpuShape::new(&shape, 5.0, 0.0, true);
        assert_eq!(gpu.rect, [15.0, 20.0, 40.0, 40.0]);
    }
}
