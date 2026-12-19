//! `deckpanelctl doctor`: read-only diagnostics with a pure evaluation core.

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::mpsc,
    time::Duration,
};

use deckpanel_core::Sysfs;
use deckpanel_ipc::DaemonProxy;
use zbus::Connection;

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
            Self::Warn => "CẢNH BÁO",
            Self::Error => "LỖI",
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
            line.push_str(" — sửa: ");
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
        (Some(true), true) => checks.push(ok("deckpaneld", "đang chạy và trả lời D-Bus")),
        (Some(true), false) => checks.push(error(
            "deckpaneld",
            format!("service đang chạy nhưng không trả lời D-Bus{bus_error}"),
            "journalctl -u deckpaneld -b rồi: sudo systemctl restart deckpaneld.service",
        )),
        (Some(false), true) => checks.push(warn(
            "deckpaneld",
            "D-Bus trả lời nhưng service systemd chưa active",
            "sudo systemctl enable --now deckpaneld.service",
        )),
        (Some(false), false) => checks.push(error(
            "deckpaneld",
            format!("chưa chạy và không trả lời D-Bus{bus_error}"),
            "sudo systemctl enable --now deckpaneld.service",
        )),
        (None, true) => checks.push(ok(
            "deckpaneld",
            "trả lời D-Bus (không đọc được trạng thái systemd)",
        )),
        (None, false) => checks.push(error(
            "deckpaneld",
            format!("không kiểm tra được service, D-Bus không trả lời{bus_error}"),
            "sudo systemctl enable --now deckpaneld.service",
        )),
    }

    // 2. User agent.
    match facts.agent_user_active {
        Some(true) => checks.push(ok("deckpanel-agent", "đang chạy (user unit)")),
        Some(false) => checks.push(error(
            "deckpanel-agent",
            "chưa chạy trong phiên người dùng",
            "systemctl --user enable --now deckpanel-agent.service",
        )),
        None => checks.push(warn(
            "deckpanel-agent",
            "không kiểm tra được systemd --user",
            "systemctl --user enable --now deckpanel-agent.service",
        )),
    }

    // 3. InputPlumber.
    match facts.inputplumber_bus {
        Some(false) => checks.push(warn(
            "InputPlumber",
            "không thấy bus name org.shadowblip.InputPlumber",
            "cài/bật inputplumber.service (nút Armoury Crate cần dịch vụ này)",
        )),
        None => checks.push(warn(
            "InputPlumber",
            facts
                .inputplumber_error
                .clone()
                .unwrap_or_else(|| "không kiểm tra được D-Bus".to_owned()),
            "kiểm tra inputplumber.service và D-Bus system",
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
                    .unwrap_or_else(|| "không đọc được CompositeDevice0.InterceptMode".to_owned());
                checks.push(warn(
                    "InputPlumber",
                    detail,
                    "kiểm tra phiên bản inputplumber và object CompositeDevice0",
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
                checks.push(ok(name, format!("đã cài action {action}")));
            }
            Some(_) => checks.push(error(
                name,
                format!("thiếu action {action} trong {POLKIT_POLICY}"),
                "cài lại gói deckpanel hoặc chép packaging/io.github.deckpanel.policy vào /usr/share/polkit-1/actions/",
            )),
            None => checks.push(error(
                name,
                format!("chưa cài {POLKIT_POLICY}"),
                "cài lại gói deckpanel hoặc chép packaging/io.github.deckpanel.policy vào /usr/share/polkit-1/actions/",
            )),
        }
    }

    // 5. sysfs capabilities (presence only; absent hardware is a warning).
    let sysfs_checks = [
        (
            "sysfs TDP",
            facts.sysfs_tdp,
            "kiểm tra driver asus-armoury (firmware-attributes/asus-armoury)",
        ),
        (
            "sysfs quạt",
            facts.sysfs_fan_curve,
            "kiểm tra driver asus_custom_fan_curve (hwmon)",
        ),
        (
            "sysfs GPU",
            facts.sysfs_gpu,
            "kiểm tra amdgpu và pp_od_clk_voltage",
        ),
        (
            "sysfs CPU boost",
            facts.sysfs_cpu_boost,
            "kiểm tra cpufreq/boost hoặc intel_pstate/no_turbo",
        ),
        (
            "sysfs đèn nền",
            facts.sysfs_backlight,
            "kiểm tra /sys/class/backlight và driver màn hình",
        ),
        (
            "sysfs giới hạn sạc",
            facts.sysfs_charge_limit,
            "kiểm tra pin BAT* có charge_control_end_threshold",
        ),
    ];
    for (name, present, fix) in sysfs_checks {
        if present {
            checks.push(ok(name, "có"));
        } else {
            checks.push(warn(name, "không tìm thấy (máy có thể không hỗ trợ)", fix));
        }
    }

    // 6. Helper commands.
    for (name, present, package) in [
        ("wpctl", facts.wpctl, "wireplumber"),
        ("pactl", facts.pactl, "libpulse"),
        ("kscreen-doctor", facts.kscreen_doctor, "kscreen"),
    ] {
        if present {
            checks.push(ok(name, "có trong PATH"));
        } else {
            checks.push(warn(
                name,
                "không có trong PATH",
                format!("cài gói {package}"),
            ));
        }
    }

    // 7. power-profiles-daemon.
    match facts.power_profiles_daemon {
        Some(true) => checks.push(ok("power-profiles-daemon", "đang chạy")),
        Some(false) => checks.push(warn(
            "power-profiles-daemon",
            "không chạy (chuyển sang ghi sysfs platform_profile)",
            "sudo systemctl enable --now power-profiles-daemon.service",
        )),
        None => checks.push(warn(
            "power-profiles-daemon",
            "không kiểm tra được trạng thái",
            "sudo systemctl enable --now power-profiles-daemon.service",
        )),
    }

    // 8. steamos-manager.
    let steamos_system_running = facts.steamos_manager_system == Some(true);
    let steamos_user_running = facts.steamos_manager_user == Some(true);
    if steamos_system_running || steamos_user_running {
        checks.push(warn(
            "steamos-manager",
            "đang chạy — có thể ghi đè TDP/GPU khi Steam gọi",
            "tắt thanh TDP/GPU trong Steam Desktop hoặc: systemctl --user mask steamos-manager (nếu không dùng Game Mode)",
        ));
    } else if facts.steamos_manager_system == Some(false)
        && facts.steamos_manager_user == Some(false)
    {
        checks.push(ok("steamos-manager", "không chạy"));
    } else {
        checks.push(warn(
            "steamos-manager",
            "không kiểm tra được trạng thái",
            "kiểm tra steamos-manager.service (system và --user)",
        ));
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
    let mut problems = Vec::new();
    if !duplicate_bins.is_empty() {
        problems.push(format!(
            "có ở cả /usr/bin và /usr/local/bin: {}",
            duplicate_bins.join(", ")
        ));
    }
    if duplicate_system_unit {
        problems.push(
            "/etc/systemd/system/deckpaneld.service đè unit gói ở /usr/lib/systemd/system/"
                .to_owned(),
        );
    }
    if duplicate_user_unit {
        problems.push(
            "/etc/systemd/user/deckpanel-agent.service đè unit gói ở /usr/lib/systemd/user/"
                .to_owned(),
        );
    }
    if problems.is_empty() {
        checks.push(ok("bản cài trùng", "không phát hiện bản cài song song"));
    } else {
        checks.push(warn(
            "bản cài trùng",
            problems.join("; "),
            "gỡ bản cũ: sudo packaging/install.sh --uninstall (hoặc sudo pacman -Rns deckpanel) rồi cài lại một bản",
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

fn systemctl_active(unit: &str, user: bool) -> Option<bool> {
    let mut command = Command::new("systemctl");
    if user {
        command.arg("--user");
    }
    let status = command.args(["--quiet", "is-active", unit]).status().ok()?;
    Some(status.success())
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

async fn probe_bus_async(session_bus: bool) -> BusFacts {
    let mut facts = BusFacts::default();
    let conn = if session_bus {
        Connection::session().await
    } else {
        Connection::system().await
    };
    let conn = match conn {
        Ok(conn) => conn,
        Err(err) => {
            let message = format!("không kết nối được D-Bus: {}", one_line(err));
            facts.daemon_bus_error = Some(message.clone());
            facts.inputplumber_error = Some(message);
            return facts;
        }
    };

    match DaemonProxy::new(&conn).await {
        Ok(proxy) => match proxy.get_state().await {
            Ok(_) => facts.daemon_bus_ok = true,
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
            daemon_bus_error: Some("hết thời gian chờ D-Bus (4 giây)".to_owned()),
            inputplumber_bus: None,
            intercept_mode: None,
            inputplumber_error: Some("hết thời gian chờ D-Bus (4 giây)".to_owned()),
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
        assert_eq!(checks.len(), 17);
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
        assert!(rendered.starts_with("LỖI"));
        assert!(!rendered.contains('\n'));
        assert!(rendered.contains("sửa:"));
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
        facts.power_profiles_daemon = Some(false);
        facts.steamos_manager_user = Some(true);
        facts.usr_local_bin = BINARIES.iter().map(|b| (*b).to_owned()).collect();
        facts.etc_system_unit = true;
        facts.etc_user_unit = true;
        let checks = evaluate(&facts);
        for name in [
            "InputPlumber",
            "wpctl",
            "pactl",
            "kscreen-doctor",
            "sysfs quạt",
            "sysfs đèn nền",
            "power-profiles-daemon",
            "steamos-manager",
            "bản cài trùng",
        ] {
            assert_eq!(status_of(&checks, name), CheckStatus::Warn, "{name}");
        }
        assert!(!has_errors(&checks));
        let duplicate = checks.iter().find(|c| c.name == "bản cài trùng").unwrap();
        assert!(duplicate.detail.contains("deckpaneld"));
        assert!(
            duplicate
                .detail
                .contains("/etc/systemd/system/deckpaneld.service")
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
}
