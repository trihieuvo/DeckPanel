//! Mapping from InputPlumber D-Bus events to UI navigation.

use std::time::{Duration, Instant};

use crate::state::NavAction;

/// A held direction starts repeating after this long.
const HOLD_DELAY: Duration = Duration::from_millis(340);
const HOLD_INTERVAL: Duration = Duration::from_millis(90);
/// A release that never arrives must not keep moving things forever.
const HOLD_LIMIT: Duration = Duration::from_secs(10);

/// Repeats the direction being held on the gamepad, as a keyboard would.
#[derive(Debug, Default)]
pub struct HoldRepeat {
    held: Option<Held>,
}

#[derive(Debug, Clone, Copy)]
struct Held {
    action: NavAction,
    next: Instant,
    until: Instant,
}

impl HoldRepeat {
    /// Feeds one raw button event; the latest direction pressed wins.
    pub fn event(&mut self, event: &str, value: f64, now: Instant) {
        let Some(action) = map_inputplumber_event(event, 1.0) else {
            return;
        };
        if value > 0.5 {
            let direction = matches!(
                action,
                NavAction::Up | NavAction::Down | NavAction::Left | NavAction::Right
            );
            if self.held.is_some_and(|held| held.action == action) {
                return;
            }
            self.held = direction.then_some(Held {
                action,
                next: now + HOLD_DELAY,
                until: now + HOLD_LIMIT,
            });
        } else if self.held.is_some_and(|held| held.action == action) {
            self.held = None;
        }
    }

    /// How long until [`HoldRepeat::due`] has something, if it ever will.
    pub fn wait(&self, now: Instant) -> Option<Duration> {
        self.held.map(|held| held.next.saturating_duration_since(now))
    }

    pub fn due(&mut self, now: Instant) -> Option<NavAction> {
        let held = self.held.as_mut()?;
        if now >= held.until {
            self.held = None;
            return None;
        }
        if now < held.next {
            return None;
        }
        held.next = now + HOLD_INTERVAL;
        Some(held.action)
    }
}

/// Tracks button edges so holding any button (`ui_accept`, `ui_back`, ...)
/// cannot count as repeated taps or open-and-close in one hold.
#[derive(Debug, Default)]
pub struct InputTracker {
    down: std::collections::HashSet<String>,
}

impl InputTracker {
    /// Stateful version of [`map_inputplumber_event`]: every button fires once
    /// on the rising edge above 0.5; releasing resets it.
    pub fn map(&mut self, event: &str, value: f64) -> Option<NavAction> {
        if value <= 0.5 {
            self.down.remove(event);
            return None;
        }
        if !self.down.insert(event.to_owned()) {
            return None;
        }
        map_inputplumber_event(event, value)
    }
}

/// Maps an `InputEvent(event, value)` from `org.shadowblip.Input.DBusDevice`
/// to a navigation action.
///
/// InputPlumber's D-Bus target reports its own action names (`ui_up`,
/// `ui_accept`, ...), not the capability names used in its YAML profiles.
///
/// `value` is treated as a press when > 0.5 and released otherwise.
pub fn map_inputplumber_event(event: &str, value: f64) -> Option<NavAction> {
    if value <= 0.5 {
        return None;
    }
    match event {
        "ui_up" => Some(NavAction::Up),
        "ui_down" => Some(NavAction::Down),
        "ui_left" => Some(NavAction::Left),
        "ui_right" => Some(NavAction::Right),
        "ui_accept" => Some(NavAction::Enter),
        "ui_back" => Some(NavAction::Close),
        // InputPlumber's D-Bus target names the shoulder buttons ui_l1/ui_r1
        // (present in /usr/share/inputplumber/schema/capability_map_v1.json
        // and the /usr/bin/inputplumber binary).
        "ui_l1" => Some(NavAction::PrevTab),
        "ui_r1" => Some(NavAction::NextTab),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_dpad_and_face_buttons_on_press() {
        assert_eq!(map_inputplumber_event("ui_up", 1.0), Some(NavAction::Up));
        assert_eq!(
            map_inputplumber_event("ui_down", 1.0),
            Some(NavAction::Down)
        );
        assert_eq!(
            map_inputplumber_event("ui_left", 1.0),
            Some(NavAction::Left)
        );
        assert_eq!(
            map_inputplumber_event("ui_right", 1.0),
            Some(NavAction::Right)
        );
        assert_eq!(
            map_inputplumber_event("ui_accept", 1.0),
            Some(NavAction::Enter)
        );
        assert_eq!(
            map_inputplumber_event("ui_back", 1.0),
            Some(NavAction::Close)
        );
        assert_eq!(
            map_inputplumber_event("ui_l1", 1.0),
            Some(NavAction::PrevTab)
        );
        assert_eq!(
            map_inputplumber_event("ui_r1", 1.0),
            Some(NavAction::NextTab)
        );
    }

    #[test]
    fn shoulder_buttons_fire_once_on_the_rising_edge() {
        let mut tracker = InputTracker::default();
        assert_eq!(tracker.map("ui_l1", 1.0), Some(NavAction::PrevTab));
        assert_eq!(tracker.map("ui_l1", 1.0), None);
        assert_eq!(tracker.map("ui_l1", 0.0), None);
        assert_eq!(tracker.map("ui_r1", 1.0), Some(NavAction::NextTab));
        assert_eq!(tracker.map("ui_r1", 0.75), None);
    }

    #[test]
    fn accept_only_fires_on_the_rising_edge() {
        let mut tracker = InputTracker::default();
        assert_eq!(tracker.map("ui_accept", 0.0), None);
        assert_eq!(tracker.map("ui_accept", 1.0), Some(NavAction::Enter));
        // Held / repeated press events do not count as another tap.
        assert_eq!(tracker.map("ui_accept", 1.0), None);
        assert_eq!(tracker.map("ui_accept", 0.7), None);
        assert_eq!(tracker.map("ui_accept", 0.0), None);
        assert_eq!(tracker.map("ui_accept", 0.6), Some(NavAction::Enter));
        assert_eq!(tracker.map("ui_accept", 0.5), None);
        assert_eq!(tracker.map("ui_accept", 0.9), Some(NavAction::Enter));
        // Every button, including B/back, is edge-triggered.
        assert_eq!(tracker.map("ui_right", 1.0), Some(NavAction::Right));
        assert_eq!(tracker.map("ui_right", 1.0), None);
        assert_eq!(tracker.map("ui_right", 0.0), None);
        assert_eq!(tracker.map("ui_right", 1.0), Some(NavAction::Right));
        assert_eq!(tracker.map("ui_back", 1.0), Some(NavAction::Close));
        assert_eq!(tracker.map("ui_back", 1.0), None);
        assert_eq!(tracker.map("ui_back", 0.4), None);
        assert_eq!(tracker.map("ui_back", 1.0), Some(NavAction::Close));
    }

    #[test]
    fn a_held_direction_repeats_until_released() {
        let mut hold = HoldRepeat::default();
        let t0 = Instant::now();
        let ms = Duration::from_millis;
        hold.event("ui_right", 1.0, t0);
        assert_eq!(hold.wait(t0), Some(HOLD_DELAY));
        assert_eq!(hold.due(t0 + ms(100)), None);
        assert_eq!(hold.due(t0 + ms(340)), Some(NavAction::Right));
        assert_eq!(hold.due(t0 + ms(400)), None);
        assert_eq!(hold.due(t0 + ms(430)), Some(NavAction::Right));
        // An analog value wobbling while held does not start over.
        hold.event("ui_right", 0.8, t0 + ms(440));
        assert_eq!(hold.due(t0 + ms(520)), Some(NavAction::Right));
        // Releasing another button changes nothing, releasing this one stops it.
        hold.event("ui_up", 0.0, t0 + ms(530));
        assert!(hold.wait(t0 + ms(530)).is_some());
        hold.event("ui_right", 0.0, t0 + ms(540));
        assert_eq!(hold.wait(t0 + ms(540)), None);
        assert_eq!(hold.due(t0 + ms(900)), None);
    }

    #[test]
    fn only_directions_repeat_and_never_forever() {
        let mut hold = HoldRepeat::default();
        let t0 = Instant::now();
        for button in ["ui_accept", "ui_back", "ui_l1", "ui_r1", "ui_guide"] {
            hold.event(button, 1.0, t0);
            assert_eq!(hold.wait(t0), None, "{button}");
        }
        hold.event("ui_down", 1.0, t0);
        assert_eq!(hold.due(t0 + HOLD_LIMIT), None);
        assert_eq!(hold.wait(t0 + HOLD_LIMIT), None);
    }

    #[test]
    fn ignores_release_and_unknown_events() {
        assert_eq!(map_inputplumber_event("ui_accept", 0.0), None);
        assert_eq!(map_inputplumber_event("ui_accept", 0.5), None);
        assert_eq!(map_inputplumber_event("ui_guide", 1.0), None);
        assert_eq!(map_inputplumber_event("ui_quick", 1.0), None);
    }
}
