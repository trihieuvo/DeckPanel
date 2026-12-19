//! Which monitor the panel opens on. The choice is a per-user preference kept
//! in `~/.config/deckpanel/screen`; connected monitors come from DRM sysfs, whose
//! connector names (`eDP-1`, `DP-2`) match the compositor's output names.

use std::{fs, io, path::Path, path::PathBuf};

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ScreenPref {
    /// The built-in display of the handheld.
    #[default]
    Handheld,
    /// Whichever monitor the compositor considers active.
    Active,
    Named(String),
}

impl ScreenPref {
    pub fn parse(text: &str) -> Self {
        match text.trim() {
            "" | "handheld" => Self::Handheld,
            "active" => Self::Active,
            name => Self::Named(name.to_owned()),
        }
    }

    pub fn as_str(&self) -> &str {
        match self {
            Self::Handheld => "handheld",
            Self::Active => "active",
            Self::Named(name) => name,
        }
    }

    /// Output to open on; `None` leaves the choice to the compositor. A chosen
    /// monitor that is unplugged falls back to the handheld display.
    pub fn target(&self, connectors: &[String]) -> Option<String> {
        let builtin = || connectors.iter().find(|name| is_builtin(name)).cloned();
        match self {
            Self::Handheld => builtin(),
            Self::Active => None,
            Self::Named(name) if connectors.contains(name) => Some(name.clone()),
            Self::Named(_) => builtin(),
        }
    }
}

pub fn is_builtin(connector: &str) -> bool {
    ["eDP", "LVDS", "DSI"]
        .iter()
        .any(|kind| connector.starts_with(kind))
}

/// Names of the connected monitors under `<sysfs>/class/drm`, sorted.
pub fn connectors(sysfs_root: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(sysfs_root.join("class/drm")) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .flatten()
        .filter(|entry| {
            fs::read_to_string(entry.path().join("status")).is_ok_and(|s| s.trim() == "connected")
        })
        .filter_map(|entry| {
            let file = entry.file_name().into_string().ok()?;
            let (_card, name) = file.split_once('-')?;
            Some(name.to_owned())
        })
        .collect();
    names.sort();
    names.dedup();
    names
}

fn config_path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))?;
    Some(base.join("deckpanel/screen"))
}

pub fn load() -> ScreenPref {
    config_path()
        .and_then(|path| fs::read_to_string(path).ok())
        .map(|text| ScreenPref::parse(&text))
        .unwrap_or_default()
}

pub fn save(pref: &ScreenPref) -> io::Result<()> {
    let path = config_path().ok_or_else(|| io::Error::other("config directory not found"))?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, format!("{}\n", pref.as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn outputs(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    #[test]
    fn defaults_to_the_handheld_display() {
        let both = outputs(&["DP-2", "eDP-1"]);
        assert_eq!(
            ScreenPref::parse("").target(&both).as_deref(),
            Some("eDP-1")
        );
        assert_eq!(ScreenPref::parse("active\n").target(&both), None);
        assert_eq!(
            ScreenPref::parse("DP-2").target(&both).as_deref(),
            Some("DP-2")
        );
        // Unplugged monitor: back to the handheld.
        assert_eq!(
            ScreenPref::parse("DP-3").target(&both).as_deref(),
            Some("eDP-1")
        );
    }
}
