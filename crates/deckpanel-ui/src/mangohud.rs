//! Toggle MangoHud's `no_display` line in `~/.config/MangoHud/MangoHud.conf`.
//!
//! Every other line is preserved byte-for-byte and writes are atomic
//! (temporary file in the same directory + rename).

use std::{
    fs, io,
    path::{Path, PathBuf},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MangoHudState {
    /// False when GOverlay's config file does not exist.
    pub available: bool,
    /// True when MangoHud is allowed to draw (`no_display` is absent).
    pub visible: bool,
}

impl Default for MangoHudState {
    fn default() -> Self {
        Self {
            available: false,
            visible: true,
        }
    }
}

fn line_is_no_display(line: &str) -> bool {
    let without_newline = line.trim_end_matches(['\r', '\n']);
    let without_comment = without_newline
        .split('#')
        .next()
        .unwrap_or("")
        .trim();
    without_comment == "no_display"
}

/// True when the config has an active `no_display` line.
pub fn has_no_display(content: &str) -> bool {
    content.lines().any(line_is_no_display)
}

/// Adds or removes `no_display` while keeping every other line intact.
pub fn updated_config(content: &str, visible: bool) -> String {
    if !visible {
        if has_no_display(content) {
            return content.to_owned();
        }
        let newline = if content.contains("\r\n") { "\r\n" } else { "\n" };
        let mut out = content.to_owned();
        if !out.is_empty() && !out.ends_with('\n') {
            out.push_str(newline);
        }
        out.push_str("no_display");
        out.push_str(newline);
        return out;
    }
    let mut out = String::with_capacity(content.len());
    for line in content.split_inclusive('\n') {
        if line_is_no_display(line) {
            continue;
        }
        out.push_str(line);
    }
    out
}

pub fn config_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").filter(|value| !value.is_empty())?;
    Some(
        PathBuf::from(home)
            .join(".config")
            .join("MangoHud")
            .join("MangoHud.conf"),
    )
}

pub fn state_at(path: &Path) -> MangoHudState {
    match fs::read_to_string(path) {
        Ok(content) => MangoHudState {
            available: true,
            visible: !has_no_display(&content),
        },
        Err(_) => MangoHudState::default(),
    }
}

pub fn set_visible_at(path: &Path, visible: bool) -> Result<(), String> {
    let content = fs::read_to_string(path)
        .map_err(|err| format!("failed to read {}: {err}", path.display()))?;
    let updated = updated_config(&content, visible);
    if updated == content {
        return Ok(());
    }
    write_atomic(path, &updated)
        .map_err(|err| format!("failed to write {}: {err}", path.display()))
}

fn write_atomic(path: &Path, content: &str) -> io::Result<()> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("MangoHud.conf");
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = parent.join(format!(
        ".{file_name}.tmp.{}.{unique}",
        std::process::id()
    ));
    let permissions = fs::metadata(path).ok().map(|meta| meta.permissions());
    let result = (|| {
        use io::Write;
        let mut file = fs::File::create(&tmp)?;
        file.write_all(content.as_bytes())?;
        if let Some(permissions) = permissions {
            fs::set_permissions(&tmp, permissions)?;
        }
        file.sync_all()?;
        fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adds_and_removes_no_display_without_touching_other_lines() {
        let original = "# created by GOverlay\nfps_limit=60\ngpu_stats\n\n";
        let hidden = updated_config(original, false);
        assert_eq!(
            hidden,
            "# created by GOverlay\nfps_limit=60\ngpu_stats\n\nno_display\n"
        );
        assert!(has_no_display(&hidden));
        assert_eq!(updated_config(&hidden, false), hidden);

        let visible = updated_config(&hidden, true);
        assert_eq!(visible, original);
        assert!(!has_no_display(&visible));
        assert_eq!(updated_config(&visible, true), visible);

        // Remove every active no_display line, but keep comments mentioning it.
        let mixed = "fps_limit=60\nno_display\n# no_display\ngpu_stats\n  no_display  # temp\n";
        let cleaned = updated_config(mixed, true);
        assert_eq!(cleaned, "fps_limit=60\n# no_display\ngpu_stats\n");
    }

    #[test]
    fn handles_missing_trailing_newline_and_empty_file() {
        let no_newline = "fps_limit=60";
        assert_eq!(
            updated_config(no_newline, false),
            "fps_limit=60\nno_display\n"
        );
        assert_eq!(updated_config("", false), "no_display\n");
        assert_eq!(updated_config("no_display\n", true), "");
        let crlf = "fps_limit=60\r\n";
        assert_eq!(
            updated_config(crlf, false),
            "fps_limit=60\r\nno_display\r\n"
        );
    }

    #[test]
    fn toggles_file_atomically_and_preserves_other_content() {
        let dir = std::env::temp_dir().join(format!(
            "deckpanel-mangohud-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("MangoHud.conf");
        let original = "# GOverlay\nfps_limit=60\ngpu_stats\n";
        fs::write(&path, original).unwrap();
        let state = state_at(&path);
        assert_eq!(
            state,
            MangoHudState {
                available: true,
                visible: true
            }
        );
        set_visible_at(&path, false).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), format!("{original}no_display\n"));
        assert!(!state_at(&path).visible);
        set_visible_at(&path, true).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
        assert!(state_at(&path).visible);
        // No temporary files left behind.
        let leftovers: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|entry| entry.file_name() != "MangoHud.conf")
            .collect();
        assert!(leftovers.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_file_is_unavailable_and_cannot_be_written() {
        let root = std::env::temp_dir().join(format!(
            "deckpanel-mangohud-missing-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let path = root.join("MangoHud.conf");
        assert_eq!(
            state_at(&path),
            MangoHudState {
                available: false,
                visible: true
            }
        );
        assert!(set_visible_at(&path, false).is_err());
        assert!(!path.exists());
    }
}
