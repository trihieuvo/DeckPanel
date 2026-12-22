//! Widgets that put glass exactly where Iced lays something out, shared verbatim
//! by GlassKey and DeckPanel.
//!
//! [`Glass`] paints a glass surface under its content and reacts to presses.
//! [`Group`] owns a [`Droplet`] that flows between the children marked for it.
//!
//! Paint order matters: within one Iced layer, shader primitives come after
//! quads and canvas meshes but before text. So a surface is painted in the
//! current layer and its content in a new layer above it.

use std::{
    cell::{Cell, RefCell},
    sync::Arc,
    time::Instant,
};

use iced::{Element, Event, Length, Point, Rectangle, Renderer, Size, Theme, Vector, mouse, touch};
use iced_core::{
    Layout, Shell, Widget, layout, overlay, renderer,
    widget::{Operation, Tree, tree},
    window,
};
use iced_renderer::wgpu::primitive::Renderer as _;

use crate::{
    backdrop::BackdropImage,
    glass::{self, Area, Droplet, GlassPrimitive, GlassShape, Material, Pulse},
};

thread_local! {
    static BACKDROP: RefCell<Option<Arc<BackdropImage>>> = const { RefCell::new(None) };
    static MARKS: RefCell<Vec<(Mark, Option<Marked>)>> = const { RefCell::new(Vec::new()) };
}

/// Call at the start of `view`, so the surfaces built there refract this picture.
pub fn set_backdrop(backdrop: Option<Arc<BackdropImage>>) {
    BACKDROP.with(|cell| *cell.borrow_mut() = backdrop);
}

fn backdrop() -> Option<Arc<BackdropImage>> {
    BACKDROP.with(|cell| cell.borrow().clone())
}

/// What a surface reports itself as to the enclosing [`Group`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    /// The gamepad cursor is on it.
    Focus,
    /// It is the chosen option.
    Selected,
}

/// Where a marked surface is, and the press it is playing, so that a droplet
/// resting on it swells and lights up with it.
#[derive(Clone, Copy)]
struct Marked {
    area: Area,
    radius: f32,
    press: Option<Press>,
}

#[derive(Clone, Copy)]
struct Press {
    grow: (f32, f32),
    at: Point,
    light: f32,
}

fn paint(renderer: &mut Renderer, shape: GlassShape) {
    let reach = shape.reach();
    let mut local = shape;
    local.area.x -= reach.x;
    local.area.y -= reach.y;
    if let Some(tail) = &mut local.tail {
        tail.area.x -= reach.x;
        tail.area.y -= reach.y;
    }
    if let Some((x, y, _)) = &mut local.light {
        *x -= reach.x;
        *y -= reach.y;
    }
    renderer.draw_primitive(
        Rectangle { x: reach.x, y: reach.y, width: reach.w, height: reach.h },
        GlassPrimitive::relative(vec![local], backdrop()),
    );
}

fn area(bounds: Rectangle) -> Area {
    Area::new(bounds.x, bounds.y, bounds.width, bounds.height)
}

fn frame_dt(last: &mut Option<Instant>, now: Instant) -> f32 {
    let dt = last.map_or(1.0 / 60.0, |prev| now.saturating_duration_since(prev).as_secs_f32());
    *last = Some(now);
    glass::motion_dt(dt.clamp(0.0, 0.05))
}

// ---------------------------------------------------------------------------
// Glass
// ---------------------------------------------------------------------------

pub struct Glass<'a, M> {
    content: Element<'a, M>,
    material: Option<Material>,
    radius: f32,
    press: bool,
    marks: [Option<Mark>; 2],
    activated: Option<Instant>,
    flash: Option<Material>,
}

#[derive(Default)]
struct GlassState {
    pulse: Option<(Pulse, Point)>,
    last: Option<Instant>,
    activated: Option<Instant>,
}

impl<'a, M> Glass<'a, M> {
    pub fn new(content: impl Into<Element<'a, M>>, radius: f32) -> Self {
        Self {
            content: content.into(),
            material: None,
            radius,
            press: false,
            marks: [None; 2],
            activated: None,
            flash: None,
        }
    }

    pub fn material(mut self, material: Material) -> Self {
        self.material = Some(material);
        self
    }

    /// Glass that only shows while a surface without any is being pressed.
    #[allow(dead_code)]
    pub fn flash(mut self, material: Material) -> Self {
        self.flash = Some(material);
        self
    }

    /// Swell and light up when clicked or tapped.
    pub fn pressable(mut self, press: bool) -> Self {
        self.press = press;
        self
    }

    pub fn mark(mut self, mark: Mark, on: bool) -> Self {
        if on {
            let slot = self.marks.iter_mut().find(|slot| slot.is_none());
            if let Some(slot) = slot {
                *slot = Some(mark);
            }
        }
        self
    }

    /// Marks a surface nested in another one as being under the cursor: the
    /// group's droplet is painted beneath it, so its own glass makes way.
    #[allow(dead_code)]
    pub fn cursor(mut self, on: bool) -> Self {
        if on {
            self.material = None;
            self.flash = None;
        }
        self.mark(Mark::Focus, on)
    }

    /// A recent activation from the keyboard or gamepad plays the press too.
    pub fn activated(mut self, at: Option<Instant>) -> Self {
        self.activated = at;
        self
    }
}

impl<M> Widget<M, Theme, Renderer> for Glass<'_, M> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<GlassState>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(GlassState::default())
    }

    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(&self.content)]
    }

    fn diff(&self, tree: &mut Tree) {
        tree.diff_children(std::slice::from_ref(&self.content));
    }

    fn size(&self) -> Size<Length> {
        self.content.as_widget().size()
    }

    fn size_hint(&self) -> Size<Length> {
        self.content.as_widget().size_hint()
    }

    fn layout(&mut self, tree: &mut Tree, renderer: &Renderer, limits: &layout::Limits) -> layout::Node {
        self.content.as_widget_mut().layout(&mut tree.children[0], renderer, limits)
    }

    fn operate(&mut self, tree: &mut Tree, layout: Layout<'_>, renderer: &Renderer, operation: &mut dyn Operation) {
        self.content
            .as_widget_mut()
            .operate(&mut tree.children[0], layout, renderer, operation);
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &Renderer,
        clipboard: &mut dyn iced_core::Clipboard,
        shell: &mut Shell<'_, M>,
        viewport: &Rectangle,
    ) {
        self.content.as_widget_mut().update(
            &mut tree.children[0],
            event,
            layout,
            cursor,
            renderer,
            clipboard,
            shell,
            viewport,
        );
        let state = tree.state.downcast_mut::<GlassState>();
        let bounds = layout.bounds();

        if self.activated.is_some() && state.activated != self.activated {
            state.activated = self.activated;
            if self.activated.is_some_and(|at| at.elapsed().as_millis() < 150) {
                state.pulse = Some((Pulse::new(), bounds.center()));
                state.last = None;
                shell.request_redraw();
            }
        }

        match event {
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left))
            | Event::Touch(touch::Event::FingerPressed { .. })
                if self.press =>
            {
                let at = match event {
                    Event::Touch(touch::Event::FingerPressed { position, .. }) => Some(*position),
                    _ => cursor.position(),
                };
                if let Some(at) = at.filter(|at| bounds.intersects(viewport) && bounds.contains(*at)) {
                    state.pulse = Some((Pulse::new(), at));
                    state.last = None;
                    shell.request_redraw();
                }
            }
            Event::Window(window::Event::RedrawRequested(now)) => {
                if let Some((pulse, _)) = &mut state.pulse {
                    let dt = frame_dt(&mut state.last, *now);
                    if pulse.step(dt) {
                        shell.request_redraw();
                    } else {
                        state.pulse = None;
                    }
                }
            }
            _ => {}
        }
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut Renderer,
        theme: &Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        let state = tree.state.downcast_ref::<GlassState>();
        let bounds = layout.bounds();
        let child = &tree.children[0];

        let press = state.pulse.as_ref().map(|(pulse, at)| Press {
            grow: pulse.grow(),
            at: *at,
            light: pulse.light(),
        });
        for mark in self.marks.into_iter().flatten() {
            MARKS.with(|marks| {
                if let Some(entry) = marks.borrow_mut().iter_mut().rev().find(|(m, _)| *m == mark) {
                    entry.1 = Some(Marked { area: area(bounds), radius: self.radius, press });
                }
            });
        }

        let material = self.material.or_else(|| {
            let (pulse, _) = state.pulse.as_ref()?;
            self.flash.map(|flash| flash.faded(pulse.light()))
        });

        if let Some(material) = material.filter(|_| bounds.intersects(viewport)) {
            let mut shape = GlassShape::new(area(bounds), self.radius, material);
            if let Some((pulse, at)) = &state.pulse {
                let (dx, dy) = pulse.grow();
                // Wide surfaces swell by the same few pixels, not in proportion.
                shape.area = shape.area.grow(dx, dy);
                shape = shape.light(at.x, at.y, pulse.light());
            }
            paint(renderer, shape);
        }

        iced_core::Renderer::with_layer(renderer, *viewport, |renderer| {
            self.content
                .as_widget()
                .draw(child, renderer, theme, style, layout, cursor, viewport);
        });
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &Renderer,
    ) -> mouse::Interaction {
        self.content
            .as_widget()
            .mouse_interaction(&tree.children[0], layout, cursor, viewport, renderer)
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: Layout<'b>,
        renderer: &Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<overlay::Element<'b, M, Theme, Renderer>> {
        self.content
            .as_widget_mut()
            .overlay(&mut tree.children[0], layout, renderer, viewport, translation)
    }
}

impl<'a, M: 'a> From<Glass<'a, M>> for Element<'a, M> {
    fn from(glass: Glass<'a, M>) -> Self {
        Element::new(glass)
    }
}

// ---------------------------------------------------------------------------
// Group
// ---------------------------------------------------------------------------

/// Draws a droplet over its marked child's glass (and under its text), flowing
/// to the next one whenever the mark moves.
pub struct Group<'a, M> {
    content: Element<'a, M>,
    mark: Mark,
    /// Changes whenever the marked child may have changed; starts the motion.
    key: u64,
    rest: Material,
    flight: Material,
    /// Which group this is; a different one starts over instead of flowing.
    scope: u64,
}

#[derive(Default)]
struct GroupState {
    drop: Cell<Droplet>,
    key: u64,
    scope: u64,
    settle_frames: u8,
    last: Option<Instant>,
}

impl<'a, M> Group<'a, M> {
    pub fn new(
        content: impl Into<Element<'a, M>>,
        mark: Mark,
        key: u64,
        rest: Material,
        flight: Material,
    ) -> Self {
        Self { content: content.into(), mark, key, rest, flight, scope: 0 }
    }

    /// Widget state is reused by position; this tells unrelated groups apart.
    #[allow(dead_code)]
    pub fn scope(mut self, scope: u64) -> Self {
        self.scope = scope;
        self
    }
}

impl<M> Widget<M, Theme, Renderer> for Group<'_, M> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<GroupState>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(GroupState::default())
    }

    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(&self.content)]
    }

    fn diff(&self, tree: &mut Tree) {
        tree.diff_children(std::slice::from_ref(&self.content));
    }

    fn size(&self) -> Size<Length> {
        self.content.as_widget().size()
    }

    fn size_hint(&self) -> Size<Length> {
        self.content.as_widget().size_hint()
    }

    fn layout(&mut self, tree: &mut Tree, renderer: &Renderer, limits: &layout::Limits) -> layout::Node {
        self.content.as_widget_mut().layout(&mut tree.children[0], renderer, limits)
    }

    fn operate(&mut self, tree: &mut Tree, layout: Layout<'_>, renderer: &Renderer, operation: &mut dyn Operation) {
        self.content
            .as_widget_mut()
            .operate(&mut tree.children[0], layout, renderer, operation);
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &Renderer,
        clipboard: &mut dyn iced_core::Clipboard,
        shell: &mut Shell<'_, M>,
        viewport: &Rectangle,
    ) {
        self.content.as_widget_mut().update(
            &mut tree.children[0],
            event,
            layout,
            cursor,
            renderer,
            clipboard,
            shell,
            viewport,
        );
        let state = tree.state.downcast_mut::<GroupState>();
        if state.scope != self.scope {
            state.scope = self.scope;
            state.drop.set(Droplet::new());
            state.key = self.key.wrapping_sub(1);
        }
        if state.key != self.key {
            state.key = self.key;
            // The new target is only known once `draw` has run.
            state.settle_frames = 3;
            if !state.drop.get_mut().is_animating() {
                state.last = None;
            }
            shell.request_redraw();
        }
        if let Event::Window(window::Event::RedrawRequested(now)) = event {
            let drop = state.drop.get_mut();
            if drop.is_animating() || state.settle_frames > 0 {
                state.settle_frames = state.settle_frames.saturating_sub(1);
                let dt = frame_dt(&mut state.last, *now);
                drop.step(dt);
                shell.request_redraw();
            } else {
                state.last = None;
            }
        }
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut Renderer,
        theme: &Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        let state = tree.state.downcast_ref::<GroupState>();
        MARKS.with(|marks| marks.borrow_mut().push((self.mark, None)));
        self.content
            .as_widget()
            .draw(&tree.children[0], renderer, theme, style, layout, cursor, viewport);
        let marked = MARKS.with(|marks| marks.borrow_mut().pop()).and_then(|(_, marked)| marked);

        // Targets are kept relative to the group, so scrolling it moves the drop too.
        let origin = layout.bounds();
        let mut drop = state.drop.get();
        match marked.map(|marked| marked.area) {
            Some(t) => {
                drop.retarget(Area::new(t.x - origin.x, t.y - origin.y, t.w, t.h));
            }
            None => drop.clear(),
        }
        state.drop.set(drop);

        let Some(frame) = drop.frame() else { return };
        let material = self.flight.lerp(self.rest, frame.solid);
        let mut head = frame.head;
        head.x += origin.x;
        head.y += origin.y;
        let tail = frame.tail.map(|mut tail| {
            tail.area.x += origin.x;
            tail.area.y += origin.y;
            tail
        });
        // A pill in flight, the target's own corners at rest.
        let round = head.w.min(head.h) * 0.5;
        let rest_radius = marked.map_or(round, |marked| marked.radius.min(round));
        let radius = round + (rest_radius - round) * frame.solid;
        let mut shape = GlassShape::new(head, radius, material).tail(tail);
        if let Some(press) = marked.and_then(|marked| marked.press) {
            shape.area = shape.area.grow(press.grow.0, press.grow.1);
            shape = shape.light(press.at.x, press.at.y, press.light);
        }
        paint(renderer, shape);
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &Renderer,
    ) -> mouse::Interaction {
        self.content
            .as_widget()
            .mouse_interaction(&tree.children[0], layout, cursor, viewport, renderer)
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: Layout<'b>,
        renderer: &Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<overlay::Element<'b, M, Theme, Renderer>> {
        self.content
            .as_widget_mut()
            .overlay(&mut tree.children[0], layout, renderer, viewport, translation)
    }
}

impl<'a, M: 'a> From<Group<'a, M>> for Element<'a, M> {
    fn from(group: Group<'a, M>) -> Self {
        Element::new(group)
    }
}
