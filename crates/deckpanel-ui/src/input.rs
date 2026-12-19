//! Mapping from InputPlumber D-Bus events to UI navigation.

use crate::state::NavAction;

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
    fn ignores_release_and_unknown_events() {
        assert_eq!(map_inputplumber_event("ui_accept", 0.0), None);
        assert_eq!(map_inputplumber_event("ui_accept", 0.5), None);
        assert_eq!(map_inputplumber_event("ui_guide", 1.0), None);
        assert_eq!(map_inputplumber_event("ui_quick", 1.0), None);
    }
}
