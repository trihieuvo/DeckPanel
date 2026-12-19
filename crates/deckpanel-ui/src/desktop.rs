//! Desktop actions run after the panel surface has closed: KDE virtual
//! keyboard and Spectacle screenshot. Fake backend for test flags/tests.

use std::{process::{Command, Stdio}, sync::{Arc, Mutex}};

use crate::{quick::COMMAND_TIMEOUT, quick::use_fake_backend, runtime::PostCloseAction};

/// Boundary for post-close desktop actions.
pub trait DesktopActions: Send {
    fn open_virtual_keyboard(&mut self) -> Result<(), String>;
    fn take_screenshot(&mut self) -> Result<(), String>;
}

#[derive(Default)]
pub struct KdeDesktopActions;

impl KdeDesktopActions {
    pub fn new() -> Self {
        Self
    }

    fn session_bus() -> Result<zbus::Connection, String> {
        zbus::block_on(async {
            zbus::connection::Builder::session()
                .method_timeout(COMMAND_TIMEOUT)
                .build()
                .await
        })
        .map_err(|error| format!("session bus: {error}"))
    }
}

/// fcitx5-osk draws its own window and ignores KWin's forceActivate, so ask it first.
#[zbus::proxy(
    interface = "io.github.trihieuvo.Fcitx5OskCustom.Controller1",
    default_service = "io.github.trihieuvo.Fcitx5OskCustom",
    default_path = "/io/github/trihieuvo/Fcitx5OskCustom/Controller"
)]
trait FcitxOsk {
    fn force_show(&self) -> zbus::Result<()>;
}

#[zbus::proxy(
    interface = "org.kde.kwin.VirtualKeyboard",
    default_service = "org.kde.KWin",
    default_path = "/VirtualKeyboard"
)]
trait VirtualKeyboard {
    // KWin's VirtualKeyboard interface uses camelCase member names.
    #[zbus(property, name = "available")]
    fn available(&self) -> zbus::Result<bool>;
    #[zbus(property, name = "active")]
    fn active(&self) -> zbus::Result<bool>;
    #[zbus(property, name = "active")]
    fn set_active(&self, active: bool) -> zbus::Result<()>;
    #[zbus(name = "forceActivate")]
    fn force_activate(&self) -> zbus::Result<()>;
}

impl DesktopActions for KdeDesktopActions {
    fn open_virtual_keyboard(&mut self) -> Result<(), String> {
        let conn = Self::session_bus()?;
        zbus::block_on(async {
            if let Ok(osk) = FcitxOskProxy::new(&conn).await
                && osk.force_show().await.is_ok()
            {
                return Ok(());
            }
            let keyboard = VirtualKeyboardProxy::builder(&conn)
                .cache_properties(zbus::proxy::CacheProperties::No)
                .build()
                .await
                .map_err(|error| format!("virtual keyboard: {error}"))?;
            if !keyboard
                .available()
                .await
                .map_err(|error| format!("virtual keyboard: {error}"))?
            {
                return Err("virtual keyboard unavailable".into());
            }
            if !keyboard
                .active()
                .await
                .map_err(|error| format!("virtual keyboard: {error}"))?
            {
                keyboard
                    .set_active(true)
                    .await
                    .map_err(|error| format!("virtual keyboard: {error}"))?;
            }
            keyboard
                .force_activate()
                .await
                .map_err(|error| format!("virtual keyboard: {error}"))
        })
    }

    fn take_screenshot(&mut self) -> Result<(), String> {
        Command::new("spectacle")
            .args(["--background", "--current"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map(|_| ())
            .map_err(|error| format!("spectacle: {error}"))
    }
}

#[derive(Clone, Default)]
pub struct FakeDesktopActions {
    actions: Arc<Mutex<Vec<PostCloseAction>>>,
    fail: Arc<Mutex<Option<String>>>,
}

impl FakeDesktopActions {
    pub fn new() -> Self {
        Self::default()
    }

    #[cfg(test)]
    pub fn actions(&self) -> Vec<PostCloseAction> {
        self.actions.lock().expect("desktop actions poisoned").clone()
    }

    #[cfg(test)]
    pub fn fail(&self, error: &str) {
        *self.fail.lock().expect("desktop fail poisoned") = Some(error.to_owned());
    }

    fn record(&self, action: PostCloseAction) -> Result<(), String> {
        if let Some(error) = self.fail.lock().expect("desktop fail poisoned").clone() {
            return Err(error);
        }
        self.actions
            .lock()
            .expect("desktop actions poisoned")
            .push(action);
        Ok(())
    }
}

impl DesktopActions for FakeDesktopActions {
    fn open_virtual_keyboard(&mut self) -> Result<(), String> {
        self.record(PostCloseAction::VirtualKeyboard)
    }

    fn take_screenshot(&mut self) -> Result<(), String> {
        self.record(PostCloseAction::Screenshot)
    }
}

/// Selects the fake actions for `--session-bus`, a non-`/sys` root or tests.
pub fn backend_for(use_session_bus: bool, sysfs_root: &std::path::Path) -> Box<dyn DesktopActions> {
    if use_fake_backend(use_session_bus, sysfs_root) {
        Box::new(FakeDesktopActions::new())
    } else {
        Box::new(KdeDesktopActions::new())
    }
}

pub fn run(action: PostCloseAction, actions: &mut dyn DesktopActions) -> Result<(), String> {
    match action {
        PostCloseAction::VirtualKeyboard => actions.open_virtual_keyboard(),
        PostCloseAction::Screenshot => actions.take_screenshot(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn virtual_keyboard_proxy_uses_kwin_camel_case_names() {
        // KWin introspected with `busctl --user introspect org.kde.KWin
        // /VirtualKeyboard` exposes `available`, `active`, `forceActivate`
        // (camelCase), not zbus's default PascalCase conversion.
        let source = include_str!("desktop.rs");
        let production = source
            .split("#[cfg(test)]")
            .next()
            .expect("production section");
        assert!(production.contains("interface = \"org.kde.kwin.VirtualKeyboard\""));
        assert!(production.contains("name = \"available\""));
        assert!(production.contains("name = \"active\""));
        assert!(production.contains("name = \"forceActivate\""));
        assert_eq!(2, production.matches("name = \"active\"").count());
    }

    #[test]
    fn fake_desktop_records_actions_without_touching_desktop() {
        let mut fake = FakeDesktopActions::new();
        fake.open_virtual_keyboard().unwrap();
        fake.take_screenshot().unwrap();
        assert_eq!(
            fake.actions(),
            vec![PostCloseAction::VirtualKeyboard, PostCloseAction::Screenshot]
        );

        fake.fail("virtual keyboard unavailable");
        let error = fake.open_virtual_keyboard().unwrap_err();
        assert!(error.contains("unavailable"));
        assert_eq!(fake.actions().len(), 2);
    }
}
