//! `deckpanelctl doctor`: read-only diagnostics with a pure evaluation core.

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::mpsc,
    time::Duration,
};

use deckpanel_core::{FirmwareOption, Sysfs};
use deckpanel_ipc::{BUS_NAME, OBJECT_PATH};

const BINARIES: [&str; 4] = [
    "deckpaneld",
    "deckpanelctl",
    "deckpanel-ui",
    "deckpanel-agent",
];

const POLKIT_POLICY: &str = "/usr/share/polkit-1/actions/io.github.deckpanel.policy";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckStatus {
    Ok,
    Warn,
    Error,
}

impl CheckStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Ok => "OK",
            Self::Warn => "WARN",
            Self::Error => "ERROR",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    pub name: &'static str,
    pub status: CheckStatus,
    pub detail: String,
    pub fix: Option<String>,
}

impl Check {
    pub fn render(&self) -> String {
        let one_line = |text: &str| text.replace(['\n', '\r'], " ");
        let mut line = format!(
            "{:<8} {}: {}",
            self.status.label(),
            self.name,
            one_line(&self.detail)
        );
        if let Some(fix) = &self.fix {
            line.push_str(" — fix: ");
            line.push_str(&one_line(fix));
        }
        line
    }
}

/// All observations used by [`evaluate`]. Tests build fake values directly.
#[derive(Debug, Clone)]
pub struct Facts {
    pub daemon_systemd_active: Option<bool>,
    pub daemon_bus_ok: bool,
    pub daemon_bus_error: Option<String>,
    pub agent_user_active: Option<bool>,
    pub inputplumber_bus: Option<bool>,
    pub intercept_mode: Option<u32>,
    pub inputplumber_error: Option<String>,
    pub polkit_policy: Option<String>,
    pub sysfs_tdp: bool,
    pub sysfs_fan_curve: bool,
    pub sysfs_gpu: bool,
    pub sysfs_cpu_boost: bool,
    pub sysfs_backlight: bool,
    pub sysfs_charge_limit: bool,
    pub sysfs_rgb: bool,
    pub sysfs_firmware: bool,
    pub wpctl: bool,
    pub pactl: bool,
    pub kscreen_doctor: bool,
    pub power_profiles_daemon: Option<bool>,
    pub steamos_manager_system: Option<bool>,
    pub steamos_manager_user: Option<bool>,
    pub usr_bin: Vec<String>,
    pub usr_local_bin: Vec<String>,
    pub usr_lib_system_unit: bool,
    pub usr_lib_user_unit: bool,
    pub etc_system_unit: bool,
    pub etc_user_unit: bool,
    pub usr_share_dbus_conf: bool,
    pub etc_dbus_conf: bool,
    pub usr_share_desktop: bool,
    pub usr_local_desktop: bool,
}

impl Default for Facts {
    fn default() -> Self {
        Self {
            daemon_systemd_active: Some(false),
            daemon_bus_ok: false,
            daemon_bus_error: None,
            agent_user_active: Some(false),
            inputplumber_bus: Some(false),
            intercept_mode: None,
            inputplumber_error: None,
            polkit_policy: None,
            sysfs_tdp: false,
            sysfs_fan_curve: false,
            sysfs_gpu: false,
            sysfs_cpu_boost: false,
            sysfs_backlight: false,
            sysfs_charge_limit: false,
            sysfs_rgb: false,
            sysfs_firmware: false,
            wpctl: false,
            pactl: false,
            kscreen_doctor: false,
            power_profiles_daemon: Some(false),
            steamos_manager_system: Some(false),
            steamos_manager_user: Some(false),
            usr_bin: Vec::new(),
            usr_local_bin: Vec::new(),
            usr_lib_system_unit: false,
            usr_lib_user_unit: false,
            etc_system_unit: false,
            etc_user_unit: false,
            usr_share_dbus_conf: false,
            etc_dbus_conf: false,
            usr_share_desktop: false,
            usr_local_desktop: false,
        }
    }
}

fn ok(name: &'static str, detail: impl Into<String>) -> Check {
    Check {
        name,
        status: CheckStatus::Ok,
        detail: detail.into(),
        fix: None,
    }
}

fn warn(name: &'static str, detail: impl Into<String>, fix: impl Into<String>) -> Check {
    Check {
        name,
        status: CheckStatus::Warn,
        detail: detail.into(),
        fix: Some(fix.into()),
    }
}

fn error(name: &'static str, detail: impl Into<String>, fix: impl Into<String>) -> Check {
    Check {
        name,
        status: CheckStatus::Error,
        detail: detail.into(),
        fix: Some(fix.into()),
    }
}

pub fn policy_has_action(xml: &str, action: &str) -> bool {
    xml.contains(&format!("id=\"{action}\"")) || xml.contains(&format!("id='{action}'"))
}

pub fn evaluate(facts: &Facts) -> Vec<Check> {
    let mut checks = Vec::new();

    // 1. Daemon systemd + D-Bus.
    let bus_error = facts
        .daemon_bus_error
        .as_deref()
        .map(|e| format!(" ({e})"))
        .unwrap_or_default();
    match (facts.daemon_systemd_active, facts.daemon_bus_ok) {
        (Some(true), true) => checks.push(ok("deckpaneld", "running and answering D-Bus")),
        (Some(true), false) => checks.push(error(
            "deckpaneld",
            format!("service is running but not answering D-Bus{bus_error}"),
            "journalctl -u deckpaneld -b then: sudo systemctl restart deckpaneld.service",
        )),
        (Some(false), true) => checks.push(warn(
            "deckpaneld",
            "D-Bus answers but systemd service is not active",
            "sudo systemctl enable --now deckpaneld.service",
        )),
        (Some(false), false) => checks.push(error(
            "deckpaneld",
            format!("not running and not answering D-Bus{bus_error}"),
            "sudo systemctl enable --now deckpaneld.service",
        )),
        (None, true) => checks.push(ok(
            "deckpaneld",
            "answering D-Bus (could not read systemd state)",
        )),
        (None, false) => checks.push(error(
            "deckpaneld",
            format!("could not check service, D-Bus not answering{bus_error}"),
            "sudo systemctl enable --now deckpaneld.service",
        )),
    }

    // 2. User agent.
    match facts.agent_user_active {
        Some(true) => checks.push(ok("deckpanel-agent", "running (user unit)")),
        Some(false) => checks.push(error(
            "deckpanel-agent",
            "not running in the user session",
            "systemctl --user enable --now deckpanel-agent.service",
        )),
        None => checks.push(warn(
            "deckpanel-agent",
            "could not check systemd --user",
            "systemctl --user enable --now deckpanel-agent.service",
        )),
    }

    // 3. InputPlumber.
    match facts.inputplumber_bus {
        Some(false) => checks.push(warn(
            "InputPlumber",
            "bus name org.shadowblip.InputPlumber not found",
            "install/enable inputplumber.service (needed for the Armoury Crate button)",
        )),
        None => checks.push(warn(
            "InputPlumber",
            facts
                .inputplumber_error
                .clone()
                .unwrap_or_else(|| "could not check D-Bus".to_owned()),
            "check inputplumber.service and the system D-Bus",
        )),
        Some(true) => match facts.intercept_mode {
            Some(mode) => checks.push(ok(
                "InputPlumber",
                format!("CompositeDevice0.InterceptMode = {mode}"),
            )),
            None => {
                let detail = facts
                    .inputplumber_error
                    .clone()
                    .unwrap_or_else(|| "could not read CompositeDevice0.InterceptMode".to_owned());
                checks.push(warn(
                    "InputPlumber",
                    detail,
                    "check inputplumber version and the CompositeDevice0 object",
                ));
            }
        },
    }

    // 4. Polkit actions.
    for action in [
        deckpanel_ipc::POLKIT_ACTION,
        deckpanel_ipc::POLKIT_POWER_ACTION,
    ] {
        let name = match action {
            deckpanel_ipc::POLKIT_ACTION => "polkit control",
            _ => "polkit power",
        };
        match facts.polkit_policy.as_deref() {
            Some(xml) if policy_has_action(xml, action) => {
                checks.push(ok(name, format!("action {action} installed")));
            }
            Some(_) => checks.push(error(
                name,
                format!("missing action {action} in {POLKIT_POLICY}"),
                "reinstall the deckpanel package or copy packaging/io.github.deckpanel.policy to /usr/share/polkit-1/actions/",
            )),
            None => checks.push(error(
                name,
                format!("{POLKIT_POLICY} not installed"),
                "reinstall the deckpanel package or copy packaging/io.github.deckpanel.policy to /usr/share/polkit-1/actions/",
            )),
        }
    }

    // 5. sysfs capabilities (presence only; absent hardware is a warning).
    let sysfs_checks = [
        (
            "sysfs TDP",
            facts.sysfs_tdp,
            "check the asus-armoury driver (firmware-attributes/asus-armoury)",
        ),
        (
            "sysfs fan",
            facts.sysfs_fan_curve,
            "check the asus_custom_fan_curve driver (hwmon)",
        ),
        (
            "sysfs GPU",
            facts.sysfs_gpu,
            "check amdgpu and pp_od_clk_voltage",
        ),
        (
            "sysfs CPU boost",
            facts.sysfs_cpu_boost,
            "check cpufreq/boost or intel_pstate/no_turbo",
        ),
        (
            "sysfs backlight",
            facts.sysfs_backlight,
            "check /sys/class/backlight and the display driver",
        ),
        (
            "sysfs charge limit",
            facts.sysfs_charge_limit,
            "check BAT* battery for charge_control_end_threshold",
        ),
        (
            "sysfs RGB",
            facts.sysfs_rgb,
            "check hidraw node for controller 0b05:1abe",
        ),
        (
            "sysfs firmware",
            facts.sysfs_firmware,
            "check boot_sound/mcu_powersave in asus-armoury",
        ),
    ];
    for (name, present, fix) in sysfs_checks {
        if present {
            checks.push(ok(name, "present"));
        } else {
            checks.push(warn(name, "not found (hardware may not support it)", fix));
        }
    }

    // 6. Helper commands.
    for (name, present, package) in [
        ("wpctl", facts.wpctl, "wireplumber"),
        ("pactl", facts.pactl, "libpulse"),
        ("kscreen-doctor", facts.kscreen_doctor, "kscreen"),
    ] {
        if present {
            checks.push(ok(name, "found in PATH"));
        } else {
            checks.push(warn(
                name,
                "not found in PATH",
                format!("install package {package}"),
            ));
        }
    }

    // 7. power-profiles-daemon.
    match facts.power_profiles_daemon {
        Some(true) => checks.push(ok("power-profiles-daemon", "running")),
        Some(false) => checks.push(warn(
            "power-profiles-daemon",
            "not running (falling back to sysfs platform_profile)",
            "sudo systemctl enable --now power-profiles-daemon.service",
        )),
        None => checks.push(warn(
            "power-profiles-daemon",
            "could not check status",
            "sudo systemctl enable --now power-profiles-daemon.service",
        )),
    }

    // 8. steamos-manager.
    let steamos_system_running = facts.steamos_manager_system == Some(true);
    let steamos_user_running = facts.steamos_manager_user == Some(true);
    match (steamos_system_running, steamos_user_running) {
        (true, true) => checks.push(warn(
            "steamos-manager",
            "running at both system and user — may override TDP/GPU when Steam calls it",
            "sudo systemctl mask --now steamos-manager.service; systemctl --user mask --now steamos-manager.service",
        )),
        (true, false) => checks.push(warn(
            "steamos-manager",
            "running at system — may override TDP/GPU when Steam calls it",
            "sudo systemctl mask --now steamos-manager.service",
        )),
        (false, true) => checks.push(warn(
            "steamos-manager",
            "running at user — may override TDP/GPU when Steam calls it",
            "systemctl --user mask --now steamos-manager.service",
        )),
        (false, false)
            if facts.steamos_manager_system == Some(false)
                && facts.steamos_manager_user == Some(false) =>
        {
            checks.push(ok("steamos-manager", "not running"));
        }
        _ => checks.push(warn(
            "steamos-manager",
            "could not check status",
            "check steamos-manager.service (system and --user)",
        )),
    }

    // 9. Duplicate installation.
    let duplicate_bins: Vec<&str> = BINARIES
        .iter()
        .copied()
        .filter(|bin| {
            facts.usr_bin.iter().any(|name| name == bin)
                && facts.usr_local_bin.iter().any(|name| name == bin)
        })
        .collect();
    let duplicate_system_unit = facts.etc_system_unit && facts.usr_lib_system_unit;
    let duplicate_user_unit = facts.etc_user_unit && facts.usr_lib_user_unit;
    let duplicate_dbus_conf = facts.etc_dbus_conf && facts.usr_share_dbus_conf;
    let duplicate_desktop = facts.usr_local_desktop && facts.usr_share_desktop;
    let mut problems = Vec::new();
    if !duplicate_bins.is_empty() {
        problems.push(format!(
            "present in both /usr/bin and /usr/local/bin: {}",
            duplicate_bins.join(", ")
        ));
    }
    if duplicate_system_unit {
        problems.push(
            "/etc/systemd/system/deckpaneld.service overrides packaged unit in /usr/lib/systemd/system/"
                .to_owned(),
        );
    }
    if duplicate_user_unit {
        problems.push(
            "/etc/systemd/user/deckpanel-agent.service overrides packaged unit in /usr/lib/systemd/user/"
                .to_owned(),
        );
    }
    if duplicate_dbus_conf {
        problems.push(
            "/etc/dbus-1/system.d/io.github.deckpanel.conf overrides packaged conf in /usr/share/dbus-1/system.d/"
                .to_owned(),
        );
    }
    if duplicate_desktop {
        problems.push(
            "/usr/local/share/applications/deckpanel.desktop overrides packaged desktop file in /usr/share/applications/"
                .to_owned(),
        );
    }
    if problems.is_empty() {
        checks.push(ok("duplicate install", "no parallel installation detected"));
    } else {
        checks.push(warn(
            "duplicate install",
            problems.join("; "),
            "remove the old install: sudo packaging/install.sh --uninstall (or sudo pacman -Rns deckpanel) and reinstall one copy",
        ));
    }

    checks
}

pub fn has_errors(checks: &[Check]) -> bool {
    checks
        .iter()
        .any(|check| check.status == CheckStatus::Error)
}

pub fn print_checks(checks: &[Check]) {
    for check in checks {
        println!("{}", check.render());
    }
}

fn install_binaries(dir: &str) -> Vec<String> {
    BINARIES
        .iter()
        .filter(|bin| Path::new(dir).join(bin).exists())
        .map(|bin| (*bin).to_owned())
        .collect()
}

fn command_in_path(program: &str) -> bool {
    let Some(path) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path).any(|dir| dir.join(program).is_file())
}

fn parse_systemctl_active(stdout: &[u8]) -> Option<bool> {
    let text = String::from_utf8_lossy(stdout);
    match text.trim() {
        "" => None,
        "active" => Some(true),
        _ => Some(false),
    }
}

fn systemctl_active(unit: &str, user: bool) -> Option<bool> {
    let mut command = Command::new("systemctl");
    if user {
        command.arg("--user");
    }
    let output = command.args(["is-active", unit]).output().ok()?;
    parse_systemctl_active(&output.stdout)
}

fn one_line(err: impl std::fmt::Display) -> String {
    err.to_string().lines().collect::<Vec<_>>().join(" ")
}

#[derive(Debug, Default)]
struct BusFacts {
    daemon_bus_ok: bool,
    daemon_bus_error: Option<String>,
    inputplumber_bus: Option<bool>,
    intercept_mode: Option<u32>,
    inputplumber_error: Option<String>,
}

#[zbus::proxy(
    interface = "org.shadowblip.Input.CompositeDevice",
    default_service = "org.shadowblip.InputPlumber",
    default_path = "/org/shadowblip/InputPlumber/CompositeDevice0"
)]
trait CompositeDevice {
    #[zbus(property)]
    fn intercept_mode(&self) -> zbus::Result<u32>;
}

async fn connect_bus(session_bus: bool) -> zbus::Result<zbus::Connection> {
    let builder = if session_bus {
        zbus::connection::Builder::session()
    } else {
        zbus::connection::Builder::system()
    };
    builder
        .method_timeout(Duration::from_secs(2))
        .build()
        .await
}

async fn probe_bus_async(session_bus: bool) -> BusFacts {
    let mut facts = BusFacts::default();
    let conn = match connect_bus(session_bus).await {
        Ok(conn) => conn,
        Err(err) => {
            let message = format!("failed to connect to D-Bus: {}", one_line(err));
            facts.daemon_bus_error = Some(message.clone());
            facts.inputplumber_error = Some(message);
            return facts;
        }
    };

    match zbus::fdo::PeerProxy::builder(&conn)
        .destination(BUS_NAME)
        .path(OBJECT_PATH)
        .build()
        .await
    {
        Ok(proxy) => match proxy.ping().await {
            Ok(()) => facts.daemon_bus_ok = true,
            Err(err) => facts.daemon_bus_error = Some(one_line(err)),
        },
        Err(err) => facts.daemon_bus_error = Some(one_line(err)),
    }

    match zbus::fdo::DBusProxy::new(&conn).await {
        Ok(bus) => {
            let inputplumber_name: zbus::names::BusName =
                match "org.shadowblip.InputPlumber".try_into() {
                    Ok(name) => name,
                    Err(err) => {
                        facts.inputplumber_bus = None;
                        facts.inputplumber_error = Some(one_line(err));
                        return facts;
                    }
                };
            match bus.name_has_owner(inputplumber_name).await {
                Ok(has_owner) => {
                    facts.inputplumber_bus = Some(has_owner);
                    if has_owner {
                        match CompositeDeviceProxy::new(&conn).await {
                            Ok(proxy) => match proxy.intercept_mode().await {
                                Ok(mode) => facts.intercept_mode = Some(mode),
                                Err(err) => facts.inputplumber_error = Some(one_line(err)),
                            },
                            Err(err) => facts.inputplumber_error = Some(one_line(err)),
                        }
                    }
                }
                Err(err) => {
                    facts.inputplumber_bus = None;
                    facts.inputplumber_error = Some(one_line(err));
                }
            }
        }
        Err(err) => {
            facts.inputplumber_bus = None;
            facts.inputplumber_error = Some(one_line(err));
        }
    }
    facts
}

fn probe_bus(session_bus: bool) -> BusFacts {
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = sender.send(zbus::block_on(probe_bus_async(session_bus)));
    });
    receiver
        .recv_timeout(Duration::from_secs(4))
        .unwrap_or_else(|_| BusFacts {
            daemon_bus_ok: false,
            daemon_bus_error: Some("D-Bus timed out (4 seconds)".to_owned()),
            inputplumber_bus: None,
            intercept_mode: None,
            inputplumber_error: Some("D-Bus timed out (4 seconds)".to_owned()),
        })
}

pub fn gather(session_bus: bool, sysfs_root: &Path) -> Facts {
    let sysfs = Sysfs::new(sysfs_root.to_path_buf());
    let bus = probe_bus(session_bus);
    let polkit_policy = fs::read_to_string(POLKIT_POLICY).ok();
    Facts {
        daemon_systemd_active: systemctl_active("deckpaneld.service", false),
        daemon_bus_ok: bus.daemon_bus_ok,
        daemon_bus_error: bus.daemon_bus_error,
        agent_user_active: systemctl_active("deckpanel-agent.service", true),
        inputplumber_bus: bus.inputplumber_bus,
        intercept_mode: bus.intercept_mode,
        inputplumber_error: bus.inputplumber_error,
        polkit_policy,
        sysfs_tdp: sysfs.power_limits().is_ok(),
        sysfs_fan_curve: sysfs.has_fan_curve(),
        sysfs_gpu: sysfs.gpu_supported(),
        sysfs_cpu_boost: sysfs.cpu_boost_supported(),
        sysfs_backlight: sysfs.backlight().is_some(),
        sysfs_charge_limit: sysfs.charge_limit().is_ok(),
        sysfs_rgb: sysfs.rgb_supported(),
        sysfs_firmware: FirmwareOption::ALL
            .iter()
            .any(|option| sysfs.firmware_supported(*option)),
        wpctl: command_in_path("wpctl"),
        pactl: command_in_path("pactl"),
        kscreen_doctor: command_in_path("kscreen-doctor"),
        power_profiles_daemon: systemctl_active("power-profiles-daemon.service", false),
        steamos_manager_system: systemctl_active("steamos-manager.service", false),
        steamos_manager_user: systemctl_active("steamos-manager.service", true),
        usr_bin: install_binaries("/usr/bin"),
        usr_local_bin: install_binaries("/usr/local/bin"),
        usr_lib_system_unit: Path::new("/usr/lib/systemd/system/deckpaneld.service").exists(),
        usr_lib_user_unit: Path::new("/usr/lib/systemd/user/deckpanel-agent.service").exists(),
        etc_system_unit: Path::new("/etc/systemd/system/deckpaneld.service").exists(),
        etc_user_unit: Path::new("/etc/systemd/user/deckpanel-agent.service").exists(),
        usr_share_dbus_conf: Path::new("/usr/share/dbus-1/system.d/io.github.deckpanel.conf")
            .exists(),
        etc_dbus_conf: Path::new("/etc/dbus-1/system.d/io.github.deckpanel.conf").exists(),
        usr_share_desktop: Path::new("/usr/share/applications/deckpanel.desktop").exists(),
        usr_local_desktop: Path::new("/usr/local/share/applications/deckpanel.desktop").exists(),
    }
}

pub fn run(session_bus: bool, sysfs_root: Option<&Path>) -> Vec<Check> {
    let root = sysfs_root
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("/sys"));
    evaluate(&gather(session_bus, &root))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn healthy() -> Facts {
        Facts {
            daemon_systemd_active: Some(true),
            daemon_bus_ok: true,
            daemon_bus_error: None,
            agent_user_active: Some(true),
            inputplumber_bus: Some(true),
            intercept_mode: Some(1),
            inputplumber_error: None,
            polkit_policy: Some(
                r#"<policyconfig>
                    <action id="io.github.deckpanel.control"></action>
                    <action id="io.github.deckpanel.power"></action>
                </policyconfig>"#
                    .to_owned(),
            ),
            sysfs_tdp: true,
            sysfs_fan_curve: true,
            sysfs_gpu: true,
            sysfs_cpu_boost: true,
            sysfs_backlight: true,
            sysfs_charge_limit: true,
            sysfs_rgb: true,
            sysfs_firmware: true,
            wpctl: true,
            pactl: true,
            kscreen_doctor: true,
            power_profiles_daemon: Some(true),
            steamos_manager_system: Some(false),
            steamos_manager_user: Some(false),
            usr_bin: BINARIES.iter().map(|b| (*b).to_owned()).collect(),
            usr_local_bin: Vec::new(),
            usr_lib_system_unit: true,
            usr_lib_user_unit: true,
            etc_system_unit: false,
            etc_user_unit: false,
            usr_share_dbus_conf: true,
            etc_dbus_conf: false,
            usr_share_desktop: true,
            usr_local_desktop: false,
        }
    }

    fn status_of(checks: &[Check], name: &str) -> CheckStatus {
        checks
            .iter()
            .find(|check| check.name == name)
            .unwrap_or_else(|| panic!("missing check {name}: {checks:?}"))
            .status
    }

    #[test]
    fn healthy_system_has_only_ok_and_no_failure() {
        let checks = evaluate(&healthy());
        assert!(checks.iter().all(|check| check.status == CheckStatus::Ok));
        assert!(!has_errors(&checks));
        assert_eq!(checks.len(), 19);
    }

    #[test]
    fn rendered_lines_are_single_line_with_fix_hint() {
        let mut facts = healthy();
        facts.daemon_systemd_active = Some(false);
        facts.daemon_bus_ok = false;
        facts.daemon_bus_error = Some("connection refused\nline two".into());
        let checks = evaluate(&facts);
        let daemon = checks.iter().find(|c| c.name == "deckpaneld").unwrap();
        assert_eq!(daemon.status, CheckStatus::Error);
        let rendered = daemon.render();
        assert!(rendered.starts_with("ERROR"));
        assert!(!rendered.contains('\n'));
        assert!(rendered.contains("fix:"));
        assert!(has_errors(&checks));
    }

    #[test]
    fn daemon_bus_failure_and_agent_missing_are_errors() {
        let mut facts = healthy();
        facts.daemon_bus_ok = false;
        facts.daemon_bus_error = Some("timeout".into());
        facts.agent_user_active = Some(false);
        let checks = evaluate(&facts);
        assert_eq!(status_of(&checks, "deckpaneld"), CheckStatus::Error);
        assert_eq!(status_of(&checks, "deckpanel-agent"), CheckStatus::Error);
        assert!(has_errors(&checks));
    }

    #[test]
    fn warnings_do_not_fail_the_exit_code() {
        let mut facts = healthy();
        facts.inputplumber_bus = Some(false);
        facts.wpctl = false;
        facts.pactl = false;
        facts.kscreen_doctor = false;
        facts.sysfs_fan_curve = false;
        facts.sysfs_backlight = false;
        facts.sysfs_rgb = false;
        facts.sysfs_firmware = false;
        facts.power_profiles_daemon = Some(false);
        facts.steamos_manager_user = Some(true);
        facts.usr_local_bin = BINARIES.iter().map(|b| (*b).to_owned()).collect();
        facts.etc_system_unit = true;
        facts.etc_user_unit = true;
        facts.etc_dbus_conf = true;
        facts.usr_local_desktop = true;
        let checks = evaluate(&facts);
        for name in [
            "InputPlumber",
            "wpctl",
            "pactl",
            "kscreen-doctor",
            "sysfs fan",
            "sysfs backlight",
            "sysfs RGB",
            "sysfs firmware",
            "power-profiles-daemon",
            "steamos-manager",
            "duplicate install",
        ] {
            assert_eq!(status_of(&checks, name), CheckStatus::Warn, "{name}");
        }
        assert!(!has_errors(&checks));
        let duplicate = checks.iter().find(|c| c.name == "duplicate install").unwrap();
        assert!(duplicate.detail.contains("deckpaneld"));
        assert!(
            duplicate
                .detail
                .contains("/etc/systemd/system/deckpaneld.service")
        );
        assert!(
            duplicate
                .detail
                .contains("/etc/dbus-1/system.d/io.github.deckpanel.conf")
        );
        assert!(
            duplicate
                .detail
                .contains("/usr/local/share/applications/deckpanel.desktop")
        );
    }

    #[test]
    fn systemctl_active_parses_states_and_unreachable_systemd() {
        assert_eq!(parse_systemctl_active(b"active\n"), Some(true));
        for state in [
            b"inactive\n".as_slice(),
            b"failed\n",
            b"activating\n",
            b"deactivating\n",
            b"reloading\n",
            b"maintenance\n",
            b"unknown\n",
        ] {
            assert_eq!(
                parse_systemctl_active(state),
                Some(false),
                "{}",
                String::from_utf8_lossy(state)
            );
        }
        assert_eq!(parse_systemctl_active(b""), None);
        assert_eq!(parse_systemctl_active(b" \n"), None);
    }

    #[test]
    fn duplicate_dbus_conf_and_desktop_are_detected() {
        let mut facts = healthy();
        facts.etc_dbus_conf = true;
        facts.usr_local_desktop = true;
        let checks = evaluate(&facts);
        let duplicate = checks.iter().find(|c| c.name == "duplicate install").unwrap();
        assert_eq!(duplicate.status, CheckStatus::Warn);
        assert!(
            duplicate
                .detail
                .contains("/etc/dbus-1/system.d/io.github.deckpanel.conf")
        );
        assert!(
            duplicate
                .detail
                .contains("/usr/local/share/applications/deckpanel.desktop")
        );
    }

    #[test]
    fn missing_or_incomplete_polkit_policy_is_an_error() {
        let mut facts = healthy();
        facts.polkit_policy = None;
        let checks = evaluate(&facts);
        assert_eq!(status_of(&checks, "polkit control"), CheckStatus::Error);
        assert_eq!(status_of(&checks, "polkit power"), CheckStatus::Error);

        facts.polkit_policy =
            Some(r#"<action id="io.github.deckpanel.control"></action>"#.to_owned());
        let checks = evaluate(&facts);
        assert_eq!(status_of(&checks, "polkit control"), CheckStatus::Ok);
        assert_eq!(status_of(&checks, "polkit power"), CheckStatus::Error);
    }

    #[test]
    fn steamos_running_is_a_warning_and_inputplumber_states_are_distinguished() {
        let mut facts = healthy();
        facts.steamos_manager_system = Some(true);
        facts.inputplumber_bus = Some(true);
        facts.intercept_mode = None;
        facts.inputplumber_error = Some("no such property".into());
        let checks = evaluate(&facts);
        assert_eq!(status_of(&checks, "steamos-manager"), CheckStatus::Warn);
        let steamos = checks
            .iter()
            .find(|c| c.name == "steamos-manager")
            .unwrap();
        assert!(steamos.detail.contains("at system"));
        assert!(
            steamos
                .fix
                .as_deref()
                .unwrap()
                .contains("sudo systemctl mask --now steamos-manager.service")
        );
        assert_eq!(status_of(&checks, "InputPlumber"), CheckStatus::Warn);
        assert!(
            checks
                .iter()
                .find(|c| c.name == "InputPlumber")
                .unwrap()
                .detail
                .contains("no such property")
        );

        facts.inputplumber_bus = None;
        facts.inputplumber_error = Some("bus timeout".into());
        let checks = evaluate(&facts);
        assert_eq!(status_of(&checks, "InputPlumber"), CheckStatus::Warn);
    }

    #[test]
    fn policy_action_matching_accepts_single_or_double_quotes() {
        assert!(policy_has_action(
            r#"<action id="io.github.deckpanel.power">"#,
            "io.github.deckpanel.power"
        ));
        assert!(policy_has_action(
            "<action id='io.github.deckpanel.power'>",
            "io.github.deckpanel.power"
        ));
        assert!(!policy_has_action(
            r#"<action id="io.github.deckpanel.control">"#,
            "io.github.deckpanel.power"
        ));
    }

    #[test]
    fn steamos_warning_names_the_running_level() {
        let mut facts = healthy();
        facts.steamos_manager_user = Some(true);
        let checks = evaluate(&facts);
        let steamos = checks
            .iter()
            .find(|c| c.name == "steamos-manager")
            .unwrap();
        assert_eq!(steamos.status, CheckStatus::Warn);
        assert!(steamos.detail.contains("at user"));
        assert_eq!(
            steamos.fix.as_deref(),
            Some("systemctl --user mask --now steamos-manager.service")
        );

        facts.steamos_manager_system = Some(true);
        let checks = evaluate(&facts);
        let steamos = checks
            .iter()
            .find(|c| c.name == "steamos-manager")
            .unwrap();
        assert!(steamos.detail.contains("system"));
        assert!(steamos.detail.contains("user"));
        let fix = steamos.fix.as_deref().unwrap();
        assert!(fix.contains("sudo systemctl mask --now steamos-manager.service"));
        assert!(fix.contains("systemctl --user mask --now steamos-manager.service"));
    }
}
