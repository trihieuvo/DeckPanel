//! Desktop actions run after the panel surface has closed: KDE virtual
//! keyboard, Spectacle screenshot, and Steam FPS F10 key tap. Fake backend for test flags/tests.

use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, Mutex},
    thread,
};

use deckpanel_ipc::DaemonProxy;

use crate::{quick::COMMAND_TIMEOUT, quick::use_fake_backend, runtime::PostCloseAction};

/// Boundary for post-close desktop actions.
pub trait DesktopActions: Send {
    fn open_virtual_keyboard(&mut self) -> Result<(), String>;
    fn take_screenshot(&mut self) -> Result<(), String>;
    fn toggle_steam_fps(&mut self) -> Result<(), String>;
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

const GLASSKEY_BUS_NAME: &str = "io.github.glasskey.UI1";

/// GlassKey UI session-bus controller (tried first before fcitx5-osk and KWin).
#[zbus::proxy(
    interface = "io.github.glasskey.UI1",
    default_service = "io.github.glasskey.UI1",
    default_path = "/io/github/glasskey/UI"
)]
trait GlassKeyUi {
    fn toggle(&self) -> zbus::Result<()>;
}

/// fcitx5-osk draws its own window and ignores KWin's forceActivate, so ask it before KWin.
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

fn is_executable_file(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        path.metadata()
            .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

fn find_binary_in(exe_dir: Option<&Path>, path_var: Option<&OsStr>, name: &str) -> Option<PathBuf> {
    if let Some(dir) = exe_dir {
        let candidate = dir.join(name);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    if let Some(paths) = path_var {
        for dir in std::env::split_paths(paths) {
            let candidate = dir.join(name);
            if is_executable_file(&candidate) {
                return Some(candidate);
            }
        }
    }
    None
}

fn glasskey_binary_path() -> Option<PathBuf> {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf));
    let path_var = std::env::var_os("PATH");
    find_binary_in(exe_dir.as_deref(), path_var.as_deref(), "glasskey-ui")
}

fn spawn_glasskey_toggle(bin: &Path) -> std::io::Result<()> {
    let mut child = Command::new(bin)
        .arg("--toggle")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

impl DesktopActions for KdeDesktopActions {
    fn open_virtual_keyboard(&mut self) -> Result<(), String> {
        let conn = Self::session_bus()?;
        zbus::block_on(async {
            let glasskey_owned = match zbus::fdo::DBusProxy::new(&conn).await {
                Ok(bus) => match zbus::names::BusName::try_from(GLASSKEY_BUS_NAME) {
                    Ok(name) => bus.name_has_owner(name).await.unwrap_or(false),
                    Err(_) => false,
                },
                Err(_) => false,
            };
            if glasskey_owned {
                if let Ok(gk) = GlassKeyUiProxy::new(&conn).await
                    && gk.toggle().await.is_ok()
                {
                    return Ok(());
                }
            } else if let Some(bin) = glasskey_binary_path()
                && spawn_glasskey_toggle(&bin).is_ok()
            {
                return Ok(());
            }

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

    fn toggle_steam_fps(&mut self) -> Result<(), String> {
        zbus::block_on(async {
            let conn = zbus::connection::Builder::system()
                .method_timeout(COMMAND_TIMEOUT)
                .build()
                .await
                .map_err(|error| format!("system bus: {error}"))?;
            let proxy = DaemonProxy::new(&conn)
                .await
                .map_err(|error| format!("deckpaneld: {error}"))?;
            proxy
                .send_key("f10")
                .await
                .map_err(|error| format!("send f10: {error}"))
        })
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

    fn toggle_steam_fps(&mut self) -> Result<(), String> {
        self.record(PostCloseAction::ToggleSteamFps)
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
        PostCloseAction::ToggleSteamFps => actions.toggle_steam_fps(),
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
        fake.toggle_steam_fps().unwrap();
        assert_eq!(
            fake.actions(),
            vec![
                PostCloseAction::VirtualKeyboard,
                PostCloseAction::Screenshot,
                PostCloseAction::ToggleSteamFps,
            ]
        );

        fake.fail("virtual keyboard unavailable");
        let error = fake.open_virtual_keyboard().unwrap_err();
        assert!(error.contains("unavailable"));
        assert_eq!(fake.actions().len(), 3);
    }
}
