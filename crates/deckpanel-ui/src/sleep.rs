//! Watch logind's `PrepareForSleep` signal on the real system bus so the panel
//! surface leaves the screen before the machine suspends.

use std::path::Path;

/// Only listen on a real system bus setup, never in `--session-bus` tests or
/// against a fake sysfs root.
pub fn should_watch(use_session_bus: bool, sysfs_root: &Path) -> bool {
    !use_session_bus && sysfs_root == Path::new(crate::runtime::DEFAULT_SYSFS_ROOT)
}

pub fn prepare_for_sleep_rule() -> zbus::Result<zbus::MatchRule<'static>> {
    zbus::MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender("org.freedesktop.login1")
        .interface("org.freedesktop.login1.Manager")
        .member("PrepareForSleep")
        .path("/org/freedesktop/login1")
        .build()
}

/// `true` when logind is about to suspend (`PrepareForSleep(true)`).
pub fn is_sleep_start(message: &zbus::Message) -> bool {
    message.body().deserialize::<bool>().unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn watches_only_real_system_setup() {
        assert!(should_watch(false, Path::new("/sys")));
        assert!(!should_watch(true, Path::new("/sys")));
        assert!(!should_watch(false, Path::new("/tmp/fake-sys")));
        assert!(!should_watch(true, Path::new("/tmp/fake-sys")));
    }

    #[test]
    fn subscribes_to_logind_prepare_for_sleep_without_polling() {
        let rule = prepare_for_sleep_rule().unwrap();
        assert_eq!(rule.msg_type(), Some(zbus::message::Type::Signal));
        assert_eq!(rule.sender().unwrap().as_str(), "org.freedesktop.login1");
        assert_eq!(
            rule.interface().unwrap().as_str(),
            "org.freedesktop.login1.Manager"
        );
        assert_eq!(rule.member().unwrap().as_str(), "PrepareForSleep");
        assert_eq!(
            rule.to_string(),
            "type='signal',sender='org.freedesktop.login1',interface='org.freedesktop.login1.Manager',member='PrepareForSleep',path='/org/freedesktop/login1'"
        );
    }
}
