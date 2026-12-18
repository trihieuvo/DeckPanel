//! Mapping from InputPlumber D-Bus events to UI navigation.

use crate::state::NavAction;

/// Maps an `InputEvent(event, value)` from `org.shadowblip.Input.DBusDevice`
/// to a navigation action.
///
/// The event names follow the InputPlumber capability names found in
/// `/usr/share/inputplumber/devices/50-rog_ally.yaml` (`Gamepad:Button:DPad*`,
/// `Gamepad:Button:South`, `Gamepad:Button:East`) and the `Gamepad:Button:`
/// prefix embedded in the installed `inputplumber` binary (0.86.1). The exact
/// wire strings have **not** been verified against a live ROG Ally yet; if they
/// differ, only this function needs to change.
///
/// `value` is treated as a press when > 0.5 and released otherwise.
pub fn map_inputplumber_event(event: &str, value: f64) -> Option<NavAction> {
    if value <= 0.5 {
        return None;
    }
    match event {
        "Gamepad:Button:DPadUp" => Some(NavAction::Up),
        "Gamepad:Button:DPadDown" => Some(NavAction::Down),
        "Gamepad:Button:DPadLeft" => Some(NavAction::Left),
        "Gamepad:Button:DPadRight" => Some(NavAction::Right),
        // Xbox-style face buttons: South = A, East = B.
        "Gamepad:Button:South" => Some(NavAction::Enter),
        "Gamepad:Button:East" => Some(NavAction::Close),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_dpad_and_face_buttons_on_press() {
        assert_eq!(
            map_inputplumber_event("Gamepad:Button:DPadUp", 1.0),
            Some(NavAction::Up)
        );
        assert_eq!(
            map_inputplumber_event("Gamepad:Button:DPadDown", 1.0),
            Some(NavAction::Down)
        );
        assert_eq!(
            map_inputplumber_event("Gamepad:Button:DPadLeft", 1.0),
            Some(NavAction::Left)
        );
        assert_eq!(
            map_inputplumber_event("Gamepad:Button:DPadRight", 1.0),
            Some(NavAction::Right)
        );
        assert_eq!(
            map_inputplumber_event("Gamepad:Button:South", 1.0),
            Some(NavAction::Enter)
        );
        assert_eq!(
            map_inputplumber_event("Gamepad:Button:East", 1.0),
            Some(NavAction::Close)
        );
    }

    #[test]
    fn ignores_release_and_unknown_events() {
        assert_eq!(map_inputplumber_event("Gamepad:Button:South", 0.0), None);
        assert_eq!(map_inputplumber_event("Gamepad:Button:South", 0.5), None);
        assert_eq!(map_inputplumber_event("Gamepad:Button:Start", 1.0), None);
        assert_eq!(map_inputplumber_event("Gamepad:Axis:LeftStick", 1.0), None);
    }
}
