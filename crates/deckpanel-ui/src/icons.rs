//! Crisp vector icons, liquid-fill slider visual, and fan-curve graph drawn
//! with `iced::widget::canvas` (software `tiny-skia`, zero external assets).

use std::f32::consts::PI;

use std::time::Instant;

use iced::{
    Color, Element, Length, Point, Radians, Rectangle, Renderer, Size, Theme, border, mouse,
    widget::canvas::{
        self, Frame, Geometry, LineCap, LineJoin, Path, Stroke,
        gradient::Linear,
        path::{Arc, Builder},
    },
};

use crate::{
    glass::{self, Spring},
    message::Message,
    theme,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Icon {
    Bolt,
    Gauge,
    Settings,
    Refresh,
    Close,
    Sun,
    Volume,
    Speaker,
    Mic,
    Display,
    Rotate,
    Wifi,
    Bluetooth,
    Gamepad,
    Hud,
    Cpu,
    Fan,
    Battery,
    Rgb,
    Power,
    Lock,
}

pub fn icon<'a>(kind: Icon, size: f32, color: Color) -> Element<'a, Message> {
    canvas::Canvas::new(IconProgram { kind, color })
        .width(Length::Fixed(size))
        .height(Length::Fixed(size))
        .into()
}

struct IconProgram {
    kind: Icon,
    color: Color,
}

impl canvas::Program<Message> for IconProgram {
    type State = ();

    fn draw(
        &self,
        _state: &Self::State,
        renderer: &Renderer,
        _theme: &Theme,
        bounds: Rectangle,
        _cursor: mouse::Cursor,
    ) -> Vec<Geometry<Renderer>> {
        let mut frame = Frame::new(renderer, bounds.size());
        let s = bounds.width.min(bounds.height) / 24.0;
        let stroke = Stroke::default()
            .with_color(self.color)
            .with_width((2.05 * s).max(1.2))
            .with_line_cap(LineCap::Round)
            .with_line_join(LineJoin::Round);

        let p = |x: f32, y: f32| Point::new(x * s, y * s);
        let line = |frame: &mut Frame<Renderer>, x1: f32, y1: f32, x2: f32, y2: f32| {
            frame.stroke(&Path::line(p(x1, y1), p(x2, y2)), stroke);
        };
        let circle = |frame: &mut Frame<Renderer>, cx: f32, cy: f32, r: f32| {
            frame.stroke(&Path::circle(p(cx, cy), r * s), stroke);
        };
        let fill_dot = |frame: &mut Frame<Renderer>, cx: f32, cy: f32, r: f32| {
            frame.fill(&Path::circle(p(cx, cy), r * s), self.color);
        };
        let rrect = |frame: &mut Frame<Renderer>, x: f32, y: f32, w: f32, h: f32, r: f32| {
            frame.stroke(
                &Path::rounded_rectangle(p(x, y), Size::new(w * s, h * s), border::Radius::new(r * s)),
                stroke,
            );
        };
        let polyline = |frame: &mut Frame<Renderer>, pts: &[(f32, f32)], close: bool| {
            let mut b = Builder::new();
            if let Some(&(x0, y0)) = pts.first() {
                b.move_to(p(x0, y0));
                for &(x, y) in &pts[1..] {
                    b.line_to(p(x, y));
                }
                if close {
                    b.close();
                }
            }
            frame.stroke(&b.build(), stroke);
        };
        let arc_deg = |frame: &mut Frame<Renderer>,
                       cx: f32,
                       cy: f32,
                       r: f32,
                       start_deg: f32,
                       end_deg: f32| {
            let mut b = Builder::new();
            b.arc(Arc {
                center: p(cx, cy),
                radius: r * s,
                start_angle: Radians(start_deg * PI / 180.0),
                end_angle: Radians(end_deg * PI / 180.0),
            });
            frame.stroke(&b.build(), stroke);
        };

        match self.kind {
            Icon::Bolt => {
                polyline(
                    &mut frame,
                    &[(13.0, 2.0), (3.5, 13.5), (11.5, 13.5), (10.5, 22.0), (20.5, 10.0), (12.5, 10.0)],
                    true,
                );
            }
            Icon::Gauge => {
                arc_deg(&mut frame, 12.0, 13.0, 8.5, 145.0, 395.0);
                line(&mut frame, 12.0, 13.0, 17.5, 7.5);
                fill_dot(&mut frame, 12.0, 13.0, 1.8);
            }
            Icon::Settings => {
                circle(&mut frame, 12.0, 12.0, 3.2);
                circle(&mut frame, 12.0, 12.0, 7.2);
                for i in 0..8 {
                    let a = (i as f32) * (PI / 4.0);
                    let (sa, ca) = a.sin_cos();
                    line(
                        &mut frame,
                        12.0 + ca * 7.2,
                        12.0 + sa * 7.2,
                        12.0 + ca * 10.2,
                        12.0 + sa * 10.2,
                    );
                }
            }
            Icon::Refresh => {
                arc_deg(&mut frame, 12.0, 12.0, 8.0, -35.0, 260.0);
                polyline(&mut frame, &[(16.0, 3.2), (20.0, 7.4), (15.0, 8.4)], false);
            }
            Icon::Close => {
                let thick = Stroke::default()
                    .with_color(self.color)
                    .with_width((2.35 * s).max(1.5))
                    .with_line_cap(LineCap::Round);
                frame.stroke(&Path::line(p(6.5, 6.5), p(17.5, 17.5)), thick);
                frame.stroke(&Path::line(p(17.5, 6.5), p(6.5, 17.5)), thick);
            }
            Icon::Sun => {
                circle(&mut frame, 12.0, 12.0, 4.0);
                for i in 0..8 {
                    let a = (i as f32) * (PI / 4.0);
                    let (sa, ca) = a.sin_cos();
                    line(
                        &mut frame,
                        12.0 + ca * 7.2,
                        12.0 + sa * 7.2,
                        12.0 + ca * 9.8,
                        12.0 + sa * 9.8,
                    );
                }
            }
            Icon::Volume => {
                polyline(
                    &mut frame,
                    &[(11.0, 5.0), (6.0, 9.0), (2.5, 9.0), (2.5, 15.0), (6.0, 15.0), (11.0, 19.0)],
                    true,
                );
                arc_deg(&mut frame, 11.5, 12.0, 4.6, -42.0, 42.0);
                arc_deg(&mut frame, 11.5, 12.0, 8.5, -44.0, 44.0);
            }
            Icon::Speaker => {
                rrect(&mut frame, 5.0, 2.5, 14.0, 19.0, 3.0);
                circle(&mut frame, 12.0, 14.2, 3.8);
                fill_dot(&mut frame, 12.0, 6.8, 1.2);
            }
            Icon::Mic => {
                rrect(&mut frame, 9.0, 2.5, 6.0, 11.0, 3.0);
                arc_deg(&mut frame, 12.0, 10.5, 6.5, 0.0, 180.0);
                line(&mut frame, 12.0, 17.0, 12.0, 21.0);
                line(&mut frame, 8.5, 21.0, 15.5, 21.0);
            }
            Icon::Display => {
                rrect(&mut frame, 2.5, 4.0, 19.0, 13.0, 2.2);
                line(&mut frame, 8.0, 20.5, 16.0, 20.5);
                line(&mut frame, 12.0, 17.0, 12.0, 20.5);
            }
            Icon::Rotate => {
                arc_deg(&mut frame, 12.0, 12.0, 8.0, -35.0, 250.0);
                polyline(&mut frame, &[(16.2, 3.2), (20.2, 7.2), (15.2, 8.2)], false);
            }
            Icon::Wifi => {
                arc_deg(&mut frame, 12.0, 18.0, 12.5, -135.0, -45.0);
                arc_deg(&mut frame, 12.0, 18.0, 8.2, -135.0, -45.0);
                arc_deg(&mut frame, 12.0, 18.0, 4.0, -135.0, -45.0);
                fill_dot(&mut frame, 12.0, 18.5, 1.3);
            }
            Icon::Bluetooth => {
                polyline(
                    &mut frame,
                    &[(7.0, 7.0), (17.0, 16.5), (12.0, 21.5), (12.0, 2.5), (17.0, 7.5), (7.0, 17.0)],
                    false,
                );
            }
            Icon::Gamepad => {
                rrect(&mut frame, 2.5, 6.0, 19.0, 12.0, 6.0);
                line(&mut frame, 6.5, 12.0, 10.5, 12.0);
                line(&mut frame, 8.5, 10.0, 8.5, 14.0);
                fill_dot(&mut frame, 15.2, 10.6, 1.25);
                fill_dot(&mut frame, 17.8, 13.4, 1.25);
            }
            Icon::Hud => {
                polyline(&mut frame, &[(3.5, 4.0), (3.5, 20.0), (20.5, 20.0)], false);
                polyline(&mut frame, &[(6.5, 15.0), (10.5, 10.5), (14.0, 13.5), (19.5, 7.5)], false);
            }
            Icon::Cpu => {
                rrect(&mut frame, 6.5, 6.5, 11.0, 11.0, 2.0);
                rrect(&mut frame, 9.8, 9.8, 4.4, 4.4, 0.8);
                for pos in [9.5, 14.5] {
                    line(&mut frame, pos, 2.5, pos, 6.5);
                    line(&mut frame, pos, 17.5, pos, 21.5);
                    line(&mut frame, 2.5, pos, 6.5, pos);
                    line(&mut frame, 17.5, pos, 21.5, pos);
                }
            }
            Icon::Fan => {
                circle(&mut frame, 12.0, 12.0, 2.2);
                for i in 0..4 {
                    let a = (i as f32) * (PI / 2.0);
                    let (sa, ca) = a.sin_cos();
                    let (pa, qa) = (a + 0.55).sin_cos();
                    let (pb, qb) = (a + 1.15).sin_cos();
                    let mut b = Builder::new();
                    b.move_to(p(12.0 + ca * 2.2, 12.0 + sa * 2.2));
                    b.bezier_curve_to(
                        p(12.0 + qa * 6.5, 12.0 + pa * 6.5),
                        p(12.0 + qb * 10.2, 12.0 + pb * 10.2),
                        p(12.0 + ca * 9.2, 12.0 + sa * 9.2),
                    );
                    b.quadratic_curve_to(
                        p(12.0 + ca * 5.2, 12.0 + sa * 5.2),
                        p(12.0 + ca * 2.2, 12.0 + sa * 2.2),
                    );
                    frame.stroke(&b.build(), stroke);
                }
            }
            Icon::Battery => {
                rrect(&mut frame, 2.5, 7.0, 17.0, 10.0, 2.2);
                line(&mut frame, 21.5, 10.2, 21.5, 13.8);
                line(&mut frame, 6.5, 10.0, 6.5, 14.0);
                line(&mut frame, 10.2, 10.0, 10.2, 14.0);
            }
            Icon::Rgb => {
                circle(&mut frame, 12.0, 12.0, 8.8);
                circle(&mut frame, 12.0, 12.0, 4.0);
            }
            Icon::Power => {
                line(&mut frame, 12.0, 3.0, 12.0, 11.5);
                arc_deg(&mut frame, 12.0, 12.8, 7.6, -55.0, 235.0);
            }
            Icon::Lock => {
                rrect(&mut frame, 5.0, 11.0, 14.0, 10.0, 2.4);
                arc_deg(&mut frame, 12.0, 9.0, 4.0, 180.0, 360.0);
                line(&mut frame, 8.0, 9.0, 8.0, 11.0);
                line(&mut frame, 16.0, 9.0, 16.0, 11.0);
                fill_dot(&mut frame, 12.0, 16.0, 1.4);
            }
        }

        vec![frame.into_geometry()]
    }
}

// ---------------------------------------------------------------------------
// D-pad hints
// ---------------------------------------------------------------------------

/// A pair of arrows for a hint badge (`←→` or `↑↓`): font glyphs for these are
/// hairline thin or missing in many fonts.
pub fn arrow_pair<'a>(vertical: bool, color: Color) -> Element<'a, Message> {
    canvas::Canvas::new(ArrowPairProgram { vertical, color })
        .width(Length::Fixed(19.0))
        .height(Length::Fixed(13.0))
        .into()
}

struct ArrowPairProgram {
    vertical: bool,
    color: Color,
}

impl canvas::Program<Message> for ArrowPairProgram {
    type State = ();

    fn draw(
        &self,
        _state: &Self::State,
        renderer: &Renderer,
        _theme: &Theme,
        bounds: Rectangle,
        _cursor: mouse::Cursor,
    ) -> Vec<Geometry<Renderer>> {
        let mut frame = Frame::new(renderer, bounds.size());
        let mid = bounds.height * 0.5;
        // Solid triangles, pointing outwards.
        let corners = if self.vertical {
            [
                [(5.0, mid - 3.0), (1.6, mid + 2.4), (8.4, mid + 2.4)],
                [(14.0, mid + 3.0), (10.6, mid - 2.4), (17.4, mid - 2.4)],
            ]
        } else {
            [
                [(2.4, mid), (7.8, mid - 3.4), (7.8, mid + 3.4)],
                [(16.6, mid), (11.2, mid - 3.4), (11.2, mid + 3.4)],
            ]
        };
        for corner in corners {
            let path = Path::new(|b| {
                b.move_to(Point::new(corner[0].0, corner[0].1));
                b.line_to(Point::new(corner[1].0, corner[1].1));
                b.line_to(Point::new(corner[2].0, corner[2].1));
                b.close();
            });
            frame.fill(&path, self.color);
        }
        vec![frame.into_geometry()]
    }
}

// ---------------------------------------------------------------------------
// Optical glass slider visual (32px touch hit target, sleek 6px optical rail
// + luminous white glass fill + 16px circular frosted thumb).
// ---------------------------------------------------------------------------

/// `scope` tells sliders of different pages apart: only within one does the
/// thumb glide from where it was.
pub fn liquid_fill_bar<'a>(fraction: f32, enabled: bool, scope: u64) -> Element<'a, Message> {
    canvas::Canvas::new(LiquidFillProgram {
        fraction: fraction.clamp(0.0, 1.0),
        enabled,
        scope,
    })
    .width(Length::Fill)
    .height(Length::Fixed(theme::SLIDER_HEIGHT))
    .into()
}

struct LiquidFillProgram {
    fraction: f32,
    enabled: bool,
    scope: u64,
}

/// Where the thumb is on its way to the value.
#[derive(Default)]
struct FillState {
    shown: Option<Spring>,
    scope: u64,
    last: Option<Instant>,
}

impl FillState {
    /// Follows `fraction`; returns true while the thumb still moves.
    fn follow(&mut self, fraction: f32, scope: u64, now: Instant) -> bool {
        // Quick enough to stay under a dragging finger, slow enough to turn
        // the steps of a d-pad into motion.
        let shown = match &mut self.shown {
            Some(shown) if self.scope == scope && glass::motion_enabled() => shown,
            shown => {
                self.scope = scope;
                shown.insert(Spring::new(fraction, 55.0, 1.0))
            }
        };
        shown.set_target(fraction);
        if shown.is_settled() {
            self.last = None;
            return false;
        }
        let dt = self
            .last
            .map_or(1.0 / 120.0, |last| now.saturating_duration_since(last).as_secs_f32());
        self.last = Some(now);
        let moving = shown.step(glass::motion_dt(dt));
        if !moving {
            self.last = None;
        }
        moving
    }
}

impl canvas::Program<Message> for LiquidFillProgram {
    type State = FillState;

    fn update(
        &self,
        state: &mut Self::State,
        event: &iced::Event,
        _bounds: Rectangle,
        _cursor: mouse::Cursor,
    ) -> Option<canvas::Action<Message>> {
        let iced::Event::Window(iced::window::Event::RedrawRequested(now)) = event else {
            return None;
        };
        state
            .follow(self.fraction, self.scope, *now)
            .then(canvas::Action::request_redraw)
    }

    fn draw(
        &self,
        state: &Self::State,
        renderer: &Renderer,
        _theme: &Theme,
        bounds: Rectangle,
        _cursor: mouse::Cursor,
    ) -> Vec<Geometry<Renderer>> {
        let mut frame = Frame::new(renderer, bounds.size());
        let w = bounds.width.max(1.0);
        let h = bounds.height.max(1.0);

        let thumb_hw = 11.0_f32;
        let thumb_hh = 7.0_f32;
        let rail_h = 6.0_f32;
        let rail_r = rail_h * 0.5;
        let rail_x = thumb_hw;
        let rail_w = (w - thumb_hw * 2.0).max(1.0);
        let rail_y = (h - rail_h) * 0.5;

        // Recessed smoked optical track
        let track = Path::rounded_rectangle(
            Point::new(rail_x, rail_y),
            Size::new(rail_w, rail_h),
            border::Radius::new(rail_r),
        );
        frame.fill(&track, theme::ink(theme::TRACK_BG));
        frame.stroke(
            &track,
            Stroke::default()
                .with_color(theme::ink(theme::RIM_TRACK))
                .with_width(1.0),
        );

        // Luminous optical fill
        let fraction = state.shown.as_ref().map_or(self.fraction, |shown| shown.value);
        let fill_w = (rail_w * fraction).clamp(0.0, rail_w);
        if fill_w > 1.5 {
            let fr = rail_r.min(fill_w * 0.5);
            let fill_path = Path::rounded_rectangle(
                Point::new(rail_x, rail_y),
                Size::new(fill_w, rail_h),
                border::Radius::new(fr),
            );
            let (left_color, right_color) = if self.enabled {
                (
                    theme::ink(theme::rgba(255, 255, 255, 0.52)),
                    theme::ink(theme::rgba(255, 255, 255, 0.82)),
                )
            } else {
                (theme::rgba(165, 178, 200, 0.22), theme::rgba(165, 178, 200, 0.36))
            };
            let grad = Linear::new(Point::new(rail_x, 0.0), Point::new(rail_x + fill_w, 0.0))
                .add_stop(0.0, left_color)
                .add_stop(1.0, right_color);
            frame.fill(&fill_path, grad);
        }

        // Translucent liquid-glass droplet pill thumb
        let cx = rail_x + fill_w;
        let cy = h * 0.5;
        let halo = Path::rounded_rectangle(
            Point::new(cx - thumb_hw - 1.2, cy - thumb_hh - 0.5),
            Size::new((thumb_hw + 1.2) * 2.0, (thumb_hh + 1.2) * 2.0),
            border::Radius::new(thumb_hh + 1.2),
        );
        frame.fill(&halo, theme::rgba(0, 0, 0, if self.enabled { 0.30 } else { 0.18 }));

        let thumb = Path::rounded_rectangle(
            Point::new(cx - thumb_hw, cy - thumb_hh),
            Size::new(thumb_hw * 2.0, thumb_hh * 2.0),
            border::Radius::new(thumb_hh),
        );
        let thumb_grad = Linear::new(Point::new(cx, cy - thumb_hh), Point::new(cx, cy + thumb_hh))
            .add_stop(
                0.0,
                theme::rgba(255, 255, 255, if self.enabled { 0.98 } else { 0.58 }),
            )
            .add_stop(
                0.55,
                theme::rgba(236, 240, 246, if self.enabled { 0.86 } else { 0.48 }),
            )
            .add_stop(
                1.0,
                theme::rgba(255, 255, 255, if self.enabled { 0.92 } else { 0.52 }),
            );
        frame.fill(&thumb, thumb_grad);
        frame.stroke(
            &thumb,
            Stroke::default()
                .with_color(theme::rgba(255, 255, 255, if self.enabled { 0.95 } else { 0.40 }))
                .with_width(1.0),
        );
        if self.enabled {
            let spec_line = Path::line(
                Point::new(cx - thumb_hw * 0.48, cy - thumb_hh + 2.0),
                Point::new(cx + thumb_hw * 0.48, cy - thumb_hh + 2.0),
            );
            frame.stroke(
                &spec_line,
                Stroke::default()
                    .with_color(theme::rgba(255, 255, 255, 0.95))
                    .with_width(1.2)
                    .with_line_cap(LineCap::Round),
            );
        }

        vec![frame.into_geometry()]
    }
}

// ---------------------------------------------------------------------------
// Universal directional specular glass bevel + top optical sheen
// (standard 2D canvas — identical on wgpu and tiny-skia across all DEs/VMs)
// ---------------------------------------------------------------------------

pub fn glass_specular_rim<'a>(radius: f32) -> Element<'a, Message> {
    canvas::Canvas::new(GlassSpecularRimProgram { radius })
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
}

struct GlassSpecularRimProgram {
    radius: f32,
}

impl canvas::Program<Message> for GlassSpecularRimProgram {
    type State = ();

    fn draw(
        &self,
        _state: &Self::State,
        renderer: &Renderer,
        _theme: &Theme,
        bounds: Rectangle,
        _cursor: mouse::Cursor,
    ) -> Vec<Geometry<Renderer>> {
        let mut frame = Frame::new(renderer, bounds.size());
        let w = bounds.width.max(2.0);
        let h = bounds.height.max(2.0);
        let r = self.radius.min(w * 0.5).min(h * 0.5);

        // Subtle top-edge optical glass sheen (fades to transparent over top 64px)
        let sheen_h = 64.0_f32.min(h * 0.22);
        let sheen_rect = Path::rounded_rectangle(
            Point::new(1.0, 1.0),
            Size::new((w - 2.0).max(0.0), sheen_h),
            border::Radius {
                top_left: (r - 1.0).max(0.0),
                top_right: (r - 1.0).max(0.0),
                bottom_right: 0.0,
                bottom_left: 0.0,
            },
        );
        let sheen_grad = Linear::new(Point::new(0.0, 1.0), Point::new(0.0, 1.0 + sheen_h))
            .add_stop(0.0, theme::rgba(255, 255, 255, 0.06))
            .add_stop(0.35, theme::rgba(255, 255, 255, 0.02))
            .add_stop(1.0, theme::rgba(255, 255, 255, 0.0));
        frame.fill(&sheen_rect, sheen_grad);

        // Crisp 1px top inner catch-light line
        if w > r * 2.0 + 4.0 {
            let top_catch = Path::line(
                Point::new(r * 0.85, 1.5),
                Point::new(w - r * 0.85, 1.5),
            );
            let catch_grad = Linear::new(Point::new(r * 0.85, 1.5), Point::new(w - r * 0.85, 1.5))
                .add_stop(0.0, theme::rgba(255, 255, 255, 0.34))
                .add_stop(0.5, theme::rgba(255, 255, 255, 0.20))
                .add_stop(1.0, theme::rgba(255, 255, 255, 0.08));
            frame.stroke(
                &top_catch,
                Stroke {
                    style: canvas::Style::Gradient(catch_grad.into()),
                    width: 1.0,
                    line_cap: LineCap::Round,
                    ..Stroke::default()
                },
            );
        }

        // Directional 1.25px specular bevel perimeter (bright top-left → soft shadow → caustic bottom-right)
        let rim_path = Path::rounded_rectangle(
            Point::new(0.65, 0.65),
            Size::new((w - 1.3).max(0.0), (h - 1.3).max(0.0)),
            border::Radius::new((r - 0.65).max(0.5)),
        );
        let rim_grad = Linear::new(Point::new(0.0, 0.0), Point::new(w, h))
            .add_stop(0.0, theme::rgba(255, 255, 255, 0.56))
            .add_stop(0.26, theme::rgba(255, 255, 255, 0.17))
            .add_stop(0.62, theme::rgba(255, 255, 255, 0.04))
            .add_stop(1.0, theme::rgba(255, 255, 255, 0.25));
        frame.stroke(
            &rim_path,
            Stroke {
                style: canvas::Style::Gradient(rim_grad.into()),
                width: 1.25,
                ..Stroke::default()
            },
        );

        vec![frame.into_geometry()]
    }
}

// ---------------------------------------------------------------------------
// Focus Mode C: pure-white directional specular prism bevel for focused card
// ---------------------------------------------------------------------------

pub fn card_focus_rim<'a>(radius: f32, intensity: f32) -> Element<'a, Message> {
    canvas::Canvas::new(CardFocusRimProgram {
        radius,
        intensity: intensity.clamp(0.0, 1.0),
    })
    .width(Length::Fill)
    .height(Length::Fill)
    .into()
}

struct CardFocusRimProgram {
    radius: f32,
    intensity: f32,
}

impl canvas::Program<Message> for CardFocusRimProgram {
    type State = ();

    fn draw(
        &self,
        _state: &Self::State,
        renderer: &Renderer,
        _theme: &Theme,
        bounds: Rectangle,
        _cursor: mouse::Cursor,
    ) -> Vec<Geometry<Renderer>> {
        let mut frame = Frame::new(renderer, bounds.size());
        let t = self.intensity;
        if t <= 0.01 {
            return vec![frame.into_geometry()];
        }
        let w = bounds.width.max(2.0);
        let h = bounds.height.max(2.0);
        let r = self.radius.min(w * 0.5).min(h * 0.5);

        // Soft top inner optical catch-light line
        if w > r * 2.0 + 4.0 {
            let top_catch = Path::line(Point::new(r * 0.75, 1.4), Point::new(w - r * 0.75, 1.4));
            let catch_grad = Linear::new(Point::new(r * 0.75, 1.4), Point::new(w - r * 0.75, 1.4))
                .add_stop(0.0, theme::rgba(255, 255, 255, 0.44 * t))
                .add_stop(0.55, theme::rgba(255, 255, 255, 0.24 * t))
                .add_stop(1.0, theme::rgba(255, 255, 255, 0.10 * t));
            frame.stroke(
                &top_catch,
                Stroke {
                    style: canvas::Style::Gradient(catch_grad.into()),
                    width: 1.0,
                    line_cap: LineCap::Round,
                    ..Stroke::default()
                },
            );
        }

        // Crisp 1.5px pure-white directional specular prism perimeter
        let rim_path = Path::rounded_rectangle(
            Point::new(0.75, 0.75),
            Size::new((w - 1.5).max(0.0), (h - 1.5).max(0.0)),
            border::Radius::new((r - 0.75).max(0.5)),
        );
        let rim_grad = Linear::new(Point::new(0.0, 0.0), Point::new(w, h))
            .add_stop(0.0, theme::rgba(255, 255, 255, 0.82 * t))
            .add_stop(0.38, theme::rgba(255, 255, 255, 0.24 * t))
            .add_stop(0.68, theme::rgba(255, 255, 255, 0.12 * t))
            .add_stop(1.0, theme::rgba(255, 255, 255, 0.50 * t));
        frame.stroke(
            &rim_path,
            Stroke {
                style: canvas::Style::Gradient(rim_grad.into()),
                width: 1.5,
                ..Stroke::default()
            },
        );

        vec![frame.into_geometry()]
    }
}

// ---------------------------------------------------------------------------
// Custom 8-point fan curve mini-graph (matching renderFanSvg() in a.html)
// ---------------------------------------------------------------------------

pub fn fan_curve_graph<'a>(points: [(u8, u8); 8], selected: usize) -> Element<'a, Message> {
    canvas::Canvas::new(FanCurveProgram {
        points,
        selected: selected.min(7),
    })
    .width(Length::Fill)
    .height(Length::Fixed(74.0))
    .into()
}

struct FanCurveProgram {
    points: [(u8, u8); 8],
    selected: usize,
}

impl canvas::Program<Message> for FanCurveProgram {
    type State = ();

    fn draw(
        &self,
        _state: &Self::State,
        renderer: &Renderer,
        _theme: &Theme,
        bounds: Rectangle,
        _cursor: mouse::Cursor,
    ) -> Vec<Geometry<Renderer>> {
        let mut frame = Frame::new(renderer, bounds.size());
        let w = bounds.width.max(1.0);
        let h = bounds.height.max(1.0);
        let r = theme::RADIUS_SUB_CARD;

        let bg = Path::rounded_rectangle(Point::ORIGIN, bounds.size(), border::Radius::new(r));
        frame.fill(&bg, theme::ink(theme::GRAPH_BG));

        // Subtle horizontal guide lines (25%, 50%, 75%)
        let pad_x = 18.0;
        let pad_top = 12.0;
        let pad_bot = 10.0;
        let graph_w = (w - pad_x * 2.0).max(1.0);
        let graph_h = (h - pad_top - pad_bot).max(1.0);
        let base_y = pad_top + graph_h;

        let guide_stroke = Stroke::default()
            .with_color(theme::ink(theme::rgba(255, 255, 255, 0.06)))
            .with_width(1.0);
        for frac in [0.25_f32, 0.5, 0.75] {
            let gy = base_y - graph_h * frac;
            frame.stroke(
                &Path::line(Point::new(pad_x, gy), Point::new(w - pad_x, gy)),
                guide_stroke,
            );
        }

        let coords: [Point; 8] = std::array::from_fn(|i| {
            let pct = (self.points[i].1 as f32).clamp(0.0, 100.0) / 100.0;
            let x = pad_x + (i as f32 / 7.0) * graph_w;
            let y = base_y - pct * graph_h;
            Point::new(x, y)
        });

        // Shaded area under curve
        let mut area = Builder::new();
        area.move_to(Point::new(coords[0].x, base_y));
        for pt in coords {
            area.line_to(pt);
        }
        area.line_to(Point::new(coords[7].x, base_y));
        area.close();
        let area_grad = Linear::new(Point::new(0.0, pad_top), Point::new(0.0, base_y))
            .add_stop(0.0, theme::ink(theme::rgba(255, 255, 255, 0.24)))
            .add_stop(1.0, theme::ink(theme::rgba(255, 255, 255, 0.02)));
        frame.fill(&area.build(), area_grad);

        // Curve polyline
        let mut line_b = Builder::new();
        line_b.move_to(coords[0]);
        for pt in &coords[1..] {
            line_b.line_to(*pt);
        }
        frame.stroke(
            &line_b.build(),
            Stroke::default()
                .with_color(theme::ink(theme::rgba(255, 255, 255, 0.92)))
                .with_width(2.2)
                .with_line_cap(LineCap::Round)
                .with_line_join(LineJoin::Round),
        );

        // Point dots
        for (i, pt) in coords.into_iter().enumerate() {
            let is_sel = i == self.selected;
            let radius = if is_sel { 5.5 } else { 3.2 };
            let dot = Path::circle(pt, radius);
            frame.fill(
                &dot,
                if is_sel {
                    theme::ink(Color::WHITE)
                } else {
                    theme::ink(theme::rgba(220, 226, 236, 0.78))
                },
            );
            frame.stroke(
                &dot,
                Stroke::default()
                    .with_color(theme::rgba(0, 0, 0, 0.42))
                    .with_width(1.5),
            );
        }

        // Border
        let border_path = Path::rounded_rectangle(
            Point::new(0.5, 0.5),
            Size::new((w - 1.0).max(0.0), (h - 1.0).max(0.0)),
            border::Radius::new(r - 0.5),
        );
        frame.stroke(
            &border_path,
            Stroke::default()
                .with_color(theme::RIM_CARD)
                .with_width(1.0),
        );

        vec![frame.into_geometry()]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slider_thumb_glides_within_a_page_and_jumps_between_pages() {
        let mut state = FillState::default();
        let mut now = Instant::now();
        assert!(!state.follow(0.5, 1, now), "starts where the value is");
        assert!(state.follow(0.55, 1, now));
        assert!(state.shown.unwrap().value < 0.54);
        let mut frames = 0;
        while state.follow(0.55, 1, now) {
            now += std::time::Duration::from_millis(8);
            frames += 1;
            assert!(frames < 40, "a step takes less than a third of a second");
        }
        assert_eq!(state.shown.unwrap().value, 0.55);
        assert!(!state.follow(0.1, 2, now));
        assert_eq!(state.shown.unwrap().value, 0.1);
    }
}
