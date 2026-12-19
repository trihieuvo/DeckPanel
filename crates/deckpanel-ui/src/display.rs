//! Display mode refresh rate and VRR control via KDE's `kscreen-doctor`.
//!
//! Only modes that already exist for the current output and resolution are
//! selected; no custom mode is ever created. The fake backend is selected for
//! `--session-bus`, a non-`/sys` `--sysfs-root` and tests.

use std::{
    process::Command,
    sync::{Arc, Mutex},
};

use crate::{quick::COMMAND_TIMEOUT, quick::system::command_with_timeout, screen::is_builtin};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VrrPolicy {
    Never,
    Automatic,
    Always,
}

impl VrrPolicy {
    pub const ALL: [Self; 3] = [Self::Never, Self::Automatic, Self::Always];

    pub fn as_kde(self) -> &'static str {
        match self {
            Self::Never => "never",
            Self::Automatic => "automatic",
            Self::Always => "always",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Never => "Tắt",
            Self::Automatic => "Tự động",
            Self::Always => "Luôn bật",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct DisplayState {
    /// False when `kscreen-doctor` is missing/failed or no output was found.
    pub available: bool,
    pub output: String,
    pub resolution: String,
    pub current_hz: Option<f32>,
    pub can_60: bool,
    pub can_120: bool,
    pub vrr_supported: bool,
    /// Current VRR policy; `None` when unsupported or unknown.
    pub vrr: Option<VrrPolicy>,
}

impl DisplayState {
    pub fn hz_available(&self, hz: u32) -> bool {
        match hz {
            60 => self.can_60,
            120 => self.can_120,
            _ => false,
        }
    }

    pub fn is_current_hz(&self, hz: u32) -> bool {
        let Some(current) = self.current_hz else {
            return false;
        };
        match hz {
            60 => (58.5..=61.5).contains(&current),
            120 => (118.5..=121.5).contains(&current),
            _ => false,
        }
    }
}

/// Hardware boundary for refresh rate and VRR controls.
pub trait DisplayBackend: Send {
    fn state(&mut self) -> DisplayState;
    fn set_refresh_rate(&mut self, hz: u32) -> Result<(), String>;
    fn set_vrr(&mut self, policy: VrrPolicy) -> Result<(), String>;
}

#[derive(Debug, Clone, Default)]
struct Mode {
    id: u32,
    width: u32,
    height: u32,
    hz: f32,
    current: bool,
}

#[derive(Debug, Clone, Default)]
struct Output {
    name: String,
    enabled: bool,
    connected: bool,
    modes: Vec<Mode>,
    vrr: Option<VrrPolicy>,
}

impl Output {
    fn current_mode(&self) -> Option<&Mode> {
        self.modes.iter().find(|mode| mode.current)
    }
}

fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for next in chars.by_ref() {
                    if next.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
            continue;
        }
        out.push(ch);
    }
    out
}

fn parse_hz(text: &str) -> Option<f32> {
    text.parse::<f32>().ok().filter(|hz| hz.is_finite() && *hz > 0.0)
}

fn parse_outputs(output: &str) -> Vec<Output> {
    let clean = strip_ansi(output);
    let mut outputs: Vec<Output> = Vec::new();
    for raw in clean.lines() {
        let line = raw.trim();
        if let Some(rest) = line.strip_prefix("Output:") {
            let mut tokens = rest.split_whitespace();
            let Some(first) = tokens.next() else {
                continue;
            };
            let name = if first.chars().all(|ch| ch.is_ascii_digit()) {
                match tokens.next() {
                    Some(name) => name.to_owned(),
                    None => continue,
                }
            } else {
                first.to_owned()
            };
            outputs.push(Output {
                name,
                ..Output::default()
            });
            continue;
        }
        let Some(current) = outputs.last_mut() else {
            continue;
        };
        if line == "enabled" {
            current.enabled = true;
        } else if line == "connected" {
            current.connected = true;
        } else if let Some(rest) = line.strip_prefix("Modes:") {
            for token in rest.split_whitespace() {
                let is_current = token.contains('*');
                let token = token.trim_end_matches(['*', '!']);
                let Some((id, rest)) = token.split_once(':') else {
                    continue;
                };
                let Some((resolution, hz)) = rest.split_once('@') else {
                    continue;
                };
                let Some((width, height)) = resolution.split_once('x') else {
                    continue;
                };
                let (Ok(id), Ok(width), Ok(height), Some(hz)) = (
                    id.parse::<u32>(),
                    width.parse::<u32>(),
                    height.parse::<u32>(),
                    parse_hz(hz),
                ) else {
                    continue;
                };
                current.modes.push(Mode {
                    id,
                    width,
                    height,
                    hz,
                    current: is_current,
                });
            }
        } else if let Some(rest) = line.strip_prefix("Vrr:") {
            current.vrr = match rest.trim().to_ascii_lowercase().as_str() {
                "never" => Some(VrrPolicy::Never),
                "automatic" => Some(VrrPolicy::Automatic),
                "always" => Some(VrrPolicy::Always),
                _ => None,
            };
        }
    }
    outputs
}

fn choose_output<'a>(outputs: &'a [Output], preferred: Option<&str>) -> Option<&'a Output> {
    // Only an enabled output with an actual current mode is usable; a docked
    // handheld may leave the built-in eDP present but disabled.
    let eligible = || {
        outputs
            .iter()
            .filter(|output| output.enabled && output.current_mode().is_some())
    };
    if let Some(name) = preferred
        && let Some(output) = eligible().find(|output| output.name == name)
    {
        return Some(output);
    }
    eligible()
        .find(|output| is_builtin(&output.name))
        .or_else(|| eligible().next())
}

fn hz_range(hz: u32) -> Option<(f32, f32)> {
    match hz {
        60 => Some((58.5, 61.5)),
        120 => Some((118.5, 121.5)),
        _ => None,
    }
}

fn mode_for_hz(output: &Output, hz: u32) -> Option<&Mode> {
    let current = output.current_mode()?;
    let (lo, hi) = hz_range(hz)?;
    output
        .modes
        .iter()
        .filter(|mode| {
            mode.width == current.width && mode.height == current.height && (lo..=hi).contains(&mode.hz)
        })
        .min_by(|a, b| {
            let target = (lo + hi) / 2.0;
            (a.hz - target).abs().total_cmp(&(b.hz - target).abs())
        })
}

fn state_for_output(selected: &Output) -> DisplayState {
    let Some(current) = selected.current_mode() else {
        return DisplayState {
            available: true,
            output: selected.name.clone(),
            ..DisplayState::default()
        };
    };
    DisplayState {
        available: true,
        output: selected.name.clone(),
        resolution: format!("{}x{}", current.width, current.height),
        current_hz: Some(current.hz),
        can_60: mode_for_hz(selected, 60).is_some(),
        can_120: mode_for_hz(selected, 120).is_some(),
        vrr_supported: selected.vrr.is_some(),
        vrr: selected.vrr,
    }
}

#[cfg(test)]
pub fn parse_display_state(output: &str, preferred: Option<&str>) -> DisplayState {
    let outputs = parse_outputs(output);
    match choose_output(&outputs, preferred) {
        Some(selected) => state_for_output(selected),
        None => DisplayState::default(),
    }
}

#[derive(Debug, Clone, Default)]
pub struct KScreenBackend {
    preferred: Option<String>,
}

impl KScreenBackend {
    pub fn new(preferred: Option<String>) -> Self {
        Self { preferred }
    }

    fn read_outputs(&self) -> Result<Vec<Output>, String> {
        let mut command = Command::new("kscreen-doctor");
        command
            .arg("-o")
            .env("LC_ALL", "C")
            .env("NO_COLOR", "1");
        let output = command_with_timeout(command, COMMAND_TIMEOUT)?;
        if !output.status.success() {
            return Err(format!("kscreen-doctor: {}", output.stderr.trim()));
        }
        Ok(parse_outputs(&output.stdout))
    }

    fn run_kscreen(&self, arg: String) -> Result<(), String> {
        let mut command = Command::new("kscreen-doctor");
        command
            .arg(&arg)
            .env("LC_ALL", "C")
            .env("NO_COLOR", "1");
        let output = command_with_timeout(command, COMMAND_TIMEOUT)?;
        if output.status.success() {
            Ok(())
        } else {
            let detail = if output.stderr.trim().is_empty() {
                output.stdout.trim()
            } else {
                output.stderr.trim()
            };
            Err(format!("kscreen-doctor {arg}: {detail}"))
        }
    }
}

impl DisplayBackend for KScreenBackend {
    fn state(&mut self) -> DisplayState {
        match self.read_outputs() {
            Ok(outputs) => match choose_output(&outputs, self.preferred.as_deref()) {
                Some(output) => state_for_output(output),
                None => DisplayState::default(),
            },
            Err(_) => DisplayState::default(),
        }
    }

    fn set_refresh_rate(&mut self, hz: u32) -> Result<(), String> {
        let outputs = self.read_outputs()?;
        let output = choose_output(&outputs, self.preferred.as_deref())
            .ok_or_else(|| "không tìm thấy màn hình".to_owned())?;
        let mode = mode_for_hz(output, hz).ok_or_else(|| {
            format!(
                "{} không có mode {} Hz cho độ phân giải hiện tại",
                output.name, hz
            )
        })?;
        self.run_kscreen(format!("output.{}.mode.{}", output.name, mode.id))
    }

    fn set_vrr(&mut self, policy: VrrPolicy) -> Result<(), String> {
        let outputs = self.read_outputs()?;
        let output = choose_output(&outputs, self.preferred.as_deref())
            .ok_or_else(|| "không tìm thấy màn hình".to_owned())?;
        if output.vrr.is_none() {
            return Err(format!("{} không hỗ trợ VRR", output.name));
        }
        self.run_kscreen(format!(
            "output.{}.vrrpolicy.{}",
            output.name,
            policy.as_kde()
        ))
    }
}

#[derive(Clone)]
pub struct FakeDisplayBackend {
    state: Arc<Mutex<DisplayState>>,
    writes: Arc<Mutex<Vec<String>>>,
    fail_refresh: Arc<Mutex<Option<String>>>,
    fail_vrr: Arc<Mutex<Option<String>>>,
}

impl Default for FakeDisplayBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl FakeDisplayBackend {
    pub fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(DisplayState {
                available: true,
                output: "eDP-1".into(),
                resolution: "1600x900".into(),
                current_hz: Some(119.95),
                can_60: true,
                can_120: true,
                vrr_supported: true,
                vrr: Some(VrrPolicy::Automatic),
            })),
            writes: Arc::new(Mutex::new(Vec::new())),
            fail_refresh: Arc::new(Mutex::new(None)),
            fail_vrr: Arc::new(Mutex::new(None)),
        }
    }

    pub fn snapshot(&self) -> DisplayState {
        self.state.lock().expect("display state poisoned").clone()
    }

    #[cfg(test)]
    pub fn set_state(&self, state: DisplayState) {
        *self.state.lock().expect("display state poisoned") = state;
    }

    #[cfg(test)]
    pub fn writes(&self) -> Vec<String> {
        self.writes.lock().expect("display writes poisoned").clone()
    }

    #[cfg(test)]
    pub fn fail_refresh(&self, error: &str) {
        *self.fail_refresh.lock().expect("display fail poisoned") = Some(error.to_owned());
    }

    #[cfg(test)]
    pub fn fail_vrr(&self, error: &str) {
        *self.fail_vrr.lock().expect("display fail poisoned") = Some(error.to_owned());
    }

    fn record(&self, write: String) {
        self.writes
            .lock()
            .expect("display writes poisoned")
            .push(write);
    }
}

impl DisplayBackend for FakeDisplayBackend {
    fn state(&mut self) -> DisplayState {
        self.snapshot()
    }

    fn set_refresh_rate(&mut self, hz: u32) -> Result<(), String> {
        if let Some(error) = self.fail_refresh.lock().expect("display fail poisoned").clone() {
            return Err(error);
        }
        let mut state = self.state.lock().expect("display state poisoned");
        if !state.available || !state.hz_available(hz) {
            return Err(format!("không có mode {hz} Hz"));
        }
        state.current_hz = Some(hz as f32);
        drop(state);
        self.record(format!("refresh:{hz}"));
        Ok(())
    }

    fn set_vrr(&mut self, policy: VrrPolicy) -> Result<(), String> {
        if let Some(error) = self.fail_vrr.lock().expect("display fail poisoned").clone() {
            return Err(error);
        }
        let mut state = self.state.lock().expect("display state poisoned");
        if !state.available || !state.vrr_supported {
            return Err("VRR không hỗ trợ".into());
        }
        state.vrr = Some(policy);
        drop(state);
        self.record(format!("vrr:{}", policy.as_kde()));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "\x1b[01;32mOutput: \x1b[0;0m1 DP-2 caed536d-2303-4a6e-85ef-7fd52f2972ff
\t\x1b[01;32menabled\x1b[0;0m
\t\x1b[01;32mconnected\x1b[0;0m
\t\x1b[01;33mpriority 2\x1b[0;0m
\t\x1b[01;33mDisplayPort\x1b[0;0m
\t\x1b[01;34mModes: \x1b[0;0m 1:\x1b[01;32m2160x1440@60.00*\x1b[0;0m!  10:1680x1050@59.95  11:1600x900@60.00  2:1920x1080@60.00
\t\x1b[01;33mCustom modes:\x1b[0;0m None
\t\x1b[01;33mVrr: \x1b[0;0mincapable
\x1b[01;32mOutput: \x1b[0;0m2 eDP-1 11fe0479-c04f-457c-8c39-ffe30db47baf
\t\x1b[01;32menabled\x1b[0;0m
\t\x1b[01;32mconnected\x1b[0;0m
\t\x1b[01;33mpriority 1\x1b[0;0m
\t\x1b[01;33mPanel\x1b[0;0m
\t\x1b[01;34mModes: \x1b[0;0m 27:1920x1080@120.00!  28:1920x1080@60.00  35:1600x900@59.95  36:\x1b[01;32m1600x900@119.95*\x1b[0;0m  37:1368x768@59.88  38:1368x768@119.83  40:1280x720@119.86
\t\x1b[01;33mCustom modes:\x1b[0;0m None
\t\x1b[01;33mVrr: \x1b[0;0mAutomatic
";

    #[test]
    fn parses_real_kscreen_output_and_prefers_builtin_panel() {
        let state = parse_display_state(SAMPLE, None);
        assert!(state.available);
        assert_eq!(state.output, "eDP-1");
        assert_eq!(state.resolution, "1600x900");
        assert_eq!(state.current_hz, Some(119.95));
        assert!(state.can_60);
        assert!(state.can_120);
        assert!(state.vrr_supported);
        assert_eq!(state.vrr, Some(VrrPolicy::Automatic));
        assert!(state.is_current_hz(120));
        assert!(!state.is_current_hz(60));
    }

    #[test]
    fn external_output_vrr_incapable_and_named_selection() {
        let state = parse_display_state(SAMPLE, Some("DP-2"));
        assert_eq!(state.output, "DP-2");
        assert_eq!(state.resolution, "2160x1440");
        assert_eq!(state.current_hz, Some(60.0));
        assert!(!state.can_120);
        assert!(!state.vrr_supported);
        assert_eq!(state.vrr, None);
    }

    #[test]
    fn mode_selection_keeps_the_current_resolution() {
        let outputs = parse_outputs(SAMPLE);
        let edp = choose_output(&outputs, None).unwrap();
        assert_eq!(edp.name, "eDP-1");
        assert_eq!(mode_for_hz(edp, 120).unwrap().id, 36);
        let sixty = mode_for_hz(edp, 60).unwrap();
        assert_eq!(sixty.id, 35);
        assert_eq!((sixty.width, sixty.height), (1600, 900));
        let external = choose_output(&outputs, Some("DP-2")).unwrap();
        assert!(mode_for_hz(external, 120).is_none());
        assert_eq!(mode_for_hz(external, 60).unwrap().id, 1);
    }

    #[test]
    fn fake_display_backend_changes_state_and_reports_errors() {
        let mut fake = FakeDisplayBackend::new();
        let initial = fake.snapshot();
        assert_eq!(initial.resolution, "1600x900");
        fake.set_refresh_rate(60).unwrap();
        assert_eq!(fake.snapshot().resolution, "1600x900");
        assert!(fake.snapshot().is_current_hz(60));
        fake.set_vrr(VrrPolicy::Always).unwrap();
        assert_eq!(fake.snapshot().vrr, Some(VrrPolicy::Always));
        assert_eq!(fake.writes(), vec!["refresh:60", "vrr:always"]);

        fake.set_state(DisplayState {
            available: true,
            output: "DP-2".into(),
            resolution: "2160x1440".into(),
            current_hz: Some(60.0),
            can_60: true,
            can_120: false,
            vrr_supported: false,
            vrr: None,
        });
        assert!(fake.set_refresh_rate(120).is_err());
        assert!(fake.set_vrr(VrrPolicy::Automatic).is_err());

        let mut failing = FakeDisplayBackend::new();
        failing.fail_refresh("mode bận");
        assert_eq!(failing.set_refresh_rate(60).unwrap_err(), "mode bận");
    }

    #[test]
    fn docked_disabled_edp_is_ignored_and_current_mode_never_falls_back() {
        let sample = "\
Output: 1 DP-2 dock
\tenabled
\tconnected
\tModes: 1:1920x1080@60.00*  2:1920x1080@120.00
Output: 2 eDP-1 panel
\tconnected
\tModes: 27:1920x1080@120.00  36:1600x900@119.95
";
        let outputs = parse_outputs(sample);
        let edp = outputs.iter().find(|o| o.name == "eDP-1").unwrap();
        assert!(edp.current_mode().is_none());
        assert_eq!(choose_output(&outputs, None).unwrap().name, "DP-2");
        // Even preferring the disabled panel cannot select it.
        assert_eq!(choose_output(&outputs, Some("eDP-1")).unwrap().name, "DP-2");
        let state = parse_display_state(sample, None);
        assert_eq!(state.output, "DP-2");
        assert_eq!(state.resolution, "1920x1080");
        assert_eq!(state.current_hz, Some(60.0));
    }

    #[test]
    fn no_enabled_current_output_is_unavailable() {
        let sample = "\
Output: 2 eDP-1 panel
\tconnected
\tModes: 27:1920x1080@120.00
";
        assert!(choose_output(&parse_outputs(sample), None).is_none());
        assert_eq!(parse_display_state(sample, None), DisplayState::default());
    }

    #[test]
    fn missing_kscreen_or_bad_output_is_unavailable() {
        let state = parse_display_state("", None);
        assert!(!state.available);
        assert!(!state.can_60);
        assert!(!state.can_120);
    }
}
