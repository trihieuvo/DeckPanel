//! Mapping from InputPlumber D-Bus events to UI navigation.

use crate::state::NavAction;

/// Tracks button edges so holding A (`ui_accept`) cannot count as two taps.
#[derive(Debug, Default)]
pub struct InputTracker {
    accept_down: bool,
}

impl InputTracker {
    /// Stateful version of [`map_inputplumber_event`]: `ui_accept` only fires
    /// on the rising edge above 0.5; releasing resets it.
    pub fn map(&mut self, event: &str, value: f64) -> Option<NavAction> {
        if event == "ui_accept" {
            let pressed = value > 0.5;
            if pressed {
                if self.accept_down {
                    return None;
                }
                self.accept_down = true;
                return Some(NavAction::Enter);
            }
            self.accept_down = false;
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
        // Other buttons keep their stateless mapping.
        assert_eq!(tracker.map("ui_right", 1.0), Some(NavAction::Right));
        assert_eq!(tracker.map("ui_right", 1.0), Some(NavAction::Right));
    }

    #[test]
    fn ignores_release_and_unknown_events() {
        assert_eq!(map_inputplumber_event("ui_accept", 0.0), None);
        assert_eq!(map_inputplumber_event("ui_accept", 0.5), None);
        assert_eq!(map_inputplumber_event("ui_guide", 1.0), None);
        assert_eq!(map_inputplumber_event("ui_quick", 1.0), None);
    }
}
