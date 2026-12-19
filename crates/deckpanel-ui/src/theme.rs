//! Design tokens and widget styles for Direction A ("Floating Glass Blade").
//!
//! All colors, gradients, borders, radii, shadows, and spacing live here so
//! future theming (light glass, dynamic accent seeds, KWin blur) only changes
//! tokens in one module.

use iced::{
    Background, Border, Color, Degrees, Gradient, Padding, Radians, Shadow, Theme, Vector,
    border,
    gradient::Linear,
    widget::{button, container, scrollable, slider},
};

// ---------------------------------------------------------------------------
// Layout & spacing tokens (matching docs/design/drafts/a.html)
// ---------------------------------------------------------------------------

/// Visual gap between the floating blades and top/right/bottom screen edges.
pub const SCREEN_MARGIN: f32 = 24.0;
/// Shadow apron padding inside the layer surface when running on `wgpu`.
/// Top/right/bottom equal `SCREEN_MARGIN` so the compositor margin drops to 0
/// while the visible blade edges stay **exactly 24 px** from screen edges.
pub const SHADOW_PAD_TOP: f32 = SCREEN_MARGIN;
pub const SHADOW_PAD_RIGHT: f32 = SCREEN_MARGIN;
pub const SHADOW_PAD_BOTTOM: f32 = SCREEN_MARGIN;
pub const SHADOW_PAD_LEFT: f32 = 36.0;
/// Layer-shell compositor margin (top, right, bottom) on CPU `tiny-skia` fallback.
pub const LAYER_MARGIN: i32 = SCREEN_MARGIN as i32;

/// Width of the detached vertical navigation rail.
pub const RAIL_WIDTH: f32 = 82.0;
/// Horizontal gap between the vertical rail and the main blade sheet.
pub const BLADE_GAP: f32 = 12.0;
/// Target width of the main content blade on 1280×720.
pub const SHEET_WIDTH: f32 = 486.0;
/// Combined visual width of both detached capsules (excluding shadow apron).
pub const PANEL_WIDTH: f32 = RAIL_WIDTH + BLADE_GAP + SHEET_WIDTH;
/// Default floating window width (matches wgpu surface width).
pub const LAYER_SURFACE_WIDTH: u32 = (PANEL_WIDTH + SHADOW_PAD_LEFT + SHADOW_PAD_RIGHT) as u32;

pub const RAIL_PAD_V: f32 = 12.0;
pub const RAIL_PAD_H: f32 = 7.0;
pub const RAIL_GAP: f32 = 6.0;
pub const RAIL_TAB_HEIGHT: f32 = 56.0;
pub const RAIL_ICON_BTN_SIZE: f32 = 44.0;

pub const HEADER_PAD: Padding = Padding {
    top: 16.0,
    right: 18.0,
    bottom: 12.0,
    left: 18.0,
};
pub const SCROLL_PAD: Padding = Padding {
    top: 12.0,
    right: 16.0,
    bottom: 18.0,
    left: 16.0,
};
pub const FOOTER_PAD: Padding = Padding {
    top: 10.0,
    right: 18.0,
    bottom: 12.0,
    left: 18.0,
};
pub const CARD_PAD: Padding = Padding {
    top: 12.0,
    right: 14.0,
    bottom: 12.0,
    left: 14.0,
};
pub const SUB_CARD_PAD: Padding = Padding {
    top: 10.0,
    right: 12.0,
    bottom: 10.0,
    left: 12.0,
};

pub const CARD_GAP: f32 = 10.0;
pub const CONTROL_GAP: f32 = 8.0;
pub const TOUCH_HEIGHT: f32 = 44.0;
pub const SLIDER_HEIGHT: f32 = 44.0;
pub const STEP_BTN_WIDTH: f32 = 48.0;
pub const STEP_WIDE_WIDTH: f32 = 60.0;
pub const SWITCH_TRACK_W: f32 = 58.0;
pub const SWITCH_TRACK_H: f32 = 34.0;
pub const SWITCH_KNOB_SIZE: f32 = 24.0;
pub const CARD_ICON_BOX: f32 = 30.0;
pub const CARD_ICON_SIZE: f32 = 17.0;
pub const RAIL_ICON_SIZE: f32 = 20.0;

// ---------------------------------------------------------------------------
// Corner radii
// ---------------------------------------------------------------------------

pub const RADIUS_RAIL: f32 = 30.0;
pub const RADIUS_SHEET: f32 = 32.0;
pub const RADIUS_CARD: f32 = 22.0;
pub const RADIUS_SUB_CARD: f32 = 16.0;
pub const RADIUS_SLIDER: f32 = 16.0;
pub const RADIUS_PILL: f32 = 15.0;
pub const RADIUS_RAIL_TAB: f32 = 20.0;
pub const RADIUS_RAIL_ICON_BTN: f32 = 18.0;
pub const RADIUS_RAIL_BAT: f32 = 18.0;
pub const RADIUS_TELE_CHIP: f32 = 14.0;
pub const RADIUS_METRIC_TILE: f32 = 16.0;
pub const RADIUS_FAN_CHIP: f32 = 13.0;
pub const RADIUS_BANNER: f32 = 15.0;
pub const RADIUS_ICON_BOX: f32 = 10.0;
pub const RADIUS_FULL: f32 = 999.0;

// ---------------------------------------------------------------------------
// Color palette (Dark Glass + Cobalt Blue seed hsl(214, 92%, 64%))
//
// Alpha values for the main shell/rail stay opaque enough over bright
// backgrounds both with KWin blur (0.80–0.85) and without it (0.87–0.92).
// ---------------------------------------------------------------------------

pub const fn rgba(r: u8, g: u8, b: u8, a: f32) -> Color {
    Color::from_rgba8(r, g, b, a)
}

// Accent tokens
pub const ACCENT: Color = rgba(78, 152, 247, 1.0); // hsl(214, 92%, 64%)
pub const ACCENT_BRIGHT: Color = rgba(136, 190, 252, 1.0); // hsl(214, 96%, 76%)
pub const ACCENT_SOFT: Color = rgba(78, 152, 247, 0.22);
pub const ACCENT_CONTAINER: Color = rgba(51, 134, 235, 0.32); // hsl(214, 82%, 56%) @ 0.32
pub const ACCENT_CONTAINER_HOVER: Color = rgba(66, 146, 242, 0.42);
pub const ACCENT_BORDER: Color = rgba(145, 195, 253, 0.78);
pub const ON_ACCENT: Color = rgba(7, 19, 33, 1.0);

// Glass surfaces: semi-transparent (fallback when blur is unavailable).
pub const SHELL_TOP: Color = rgba(28, 34, 48, 0.87);
pub const SHELL_MID: Color = rgba(16, 20, 30, 0.91);
pub const SHELL_BOT: Color = rgba(22, 27, 40, 0.87);

pub const RAIL_TOP: Color = rgba(30, 36, 52, 0.88);
pub const RAIL_BOT: Color = rgba(15, 19, 29, 0.92);

// Glass alpha values used when KWin blur is active (0.80–0.85 for crisp contrast).
pub const SHELL_BLUR_TOP: Color = rgba(28, 34, 48, 0.80);
pub const SHELL_BLUR_MID: Color = rgba(16, 20, 30, 0.85);
pub const SHELL_BLUR_BOT: Color = rgba(22, 27, 40, 0.81);

pub const RAIL_BLUR_TOP: Color = rgba(30, 36, 52, 0.82);
pub const RAIL_BLUR_BOT: Color = rgba(15, 19, 29, 0.85);

pub const CARD_TOP: Color = rgba(255, 255, 255, 0.095);
pub const CARD_BOT: Color = rgba(255, 255, 255, 0.04);
pub const CARD_FOCUS_TOP: Color = rgba(126, 178, 246, 0.22);
pub const CARD_FOCUS_BOT: Color = rgba(255, 255, 255, 0.075);

pub const SUB_CARD_BG: Color = rgba(0, 0, 0, 0.22);
pub const GRAPH_BG: Color = rgba(0, 0, 0, 0.24);

pub const GLASS_PILL: Color = rgba(255, 255, 255, 0.09);
pub const GLASS_PILL_HOVER: Color = rgba(255, 255, 255, 0.155);
pub const GLASS_PILL_PRESSED: Color = rgba(255, 255, 255, 0.055);
pub const GLASS_PILL_DISABLED: Color = rgba(255, 255, 255, 0.04);
pub const GLASS_TRACK: Color = rgba(255, 255, 255, 0.12);

// Rim & divider highlights (glass specular border)
pub const RIM_SPECULAR_MID: Color = rgba(255, 255, 255, 0.22);
pub const RIM_CARD: Color = rgba(255, 255, 255, 0.13);
pub const DIVIDER: Color = rgba(255, 255, 255, 0.09);

// Text hierarchy
pub const TEXT_PRIMARY: Color = rgba(246, 249, 255, 0.96);
pub const TEXT_SECONDARY: Color = rgba(203, 214, 232, 0.88);
pub const TEXT_MUTED: Color = rgba(173, 186, 208, 0.80);

// Semantic colors
pub const OK: Color = rgba(91, 227, 151, 1.0); // #5be397
pub const OK_SOFT: Color = rgba(91, 227, 151, 0.18);
pub const OK_BORDER: Color = rgba(91, 227, 151, 0.36);

pub const WARN: Color = rgba(255, 190, 92, 1.0); // #ffbe5c
pub const WARN_SOFT: Color = rgba(255, 190, 92, 0.20);
pub const WARN_BORDER: Color = rgba(255, 190, 92, 0.48);

pub const DANGER: Color = rgba(255, 107, 122, 1.0); // #ff6b7a
pub const DANGER_SOFT: Color = rgba(255, 107, 122, 0.22);
pub const DANGER_SOFT_HOVER: Color = rgba(255, 107, 122, 0.32);
pub const DANGER_SOFT_ACTIVE: Color = rgba(255, 107, 122, 0.36);
pub const DANGER_BORDER: Color = rgba(255, 107, 122, 0.46);
pub const DANGER_BORDER_ACTIVE: Color = rgba(255, 152, 162, 0.96);

pub const SCROLL_THUMB: Color = rgba(255, 255, 255, 0.22);
pub const SCROLL_THUMB_HOVER: Color = rgba(255, 255, 255, 0.34);

// Shadows are enabled on `wgpu` where alpha blending and clipping work properly;
// `iced_tiny_skia` 0.14.1 ignores clip_mask on quad shadows and burns CPU.
pub const PANEL_SHADOW_GPU: Shadow = Shadow {
    color: rgba(0, 0, 0, 0.44),
    offset: Vector::new(0.0, 10.0),
    blur_radius: 26.0,
};

pub const FOCUS_SHADOW_GPU: Shadow = Shadow {
    color: rgba(78, 152, 247, 0.28),
    offset: Vector::new(0.0, 6.0),
    blur_radius: 16.0,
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

pub const FOCUS_SHADOW: Shadow = Shadow {
    color: Color::TRANSPARENT,
    offset: Vector::ZERO,
    blur_radius: 0.0,
};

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
                (0.52, SHELL_BLUR_MID),
                (1.0, SHELL_BLUR_BOT),
            ],
        )
    } else {
        linear(
            155.0,
            &[(0.0, SHELL_TOP), (0.52, SHELL_MID), (1.0, SHELL_BOT)],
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

pub fn card_bg_t(focus_t: f32) -> Background {
    let t = focus_t.clamp(0.0, 1.0);
    let top = crate::anim::lerp_color(CARD_TOP, CARD_FOCUS_TOP, t);
    let bot = crate::anim::lerp_color(CARD_BOT, CARD_FOCUS_BOT, t);
    linear(160.0, &[(0.0, top), (1.0, bot)])
}

pub fn edge_fade_style(top: bool, opacity: f32, blur_active: bool) -> impl Fn(&Theme) -> container::Style {
    // Keep the overlay subtle so it does not double-darken the translucent glass sheet.
    let a = opacity.clamp(0.0, 1.0) * if blur_active { 0.36 } else { 0.44 };
    let base = if top { SHELL_TOP } else { SHELL_BOT };
    let solid = Color::from_rgba(base.r, base.g, base.b, a);
    let clear = Color::from_rgba(base.r, base.g, base.b, 0.0);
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
    let _ = radius;
    move |_theme| container::Style {
        background: None,
        border: border::rounded(radius),
        shadow: panel_shadow(is_gpu),
        ..container::Style::default()
    }
}

pub fn rail_inner_style(blur_active: bool) -> impl Fn(&Theme) -> container::Style {
    move |_theme| container::Style {
        background: Some(rail_bg(blur_active)),
        border: Border {
            color: RIM_SPECULAR_MID,
            width: 1.0,
            radius: RADIUS_RAIL.into(),
        },
        text_color: Some(TEXT_PRIMARY),
        ..container::Style::default()
    }
}

pub fn sheet_inner_style(blur_active: bool) -> impl Fn(&Theme) -> container::Style {
    move |_theme| container::Style {
        background: Some(shell_bg(blur_active)),
        border: Border {
            color: RIM_SPECULAR_MID,
            width: 1.0,
            radius: RADIUS_SHEET.into(),
        },
        text_color: Some(TEXT_PRIMARY),
        ..container::Style::default()
    }
}

pub fn card_style_animated(focus_t: f32, is_gpu: bool) -> impl Fn(&Theme) -> container::Style {
    let t = focus_t.clamp(0.0, 1.0);
    let border_color = crate::anim::lerp_color(RIM_CARD, ACCENT_BORDER, t);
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
    move |_theme| container::Style {
        background: Some(card_bg_t(t)),
        border: Border {
            color: border_color,
            width: 1.5,
            radius: RADIUS_CARD.into(),
        },
        shadow,
        text_color: Some(TEXT_PRIMARY),
        ..container::Style::default()
    }
}

pub fn card_button_style(
    focus_t: f32,
    is_gpu: bool,
) -> impl Fn(&Theme, button::Status) -> button::Style {
    let base_t = focus_t.clamp(0.0, 1.0);
    move |_theme, status| {
        let (t, border_color, shadow_t) = match status {
            button::Status::Pressed => (
                (base_t * 0.4).clamp(0.0, 1.0),
                crate::anim::lerp_color(RIM_CARD, ACCENT_BORDER, base_t.max(0.55)),
                base_t * 0.3,
            ),
            button::Status::Hovered => (
                base_t.max(0.32),
                crate::anim::lerp_color(RIM_CARD, ACCENT_BORDER, base_t.max(0.45)),
                base_t.max(0.25),
            ),
            button::Status::Active | button::Status::Disabled => (
                base_t,
                crate::anim::lerp_color(RIM_CARD, ACCENT_BORDER, base_t),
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
        button::Style {
            background: Some(card_bg_t(t)),
            text_color: TEXT_PRIMARY,
            border: Border {
                color: border_color,
                width: 1.5,
                radius: RADIUS_CARD.into(),
            },
            shadow,
            snap: true,
        }
    }
}

pub fn focus_bar_style_t(focus_t: f32) -> impl Fn(&Theme) -> container::Style {
    let t = focus_t.clamp(0.0, 1.0);
    let color = Color::from_rgba(ACCENT_BRIGHT.r, ACCENT_BRIGHT.g, ACCENT_BRIGHT.b, t);
    move |_theme| container::Style {
        background: Some(color.into()),
        border: border::rounded(RADIUS_FULL),
        shadow: Shadow::default(),
        ..container::Style::default()
    }
}

pub fn sub_card_style(focused: bool) -> impl Fn(&Theme) -> container::Style {
    move |_theme| container::Style {
        background: Some(if focused { ACCENT_SOFT } else { SUB_CARD_BG }.into()),
        border: Border {
            color: if focused {
                ACCENT_BORDER
            } else {
                Color::TRANSPARENT
            },
            width: 1.5,
            radius: RADIUS_SUB_CARD.into(),
        },
        text_color: Some(TEXT_PRIMARY),
        ..container::Style::default()
    }
}

pub fn icon_box_style(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(GLASS_PILL.into()),
        border: border::rounded(RADIUS_ICON_BOX),
        ..container::Style::default()
    }
}

pub fn bumper_hint_style(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(GLASS_PILL.into()),
        border: Border {
            color: RIM_CARD,
            width: 1.0,
            radius: RADIUS_FULL.into(),
        },
        text_color: Some(TEXT_MUTED),
        ..container::Style::default()
    }
}

pub fn rail_battery_style(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(card_bg_t(0.0)),
        border: Border {
            color: RIM_CARD,
            width: 1.0,
            radius: RADIUS_RAIL_BAT.into(),
        },
        ..container::Style::default()
    }
}

pub fn daemon_pill_style(online: bool) -> impl Fn(&Theme) -> container::Style {
    move |_theme| container::Style {
        background: Some(if online { OK_SOFT } else { DANGER_SOFT }.into()),
        border: Border {
            color: if online { OK_BORDER } else { DANGER_BORDER },
            width: 1.0,
            radius: RADIUS_FULL.into(),
        },
        ..container::Style::default()
    }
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
            color: rgba(255, 255, 255, 0.72),
            width: 1.5,
            radius: RADIUS_FULL.into(),
        },
        ..container::Style::default()
    }
}

pub fn tele_chip_style(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(card_bg_t(0.0)),
        border: Border {
            color: RIM_CARD,
            width: 1.0,
            radius: RADIUS_TELE_CHIP.into(),
        },
        ..container::Style::default()
    }
}

pub fn metric_tile_style(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(GLASS_PILL.into()),
        border: Border {
            color: RIM_CARD,
            width: 1.0,
            radius: RADIUS_METRIC_TILE.into(),
        },
        ..container::Style::default()
    }
}

pub fn divider_style(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(DIVIDER.into()),
        ..container::Style::default()
    }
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
        container::Style {
            background: Some(bg.into()),
            border: Border {
                color: border_color,
                width: 1.0,
                radius: RADIUS_BANNER.into(),
            },
            text_color: Some(TEXT_PRIMARY),
            ..container::Style::default()
        }
    }
}

// ---------------------------------------------------------------------------
// Button styles
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ButtonKind {
    Primary,
    Secondary,
    Selected,
    Danger,
    Ghost,
}

pub fn pill_button_style(
    kind: ButtonKind,
    enabled: bool,
    active_ring: bool,
) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_theme, status| {
        let (bg, border_color, text_color) = if !enabled {
            (GLASS_PILL_DISABLED, rgba(255, 255, 255, 0.08), TEXT_MUTED)
        } else {
            let hovered = matches!(status, button::Status::Hovered);
            let pressed = matches!(status, button::Status::Pressed);
            match kind {
                ButtonKind::Primary => {
                    let bg = if pressed {
                        rgba(56, 126, 224, 1.0)
                    } else if hovered {
                        rgba(98, 168, 255, 1.0)
                    } else {
                        ACCENT
                    };
                    (bg, ACCENT_BRIGHT, ON_ACCENT)
                }
                ButtonKind::Secondary => {
                    let bg = if pressed {
                        GLASS_PILL_PRESSED
                    } else if hovered {
                        GLASS_PILL_HOVER
                    } else {
                        GLASS_PILL
                    };
                    (
                        bg,
                        if active_ring { OK } else { RIM_CARD },
                        TEXT_PRIMARY,
                    )
                }
                ButtonKind::Selected => {
                    let bg = if pressed {
                        ACCENT_SOFT
                    } else if hovered {
                        ACCENT_CONTAINER_HOVER
                    } else {
                        ACCENT_CONTAINER
                    };
                    (
                        bg,
                        if active_ring { OK } else { ACCENT_BORDER },
                        TEXT_PRIMARY,
                    )
                }
                ButtonKind::Danger => {
                    let bg = if pressed {
                        rgba(255, 107, 122, 0.16)
                    } else if active_ring {
                        DANGER_SOFT_ACTIVE
                    } else if hovered {
                        DANGER_SOFT_HOVER
                    } else {
                        DANGER_SOFT
                    };
                    let border_color = if active_ring {
                        DANGER_BORDER_ACTIVE
                    } else {
                        DANGER_BORDER
                    };
                    (bg, border_color, DANGER)
                }
                ButtonKind::Ghost => {
                    let bg = if pressed {
                        GLASS_PILL_PRESSED
                    } else if hovered {
                        GLASS_PILL_HOVER
                    } else {
                        GLASS_PILL
                    };
                    (bg, RIM_CARD, TEXT_PRIMARY)
                }
            }
        };
        let shadow = if enabled && matches!(kind, ButtonKind::Selected | ButtonKind::Primary) {
            FOCUS_SHADOW
        } else {
            Shadow::default()
        };
        button::Style {
            background: Some(bg.into()),
            text_color,
            border: Border {
                color: border_color,
                width: if active_ring { 2.0 } else { 1.5 },
                radius: RADIUS_PILL.into(),
            },
            shadow,
            snap: true,
        }
    }
}

pub fn fan_chip_style(
    selected: bool,
    enabled: bool,
) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_theme, status| {
        let hovered = matches!(status, button::Status::Hovered);
        let (bg, border_color) = if !enabled {
            (GLASS_PILL_DISABLED, rgba(255, 255, 255, 0.08))
        } else if selected {
            (
                if hovered {
                    ACCENT_CONTAINER_HOVER
                } else {
                    ACCENT_CONTAINER
                },
                ACCENT_BORDER,
            )
        } else {
            (
                if hovered {
                    GLASS_PILL_HOVER
                } else {
                    GLASS_PILL
                },
                RIM_CARD,
            )
        };
        button::Style {
            background: Some(bg.into()),
            text_color: if enabled { TEXT_PRIMARY } else { TEXT_MUTED },
            border: Border {
                color: border_color,
                width: 1.5,
                radius: RADIUS_FAN_CHIP.into(),
            },
            shadow: if selected && enabled {
                FOCUS_SHADOW
            } else {
                Shadow::default()
            },
            snap: true,
        }
    }
}

pub fn rail_icon_btn_style(danger: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_theme, status| {
        let hovered = matches!(status, button::Status::Hovered);
        let pressed = matches!(status, button::Status::Pressed);
        let (bg, border_color, text_color) = if danger {
            let bg = if pressed {
                rgba(255, 107, 122, 0.16)
            } else if hovered {
                DANGER_SOFT_HOVER
            } else {
                DANGER_SOFT
            };
            (bg, DANGER_BORDER, DANGER)
        } else {
            let bg = if pressed {
                GLASS_PILL_PRESSED
            } else if hovered {
                GLASS_PILL_HOVER
            } else {
                GLASS_PILL
            };
            (bg, RIM_CARD, TEXT_PRIMARY)
        };
        button::Style {
            background: Some(bg.into()),
            text_color,
            border: Border {
                color: border_color,
                width: 1.0,
                radius: RADIUS_RAIL_ICON_BTN.into(),
            },
            shadow: Shadow::default(),
            snap: true,
        }
    }
}

// ---------------------------------------------------------------------------
// Slider & scrollable styles
// ---------------------------------------------------------------------------

/// Completely invisible native slider layered over the liquid-fill canvas so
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
        TEXT_MUTED
    } else if matches!(kind, ButtonKind::Primary) {
        ON_ACCENT
    } else if matches!(kind, ButtonKind::Danger) {
        DANGER
    } else {
        TEXT_PRIMARY
    }
}
