//! Optical Liquid Glass background renderer for Iced 0.14 + `wgpu`.
//!
//! A single instanced WGSL shader draws every glass surface in one draw call:
//! rounded-rect SDF → bevel height field → backdrop refraction + chromatic
//! dispersion → frost/edge blur → top sheen → inner shading → Fresnel rim light
//! → caustic → drop shadow. When a real screen backdrop is available
//! (`BackdropImage`, captured once from the desktop behind the overlay) the
//! glass refracts it; otherwise the shader composites translucent tint + specular
//! optics over the compositor's `ext_background_effect_v1` blur.
//!
//! Ported/adapted from the optical model of bilalgursen/liquid-glass (MIT,
//! Copyright (c) 2026 Bilal Abdullah Gürşen) to WGSL/Iced with explicit
//! attribution. The look constants are kept close to the reference.

use std::sync::Arc;

use bytemuck::{Pod, Zeroable};
use iced::{
    Color, Element, Length, Rectangle,
    widget::shader::{Pipeline, Primitive, Program},
};
use iced_renderer::wgpu::wgpu;

use crate::backdrop::BackdropImage;


/// Lightweight damped spring used to animate glass swell/focus pulses.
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

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GlassShape {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub radius: f32,
    /// sRGB tint colour and cover alpha.
    pub tint_r: f32,
    pub tint_g: f32,
    pub tint_b: f32,
    pub cover: f32,
    /// Rim refraction pull in logical px.
    pub refract: f32,
    pub dispersion: f32,
    pub magnification: f32,
    pub frost: f32,
    pub blur_center: f32,
    pub blur_edge: f32,
    pub rim: f32,
    pub top_refl: f32,
    pub inner: f32,
    pub caustic: f32,
    pub saturation: f32,
    pub edge_clear: f32,
    pub shadow: f32,
    pub shadow_softness: f32,
    pub shadow_offset: f32,
    pub bevel: f32,
    pub light: f32,
    /// Extra neutral smoked darkening applied dynamically over bright backdrops
    /// (`has_backdrop = true`), preserving full translucency over dark scenes.
    pub adaptive_dark: f32,
}

#[allow(dead_code)]
impl GlassShape {
    /// Start a clear liquid-glass lens owning `(x, y, w, h)` in logical px.
    pub fn new(x: f32, y: f32, w: f32, h: f32, radius: f32) -> Self {
        let r = radius.max(0.0).min(w * 0.5).min(h * 0.5);
        let bevel = (r.max(3.0) * 1.2).clamp(4.0, (h * 0.48).max(4.0));
        Self {
            x,
            y,
            w,
            h,
            radius: r,
            tint_r: 1.0,
            tint_g: 1.0,
            tint_b: 1.0,
            cover: 0.10,
            refract: h * 0.20,
            dispersion: 0.28,
            magnification: 0.02,
            frost: 0.04,
            blur_center: 0.35,
            blur_edge: 1.8,
            rim: 0.90,
            top_refl: 0.32,
            inner: 0.14,
            caustic: 0.06,
            saturation: 1.14,
            edge_clear: 0.28,
            shadow: 0.16,
            shadow_softness: 10.0,
            shadow_offset: 4.0,
            bevel,
            light: 1.0,
            adaptive_dark: 0.0,
        }
    }

    pub fn tint(mut self, r: f32, g: f32, b: f32, cover: f32) -> Self {
        self.tint_r = r;
        self.tint_g = g;
        self.tint_b = b;
        self.cover = cover;
        self
    }

    /// Tint from an Iced colour (sRGB channels); `cover` is the tint opacity over the backdrop.
    pub fn tint_iced(self, color: Color, cover: f32) -> Self {
        self.tint(color.r, color.g, color.b, cover)
    }

    pub fn cover(mut self, cover: f32) -> Self {
        self.cover = cover;
        self
    }

    pub fn refract(mut self, refract_px: f32) -> Self {
        self.refract = refract_px;
        self
    }

    /// Refraction as a fraction of the shape height (the reference lens scales with size).
    pub fn refract_ratio(mut self, ratio: f32) -> Self {
        self.refract = self.h * ratio;
        self
    }

    pub fn dispersion(mut self, dispersion: f32) -> Self {
        self.dispersion = dispersion;
        self
    }

    pub fn magnify(mut self, magnify: f32) -> Self {
        self.magnification = magnify;
        self
    }

    pub fn frost(mut self, frost: f32) -> Self {
        self.frost = frost;
        self
    }

    pub fn blur(mut self, center_lod: f32, edge_lod: f32) -> Self {
        self.blur_center = center_lod;
        self.blur_edge = edge_lod;
        self
    }

    pub fn rim(mut self, rim: f32) -> Self {
        self.rim = rim;
        self
    }

    pub fn top_refl(mut self, top_refl: f32) -> Self {
        self.top_refl = top_refl;
        self
    }

    pub fn inner(mut self, inner: f32) -> Self {
        self.inner = inner;
        self
    }

    pub fn caustic(mut self, caustic: f32) -> Self {
        self.caustic = caustic;
        self
    }

    pub fn saturation(mut self, saturation: f32) -> Self {
        self.saturation = saturation;
        self
    }

    pub fn edge_clear(mut self, edge_clear: f32) -> Self {
        self.edge_clear = edge_clear;
        self
    }

    pub fn shadow(mut self, strength: f32, softness: f32, offset_y: f32) -> Self {
        self.shadow = strength;
        self.shadow_softness = softness;
        self.shadow_offset = offset_y;
        self
    }

    pub fn bevel(mut self, bevel: f32) -> Self {
        self.bevel = bevel;
        self
    }

    pub fn light(mut self, light: f32) -> Self {
        self.light = light;
        self
    }

    /// Adaptive smoked veil strength applied only over bright backdrops (`0.0..=1.0`).
    pub fn adaptive_dark(mut self, adaptive_dark: f32) -> Self {
        self.adaptive_dark = adaptive_dark;
        self
    }
}

#[derive(Debug, Clone)]
pub struct GlassScene {
    pub width: f32,
    pub height: f32,
    pub shapes: Vec<GlassShape>,
    pub backdrop: Option<Arc<BackdropImage>>,
}

#[allow(dead_code)]
impl GlassScene {
    pub fn new(width: f32, height: f32) -> Self {
        Self {
            width: width.max(1.0),
            height: height.max(1.0),
            shapes: Vec::new(),
            backdrop: None,
        }
    }

    pub fn push(&mut self, shape: GlassShape) {
        self.shapes.push(shape);
    }

    pub fn with_backdrop(mut self, backdrop: Option<Arc<BackdropImage>>) -> Self {
        self.backdrop = backdrop;
        self
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
struct GpuShape {
    rect: [f32; 4],
    g0: [f32; 4],
    tint: [f32; 4],
    g1: [f32; 4],
    g2: [f32; 4],
    g3: [f32; 4],
    g4: [f32; 4],
    g5: [f32; 4],
}

impl From<&GlassShape> for GpuShape {
    fn from(s: &GlassShape) -> Self {
        Self {
            rect: [s.x, s.y, s.w, s.h],
            g0: [s.radius, s.bevel, s.refract, s.dispersion],
            tint: [s.tint_r, s.tint_g, s.tint_b, s.cover],
            g1: [s.frost, s.magnification, s.rim, s.top_refl],
            g2: [s.inner, s.caustic, s.saturation, s.edge_clear],
            g3: [s.shadow, s.shadow_softness, s.shadow_offset, 0.0],
            g4: [s.blur_center, s.blur_edge, s.light, 0.0],
            g5: [s.adaptive_dark, 0.0, 0.0, 0.0],
        }
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
struct Globals {
    size: [f32; 4],
    env: [f32; 4],
    reserved: [f32; 4],
}

const SHADER: &str = r#"
struct Globals {
    size: vec4<f32>, // xy = logical surface size, zw = physical size
    env: vec4<f32>,  // x = has_backdrop, y = shape_count, z = dpr
    reserved: vec4<f32>,
};

@group(0) @binding(0) var<uniform> globals: Globals;

struct GpuShape {
    rect: vec4<f32>,
    g0: vec4<f32>, // radius, bevel, refract, dispersion
    tint: vec4<f32>, // srgb rgb, cover alpha
    g1: vec4<f32>, // frost, magnification, rim, top_refl
    g2: vec4<f32>, // inner, caustic, saturation, edge_clear
    g3: vec4<f32>, // shadow strength, shadow softness, shadow offset, unused
    g4: vec4<f32>, // blur center lod, blur edge lod, light, unused
    g5: vec4<f32>,
};

@group(0) @binding(1) var<storage, read> shapes: array<GpuShape>;
@group(0) @binding(2) var backdrop_tex: texture_2d<f32>;
@group(0) @binding(3) var backdrop_sampler: sampler;

struct VSOut {
    @builtin(position) position: vec4<f32>,
    @location(0) local: vec2<f32>,
    @location(1) surface_pos: vec2<f32>,
    @location(2) @interpolate(flat) idx: u32,
};

@vertex
fn vs_main(@builtin(vertex_index) vi: u32, @builtin(instance_index) ii: u32) -> VSOut {
    let s = shapes[ii];
    var quad = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(1.0, 1.0),
        vec2<f32>(0.0, 0.0),
        vec2<f32>(1.0, 1.0),
        vec2<f32>(0.0, 1.0),
    );
    let c = quad[vi];
    let half = s.rect.zw * 0.5;
    let radius = min(s.g0.x, min(half.x, half.y));
    let pad = max(s.g3.y * 1.9 + s.g3.z + 16.0, 18.0);
    let p0 = s.rect.xy - vec2<f32>(pad, pad);
    let p1 = s.rect.xy + s.rect.zw + vec2<f32>(pad, pad);
    let sp = mix(p0, p1, c);
    // Iced sets the wgpu viewport to this custom primitive's widget bounds,
    // not the full surface. Convert surface-space coordinates into the
    // widget's local viewport so shapes stay 1:1 with the Iced layout.
    let viewport_pos = (sp - globals.reserved.xy) / max(globals.reserved.zw, vec2<f32>(1.0, 1.0));
    let ndc = vec2<f32>(viewport_pos.x * 2.0 - 1.0, 1.0 - viewport_pos.y * 2.0);
    var out: VSOut;
    out.position = vec4<f32>(ndc, 0.0, 1.0);
    out.surface_pos = sp;
    out.local = sp - (s.rect.xy + half);
    out.idx = ii;
    return out;
}

fn sd_round_box(p: vec2<f32>, h: vec2<f32>, r: f32) -> f32 {
    let rr = min(r, min(h.x, h.y));
    let q = abs(p) - h + vec2<f32>(rr, rr);
    return length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0) - rr;
}

fn ss(a: f32, b: f32, x: f32) -> f32 {
    let delta = b - a;
    if (abs(delta) < 1e-6) {
        return select(0.0, 1.0, x >= b);
    }
    let t = clamp((x - a) / delta, 0.0, 1.0);
    return t * t * (3.0 - 2.0 * t);
}

fn bevel_h(p: vec2<f32>, h: vec2<f32>, r: f32, bevel: f32) -> f32 {
    let d = sd_round_box(p, h, r);
    let t = clamp(-d / max(bevel, 0.5), 0.0, 1.0);
    let u = pow(t, 1.0 / 1.4);
    return sqrt(max(1.0 - (1.0 - u) * (1.0 - u), 0.0));
}

fn to_linear(c: vec3<f32>) -> vec3<f32> {
    return pow(clamp(c, vec3<f32>(0.0), vec3<f32>(1.0)), vec3<f32>(2.2));
}

fn sample_backdrop(uv: vec2<f32>, lod: f32) -> vec3<f32> {
    let clamped = clamp(uv, vec2<f32>(0.001), vec2<f32>(0.999));
    return textureSampleLevel(backdrop_tex, backdrop_sampler, clamped, max(lod, 0.0)).rgb;
}

fn sample_backdrop_soft(uv: vec2<f32>, lod: f32, inv: vec2<f32>) -> vec3<f32> {
    let clamped_lod = max(lod, 0.0);
    let r = max(pow(2.0, clamped_lod) * 0.72, 0.5) * inv;
    let c0 = sample_backdrop(uv, clamped_lod) * 0.36;
    let c1 = sample_backdrop(uv + vec2<f32>( r.x,  r.y), clamped_lod) * 0.16;
    let c2 = sample_backdrop(uv + vec2<f32>(-r.x,  r.y), clamped_lod) * 0.16;
    let c3 = sample_backdrop(uv + vec2<f32>( r.x, -r.y), clamped_lod) * 0.16;
    let c4 = sample_backdrop(uv + vec2<f32>(-r.x, -r.y), clamped_lod) * 0.16;
    return c0 + c1 + c2 + c3 + c4;
}

@fragment
fn fs_main(input: VSOut) -> @location(0) vec4<f32> {
    let s = shapes[input.idx];
    let half = s.rect.zw * 0.5;
    let radius = min(s.g0.x, min(half.x, half.y));
    let bevel = clamp(s.g0.y, 1.0, max(min(half.x, half.y) * 0.8, 1.0));
    let local = input.local;

    let d = sd_round_box(local, half, radius);
    let aa = max(fwidth(d), 0.45);
    let mask = 1.0 - smoothstep(-aa, aa, d);

    // Drop shadow (outside body).
    let shadow_sd = sd_round_box(local - vec2<f32>(0.0, s.g3.z), half, radius);
    let soft = max(s.g3.y, 1.0);
    let shadow_alpha = (1.0 - smoothstep(-soft * 0.25, soft * 1.55, shadow_sd)) * s.g3.x;
    let shadow_mask = (1.0 - mask) * clamp(shadow_alpha, 0.0, 1.0);

    // Common height-field / normal / directional rim terms.
    let unit = max(s.rect.w, 1.0) / 120.0;
    let hgt = bevel_h(local, half, radius, bevel);
    let e = 1.25;
    let hx = bevel_h(local + vec2<f32>(e, 0.0), half, radius, bevel);
    let hy = bevel_h(local + vec2<f32>(0.0, e), half, radius, bevel);
    let d_dx = sd_round_box(local + vec2<f32>(e, 0.0), half, radius);
    let d_dy = sd_round_box(local + vec2<f32>(0.0, e), half, radius);
    let sdf_slope = vec2<f32>(d_dx - d, d_dy - d);
    let dir = select(vec2<f32>(0.0, -1.0), normalize(sdf_slope), dot(sdf_slope, sdf_slope) > 1e-10);
    let height_grad = vec2<f32>(hx - hgt, hy - hgt) / e;
    let normal = normalize(vec3<f32>(-height_grad * 42.0 * unit, 1.0));

    let depth = clamp(1.0 - hgt, 0.0, 1.0);
    let edge = 1.0 - smoothstep(0.0, bevel * 0.35, -d);
    let nx = local.x / half.x;
    let ny = local.y / half.y;
    let up = clamp(-dir.y, 0.0, 1.0);
    let down = clamp(dir.y, 0.0, 1.0);
    let right = clamp(dir.x, 0.0, 1.0);
    let left = clamp(-dir.x, 0.0, 1.0);
    let light = s.g4.z;

    // Diagonal pure-white optical sheen (crisp & restrained so glass stays clear).
    let sheen_axis = ny * 0.82 + nx * 0.36;
    let sheen_grad = pow(1.0 - ss(-0.45, 0.90, sheen_axis), 2.4);
    let top_lip = (1.0 - smoothstep(0.0, max(bevel * 0.72, 3.5), -d)) * clamp(-dir.y * 0.85 + 0.15, 0.0, 1.0);
    let sheen = (sheen_grad * s.g1.w * 0.10 + top_lip * s.g1.w * 0.11) * light;

    // Restrained inner glass shading (sculpts lower/side meniscus without muddying top).
    let inner = s.g2.x * light;
    let inner_band = ss(bevel * -0.20, bevel * -0.02, d);
    let ring_x = (d + bevel * 0.40) / max(bevel * 0.25, 0.5);
    let ring = exp(-ring_x * ring_x);
    var atten = 1.0;
    let ib = clamp(inner_band * (down * 0.70 + left * 0.40 + right * 0.32 + up * 0.12) * inner * 0.95, 0.0, 0.65);
    atten *= pow(1.0 - ib, 0.4545);
    let rb = clamp(ring * (down * 0.50 + right * 0.40 + left * 0.32 + up * 0.16) * inner * 0.55, 0.0, 0.50);
    atten *= pow(1.0 - rb, 0.4545);

    // Dual Fresnel specular rim light (top-left key light + bottom-right bounce).
    let rim_w = 0.95;
    let rim_line = 1.0 - smoothstep(0.0, rim_w * 1.45, abs(d + rim_w * 1.15));
    let diag_tl = clamp((-dir.y * 0.78 - dir.x * 0.62) * 0.85 + 0.20, 0.0, 1.0);
    let diag_br = clamp(( dir.y * 0.72 + dir.x * 0.68) * 0.80 + 0.12, 0.0, 1.0);
    let side_glint = (left * left * 0.40 + right * right * 0.40) * exp(-pow(local.y / max(34.0 * unit, 8.0), 2.0));
    let studio = diag_tl * diag_tl * 0.96 + diag_br * diag_br * 0.62 + side_glint;
    let fresnel = pow(clamp(1.0 - normal.z, 0.0, 1.0), 3.4);
    let rim_strength = s.g1.z * light;
    let rim_light = vec3<f32>(1.0) * (
        rim_line * studio * rim_strength * 0.82
        + fresnel * (diag_tl * 0.58 + diag_br * 0.38 + 0.10) * 0.34 * rim_strength
    );
    // Subtle optical prism fringe along the curved bevel lip when dispersion > 0.
    let prism_band = (1.0 - smoothstep(0.0, rim_w * 2.5, abs(d + rim_w * 1.55))) * s.g0.w * 0.26 * light;
    let prism_tint = vec3<f32>(diag_tl * 0.92, (diag_tl + diag_br) * 0.42, diag_br * 0.96) * prism_band;
    let caustic = vec3<f32>(0.97, 0.98, 1.0) * ss(0.68, 0.98, depth) * (down * 0.75 + right * 0.25) * s.g2.y * light;

    let has_backdrop = globals.env.x > 0.5;
    let tint_srgb = clamp(s.tint.rgb, vec3<f32>(0.0), vec3<f32>(1.0));
    var out_srgb = vec3<f32>(0.0);
    var out_a = 1.0;

    if (has_backdrop) {
        // Refraction with smooth 5-tap Gaussian blur and chromatic dispersion.
        let magnified = local / (1.0 + s.g1.y * hgt);
        let bend = -dir * s.g0.z * pow(edge, 1.6);
        let center = s.rect.xy + half;
        let lod = mix(s.g4.x, s.g4.y, pow(edge, 1.3)) + log2(max(1.0 + s.g1.y * hgt, 0.5)) * 0.35;
        let split = s.g0.w * 0.65;
        let at_g = center + magnified + bend;
        let at_r = center + magnified + bend * (1.0 + split);
        let at_b = center + magnified + bend * (1.0 - split);
        let inv = vec2<f32>(1.0) / globals.size.xy;
        let tg = sample_backdrop_soft(at_g * inv, lod, inv);
        let tr = sample_backdrop_soft(at_r * inv, lod, inv);
        let tb = sample_backdrop_soft(at_b * inv, lod, inv);
        var glass = vec3<f32>(tr.r, tg.g, tb.b);

        // Saturation / vibrancy.
        let luma = dot(glass, vec3<f32>(0.2126, 0.7152, 0.0722));
        glass = max(mix(vec3<f32>(luma), glass, s.g2.z), vec3<f32>(0.0));

        // Subtle pure-white diagonal optical sheen (before adaptive darkening so
        // bright wallpapers never wash out white text).
        glass = clamp(glass + vec3<f32>(sheen) * (vec3<f32>(1.0) - glass * 0.45), vec3<f32>(0.0), vec3<f32>(1.0));

        // Tint cover fades at the rim (edge_clear), keeping bevel crystal clear.
        let edge_fade = 1.0 - edge * s.g2.w;
        let cover = clamp(s.tint.a * edge_fade, 0.0, 1.0);
        glass = mix(glass, tint_srgb, cover);

        // Adaptive neutral smoked veil over bright backdrops only (threshold shifted
        // to 0.32..0.92 so dark, mid-tone, sky, and sunset scenes stay crystal clear).
        if (s.g5.x > 0.001) {
            let bg_avg = sample_backdrop((center + local) * inv, max(lod, 5.0));
            let bg_luma = dot(bg_avg, vec3<f32>(0.2126, 0.7152, 0.0722));
            let dark_veil = clamp(s.g5.x * ss(0.32, 0.92, bg_luma) * (1.0 - edge * s.g2.w * 0.85), 0.0, 0.80);
            glass = mix(glass, vec3<f32>(0.036, 0.040, 0.046), dark_veil);
        }

        // Frost further veils toward tint.
        glass = mix(glass, tint_srgb, clamp(s.g1.x, 0.0, 1.0));

        // Inner shading, dual Fresnel specular rim, prism fringe, caustic.
        glass *= atten;
        glass += rim_light;
        glass += prism_tint;
        glass += caustic;
        out_srgb = clamp(glass, vec3<f32>(0.0), vec3<f32>(1.0));
        out_a = 1.0;
    } else {
        // No backdrop texture: translucent compositing over the compositor blur.
        let alpha_base = clamp(s.tint.a, 0.0, 1.0);
        let shaded = clamp(tint_srgb * atten + vec3<f32>(sheen) * 0.65, vec3<f32>(0.0), vec3<f32>(1.0));
        let spec = rim_light + prism_tint * 0.7;
        let spec_luma = dot(spec, vec3<f32>(0.2126, 0.7152, 0.0722));
        let caus_luma = dot(caustic, vec3<f32>(0.2126, 0.7152, 0.0722));
        let a = clamp(alpha_base * atten + spec_luma * 0.68 + caus_luma * alpha_base * 0.8 + sheen * 0.25, 0.0, 1.0);
        let premul_srgb = shaded * alpha_base + spec * 0.72 + caustic * alpha_base * 0.8;
        out_srgb = clamp(premul_srgb / max(a, 1e-5), vec3<f32>(0.0), vec3<f32>(1.0));
        out_a = a;
    }

    // Iced's wgpu target is sRGB and uses PREMULTIPLIED_ALPHA blending, so convert
    // the reference's sRGB-space optics to linear and premultiply.
    let inside_lin = to_linear(out_srgb);
    let inside_premul = inside_lin * (mask * out_a);
    let inside_a = mask * out_a;
    let final_a = inside_a + shadow_mask * (1.0 - inside_a);
    return vec4<f32>(inside_premul, final_a);
}
"#;

#[derive(Debug)]
pub struct GlassPrimitive {
    scene: Arc<GlassScene>,
}

#[derive(Debug)]
pub struct GlassPipeline {
    pipeline: wgpu::RenderPipeline,
    bind_layout: wgpu::BindGroupLayout,
    bind_group: wgpu::BindGroup,
    globals_buf: wgpu::Buffer,
    shapes_buf: wgpu::Buffer,
    shapes_cap: usize,
    backdrop_tex: wgpu::Texture,
    sampler: wgpu::Sampler,
    backdrop_tex_id: Option<u64>,
    shape_count: u32,
}

impl Pipeline for GlassPipeline {
    fn new(device: &wgpu::Device, queue: &wgpu::Queue, format: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("glasskey.glass.shader"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let bind_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("glasskey.glass.bind_layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: true },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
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
            label: Some("glasskey.glass.layout"),
            bind_group_layouts: &[&bind_layout],
            push_constant_ranges: &[],
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("glasskey.glass.pipeline"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
            },
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                strip_index_format: None,
                front_face: wgpu::FrontFace::Ccw,
                cull_mode: None,
                polygon_mode: wgpu::PolygonMode::Fill,
                unclipped_depth: false,
                conservative: false,
            },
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
            label: Some("glasskey.glass.globals"),
            size: std::mem::size_of::<Globals>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let shapes_cap = 256usize;
        let shapes_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("glasskey.glass.shapes"),
            size: (shapes_cap * std::mem::size_of::<GpuShape>()) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("glasskey.glass.sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::FilterMode::Linear,
            ..wgpu::SamplerDescriptor::default()
        });
        let backdrop_tex = create_dummy_texture(device);
        let bind_group = make_bind_group(
            device,
            &bind_layout,
            &globals_buf,
            &shapes_buf,
            &backdrop_tex,
            &sampler,
        );
        let _ = queue;

        Self {
            pipeline,
            bind_layout,
            bind_group,
            globals_buf,
            shapes_buf,
            shapes_cap,
            backdrop_tex,
            sampler,
            backdrop_tex_id: None,
            shape_count: 0,
        }
    }
}

fn create_dummy_texture(device: &wgpu::Device) -> wgpu::Texture {
    let tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("glasskey.glass.dummy_backdrop"),
        size: wgpu::Extent3d {
            width: 1,
            height: 1,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    tex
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
        label: Some("glasskey.glass.bind_group"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: globals_buf.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: shapes_buf.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: wgpu::BindingResource::TextureView(&view),
            },
            wgpu::BindGroupEntry {
                binding: 3,
                resource: wgpu::BindingResource::Sampler(sampler),
            },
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
        let scene = &self.scene;
        let physical = viewport.physical_size();
        let globals = Globals {
            size: [
                scene.width.max(1.0),
                scene.height.max(1.0),
                physical.width as f32,
                physical.height as f32,
            ],
            env: [
                if scene.backdrop.is_some() { 1.0 } else { 0.0 },
                scene.shapes.len() as f32,
                viewport.scale_factor(),
                0.0,
            ],
            reserved: [
                bounds.x,
                bounds.y,
                bounds.width.max(1.0),
                bounds.height.max(1.0),
            ],
        };
        queue.write_buffer(&pipeline.globals_buf, 0, bytemuck::bytes_of(&globals));

        // Grow the shape storage buffer if a scene has more shapes.
        if scene.shapes.len() > pipeline.shapes_cap {
            pipeline.shapes_cap = scene.shapes.len().next_power_of_two();
            pipeline.shapes_buf = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("glasskey.glass.shapes"),
                size: (pipeline.shapes_cap * std::mem::size_of::<GpuShape>()) as u64,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            pipeline.bind_group = make_bind_group(
                device,
                &pipeline.bind_layout,
                &pipeline.globals_buf,
                &pipeline.shapes_buf,
                &pipeline.backdrop_tex,
                &pipeline.sampler,
            );
        }
        if !scene.shapes.is_empty() {
            let gpu: Vec<GpuShape> = scene.shapes.iter().map(GpuShape::from).collect();
            queue.write_buffer(&pipeline.shapes_buf, 0, bytemuck::cast_slice(&gpu));
        }
        pipeline.shape_count = scene.shapes.len() as u32;

        let backdrop_id = scene.backdrop.as_ref().map(|b| b.id);
        if backdrop_id != pipeline.backdrop_tex_id {
            let tex = match scene.backdrop.as_ref() {
                Some(image) => {
                    let tex = device.create_texture(&wgpu::TextureDescriptor {
                        label: Some("glasskey.glass.backdrop"),
                        size: wgpu::Extent3d {
                            width: image.width,
                            height: image.height,
                            depth_or_array_layers: 1,
                        },
                        mip_level_count: image.mip_levels.len() as u32,
                        sample_count: 1,
                        dimension: wgpu::TextureDimension::D2,
                        format: wgpu::TextureFormat::Rgba8Unorm,
                        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                        view_formats: &[],
                    });
                    for (level, (pixels, &(w, h))) in image.mip_levels.iter().zip(image.mip_dims.iter()).enumerate() {
                        let row_bytes = (w as usize) * 4;
                        let align = 256usize;
                        let padded = row_bytes.div_ceil(align) * align;
                        let data: std::borrow::Cow<'_, [u8]> = if padded == row_bytes {
                            std::borrow::Cow::Borrowed(pixels.as_slice())
                        } else {
                            let mut buf = vec![0u8; padded * h as usize];
                            for (y, row) in pixels.chunks_exact(row_bytes).enumerate() {
                                buf[y * padded..y * padded + row_bytes].copy_from_slice(row);
                            }
                            std::borrow::Cow::Owned(buf)
                        };
                        queue.write_texture(
                            wgpu::TexelCopyTextureInfo {
                                texture: &tex,
                                mip_level: level as u32,
                                origin: wgpu::Origin3d::ZERO,
                                aspect: wgpu::TextureAspect::All,
                            },
                            &data,
                            wgpu::TexelCopyBufferLayout {
                                offset: 0,
                                bytes_per_row: Some(padded as u32),
                                rows_per_image: Some(h),
                            },
                            wgpu::Extent3d {
                                width: w,
                                height: h,
                                depth_or_array_layers: 1,
                            },
                        );
                    }
                    tex
                }
                None => {
                    let tex = create_dummy_texture(device);
                    queue.write_texture(
                        wgpu::TexelCopyTextureInfo {
                            texture: &tex,
                            mip_level: 0,
                            origin: wgpu::Origin3d::ZERO,
                            aspect: wgpu::TextureAspect::All,
                        },
                        &[20u8, 22, 28, 255],
                        wgpu::TexelCopyBufferLayout {
                            offset: 0,
                            bytes_per_row: Some(4),
                            rows_per_image: Some(1),
                        },
                        wgpu::Extent3d {
                            width: 1,
                            height: 1,
                            depth_or_array_layers: 1,
                        },
                    );
                    tex
                }
            };
            pipeline.backdrop_tex = tex;
            pipeline.backdrop_tex_id = backdrop_id;
            pipeline.bind_group = make_bind_group(
                device,
                &pipeline.bind_layout,
                &pipeline.globals_buf,
                &pipeline.shapes_buf,
                &pipeline.backdrop_tex,
                &pipeline.sampler,
            );
        }
    }

    fn draw(&self, pipeline: &Self::Pipeline, render_pass: &mut wgpu::RenderPass<'_>) -> bool {
        if pipeline.shape_count == 0 {
            return false;
        }
        render_pass.set_pipeline(&pipeline.pipeline);
        render_pass.set_bind_group(0, &pipeline.bind_group, &[]);
        render_pass.draw(0..6, 0..pipeline.shape_count);
        true
    }
}

#[derive(Debug)]
pub struct GlassProgram {
    scene: Arc<GlassScene>,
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
        GlassPrimitive {
            scene: self.scene.clone(),
        }
    }
}

/// Build the full-surface glass background widget (`Shader`).
pub fn glass_layer<Message: 'static>(scene: Arc<GlassScene>) -> Element<'static, Message> {
    iced::widget::shader::Shader::new(GlassProgram { scene })
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spring_settles_and_overshoots_softly() {
        let mut s = Spring::new(0.0, 18.0, 0.42);
        s.set_target(1.0);
        let mut elapsed = 0.0;
        let mut max = 0.0_f32;
        for _ in 0..120 {
            let active = s.step(1.0 / 60.0);
            elapsed += 1.0 / 60.0;
            max = max.max(s.value);
            if !active {
                break;
            }
        }
        assert!((s.value - 1.0).abs() < 0.02);
        assert!(elapsed < 1.0);
        assert!(max > 1.0 && max < 1.25, "soft overshoot expected, got {max}");
    }

    #[test]
    fn shape_sizes_and_tint_roundtrip_to_gpu() {
        let shape = GlassShape::new(10.0, 20.0, 100.0, 48.0, 8.0)
            .tint(0.5, 0.6, 0.7, 0.25)
            .refract_ratio(0.2)
            .adaptive_dark(0.58);
        assert!((shape.refract - 9.6).abs() < 1e-4);
        assert!(shape.bevel >= 4.0 && shape.bevel <= 48.0 * 0.48 + 1e-3);
        let gpu = GpuShape::from(&shape);
        assert_eq!(&gpu.rect[..], &[10.0, 20.0, 100.0, 48.0]);
        assert_eq!(gpu.tint, [0.5, 0.6, 0.7, 0.25]);
        assert_eq!(gpu.g0[2], shape.refract);
        assert_eq!(gpu.g5[0], 0.58);
    }
}
