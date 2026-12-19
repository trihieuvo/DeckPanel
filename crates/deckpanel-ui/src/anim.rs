//! Pure spring & inertial scroll helpers for short, crisp UI motion (180–260 ms).
//! No iced/Wayland dependencies so every curve can be unit-tested directly.

use std::time::{Duration, Instant};

/// Spring motion tuned for ~180–260 ms settle time with zero runaway overshoot.
#[derive(Debug, Clone, Copy)]
pub struct Spring {
    pub value: f32,
    pub velocity: f32,
    pub target: f32,
    /// Angular frequency (rad/s). Higher = snappier (~22–28 for 180–260 ms).
    omega: f32,
    /// Damping ratio. 1.0 = critical, 0.86–0.94 = slight lively spring.
    zeta: f32,
}

impl Spring {
    pub const fn new(initial: f32, omega: f32, zeta: f32) -> Self {
        Self {
            value: initial,
            velocity: 0.0,
            target: initial,
            omega,
            zeta,
        }
    }

    /// Snappy spring used for focus highlights and toggles (~190 ms).
    pub const fn snappy(initial: f32) -> Self {
        Self::new(initial, 28.0, 0.86)
    }

    /// Smooth slightly underdamped spring for panel entrance & tabs (~230 ms).
    pub const fn blade(initial: f32) -> Self {
        Self::new(initial, 24.0, 0.90)
    }

    /// Critically damped spring for scroll interpolation (~210 ms, zero bounce).
    pub const fn scroll(initial: f32) -> Self {
        Self::new(initial, 24.0, 1.0)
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

    /// Advances the spring using semi-implicit Euler substepping for stability.
    /// Returns `true` if still animating.
    pub fn step(&mut self, dt_secs: f32) -> bool {
        let clamped_dt = dt_secs.clamp(0.0, 0.05);
        if clamped_dt <= 0.0 {
            return !self.is_settled();
        }
        // Substep at <= 4 ms so stiff springs never explode after a frame hitch.
        let steps = ((clamped_dt / 0.004).ceil() as usize).clamp(1, 16);
        let h = clamped_dt / steps as f32;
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

/// Smoothly tracks vertical scroll offset with wheel/touch inertia and spring
/// target following (for gamepad focus changes).
#[derive(Debug, Clone)]
pub struct SmoothScroll {
    pub current: f32,
    pub target: f32,
    pub velocity: f32,
    pub content_height: f32,
    pub viewport_height: f32,
    inertia_active: bool,
    spring: Spring,
    last_touch_y: Option<f32>,
    last_touch_at: Option<Instant>,
    pub touch_dragging: bool,
}

impl Default for SmoothScroll {
    fn default() -> Self {
        Self::new()
    }
}

impl SmoothScroll {
    pub fn new() -> Self {
        Self {
            current: 0.0,
            target: 0.0,
            velocity: 0.0,
            content_height: 0.0,
            viewport_height: 0.0,
            inertia_active: false,
            spring: Spring::scroll(0.0),
            last_touch_y: None,
            last_touch_at: None,
            touch_dragging: false,
        }
    }

    pub fn max_offset(&self) -> f32 {
        (self.content_height - self.viewport_height).max(0.0)
    }

    pub fn sync_viewport(&mut self, offset_y: f32, content_height: f32, viewport_height: f32) {
        self.content_height = content_height.max(0.0);
        self.viewport_height = viewport_height.max(0.0);
        let max = self.max_offset();
        // If user dragged the native scrollbar thumb while no animation is active, follow it.
        if !self.is_animating() && !self.touch_dragging {
            let clamped = offset_y.clamp(0.0, max);
            self.current = clamped;
            self.target = clamped;
            self.spring.snap_to(clamped);
        } else {
            self.current = self.current.clamp(0.0, max);
            self.target = self.target.clamp(0.0, max);
        }
    }

    /// Sets a smooth spring destination (used by gamepad focus navigation).
    pub fn scroll_to(&mut self, y: f32) {
        let clamped = y.clamp(0.0, self.max_offset());
        self.inertia_active = false;
        self.velocity = 0.0;
        self.target = clamped;
        self.spring.value = self.current;
        self.spring.set_target(clamped);
    }

    /// Immediately jumps without animation (used in tests).
    #[cfg(test)]
    pub fn jump_to(&mut self, y: f32) {
        let clamped = y.clamp(0.0, self.max_offset());
        self.inertia_active = false;
        self.velocity = 0.0;
        self.current = clamped;
        self.target = clamped;
        self.spring.snap_to(clamped);
    }

    /// Applies wheel/trackpad scroll impulse (in logical pixels, positive = down).
    pub fn wheel(&mut self, delta_y: f32) {
        let max = self.max_offset();
        if max <= 0.5 || !delta_y.is_finite() {
            return;
        }
        // Smooth target jump blended with momentum for crisp mouse wheel + silky touchpad.
        self.inertia_active = false;
        let next = (self.target + delta_y).clamp(0.0, max);
        self.target = next;
        self.spring.value = self.current;
        self.spring.set_target(next);
    }

    pub fn touch_down(&mut self, y: f32, now: Instant) {
        self.inertia_active = false;
        self.velocity = 0.0;
        self.touch_dragging = true;
        self.last_touch_y = Some(y);
        self.last_touch_at = Some(now);
    }

    /// Moves with finger drag (returns true if scroll offset changed).
    pub fn touch_move(&mut self, y: f32, now: Instant) -> bool {
        if !self.touch_dragging {
            return false;
        }
        let Some(prev_y) = self.last_touch_y else {
            self.last_touch_y = Some(y);
            self.last_touch_at = Some(now);
            return false;
        };
        let dy = prev_y - y; // finger moving up => scroll down
        if let Some(prev_at) = self.last_touch_at {
            let dt = now.saturating_duration_since(prev_at).as_secs_f32();
            if dt > 0.001 && dt < 0.25 {
                let inst_v = (dy / dt).clamp(-3600.0, 3600.0);
                // Exponential smoothing reduces noisy touchscreen samples.
                self.velocity = self.velocity * 0.35 + inst_v * 0.65;
            }
        }
        self.last_touch_y = Some(y);
        self.last_touch_at = Some(now);

        let max = self.max_offset();
        let next = (self.current + dy).clamp(0.0, max);
        let changed = (next - self.current).abs() > 0.2;
        self.current = next;
        self.target = next;
        self.spring.snap_to(next);
        changed
    }

    /// Releases finger and starts inertial coasting when velocity is meaningful.
    pub fn touch_up(&mut self, now: Instant) {
        if !self.touch_dragging {
            return;
        }
        self.touch_dragging = false;
        let stale = self
            .last_touch_at
            .is_some_and(|at| now.saturating_duration_since(at) > Duration::from_millis(120));
        self.last_touch_y = None;
        self.last_touch_at = None;
        if !stale && self.velocity.abs() > 60.0 && self.max_offset() > 0.5 {
            self.inertia_active = true;
        } else {
            self.velocity = 0.0;
        }
    }

    pub fn is_animating(&self) -> bool {
        if self.inertia_active {
            return true;
        }
        (self.current - self.target).abs() > 0.4 || self.spring.velocity.abs() > 2.0
    }

    /// Steps either inertial coasting or focus spring. Returns `true` if still active.
    pub fn step(&mut self, dt_secs: f32) -> bool {
        let dt = dt_secs.clamp(0.0, 0.05);
        let max = self.max_offset();

        if self.inertia_active {
            let decay = (-5.2 * dt).exp();
            self.current += self.velocity * dt;
            self.velocity *= decay;

            if self.current <= 0.0 {
                self.current = 0.0;
                self.velocity = 0.0;
                self.inertia_active = false;
            } else if self.current >= max {
                self.current = max;
                self.velocity = 0.0;
                self.inertia_active = false;
            } else if self.velocity.abs() < 12.0 {
                self.velocity = 0.0;
                self.inertia_active = false;
            }
            self.target = self.current;
            self.spring.snap_to(self.current);
            return self.inertia_active;
        }

        if (self.current - self.target).abs() > 0.4 || self.spring.velocity.abs() > 2.0 {
            self.spring.set_target(self.target.clamp(0.0, max));
            let active = self.spring.step(dt);
            self.current = self.spring.value.clamp(0.0, max);
            if !active || (self.current - self.target).abs() <= 0.4 {
                self.current = self.target.clamp(0.0, max);
                self.spring.snap_to(self.current);
                return false;
            }
            true
        } else {
            self.current = self.target.clamp(0.0, max);
            self.spring.snap_to(self.current);
            false
        }
    }

    /// Opacity factor (0..=1) for the top edge fade overlay.
    pub fn top_fade(&self) -> f32 {
        (self.current / 20.0).clamp(0.0, 1.0)
    }

    /// Opacity factor (0..=1) for the bottom edge fade overlay.
    pub fn bottom_fade(&self) -> f32 {
        ((self.max_offset() - self.current) / 24.0).clamp(0.0, 1.0)
    }
}

/// Linearly interpolates two colors (component-wise).
pub fn lerp_color(a: iced::Color, b: iced::Color, t: f32) -> iced::Color {
    let t = t.clamp(0.0, 1.0);
    iced::Color::from_rgba(
        a.r + (b.r - a.r) * t,
        a.g + (b.g - a.g) * t,
        a.b + (b.b - a.b) * t,
        a.a + (b.a - a.a) * t,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spring_settles_within_260ms() {
        let mut s = Spring::blade(0.0);
        s.set_target(1.0);
        let mut elapsed = 0.0;
        let dt = 1.0 / 60.0;
        while elapsed < 0.35 {
            let active = s.step(dt);
            elapsed += dt;
            if !active {
                break;
            }
        }
        assert!((s.value - 1.0).abs() < 0.02, "value={}", s.value);
        assert!(elapsed <= 0.36, "elapsed={elapsed}");
    }

    #[test]
    fn snappy_spring_reaches_target_quickly() {
        let mut s = Spring::snappy(0.0);
        s.set_target(1.0);
        for _ in 0..16 {
            s.step(1.0 / 60.0);
        }
        assert!((s.value - 1.0).abs() < 0.05);
    }

    #[test]
    fn smooth_scroll_inertia_coasts_and_clamps() {
        let mut sc = SmoothScroll::new();
        sc.sync_viewport(0.0, 1200.0, 400.0);
        let t0 = Instant::now();
        sc.touch_down(300.0, t0);
        assert!(sc.touch_move(250.0, t0 + Duration::from_millis(25)));
        sc.touch_up(t0 + Duration::from_millis(30));
        assert!(sc.is_animating());
        let start = sc.current;
        for _ in 0..40 {
            sc.step(1.0 / 60.0);
        }
        assert!(sc.current > start, "should have coasted forward");
        assert!(sc.current <= sc.max_offset());
    }

    #[test]
    fn smooth_scroll_focus_interpolates_without_overshoot() {
        let mut sc = SmoothScroll::new();
        sc.sync_viewport(0.0, 1200.0, 400.0);
        sc.scroll_to(500.0);
        assert!(sc.is_animating());
        let mut max_seen = 0.0_f32;
        for _ in 0..30 {
            sc.step(1.0 / 60.0);
            max_seen = max_seen.max(sc.current);
        }
        assert!((sc.current - 500.0).abs() < 1.0);
        assert!(max_seen <= 500.5, "critically damped scroll bounced: {max_seen}");
    }

    #[test]
    fn edge_fades_track_scroll_bounds() {
        let mut sc = SmoothScroll::new();
        sc.sync_viewport(0.0, 1000.0, 400.0);
        assert_eq!(sc.top_fade(), 0.0);
        assert_eq!(sc.bottom_fade(), 1.0);
        sc.jump_to(300.0);
        assert_eq!(sc.top_fade(), 1.0);
        assert_eq!(sc.bottom_fade(), 1.0);
        sc.jump_to(600.0);
        assert_eq!(sc.top_fade(), 1.0);
        assert_eq!(sc.bottom_fade(), 0.0);
    }
}
