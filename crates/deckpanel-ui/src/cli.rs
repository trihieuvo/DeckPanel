//! Command-line flags and display backend selection.

use std::path::PathBuf;

use crate::i18n::Lang;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendChoice {
    Auto,
    LayerShell,
    Floating,
}

impl BackendChoice {
    fn parse(s: &str) -> Result<Self, String> {
        match s {
            "auto" => Ok(Self::Auto),
            "layer-shell" => Ok(Self::LayerShell),
            "floating" => Ok(Self::Floating),
            other => Err(format!(
                "invalid --backend value: {other} (use auto|layer-shell|floating)"
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cli {
    pub backend: BackendChoice,
    pub lang: Option<Lang>,
    pub session_bus: bool,
    pub sysfs_root: Option<PathBuf>,
    pub help: bool,
}

impl Default for Cli {
    fn default() -> Self {
        Self {
            backend: BackendChoice::Auto,
            lang: None,
            session_bus: false,
            sysfs_root: None,
            help: false,
        }
    }
}

impl Cli {
    /// Parses arguments without the program name.
    pub fn parse<I>(args: I) -> Result<Self, String>
    where
        I: IntoIterator<Item = String>,
    {
        let mut cli = Self::default();
        let mut args = args.into_iter();
        while let Some(arg) = args.next() {
            if arg == "--help" || arg == "-h" {
                cli.help = true;
            } else if arg == "--session-bus" {
                cli.session_bus = true;
            } else if arg == "--backend" {
                let value = args
                    .next()
                    .ok_or_else(|| "missing value for --backend".to_owned())?;
                cli.backend = BackendChoice::parse(&value)?;
            } else if let Some(value) = arg.strip_prefix("--backend=") {
                cli.backend = BackendChoice::parse(value)?;
            } else if arg == "--lang" {
                let value = args
                    .next()
                    .ok_or_else(|| "missing value for --lang".to_owned())?;
                cli.lang = Some(Lang::parse(&value)?);
            } else if let Some(value) = arg.strip_prefix("--lang=") {
                cli.lang = Some(Lang::parse(value)?);
            } else if arg == "--sysfs-root" {
                let value = args
                    .next()
                    .ok_or_else(|| "missing path for --sysfs-root".to_owned())?;
                if value.is_empty() {
                    return Err("--sysfs-root is empty".to_owned());
                }
                cli.sysfs_root = Some(PathBuf::from(value));
            } else if let Some(value) = arg.strip_prefix("--sysfs-root=") {
                if value.is_empty() {
                    return Err("--sysfs-root is empty".to_owned());
                }
                cli.sysfs_root = Some(PathBuf::from(value));
            } else {
                return Err(format!("unrecognized argument: {arg}"));
            }
        }
        Ok(cli)
    }
}

pub fn help_text() -> &'static str {
    "deckpanel-ui - floating quick panel for ROG Ally\n\
     \n\
     Usage: deckpanel-ui [--backend auto|layer-shell|floating] [--lang en|vi] [--session-bus] [--sysfs-root <dir>]\n\
     \n\
       --backend auto         layer-shell on Wayland except GNOME, otherwise floating (default)\n\
       --backend layer-shell  always use wlr-layer-shell\n\
       --backend floating     always use a regular window\n\
       --lang en|vi           UI language (default: DECKPANEL_LANG or en; ignores system locale)\n\
       --session-bus          use the session D-Bus instead of the system bus (for testing)\n\
       --sysfs-root <dir>     read telemetry from an alternate sysfs tree (for testing)\n"
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolvedBackend {
    LayerShell,
    Floating,
}

/// `auto` chooses layer-shell on Wayland except GNOME, otherwise a regular window.
pub fn resolve_backend(
    choice: BackendChoice,
    env: &dyn Fn(&str) -> Option<String>,
) -> ResolvedBackend {
    match choice {
        BackendChoice::LayerShell => ResolvedBackend::LayerShell,
        BackendChoice::Floating => ResolvedBackend::Floating,
        BackendChoice::Auto => {
            let wayland = env("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
                || env("XDG_SESSION_TYPE").is_some_and(|v| v.eq_ignore_ascii_case("wayland"));
            let gnome = [
                "XDG_CURRENT_DESKTOP",
                "XDG_SESSION_DESKTOP",
                "DESKTOP_SESSION",
            ]
            .into_iter()
            .any(|key| env(key).is_some_and(|v| v.to_ascii_lowercase().contains("gnome")))
                || env("GNOME_DESKTOP_SESSION_ID").is_some_and(|v| !v.is_empty());
            if wayland && !gnome {
                ResolvedBackend::LayerShell
            } else {
                ResolvedBackend::Floating
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env_from(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> + use<> {
        let map: std::collections::HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        move |key| map.get(key).cloned()
    }

    #[test]
    fn parse_defaults() {
        let cli = Cli::parse(Vec::<String>::new()).unwrap();
        assert_eq!(cli, Cli::default());
    }

    #[test]
    fn parse_all_flags() {
        let cli = Cli::parse(
            [
                "--backend",
                "floating",
                "--lang",
                "vi",
                "--session-bus",
                "--sysfs-root",
                "/tmp/sys",
            ]
            .into_iter()
            .map(str::to_owned),
        )
        .unwrap();
        assert_eq!(cli.backend, BackendChoice::Floating);
        assert_eq!(cli.lang, Some(Lang::Vi));
        assert!(cli.session_bus);
        assert_eq!(cli.sysfs_root, Some(PathBuf::from("/tmp/sys")));
    }

    #[test]
    fn parse_equals_forms() {
        let cli = Cli::parse(
            ["--backend=layer-shell", "--lang=en", "--sysfs-root=/x"]
                .into_iter()
                .map(str::to_owned),
        )
        .unwrap();
        assert_eq!(cli.backend, BackendChoice::LayerShell);
        assert_eq!(cli.lang, Some(Lang::En));
        assert_eq!(cli.sysfs_root, Some(PathBuf::from("/x")));
    }

    #[test]
    fn parse_rejects_bad_values() {
        assert!(Cli::parse(["--backend".to_owned()]).is_err());
        assert!(Cli::parse(["--backend=nope".to_owned()]).is_err());
        assert!(Cli::parse(["--lang".to_owned()]).is_err());
        assert!(Cli::parse(["--lang=fr".to_owned()]).is_err());
        assert!(Cli::parse(["--sysfs-root".to_owned()]).is_err());
        assert!(Cli::parse(["--what".to_owned()]).is_err());
    }

    #[test]
    fn auto_wayland_kde_uses_layer_shell() {
        let env = env_from(&[
            ("WAYLAND_DISPLAY", "wayland-0"),
            ("XDG_CURRENT_DESKTOP", "KDE"),
        ]);
        assert_eq!(
            resolve_backend(BackendChoice::Auto, &env),
            ResolvedBackend::LayerShell
        );
    }

    #[test]
    fn auto_wayland_gnome_uses_floating() {
        let env = env_from(&[
            ("WAYLAND_DISPLAY", "wayland-0"),
            ("XDG_CURRENT_DESKTOP", "ubuntu:GNOME"),
        ]);
        assert_eq!(
            resolve_backend(BackendChoice::Auto, &env),
            ResolvedBackend::Floating
        );
        let env = env_from(&[
            ("XDG_SESSION_TYPE", "wayland"),
            ("GNOME_DESKTOP_SESSION_ID", "this-is-deprecated"),
        ]);
        assert_eq!(
            resolve_backend(BackendChoice::Auto, &env),
            ResolvedBackend::Floating
        );
    }

    #[test]
    fn auto_x11_uses_floating() {
        let env = env_from(&[("XDG_SESSION_TYPE", "x11"), ("XDG_CURRENT_DESKTOP", "KDE")]);
        assert_eq!(
            resolve_backend(BackendChoice::Auto, &env),
            ResolvedBackend::Floating
        );
    }

    #[test]
    fn explicit_choice_overrides_environment() {
        let env = env_from(&[("WAYLAND_DISPLAY", "wayland-0")]);
        assert_eq!(
            resolve_backend(BackendChoice::Floating, &env),
            ResolvedBackend::Floating
        );
        let env = env_from(&[]);
        assert_eq!(
            resolve_backend(BackendChoice::LayerShell, &env),
            ResolvedBackend::LayerShell
        );
    }
}
