//! Design tokens and widget styles for Style 1 + Focus C
//! ("Pure Achromatic Optical Liquid Glass — Hybrid Depth + Specular Prism Rim").
//!
//! Portable across Wayland compositors, DEs, WMs, and VMs:
//! - Uses standard `ext_background_effect_v1` blur when available (`blur_active`),
//!   allowing translucent smoked obsidian glass (`0.55–0.62`) to refract the scene.
//! - Automatically steps up to high-contrast deep smoked obsidian (`0.84–0.90`)
//!   when running on a DE/WM/VM without compositor blur or on CPU `tiny-skia`.
//! - Zero blue color bias: focus, active lenses, switches, and primary actions use
//!   pure optical light/depth physics (bright white specular prism rim + subtle
//!   receding of unfocused cards).

use iced::{
    Background, Border, Color, Degrees, Gradient, Padding, Radians, Shadow, Theme, Vector,
    border,
    gradient::Linear,
    widget::{button, container, scrollable, slider},
};

// ---------------------------------------------------------------------------
// Layout & spacing tokens
// ---------------------------------------------------------------------------

/// Visual gap between the floating blades and top/right/bottom screen edges.
pub const SCREEN_MARGIN: f32 = 24.0;
/// Shadow apron padding inside the layer surface when running on `wgpu`.
/// Top/right/bottom equal `SCREEN_MARGIN` so the compositor margin drops to 0
/// while the visible blade edges stay **exactly 24 px** from screen edges.
pub const SHADOW_PAD_TOP: f32 = SCREEN_MARGIN;
pub const SHADOW_PAD_RIGHT: f32 = SCREEN_MARGIN;
pub const SHADOW_PAD_BOTTOM: f32 = SCREEN_MARGIN;
pub const SHADOW_PAD_LEFT: f32 = 34.0;
/// Layer-shell compositor margin (top, right, bottom) on CPU `tiny-skia` fallback.
pub const LAYER_MARGIN: i32 = SCREEN_MARGIN as i32;

/// Width of the detached vertical navigation rail.
pub const RAIL_WIDTH: f32 = 72.0;
/// Horizontal gap between the vertical rail and the main blade sheet.
pub const BLADE_GAP: f32 = 10.0;
/// Target width of the main content blade on 1280×720.
pub const SHEET_WIDTH: f32 = 472.0;
/// Combined visual width of both detached capsules (excluding shadow apron).
pub const PANEL_WIDTH: f32 = RAIL_WIDTH + BLADE_GAP + SHEET_WIDTH;
/// Default floating window width (matches wgpu surface width).
pub const LAYER_SURFACE_WIDTH: u32 = (PANEL_WIDTH + SHADOW_PAD_LEFT + SHADOW_PAD_RIGHT) as u32;

pub const RAIL_PAD_V: f32 = 10.0;
pub const RAIL_PAD_H: f32 = 6.0;
pub const RAIL_GAP: f32 = 5.0;
pub const BUMPER_HINT_H: f32 = 18.0;
pub const RAIL_TAB_HEIGHT: f32 = 54.0;
pub const RAIL_ICON_BTN_SIZE: f32 = 38.0;

pub const HEADER_PAD: Padding = Padding {
    top: 14.0,
    right: 16.0,
    bottom: 10.0,
    left: 16.0,
};
pub const SCROLL_PAD: Padding = Padding {
    top: 10.0,
    right: 14.0,
    bottom: 14.0,
    left: 14.0,
};
pub const FOOTER_PAD: Padding = Padding {
    top: 8.0,
    right: 16.0,
    bottom: 10.0,
    left: 16.0,
};
pub const CARD_PAD: Padding = Padding {
    top: 10.0,
    right: 13.0,
    bottom: 10.0,
    left: 13.0,
};
pub const CARD_PAD_COMPACT: Padding = Padding {
    top: 7.0,
    right: 13.0,
    bottom: 7.0,
    left: 13.0,
};
pub const SUB_CARD_PAD: Padding = Padding {
    top: 9.0,
    right: 11.0,
    bottom: 9.0,
    left: 11.0,
};

pub const CARD_GAP: f32 = 8.0;
pub const CONTROL_GAP: f32 = 6.0;
pub const SEG_GAP: f32 = 4.0;
pub const TOUCH_HEIGHT: f32 = 36.0;
pub const SLIDER_HEIGHT: f32 = 30.0;
pub const STEP_BTN_WIDTH: f32 = 42.0;
pub const STEP_WIDE_WIDTH: f32 = 54.0;
pub const SWITCH_TRACK_W: f32 = 44.0;
pub const SWITCH_TRACK_H: f32 = 24.0;
pub const SWITCH_KNOB_SIZE: f32 = 18.0;
pub const CARD_ICON_SIZE: f32 = 16.0;
pub const RAIL_ICON_SIZE: f32 = 18.0;

// ---------------------------------------------------------------------------
// Concentric corner radii (restrained optical geometry)
// ---------------------------------------------------------------------------

pub const RADIUS_RAIL: f32 = 22.0;
pub const RADIUS_SHEET: f32 = 26.0;
pub const RADIUS_CARD: f32 = 16.0;
pub const RADIUS_SUB_CARD: f32 = 13.0;
pub const RADIUS_TRACK: f32 = 14.0;
pub const RADIUS_PILL: f32 = 999.0;
pub const RADIUS_RAIL_TAB: f32 = 16.0;
pub const RADIUS_RAIL_ICON_BTN: f32 = 999.0;
pub const RADIUS_BUMPER: f32 = 6.0;
pub const RADIUS_METRIC_TILE: f32 = 12.0;
pub const RADIUS_FAN_CHIP: f32 = 10.0;
pub const RADIUS_BANNER: f32 = 12.0;
pub const RADIUS_FULL: f32 = 999.0;

// ---------------------------------------------------------------------------
// Color palette (Pure Achromatic Optical Liquid Glass — Zero Blue Bias)
// ---------------------------------------------------------------------------

pub const fn rgba(r: u8, g: u8, b: u8, a: f32) -> Color {
    Color::from_rgba8(r, g, b, a)
}

// Pure frosted crystal white (switches ON, primary confirmation CTAs, optical highlights)
pub const CRYSTAL: Color = rgba(246, 249, 254, 0.93);
pub const CRYSTAL_HOVER: Color = rgba(255, 255, 255, 0.99);
pub const CRYSTAL_PRESSED: Color = rgba(224, 230, 240, 0.86);
pub const CRYSTAL_SOFT: Color = rgba(255, 255, 255, 0.14);
pub const ON_CRYSTAL: Color = rgba(12, 15, 22, 1.0);

// Glass surfaces: universal fallback when compositor blur is unavailable (DEs/WMs/VMs).
pub const SHELL_TOP: Color = rgba(22, 25, 33, 0.84);
pub const SHELL_MID: Color = rgba(12, 14, 20, 0.89);
pub const SHELL_BOT: Color = rgba(17, 20, 28, 0.85);

pub const RAIL_TOP: Color = rgba(24, 27, 36, 0.86);
pub const RAIL_BOT: Color = rgba(12, 14, 20, 0.90);

// Glass surfaces when standard Wayland compositor blur (`ext_background_effect_v1`) is active.
// Balanced Liquid Glass v2: airy smoked obsidian (0.48–0.54) lets Wayland blur
// shine through; GPU shader mode uses lower base cover + adaptive_dark.
pub const SHELL_BLUR_TOP: Color = rgba(15, 18, 26, 0.45);
pub const SHELL_BLUR_MID: Color = rgba(10, 12, 18, 0.49);
pub const SHELL_BLUR_BOT: Color = rgba(14, 17, 25, 0.46);

pub const RAIL_BLUR_TOP: Color = rgba(15, 18, 26, 0.46);
pub const RAIL_BLUR_BOT: Color = rgba(10, 12, 18, 0.49);

// Focus Mode C (Hybrid Depth + Specular Prism Rim):
// Airy frosted white glass wells replace muddy stacked black boxes.
pub const CARD_TOP: Color = rgba(255, 255, 255, 0.065);
pub const CARD_BOT: Color = rgba(255, 255, 255, 0.02);
pub const CARD_FOCUS_TOP: Color = rgba(255, 255, 255, 0.14);
pub const CARD_FOCUS_BOT: Color = rgba(255, 255, 255, 0.05);

pub const SUB_CARD_BG: Color = rgba(255, 255, 255, 0.04);
pub const TRACK_BG: Color = rgba(0, 0, 0, 0.18);
pub const GRAPH_BG: Color = rgba(0, 0, 0, 0.14);

// Tactile glass keys & segments (pure achromatic frosted glass lenses)
pub const GLASS_KEY_TOP: Color = rgba(255, 255, 255, 0.11);
pub const GLASS_KEY_BOT: Color = rgba(255, 255, 255, 0.045);
pub const GLASS_KEY_HOVER_TOP: Color = rgba(255, 255, 255, 0.18);
pub const GLASS_KEY_HOVER_BOT: Color = rgba(255, 255, 255, 0.085);
pub const GLASS_LENS_TOP: Color = rgba(255, 255, 255, 0.23);
pub const GLASS_LENS_BOT: Color = rgba(255, 255, 255, 0.12);
pub const GLASS_LENS_HOVER_TOP: Color = rgba(255, 255, 255, 0.29);
pub const GLASS_LENS_HOVER_BOT: Color = rgba(255, 255, 255, 0.16);

pub const GLASS_PILL: Color = rgba(255, 255, 255, 0.075);
pub const GLASS_PILL_HOVER: Color = rgba(255, 255, 255, 0.14);
pub const GLASS_PILL_PRESSED: Color = rgba(255, 255, 255, 0.04);
pub const GLASS_PILL_DISABLED: Color = rgba(255, 255, 255, 0.03);
pub const GLASS_TRACK: Color = rgba(0, 0, 0, 0.36);

// Hairline borders & dividers (outer & focused prism rims are drawn by `icons`)
pub const RIM_CARD: Color = rgba(255, 255, 255, 0.125);
pub const RIM_CARD_FOCUS: Color = rgba(255, 255, 255, 0.54);
pub const RIM_TRACK: Color = rgba(255, 255, 255, 0.12);
pub const RIM_KEY: Color = rgba(255, 255, 255, 0.18);
pub const RIM_LENS: Color = rgba(255, 255, 255, 0.48);
pub const DIVIDER: Color = rgba(255, 255, 255, 0.11);

// Text hierarchy (high alpha preserved for crisp contrast over bright scenes)
pub const TEXT_PRIMARY: Color = rgba(252, 253, 255, 0.98);
pub const TEXT_SECONDARY: Color = rgba(228, 232, 240, 0.92);
pub const TEXT_MUTED: Color = rgba(208, 214, 224, 0.88);

// Focus Mode C: subtle receding luminance for unfocused cards (~76% contrast)
pub const TEXT_DIM_PRIMARY: Color = rgba(214, 220, 230, 0.76);

pub fn card_text_primary(focused: bool) -> Color {
    if focused {
        TEXT_PRIMARY
    } else {
        TEXT_DIM_PRIMARY
    }
}

// Semantic colors (restrained — status indicators & destructive confirmations only)
pub const OK: Color = rgba(91, 227, 151, 1.0);

pub const WARN: Color = rgba(251, 191, 74, 1.0);
pub const WARN_SOFT: Color = rgba(251, 191, 74, 0.16);
pub const WARN_BORDER: Color = rgba(251, 191, 74, 0.42);

pub const DANGER: Color = rgba(255, 114, 128, 1.0);
pub const DANGER_SOFT: Color = rgba(255, 107, 122, 0.18);
pub const DANGER_SOFT_HOVER: Color = rgba(255, 107, 122, 0.28);
pub const DANGER_SOFT_ACTIVE: Color = rgba(255, 107, 122, 0.34);
pub const DANGER_BORDER: Color = rgba(255, 114, 128, 0.42);
pub const DANGER_BORDER_ACTIVE: Color = rgba(255, 158, 168, 0.92);

pub const SCROLL_THUMB: Color = rgba(255, 255, 255, 0.20);
pub const SCROLL_THUMB_HOVER: Color = rgba(255, 255, 255, 0.34);

// Shadows are enabled on `wgpu` where alpha blending and clipping work properly;
// `iced_tiny_skia` 0.14.1 ignores clip_mask on quad shadows and burns CPU.
pub const PANEL_SHADOW_GPU: Shadow = Shadow {
    color: rgba(0, 0, 0, 0.46),
    offset: Vector::new(0.0, 12.0),
    blur_radius: 28.0,
};

pub const FOCUS_SHADOW_GPU: Shadow = Shadow {
    color: rgba(0, 0, 0, 0.34),
    offset: Vector::new(0.0, 6.0),
    blur_radius: 18.0,
};

pub const fn panel_shadow(is_gpu: bool) -> Shadow {
    if is_gpu {
        PANEL_SHADOW_GPU
    } else {
        Shadow {
            color: Color::TRANSPARENT,
            offset: Vector::ZERO,
            blur_radius: 0.0,
        }
    }
}

pub const fn focus_shadow(is_gpu: bool) -> Shadow {
    if is_gpu {
        FOCUS_SHADOW_GPU
    } else {
        Shadow {
            color: Color::TRANSPARENT,
            offset: Vector::ZERO,
            blur_radius: 0.0,
        }
    }
}

// ---------------------------------------------------------------------------
// Tone adaptation and shader-glass mode
// ---------------------------------------------------------------------------

std::thread_local! {
    static SHADER_GLASS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// While set, the glass shader paints the surfaces and widget styles stay clear.
pub fn set_shader_glass(on: bool) {
    SHADER_GLASS.with(|cell| cell.set(on));
}

pub fn shader_glass() -> bool {
    SHADER_GLASS.with(std::cell::Cell::get)
}

/// The palette above is written for dark glass. Over a bright backdrop the
/// glass turns light, so white ink and overlays become dark ones.
pub fn ink(c: Color) -> Color {
    faded(match crate::glass::tone() {
        crate::glass::Tone::Dark => c,
        crate::glass::Tone::Light => on_light(c),
    })
}

fn faded(c: Color) -> Color {
    Color { a: c.a * crate::surface::fade(), ..c }
}

fn on_light(c: Color) -> Color {
    let (max, min) = (c.r.max(c.g).max(c.b), c.r.min(c.g).min(c.b));
    if max - min > 0.15 {
        // A status colour: same hue, deep enough to read on pale glass.
        Color::from_rgba(c.r * 0.55, c.g * 0.55, c.b * 0.55, c.a)
    } else if max > 0.5 {
        Color::from_rgba(0.05, 0.06, 0.08, c.a)
    } else {
        Color::from_rgba(c.r, c.g, c.b, c.a * 0.25)
    }
}

/// Ink on a solid crystal surface: the opposite of the current tone's.
pub fn on_crystal() -> Color {
    faded(match crate::glass::tone() {
        crate::glass::Tone::Dark => ON_CRYSTAL,
        crate::glass::Tone::Light => TEXT_PRIMARY,
    })
}

fn ink_bg(bg: Background) -> Background {
    match bg {
        Background::Color(c) => Background::Color(ink(c)),
        Background::Gradient(Gradient::Linear(mut grad)) => {
            for stop in grad.stops.iter_mut().flatten() {
                stop.color = ink(stop.color);
            }
            Background::Gradient(Gradient::Linear(grad))
        }
    }
}

fn skin(mut style: container::Style) -> container::Style {
    style.background = style.background.map(ink_bg);
    style.border.color = ink(style.border.color);
    style.text_color = style.text_color.map(ink);
    style
}

fn skin_button(mut style: button::Style) -> button::Style {
    style.background = style.background.map(ink_bg);
    style.border.color = ink(style.border.color);
    style.text_color = ink(style.text_color);
    style
}

/// A button whose glass is painted by the shader keeps only a hover wash.
fn clear_button(mut style: button::Style, status: button::Status) -> button::Style {
    style.background = matches!(status, button::Status::Hovered)
        .then(|| ink(rgba(255, 255, 255, 0.07)).into());
    style.border.color = Color::TRANSPARENT;
    style.shadow = Shadow::default();
    style
}

// ---------------------------------------------------------------------------
// Gradients
// ---------------------------------------------------------------------------

fn linear(css_deg: f32, stops: &[(f32, Color)]) -> Background {
    let mut grad = Linear::new(Radians::from(Degrees(css_deg)));
    for &(offset, color) in stops {
        grad = grad.add_stop(offset, color);
    }
    Background::Gradient(Gradient::Linear(grad))
}

pub fn shell_bg(blur_active: bool) -> Background {
    if blur_active {
        linear(
            155.0,
            &[
                (0.0, SHELL_BLUR_TOP),
                (0.54, SHELL_BLUR_MID),
                (1.0, SHELL_BLUR_BOT),
            ],
        )
    } else {
        linear(
            155.0,
            &[(0.0, SHELL_TOP), (0.54, SHELL_MID), (1.0, SHELL_BOT)],
        )
    }
}

pub fn rail_bg(blur_active: bool) -> Background {
    if blur_active {
        linear(175.0, &[(0.0, RAIL_BLUR_TOP), (1.0, RAIL_BLUR_BOT)])
    } else {
        linear(175.0, &[(0.0, RAIL_TOP), (1.0, RAIL_BOT)])
    }
}

pub fn glass_lens_bg(hovered: bool) -> Background {
    if hovered {
        linear(
            180.0,
            &[(0.0, GLASS_LENS_HOVER_TOP), (1.0, GLASS_LENS_HOVER_BOT)],
        )
    } else {
        linear(180.0, &[(0.0, GLASS_LENS_TOP), (1.0, GLASS_LENS_BOT)])
    }
}

pub fn glass_key_bg(hovered: bool) -> Background {
    if hovered {
        linear(
            180.0,
            &[(0.0, GLASS_KEY_HOVER_TOP), (1.0, GLASS_KEY_HOVER_BOT)],
        )
    } else {
        linear(180.0, &[(0.0, GLASS_KEY_TOP), (1.0, GLASS_KEY_BOT)])
    }
}

pub fn card_bg_t(focus_t: f32) -> Background {
    let t = focus_t.clamp(0.0, 1.0);
    let top = crate::anim::lerp_color(CARD_TOP, CARD_FOCUS_TOP, t);
    let bot = crate::anim::lerp_color(CARD_BOT, CARD_FOCUS_BOT, t);
    linear(166.0, &[(0.0, top), (1.0, bot)])
}

pub fn edge_fade_style(top: bool, opacity: f32, blur_active: bool) -> impl Fn(&Theme) -> container::Style {
    let a = opacity.clamp(0.0, 1.0) * if blur_active { 0.34 } else { 0.48 };
    let base = if top { SHELL_MID } else { SHELL_BOT };
    let solid = ink(Color::from_rgba(base.r, base.g, base.b, a));
    let clear = Color { a: 0.0, ..solid };
    let bg = if top {
        linear(180.0, &[(0.0, solid), (1.0, clear)])
    } else {
        linear(180.0, &[(0.0, clear), (1.0, solid)])
    };
    move |_theme| container::Style {
        background: Some(bg),
        ..container::Style::default()
    }
}

// ---------------------------------------------------------------------------
// Container styles
// ---------------------------------------------------------------------------

pub fn rim_style(radius: f32, is_gpu: bool) -> impl Fn(&Theme) -> container::Style {
    // Transparent outer wrapper that casts the panel shadow without painting
    // an opaque/milky backing layer behind the translucent glass inner fill.
    // The shader casts the panel shadow itself.
    let shadow = panel_shadow(is_gpu && !shader_glass());
    move |_theme| container::Style {
        background: None,
        border: border::rounded(radius),
        shadow,
        ..container::Style::default()
    }
}

/// Transparent rail inner style when the optical glass shader paints it.
pub fn rail_inner_shader_style(_theme: &Theme) -> container::Style {
    skin(container::Style {
        background: None,
        border: Border {
            color: Color::TRANSPARENT,
            width: 0.0,
            radius: RADIUS_RAIL.into(),
        },
        text_color: Some(TEXT_PRIMARY),
        ..container::Style::default()
    })
}

/// Transparent sheet inner style when the optical glass shader paints it.
pub fn sheet_inner_shader_style(_theme: &Theme) -> container::Style {
    skin(container::Style {
        background: None,
        border: Border {
            color: Color::TRANSPARENT,
            width: 0.0,
            radius: RADIUS_SHEET.into(),
        },
        text_color: Some(TEXT_PRIMARY),
        ..container::Style::default()
    })
}

pub fn rail_inner_style(blur_active: bool) -> impl Fn(&Theme) -> container::Style {
    move |_theme| skin(container::Style {
        background: Some(rail_bg(blur_active)),
        border: Border {
            color: Color::TRANSPARENT,
            width: 0.0,
            radius: RADIUS_RAIL.into(),
        },
        text_color: Some(TEXT_PRIMARY),
        ..container::Style::default()
    })
}

pub fn sheet_inner_style(blur_active: bool) -> impl Fn(&Theme) -> container::Style {
    move |_theme| skin(container::Style {
        background: Some(shell_bg(blur_active)),
        border: Border {
            color: Color::TRANSPARENT,
            width: 0.0,
            radius: RADIUS_SHEET.into(),
        },
        text_color: Some(TEXT_PRIMARY),
        ..container::Style::default()
    })
}

pub fn card_style_animated(focus_t: f32, is_gpu: bool) -> impl Fn(&Theme) -> container::Style {
    let t = focus_t.clamp(0.0, 1.0);
    // When focused, `icons::card_focus_rim` paints the directional white prism bevel,
    // so the base border smoothly fades out to avoid double-stroking.
    let border_color = Color::from_rgba(
        RIM_CARD.r,
        RIM_CARD.g,
        RIM_CARD.b,
        RIM_CARD.a * (1.0 - t),
    );
    let shadow = if is_gpu && t > 0.02 {
        Shadow {
            color: Color::from_rgba(
                FOCUS_SHADOW_GPU.color.r,
                FOCUS_SHADOW_GPU.color.g,
                FOCUS_SHADOW_GPU.color.b,
                FOCUS_SHADOW_GPU.color.a * t,
            ),
            offset: Vector::new(0.0, FOCUS_SHADOW_GPU.offset.y * t),
            blur_radius: FOCUS_SHADOW_GPU.blur_radius * t,
        }
    } else {
        Shadow::default()
    };
    let glass = shader_glass();
    move |_theme| skin(container::Style {
        background: (!glass).then(|| card_bg_t(t)),
        border: Border {
            color: if glass { Color::TRANSPARENT } else { border_color },
            width: 1.0,
            radius: RADIUS_CARD.into(),
        },
        shadow: if glass { Shadow::default() } else { shadow },
        text_color: Some(card_text_primary(t > 0.5)),
        ..container::Style::default()
    })
}

pub fn card_button_style(
    focus_t: f32,
    is_gpu: bool,
) -> impl Fn(&Theme, button::Status) -> button::Style {
    let base_t = focus_t.clamp(0.0, 1.0);
    let glass = shader_glass();
    move |_theme, status| {
        let (t, border_color, shadow_t) = match status {
            button::Status::Pressed => (
                (base_t * 0.35).clamp(0.0, 1.0),
                crate::anim::lerp_color(RIM_CARD, RIM_CARD_FOCUS, base_t.max(0.45)),
                base_t * 0.3,
            ),
            button::Status::Hovered => (
                base_t.max(0.42),
                crate::anim::lerp_color(RIM_CARD, RIM_CARD_FOCUS, base_t.max(0.48)),
                base_t.max(0.25),
            ),
            button::Status::Active | button::Status::Disabled => (
                base_t,
                Color::from_rgba(
                    RIM_CARD.r,
                    RIM_CARD.g,
                    RIM_CARD.b,
                    RIM_CARD.a * (1.0 - base_t),
                ),
                base_t,
            ),
        };
        let shadow = if is_gpu && shadow_t > 0.02 {
            Shadow {
                color: Color::from_rgba(
                    FOCUS_SHADOW_GPU.color.r,
                    FOCUS_SHADOW_GPU.color.g,
                    FOCUS_SHADOW_GPU.color.b,
                    FOCUS_SHADOW_GPU.color.a * shadow_t,
                ),
                offset: Vector::new(0.0, FOCUS_SHADOW_GPU.offset.y * shadow_t),
                blur_radius: FOCUS_SHADOW_GPU.blur_radius * shadow_t,
            }
        } else {
            Shadow::default()
        };
        let style = skin_button(button::Style {
            background: Some(card_bg_t(t)),
            text_color: card_text_primary(t > 0.5),
            border: Border {
                color: border_color,
                width: 1.0,
                radius: RADIUS_CARD.into(),
            },
            shadow,
            snap: true,
        });
        if glass { clear_button(style, status) } else { style }
    }
}

pub fn segmented_track_style(_theme: &Theme) -> container::Style {
    skin(container::Style {
        background: Some(TRACK_BG.into()),
        border: Border {
            color: RIM_TRACK,
            width: 1.0,
            radius: RADIUS_TRACK.into(),
        },
        ..container::Style::default()
    })
}

pub fn sub_card_style(focused: bool) -> impl Fn(&Theme) -> container::Style {
    move |_theme| skin(container::Style {
        background: Some(if focused { CRYSTAL_SOFT } else { SUB_CARD_BG }.into()),
        border: Border {
            color: if focused { RIM_CARD_FOCUS } else { RIM_TRACK },
            width: 1.0,
            radius: RADIUS_SUB_CARD.into(),
        },
        text_color: Some(card_text_primary(focused)),
        ..container::Style::default()
    })
}

pub fn bumper_hint_style(_theme: &Theme) -> container::Style {
    skin(container::Style {
        background: Some(rgba(255, 255, 255, 0.06).into()),
        border: Border {
            color: rgba(255, 255, 255, 0.09),
            width: 1.0,
            radius: RADIUS_BUMPER.into(),
        },
        text_color: Some(TEXT_MUTED),
        ..container::Style::default()
    })
}

pub fn dot_style(color: Color) -> impl Fn(&Theme) -> container::Style {
    move |_theme| container::Style {
        background: Some(color.into()),
        border: border::rounded(RADIUS_FULL),
        shadow: Shadow::default(),
        ..container::Style::default()
    }
}

pub fn swatch_style(color: Color) -> impl Fn(&Theme) -> container::Style {
    move |_theme| container::Style {
        background: Some(color.into()),
        border: Border {
            color: ink(rgba(255, 255, 255, 0.72)),
            width: 1.25,
            radius: RADIUS_FULL.into(),
        },
        ..container::Style::default()
    }
}

pub fn metric_tile_style(_theme: &Theme) -> container::Style {
    skin(container::Style {
        background: Some(TRACK_BG.into()),
        border: Border {
            color: RIM_TRACK,
            width: 1.0,
            radius: RADIUS_METRIC_TILE.into(),
        },
        ..container::Style::default()
    })
}

pub fn divider_style(_theme: &Theme) -> container::Style {
    skin(container::Style {
        background: Some(DIVIDER.into()),
        ..container::Style::default()
    })
}

#[derive(Clone, Copy)]
pub enum BannerKind {
    Warn,
    Danger,
}

pub fn banner_style(kind: BannerKind) -> impl Fn(&Theme) -> container::Style {
    move |_theme| {
        let (bg, border_color) = match kind {
            BannerKind::Warn => (WARN_SOFT, WARN_BORDER),
            BannerKind::Danger => (DANGER_SOFT, DANGER_BORDER),
        };
        skin(container::Style {
            background: Some(bg.into()),
            border: Border {
                color: border_color,
                width: 1.0,
                radius: RADIUS_BANNER.into(),
            },
            text_color: Some(TEXT_PRIMARY),
            ..container::Style::default()
        })
    }
}

// ---------------------------------------------------------------------------
// Button styles
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ButtonKind {
    /// High-contrast pure crystal white CTA (zero color bias)
    Primary,
    /// Standalone tactile glass key (e.g. Quick actions, Add custom)
    Secondary,
    /// Unselected option inside a recessed segmented track (clean, borderless)
    Segment,
    /// Active illuminated glass lens (inside segmented track or grid)
    Selected,
    /// Destructive action (Power off, Delete preset)
    Danger,
    /// Subtle glass utility button
    Ghost,
}

pub fn pill_button_style(
    kind: ButtonKind,
    enabled: bool,
    active_ring: bool,
) -> impl Fn(&Theme, button::Status) -> button::Style {
    let glass = shader_glass();
    move |_theme, status| {
        let (bg, border_color, border_width, text_color) = if !enabled {
            match kind {
                ButtonKind::Segment => (
                    Background::Color(Color::TRANSPARENT),
                    Color::TRANSPARENT,
                    0.0,
                    TEXT_MUTED,
                ),
                _ => (
                    Background::Color(GLASS_PILL_DISABLED),
                    rgba(255, 255, 255, 0.06),
                    1.0,
                    TEXT_MUTED,
                ),
            }
        } else {
            let hovered = matches!(status, button::Status::Hovered);
            let pressed = matches!(status, button::Status::Pressed);
            match kind {
                ButtonKind::Primary => {
                    let c = if pressed {
                        CRYSTAL_PRESSED
                    } else if hovered {
                        CRYSTAL_HOVER
                    } else {
                        CRYSTAL
                    };
                    (Background::Color(c), rgba(255, 255, 255, 0.92), 1.0, ON_CRYSTAL)
                }
                ButtonKind::Secondary => {
                    let bg = if pressed {
                        Background::Color(GLASS_PILL_PRESSED)
                    } else {
                        glass_key_bg(hovered)
                    };
                    (
                        bg,
                        if active_ring {
                            rgba(255, 255, 255, 0.72)
                        } else if hovered {
                            rgba(255, 255, 255, 0.26)
                        } else {
                            RIM_KEY
                        },
                        if active_ring { 1.5 } else { 1.0 },
                        TEXT_PRIMARY,
                    )
                }
                ButtonKind::Segment => {
                    let (bg, border_c, bw) = if pressed {
                        (Background::Color(GLASS_PILL_PRESSED), Color::TRANSPARENT, 0.0)
                    } else if hovered {
                        (Background::Color(rgba(255, 255, 255, 0.08)), rgba(255, 255, 255, 0.14), 1.0)
                    } else {
                        (Background::Color(Color::TRANSPARENT), Color::TRANSPARENT, 0.0)
                    };
                    (
                        bg,
                        if active_ring { rgba(255, 255, 255, 0.65) } else { border_c },
                        if active_ring { 1.25 } else { bw },
                        if hovered { TEXT_PRIMARY } else { TEXT_SECONDARY },
                    )
                }
                ButtonKind::Selected => {
                    let bg = if pressed {
                        Background::Color(rgba(255, 255, 255, 0.15))
                    } else {
                        glass_lens_bg(hovered)
                    };
                    (
                        bg,
                        if active_ring { rgba(255, 255, 255, 0.72) } else { RIM_LENS },
                        if active_ring { 1.25 } else { 1.0 },
                        TEXT_PRIMARY,
                    )
                }
                ButtonKind::Danger => {
                    let c = if pressed {
                        rgba(255, 107, 122, 0.14)
                    } else if active_ring {
                        DANGER_SOFT_ACTIVE
                    } else if hovered {
                        DANGER_SOFT_HOVER
                    } else {
                        DANGER_SOFT
                    };
                    let bc = if active_ring {
                        DANGER_BORDER_ACTIVE
                    } else {
                        DANGER_BORDER
                    };
                    (
                        Background::Color(c),
                        bc,
                        if active_ring { 2.0 } else { 1.0 },
                        DANGER,
                    )
                }
                ButtonKind::Ghost => {
                    let bg = if pressed {
                        Background::Color(GLASS_PILL_PRESSED)
                    } else if hovered {
                        Background::Color(GLASS_PILL_HOVER)
                    } else {
                        Background::Color(GLASS_PILL)
                    };
                    (bg, RIM_CARD, 1.0, TEXT_PRIMARY)
                }
            }
        };
        let mut style = skin_button(button::Style {
            background: Some(bg),
            text_color,
            border: Border {
                color: border_color,
                width: border_width,
                radius: RADIUS_PILL.into(),
            },
            shadow: Shadow::default(),
            snap: true,
        });
        if enabled && kind == ButtonKind::Primary {
            style.text_color = on_crystal();
        }
        // Danger keeps its red wash and rim on top of the glass.
        if !glass || (enabled && kind == ButtonKind::Danger) {
            style
        } else {
            clear_button(style, status)
        }
    }
}

pub fn fan_chip_style(
    selected: bool,
    enabled: bool,
) -> impl Fn(&Theme, button::Status) -> button::Style {
    let glass = shader_glass();
    move |_theme, status| {
        let hovered = matches!(status, button::Status::Hovered);
        let (bg, border_color) = if !enabled {
            (Background::Color(GLASS_PILL_DISABLED), rgba(255, 255, 255, 0.06))
        } else if selected {
            (glass_lens_bg(hovered), RIM_LENS)
        } else {
            (
                Background::Color(if hovered { GLASS_PILL_HOVER } else { TRACK_BG }),
                if hovered { RIM_KEY } else { RIM_TRACK },
            )
        };
        let style = skin_button(button::Style {
            background: Some(bg),
            text_color: if enabled { TEXT_PRIMARY } else { TEXT_MUTED },
            border: Border {
                color: border_color,
                width: 1.0,
                radius: RADIUS_FAN_CHIP.into(),
            },
            shadow: Shadow::default(),
            snap: true,
        });
        if glass { clear_button(style, status) } else { style }
    }
}

pub fn rail_icon_btn_style(danger: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    let glass = shader_glass();
    move |_theme, status| {
        let hovered = matches!(status, button::Status::Hovered);
        let pressed = matches!(status, button::Status::Pressed);
        let (bg, border_color, text_color) = if danger && (hovered || pressed) {
            let c = if pressed {
                rgba(255, 107, 122, 0.18)
            } else {
                DANGER_SOFT_HOVER
            };
            (c, DANGER_BORDER, DANGER)
        } else {
            let c = if pressed {
                GLASS_PILL_PRESSED
            } else if hovered {
                GLASS_PILL_HOVER
            } else {
                rgba(255, 255, 255, 0.055)
            };
            (c, rgba(255, 255, 255, 0.095), if hovered { TEXT_PRIMARY } else { TEXT_SECONDARY })
        };
        let style = skin_button(button::Style {
            background: Some(bg.into()),
            text_color,
            border: Border {
                color: border_color,
                width: 1.0,
                radius: RADIUS_RAIL_ICON_BTN.into(),
            },
            shadow: Shadow::default(),
            snap: true,
        });
        if glass && !(danger && hovered) { clear_button(style, status) } else { style }
    }
}

// ---------------------------------------------------------------------------
// Slider & scrollable styles
// ---------------------------------------------------------------------------

/// Completely invisible native slider layered over the optical slider canvas so
/// drag, touch, click-to-jump, and stepping remain 100% native.
pub fn transparent_slider_style(_theme: &Theme, _status: slider::Status) -> slider::Style {
    slider::Style {
        rail: slider::Rail {
            backgrounds: (Color::TRANSPARENT.into(), Color::TRANSPARENT.into()),
            width: 0.0,
            border: Border::default(),
        },
        handle: slider::Handle {
            shape: slider::HandleShape::Circle { radius: 0.0 },
            background: Color::TRANSPARENT.into(),
            border_width: 0.0,
            border_color: Color::TRANSPARENT,
        },
    }
}

pub fn scrollable_style(_theme: &Theme, status: scrollable::Status) -> scrollable::Style {
    let thumb_color = match status {
        scrollable::Status::Hovered {
            is_vertical_scrollbar_hovered: true,
            ..
        }
        | scrollable::Status::Dragged {
            is_vertical_scrollbar_dragged: true,
            ..
        } => SCROLL_THUMB_HOVER,
        _ => SCROLL_THUMB,
    };
    let thumb_color = ink(thumb_color);
    let rail = scrollable::Rail {
        background: None,
        border: Border::default(),
        scroller: scrollable::Scroller {
            background: thumb_color.into(),
            border: border::rounded(RADIUS_FULL),
        },
    };
    scrollable::Style {
        container: container::Style::default(),
        vertical_rail: rail,
        horizontal_rail: scrollable::Rail {
            background: None,
            border: Border::default(),
            scroller: scrollable::Scroller {
                background: Color::TRANSPARENT.into(),
                border: Border::default(),
            },
        },
        gap: None,
        auto_scroll: scrollable::AutoScroll {
            background: Color::TRANSPARENT.into(),
            border: Border::default(),
            shadow: Shadow::default(),
            icon: Color::TRANSPARENT,
        },
    }
}

/// Returns the foreground text color corresponding to a button kind.
pub fn button_text_color(kind: ButtonKind, enabled: bool) -> Color {
    if !enabled {
        ink(TEXT_MUTED)
    } else if matches!(kind, ButtonKind::Primary) {
        on_crystal()
    } else if matches!(kind, ButtonKind::Danger) {
        ink(DANGER)
    } else if matches!(kind, ButtonKind::Segment) {
        ink(TEXT_SECONDARY)
    } else {
        ink(TEXT_PRIMARY)
    }
}
