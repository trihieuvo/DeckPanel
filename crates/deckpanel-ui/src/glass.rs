//! Liquid Glass renderer for Iced 0.14 + `wgpu`, shared verbatim by GlassKey and DeckPanel.
//!
//! Every glass surface is one instance of a single WGSL shader:
//! rounded-rect SDF (optionally melted into a second "droplet" box) → bezel
//! refraction → frost → luminance remap ("vibrancy") → tint → rim light →
//! press light → drop shadow.
//!
//! Legibility comes from the luminance remap, not from an opaque veil: whatever
//! lies behind keeps its colour and shape, but its brightness is squeezed into
//! a range that always contrasts with the ink of the current [`Tone`].
//!
//! The bezel bend, rim light, press light and squash/bridge motion follow the
//! optics of bilalgursen/liquid-glass (MIT, Copyright (c) 2026 Bilal Abdullah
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

/// The trailing part of a droplet, melted into the head by `smooth` px with a
/// bridge of radius `neck` between the two centres.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Blob {
    pub area: Area,
    pub radius: f32,
    pub smooth: f32,
    pub neck: f32,
}

/// What a [`Droplet`] looks like this frame.
#[derive(Debug, Clone, Copy)]
pub struct DropFrame {
    pub head: Area,
    pub tail: Option<Blob>,
    /// 1 = resting on its target, 0 = a clear lens in flight.
    pub solid: f32,
}

/// A liquid highlight that moves between targets like a water drop: the head
/// springs ahead, the tail follows late, and a bridge between them thins out
/// until the tail is swallowed.
#[derive(Debug, Clone, Copy)]
pub struct Droplet {
    head: [Spring; 4],
    tail: [Spring; 4],
    target: Option<Area>,
}

impl Default for Droplet {
    fn default() -> Self {
        Self::new()
    }
}

impl Droplet {
    pub const fn new() -> Self {
        Self {
            // Centre x/y and size; the head overshoots a little, the tail does not.
            head: [
                Spring::new(0.0, 23.0, 0.70),
                Spring::new(0.0, 23.0, 0.70),
                Spring::new(0.0, 19.0, 0.62),
                Spring::new(0.0, 16.0, 0.55),
            ],
            tail: [
                Spring::new(0.0, 9.5, 0.95),
                Spring::new(0.0, 9.5, 0.95),
                Spring::new(0.0, 12.0, 0.95),
                Spring::new(0.0, 12.0, 0.95),
            ],
            target: None,
        }
    }

    /// Forget the target; the next one is taken without motion.
    pub fn clear(&mut self) {
        self.target = None;
    }

    /// Sends the drop to `area`. Returns true when the target changed.
    pub fn retarget(&mut self, area: Area) -> bool {
        if self.target == Some(area) {
            return false;
        }
        let (cx, cy) = area.center();
        let goal = [cx, cy, area.w, area.h];
        if self.target.is_none() {
            for ((head, tail), v) in self.head.iter_mut().zip(&mut self.tail).zip(goal) {
                head.snap_to(v);
                tail.snap_to(v);
            }
        } else {
            // A very long hop (wrap-around) would drag a thread across the whole
            // surface: start close to the destination instead and pop in.
            let (dx, dy) = (cx - self.head[0].value, cy - self.head[1].value);
            let reach = (area.h * 4.5).max(area.w * 2.6);
            let dist = dx.hypot(dy);
            if dist > reach {
                let keep = area.h * 0.9 / dist;
                for (i, d) in [dx, dy].into_iter().enumerate() {
                    let from = goal[i] - d * keep;
                    self.head[i].snap_to(from);
                    self.tail[i].snap_to(from);
                }
                for (i, size) in [area.w, area.h].into_iter().enumerate() {
                    self.head[i + 2].snap_to(size * 0.72);
                    self.tail[i + 2].snap_to(size * 0.72);
                }
            }
            for ((head, tail), v) in self.head.iter_mut().zip(&mut self.tail).zip(goal) {
                head.set_target(v);
                tail.set_target(v);
            }
        }
        self.target = Some(area);
        true
    }

    pub fn is_animating(&self) -> bool {
        self.target.is_some() && self.head.iter().chain(&self.tail).any(|s| !s.is_settled())
    }

    pub fn step(&mut self, dt: f32) -> bool {
        let mut moving = false;
        for spring in self.head.iter_mut().chain(&mut self.tail) {
            moving |= spring.step(dt);
        }
        moving
    }

    pub fn frame(&self) -> Option<DropFrame> {
        let target = self.target?;
        let [cx, cy, mut w, mut h] = self.head.map(|s| s.value);
        let [tx, ty, tw, th] = self.tail.map(|s| s.value);
        let travel = (tx - cx).hypot(ty - cy);
        let size = target.h.min(target.w).max(8.0);
        let apart = (travel / size).min(1.0);
        // Water is conserved: what is left behind comes out of the head.
        w *= 1.0 - 0.16 * apart;
        h *= 1.0 - 0.10 * apart;
        // Squash and stretch along the velocity.
        let stretch_x = (self.head[0].velocity.abs() * 0.010).min(w * 0.18);
        let stretch_y = (self.head[1].velocity.abs() * 0.010).min(h * 0.22);
        w += stretch_x - stretch_y * 0.45;
        h += stretch_y - stretch_x * 0.22;
        let head = Area::new(cx - w * 0.5, cy - h * 0.5, w.max(4.0), h.max(4.0));

        let tail = (travel > 1.5).then(|| {
            // The drop left behind is round and drains as the head pulls away.
            let round = tw.min(th);
            let side = round * (0.92 - 0.40 * (travel / (size * 2.2)).min(1.0));
            let (tw, th) = (side + (tw - round) * (1.0 - apart) * 0.6, side);
            Blob {
                area: Area::new(tx - tw * 0.5, ty - th * 0.5, tw.max(4.0), th.max(4.0)),
                radius: tw.min(th) * 0.5,
                smooth: size * 0.36,
                neck: size * 0.22 * (1.0 - travel / (size * 3.6)).max(0.0),
            }
        });
        let (gx, gy) = target.center();
        let off = (cx - gx).hypot(cy - gy) + travel;
        let solid = 1.0 - (off / (size * 0.75)).clamp(0.0, 1.0);
        Some(DropFrame { head, tail, solid })
    }
}

/// Press feedback: the glass swells with width and height out of phase (a
/// jelly wobble) and lights up from the point that was pressed.
#[derive(Debug, Clone, Copy)]
pub struct Pulse {
    swell_x: Spring,
    swell_y: Spring,
    age: f32,
}

/// The glass stays swollen this long after a tap before it springs back.
const PULSE_HOLD: f32 = 0.11;
const LIGHT_RISE: f32 = 0.07;
const LIGHT_FADE: f32 = 0.42;

impl Default for Pulse {
    fn default() -> Self {
        Self::new()
    }
}

impl Pulse {
    pub fn new() -> Self {
        let mut swell_x = Spring::new(0.0, 24.0, 0.40);
        let mut swell_y = Spring::new(0.0, 18.0, 0.34);
        swell_x.set_target(1.0);
        swell_y.set_target(1.0);
        Self { swell_x, swell_y, age: 0.0 }
    }

    /// Returns true while still visible.
    pub fn step(&mut self, dt: f32) -> bool {
        self.age += dt.clamp(0.0, 0.05);
        if self.age > PULSE_HOLD {
            self.swell_x.set_target(0.0);
            self.swell_y.set_target(0.0);
        }
        let x = self.swell_x.step(dt);
        let y = self.swell_y.step(dt);
        x || y || self.age < PULSE_HOLD + LIGHT_FADE
    }

    /// Extra half-width and half-height in logical px.
    pub fn grow(&self) -> (f32, f32) {
        (self.swell_x.value * 3.2, self.swell_y.value * 2.8)
    }

    /// Press light strength, 0..=1.
    pub fn light(&self) -> f32 {
        if self.age < LIGHT_RISE {
            self.age / LIGHT_RISE
        } else {
            (1.0 - (self.age - LIGHT_RISE) / LIGHT_FADE).max(0.0)
        }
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
    pub magnify: f32,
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
        saturation: 1.55,
        blur: 4.5,
        tint: [1.0, 1.0, 1.0, 0.0],
        bevel: 12.0,
        bend: 12.0,
        dispersion: 0.14,
        magnify: 0.0,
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
                tint: [0.06, 0.07, 0.09, 0.08],
                rim: 0.60,
                fallback_alpha: 0.66,
                ..material(0.05, 0.36)
            },
            Tone::Light => Material {
                tint: [1.0, 1.0, 1.0, 0.06],
                rim: 0.95,
                saturation: 1.25,
                fallback_alpha: 0.70,
                ..material(0.56, 0.90)
            },
        };
        Material { blur: 7.0, bevel: 30.0, bend: 30.0, shadow: 0.0, ..base }
    }

    /// A clear key or button.
    pub fn key(tone: Tone) -> Self {
        match tone {
            Tone::Dark => Material {
                tint: [1.0, 1.0, 1.0, 0.035],
                rim: 0.52,
                fallback_alpha: 0.16,
                ..material(0.13, 0.46)
            },
            Tone::Light => Material {
                tint: [1.0, 1.0, 1.0, 0.22],
                rim: 1.0,
                saturation: 1.18,
                shadow: 0.13,
                fallback_alpha: 0.55,
                ..material(0.72, 0.97)
            },
        }
    }

    /// A recessed, quieter key (modifiers, navigation).
    pub fn key_quiet(tone: Tone) -> Self {
        match tone {
            Tone::Dark => Material {
                tint: [0.0, 0.0, 0.0, 0.12],
                rim: 0.34,
                fallback_alpha: 0.30,
                ..material(0.08, 0.36)
            },
            Tone::Light => Material {
                tint: [0.55, 0.58, 0.64, 0.16],
                rim: 0.75,
                shadow: 0.11,
                saturation: 1.18,
                fallback_alpha: 0.45,
                ..material(0.66, 0.90)
            },
        }
    }

    /// Solid "crystal": the resting highlight. Its ink is the opposite of the tone's.
    pub fn crystal(tone: Tone) -> Self {
        match tone {
            Tone::Dark => Material {
                tint: [1.0, 1.0, 1.0, 0.55],
                rim: 1.0,
                saturation: 1.1,
                shadow: 0.32,
                shadow_soft: 13.0,
                shadow_dy: 5.0,
                fallback_alpha: 0.95,
                ..material(0.80, 1.0)
            },
            Tone::Light => Material {
                tint: [0.06, 0.07, 0.09, 0.30],
                rim: 0.85,
                saturation: 1.2,
                shadow: 0.30,
                shadow_soft: 13.0,
                shadow_dy: 5.0,
                fallback_alpha: 0.94,
                ..material(0.14, 0.36)
            },
        }
    }

    /// A card or toolbar pill resting on a panel.
    pub fn card(tone: Tone) -> Self {
        match tone {
            Tone::Dark => Material {
                tint: [1.0, 1.0, 1.0, 0.02],
                rim: 0.42,
                shadow: 0.14,
                fallback_alpha: 0.12,
                ..material(0.10, 0.41)
            },
            Tone::Light => Material {
                tint: [1.0, 1.0, 1.0, 0.16],
                rim: 0.90,
                saturation: 1.18,
                shadow: 0.10,
                fallback_alpha: 0.42,
                ..material(0.66, 0.94)
            },
        }
    }

    /// The chosen option: brighter glass that keeps the tone's own ink.
    pub fn selected(tone: Tone) -> Self {
        match tone {
            Tone::Dark => Material {
                tint: [1.0, 1.0, 1.0, 0.07],
                rim: 1.0,
                shadow: 0.28,
                shadow_soft: 10.0,
                fallback_alpha: 0.24,
                ..material(0.27, 0.54)
            },
            Tone::Light => Material {
                tint: [1.0, 1.0, 1.0, 0.55],
                rim: 1.0,
                saturation: 1.2,
                shadow: 0.24,
                shadow_soft: 10.0,
                fallback_alpha: 0.85,
                ..material(0.86, 1.0)
            },
        }
    }

    /// The droplet resting on the card the gamepad is on.
    #[allow(dead_code)]
    pub fn halo(tone: Tone) -> Self {
        match tone {
            Tone::Dark => Material {
                tint: [1.0, 1.0, 1.0, 0.05],
                rim: 1.55,
                ring: 0.80,
                shadow: 0.36,
                shadow_soft: 14.0,
                shadow_dy: 5.0,
                fallback_alpha: 0.22,
                ..material(0.17, 0.50)
            },
            Tone::Light => Material {
                tint: [1.0, 1.0, 1.0, 0.42],
                rim: 1.2,
                ring: 0.78,
                saturation: 1.2,
                shadow: 0.30,
                shadow_soft: 14.0,
                shadow_dy: 5.0,
                fallback_alpha: 0.80,
                ..material(0.82, 1.0)
            },
        }
    }

    /// The droplet in flight: barely frosted, strongly bending, see-through.
    pub fn lens(tone: Tone) -> Self {
        let base = match tone {
            Tone::Dark => material(0.14, 0.78),
            Tone::Light => material(0.42, 0.98),
        };
        Material {
            saturation: 1.9,
            blur: 0.8,
            tint: [1.0, 1.0, 1.0, 0.05],
            bevel: 22.0,
            bend: 22.0,
            dispersion: 0.30,
            magnify: 0.14,
            rim: 1.0,
            shadow: 0.30,
            shadow_soft: 14.0,
            shadow_dy: 6.0,
            opacity: 0.86,
            fallback_alpha: 0.30,
            ..base
        }
    }

    pub fn lerp(self, to: Material, t: f32) -> Material {
        let t = t.clamp(0.0, 1.0);
        let mix = |a: f32, b: f32| a + (b - a) * t;
        Material {
            lo: mix(self.lo, to.lo),
            hi: mix(self.hi, to.hi),
            saturation: mix(self.saturation, to.saturation),
            blur: mix(self.blur, to.blur),
            tint: std::array::from_fn(|i| mix(self.tint[i], to.tint[i])),
            bevel: mix(self.bevel, to.bevel),
            bend: mix(self.bend, to.bend),
            dispersion: mix(self.dispersion, to.dispersion),
            magnify: mix(self.magnify, to.magnify),
            rim: mix(self.rim, to.rim),
            shadow: mix(self.shadow, to.shadow),
            shadow_soft: mix(self.shadow_soft, to.shadow_soft),
            shadow_dy: mix(self.shadow_dy, to.shadow_dy),
            opacity: mix(self.opacity, to.opacity),
            fallback_alpha: mix(self.fallback_alpha, to.fallback_alpha),
            ring: mix(self.ring, to.ring),
        }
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
    pub tail: Option<Blob>,
    /// Press light: (x, y) and strength.
    pub light: Option<(f32, f32, f32)>,
}

impl GlassShape {
    pub fn new(area: Area, radius: f32, material: Material) -> Self {
        let radius = radius.max(0.0).min(area.w * 0.5).min(area.h * 0.5);
        Self { area, radius, material, tail: None, light: None }
    }

    pub fn tail(mut self, tail: Option<Blob>) -> Self {
        self.tail = tail;
        self
    }

    pub fn light(mut self, x: f32, y: f32, strength: f32) -> Self {
        self.light = (strength > 0.001).then_some((x, y, strength));
        self
    }

    /// Everything this shape paints, shadow included.
    pub fn reach(&self) -> Area {
        let mut a = self.area;
        if let Some(tail) = self.tail {
            let x0 = a.x.min(tail.area.x);
            let y0 = a.y.min(tail.area.y);
            let x1 = (a.x + a.w).max(tail.area.x + tail.area.w);
            let y1 = (a.y + a.h).max(tail.area.y + tail.area.h);
            a = Area::new(x0, y0, x1 - x0, y1 - y0);
        }
        let pad = self.material.shadow_soft * 1.6 + self.material.shadow_dy + 2.0;
        a.grow(pad, pad)
    }
}

// ---------------------------------------------------------------------------
// GPU side
// ---------------------------------------------------------------------------

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
struct GpuShape {
    rect: [f32; 4],
    blob: [f32; 4],
    tint: [f32; 4],
    g0: [f32; 4],
    g1: [f32; 4],
    g2: [f32; 4],
    g3: [f32; 4],
    g4: [f32; 4],
    g5: [f32; 4],
}

impl GpuShape {
    fn new(s: &GlassShape, ox: f32, oy: f32, has_backdrop: bool) -> Self {
        let m = s.material;
        let half = s.area.w.min(s.area.h) * 0.5;
        let bevel = m.bevel.min(half * 0.72).max(1.0);
        let (blob, blob_radius, smooth, neck) = match s.tail {
            Some(t) => (
                [t.area.x + ox, t.area.y + oy, t.area.w, t.area.h],
                t.radius,
                t.smooth,
                t.neck,
            ),
            None => ([0.0; 4], 0.0, 0.0, 0.0),
        };
        let (lx, ly, strength) = s.light.unwrap_or((0.0, 0.0, 0.0));
        let light_radius = (s.area.w.max(s.area.h) * 0.9).clamp(36.0, 180.0);
        Self {
            rect: [s.area.x + ox, s.area.y + oy, s.area.w, s.area.h],
            blob,
            tint: m.tint,
            g0: [s.radius, bevel, m.bend.min(bevel), m.dispersion],
            g1: [m.lo, m.hi, m.saturation, m.blur],
            g2: [m.rim, m.shadow, m.shadow_soft, m.shadow_dy],
            g3: [m.magnify, m.opacity, strength, light_radius],
            g4: [lx + ox, ly + oy, smooth, neck],
            g5: [blob_radius, m.fallback_alpha, if has_backdrop { 1.0 } else { 0.0 }, m.ring],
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
    blob: vec4<f32>,
    tint: vec4<f32>,
    g0: vec4<f32>, // radius, bevel, bend, dispersion
    g1: vec4<f32>, // lo, hi, saturation, blur
    g2: vec4<f32>, // rim, shadow, shadow softness, shadow offset
    g3: vec4<f32>, // magnify, opacity, light strength, light radius
    g4: vec4<f32>, // light x, light y, melt softness, neck radius
    g5: vec4<f32>, // blob radius, fallback alpha, has backdrop, focus ring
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
    var p0 = s.rect.xy;
    var p1 = s.rect.xy + s.rect.zw;
    if (s.blob.z > 0.0) {
        p0 = min(p0, s.blob.xy);
        p1 = max(p1, s.blob.xy + s.blob.zw);
    }
    let pad = s.g2.z * 1.6 + s.g2.w + 2.0;
    let sp = mix(p0 - vec2<f32>(pad), p1 + vec2<f32>(pad), corner[vi]);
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

fn smin(a: f32, b: f32, k: f32) -> f32 {
    let h = clamp(0.5 + 0.5 * (a - b) / k, 0.0, 1.0);
    return mix(a, b, h) - k * h * (1.0 - h);
}

fn shape_sd(s: Shape, p: vec2<f32>) -> f32 {
    let head_c = s.rect.xy + s.rect.zw * 0.5;
    var d = sd_box(p, head_c, s.rect.zw * 0.5, s.g0.x);
    if (s.blob.z > 0.0) {
        let k = max(s.g4.z, 0.5);
        let tail_c = s.blob.xy + s.blob.zw * 0.5;
        d = smin(d, sd_box(p, tail_c, s.blob.zw * 0.5, s.g5.x), k);
        if (s.g4.w > 0.5) {
            let pa = p - tail_c;
            let ba = head_c - tail_c;
            let h = clamp(dot(pa, ba) / max(dot(ba, ba), 0.001), 0.0, 1.0);
            // The bridge is thinnest halfway, like a drop about to part.
            let waist = 1.0 - 0.35 * sin(h * 3.14159);
            d = smin(d, length(pa - ba * h) - s.g4.w * waist, k * 0.6);
        }
    }
    return d;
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
    let has_backdrop = s.g5.z > 0.5;

    var col: vec3<f32>;
    var alpha = 1.0;
    if (has_backdrop) {
        // Rounded bezel: the rim shows what lies further in, fading to nothing at its inner end.
        let pull = s.g0.z * (1.0 - sqrt(max((2.0 - t) * t, 0.0)));
        let at = center + local / (1.0 + s.g3.x) - dir * pull;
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
        alpha = s.g5.y;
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
    if (s.g5.w > 0.0) {
        let ring = (1.0 - smoothstep(2.0 - px, 2.0 + px, -d)) * s.g5.w;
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
    /// Shape coordinates are relative to the primitive's bounds (widgets inside
    /// scrollables) rather than to the surface.
    relative: bool,
    start: AtomicU32,
    count: AtomicU32,
}

impl GlassPrimitive {
    pub fn surface(shapes: Arc<Vec<GlassShape>>, backdrop: Option<Arc<BackdropImage>>) -> Self {
        Self {
            shapes,
            backdrop,
            relative: false,
            start: AtomicU32::new(0),
            count: AtomicU32::new(0),
        }
    }

    pub fn relative(shapes: Vec<GlassShape>, backdrop: Option<Arc<BackdropImage>>) -> Self {
        Self {
            relative: true,
            ..Self::surface(Arc::new(shapes), backdrop)
        }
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

        let (ox, oy) = if self.relative { (bounds.x, bounds.y) } else { (0.0, 0.0) };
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
        _bounds: Rectangle,
    ) -> Self::Primitive {
        GlassPrimitive::surface(self.shapes.clone(), self.backdrop.clone())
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

    fn run(drop: &mut Droplet, secs: f32) {
        for _ in 0..(secs * 60.0) as usize {
            drop.step(1.0 / 60.0);
        }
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
    fn droplet_stretches_a_tail_then_becomes_one_drop_again() {
        let mut drop = Droplet::new();
        drop.retarget(Area::new(0.0, 0.0, 70.0, 44.0));
        assert!(!drop.is_animating(), "the first target is taken at once");
        drop.retarget(Area::new(75.0, 0.0, 70.0, 44.0));
        run(&mut drop, 0.09);
        let flying = drop.frame().unwrap();
        let tail = flying.tail.expect("a tail trails the head mid-flight");
        assert!(tail.area.center().0 < flying.head.center().0);
        assert!(tail.neck > 0.0);
        assert!(flying.solid < 0.5);
        // The slow tail needs the longest to arrive.
        run(&mut drop, 2.0);
        assert!(!drop.is_animating());
        let rest = drop.frame().unwrap();
        assert!(rest.tail.is_none());
        assert_eq!(rest.solid, 1.0);
        assert!((rest.head.x - 75.0).abs() < 0.5);
    }

    #[test]
    fn droplet_does_not_drag_a_thread_across_a_wrap_around() {
        let mut drop = Droplet::new();
        drop.retarget(Area::new(900.0, 0.0, 70.0, 44.0));
        drop.retarget(Area::new(0.0, 0.0, 70.0, 44.0));
        assert!(drop.frame().unwrap().head.x < 120.0);
    }

    #[test]
    fn pulse_swells_lights_and_dies_out() {
        let mut p = Pulse::new();
        let mut lit = 0.0_f32;
        let mut grown = 0.0_f32;
        let mut frames = 0;
        while p.step(1.0 / 60.0) && frames < 300 {
            lit = lit.max(p.light());
            grown = grown.max(p.grow().0);
            frames += 1;
        }
        assert!(lit > 0.8 && grown > 2.0);
        assert!(frames < 120, "a tap settles within two seconds");
        assert_eq!(p.light(), 0.0);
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
    fn shape_reaches_over_its_tail_and_shadow() {
        let shape = GlassShape::new(Area::new(10.0, 20.0, 40.0, 40.0), 99.0, Material::key(Tone::Dark))
            .tail(Some(Blob { area: Area::new(100.0, 20.0, 20.0, 20.0), radius: 10.0, smooth: 8.0, neck: 4.0 }));
        assert_eq!(shape.radius, 20.0);
        let reach = shape.reach();
        assert!(reach.x < 10.0 && reach.x + reach.w > 120.0);
        let gpu = GpuShape::new(&shape, 5.0, 0.0, true);
        assert_eq!(gpu.rect, [15.0, 20.0, 40.0, 40.0]);
        assert_eq!(gpu.blob[0], 105.0);
    }
}
