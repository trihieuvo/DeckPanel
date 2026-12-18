use std::path::PathBuf;
use std::process::ExitCode;

use deckpanel_core::{CHARGE_LIMIT_RANGE, Profile, Sysfs};
use deckpanel_ipc::{DaemonProxy, PresetDto, State};
use zbus::Connection;

const HELP: &str = "\
deckpanelctl - điều khiển DeckPanel

Cách dùng:
  deckpanelctl [TÙY CHỌN] <LỆNH>

Lệnh:
  status                                          Xem trạng thái hiện tại
  tdp <W>                                         Đặt TDP cho cả 3 giới hạn
  limits <spl> <sppt> <fppt>                      Đặt từng giới hạn công suất (W)
  profile <low-power|balanced|performance>        Đổi chế độ điện
  charge <40-100>                                 Đặt giới hạn sạc pin (%)
  preset list                                    Liệt kê preset
  preset apply <name>                             Áp dụng preset
  preset save <name> <spl> <sppt> <fppt> <profile>
                                                  Lưu preset (thêm hoặc ghi đè)
  preset delete <name>                            Xoá preset
  --help                                          Hiện trợ giúp này

Tùy chọn:
  --session-bus          Dùng session bus thay vì system bus (để thử nghiệm)
  --sysfs-root <dir>     Đọc sysfs từ thư mục gốc khác (mặc định /sys)
";

#[derive(Debug, Clone, PartialEq, Eq)]
struct Cli {
    session_bus: bool,
    sysfs_root: Option<PathBuf>,
    command: Command,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Command {
    Help,
    Status,
    Tdp(u32),
    Limits { spl: u32, sppt: u32, fppt: u32 },
    Profile(Profile),
    Charge(u8),
    Preset(PresetCommand),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PresetCommand {
    List,
    Apply(String),
    Save {
        name: String,
        spl: u32,
        sppt: u32,
        fppt: u32,
        profile: Profile,
    },
    Delete(String),
}

fn parse_u32(s: &str, what: &str) -> Result<u32, String> {
    s.parse::<u32>()
        .map_err(|_| format!("{what} phải là số nguyên không âm: {s}"))
}

fn parse_profile(s: &str) -> Result<Profile, String> {
    s.parse::<Profile>().map_err(|_| {
        format!("profile không hợp lệ: {s} (chọn low-power, balanced hoặc performance)")
    })
}

fn parse_charge(s: &str) -> Result<u8, String> {
    let value = s
        .parse::<u8>()
        .map_err(|_| format!("charge phải là số nguyên từ 40 đến 100: {s}"))?;
    if !CHARGE_LIMIT_RANGE.contains(&value) {
        return Err(format!(
            "charge phải nằm trong khoảng {}..={}: {s}",
            CHARGE_LIMIT_RANGE.start(),
            CHARGE_LIMIT_RANGE.end()
        ));
    }
    Ok(value)
}

fn parse_args(args: impl IntoIterator<Item = String>) -> Result<Cli, String> {
    let args: Vec<String> = args.into_iter().collect();

    if args.iter().any(|a| a == "--help") {
        return Ok(Cli {
            session_bus: false,
            sysfs_root: None,
            command: Command::Help,
        });
    }

    let mut session_bus = false;
    let mut sysfs_root = None;
    let mut rest = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--session-bus" => {
                session_bus = true;
                i += 1;
            }
            "--sysfs-root" => {
                let value = args
                    .get(i + 1)
                    .ok_or_else(|| "thiếu giá trị cho --sysfs-root".to_owned())?;
                sysfs_root = Some(PathBuf::from(value));
                i += 2;
            }
            arg if arg.starts_with('-') => {
                return Err(format!("tùy chọn không hợp lệ: {arg}"));
            }
            _ => {
                rest.push(args[i].clone());
                i += 1;
            }
        }
    }

    if rest.is_empty() {
        return Err("thiếu lệnh (xem --help)".to_owned());
    }

    let command = match rest[0].as_str() {
        "status" => {
            if rest.len() != 1 {
                return Err("status không nhận tham số".to_owned());
            }
            Command::Status
        }
        "tdp" => {
            if rest.len() != 2 {
                return Err("cách dùng: tdp <W>".to_owned());
            }
            Command::Tdp(parse_u32(&rest[1], "W")?)
        }
        "limits" => {
            if rest.len() != 4 {
                return Err("cách dùng: limits <spl> <sppt> <fppt>".to_owned());
            }
            Command::Limits {
                spl: parse_u32(&rest[1], "spl")?,
                sppt: parse_u32(&rest[2], "sppt")?,
                fppt: parse_u32(&rest[3], "fppt")?,
            }
        }
        "profile" => {
            if rest.len() != 2 {
                return Err("cách dùng: profile <low-power|balanced|performance>".to_owned());
            }
            Command::Profile(parse_profile(&rest[1])?)
        }
        "charge" => {
            if rest.len() != 2 {
                return Err("cách dùng: charge <40-100>".to_owned());
            }
            Command::Charge(parse_charge(&rest[1])?)
        }
        "preset" => {
            if rest.len() < 2 {
                return Err("cách dùng: preset list|apply|save|delete ...".to_owned());
            }
            let sub = match rest[1].as_str() {
                "list" => {
                    if rest.len() != 2 {
                        return Err("cách dùng: preset list".to_owned());
                    }
                    PresetCommand::List
                }
                "apply" => {
                    if rest.len() != 3 {
                        return Err("cách dùng: preset apply <name>".to_owned());
                    }
                    PresetCommand::Apply(rest[2].clone())
                }
                "save" => {
                    if rest.len() != 7 {
                        return Err(
                            "cách dùng: preset save <name> <spl> <sppt> <fppt> <profile>"
                                .to_owned(),
                        );
                    }
                    PresetCommand::Save {
                        name: rest[2].clone(),
                        spl: parse_u32(&rest[3], "spl")?,
                        sppt: parse_u32(&rest[4], "sppt")?,
                        fppt: parse_u32(&rest[5], "fppt")?,
                        profile: parse_profile(&rest[6])?,
                    }
                }
                "delete" => {
                    if rest.len() != 3 {
                        return Err("cách dùng: preset delete <name>".to_owned());
                    }
                    PresetCommand::Delete(rest[2].clone())
                }
                other => return Err(format!("lệnh con preset không hợp lệ: {other}")),
            };
            Command::Preset(sub)
        }
        other => return Err(format!("lệnh không hợp lệ: {other}")),
    };

    Ok(Cli {
        session_bus,
        sysfs_root,
        command,
    })
}

fn one_line(err: impl std::fmt::Display) -> String {
    err.to_string().lines().collect::<Vec<_>>().join(" ")
}

async fn connect(cli: &Cli) -> Result<Connection, String> {
    let result = if cli.session_bus {
        Connection::session().await
    } else {
        Connection::system().await
    };
    result.map_err(|e| format!("không kết nối được D-Bus: {}", one_line(e)))
}

fn print_state(state: &State) {
    let limits = if state.limits.len() == 3 {
        format!(
            "spl={}W sppt={}W fppt={}W",
            state.limits[0].current, state.limits[1].current, state.limits[2].current
        )
    } else {
        state
            .limits
            .iter()
            .map(|l| format!("{}W", l.current))
            .collect::<Vec<_>>()
            .join(" ")
    };
    println!("TDP: {limits}");
    println!("Profile: {}", state.profile);
    if state.charge_limit == 0 {
        println!("Charge limit: không hỗ trợ");
    } else {
        println!("Charge limit: {}%", state.charge_limit);
    }
    if state.active_preset.is_empty() {
        println!("Active preset: (không có)");
    } else {
        println!("Active preset: {}", state.active_preset);
    }
    print_presets(&state.presets, "");
}

fn print_presets(presets: &[PresetDto], indent: &str) {
    if presets.is_empty() {
        println!("{indent}(không có preset)");
        return;
    }
    for p in presets {
        println!(
            "{indent}{}: spl={}W sppt={}W fppt={}W profile={}",
            p.name, p.spl, p.sppt, p.fppt, p.profile
        );
    }
}

fn run_status_direct(cli: &Cli) -> Result<(), String> {
    let sysfs = Sysfs::new(
        cli.sysfs_root
            .clone()
            .unwrap_or_else(|| PathBuf::from("/sys")),
    );
    let limits = sysfs.power_limits().map_err(|e| {
        format!(
            "không đọc được giới hạn công suất từ sysfs: {}",
            one_line(e)
        )
    })?;
    let profile = sysfs
        .profile()
        .map_err(|e| format!("không đọc được profile từ sysfs: {}", one_line(e)))?;
    println!("(daemon không chạy — đọc trực tiếp từ sysfs)");
    println!(
        "TDP: spl={}W sppt={}W fppt={}W",
        limits[0].current, limits[1].current, limits[2].current
    );
    println!("Profile: {}", profile.as_str());
    match sysfs.charge_limit() {
        Ok(0) => println!("Charge limit: không hỗ trợ"),
        Ok(v) => println!("Charge limit: {v}%"),
        Err(_) => println!("Charge limit: không hỗ trợ"),
    }
    println!("Active preset: không rõ (daemon không chạy)");
    Ok(())
}

async fn run_status(conn: &Connection, cli: &Cli) -> Result<(), String> {
    let proxy = DaemonProxy::new(conn)
        .await
        .map_err(|e| format!("không tạo được proxy D-Bus: {}", one_line(e)))?;
    match proxy.get_state().await {
        Ok(state) => {
            print_state(&state);
            Ok(())
        }
        Err(_) => run_status_direct(cli),
    }
}

async fn run(cli: &Cli) -> Result<(), String> {
    if matches!(cli.command, Command::Help) {
        print!("{HELP}");
        return Ok(());
    }

    if matches!(cli.command, Command::Status) {
        // If D-Bus itself cannot be reached, still report from sysfs directly.
        return match connect(cli).await {
            Ok(conn) => run_status(&conn, cli).await,
            Err(_) => run_status_direct(cli),
        };
    }

    let conn = connect(cli).await?;
    let proxy = DaemonProxy::new(&conn)
        .await
        .map_err(|e| format!("không tạo được proxy D-Bus: {}", one_line(e)))?;

    match &cli.command {
        Command::Help | Command::Status => unreachable!(),
        Command::Tdp(watts) => {
            let (spl, sppt, fppt) = proxy
                .set_tdp(*watts)
                .await
                .map_err(|e| format!("không đặt được TDP: {}", one_line(e)))?;
            println!("TDP: spl={spl}W sppt={sppt}W fppt={fppt}W");
        }
        Command::Limits { spl, sppt, fppt } => {
            let (spl, sppt, fppt) = proxy
                .set_power_limits(*spl, *sppt, *fppt)
                .await
                .map_err(|e| format!("không đặt được giới hạn công suất: {}", one_line(e)))?;
            println!("TDP: spl={spl}W sppt={sppt}W fppt={fppt}W");
        }
        Command::Profile(profile) => {
            proxy
                .set_profile(profile.as_str())
                .await
                .map_err(|e| format!("không đổi được profile: {}", one_line(e)))?;
            println!("Profile: {}", profile.as_str());
        }
        Command::Charge(percent) => {
            proxy
                .set_charge_limit(*percent)
                .await
                .map_err(|e| format!("không đặt được giới hạn sạc: {}", one_line(e)))?;
            println!("Charge limit: {percent}%");
        }
        Command::Preset(cmd) => match cmd {
            PresetCommand::List => {
                let state = proxy
                    .get_state()
                    .await
                    .map_err(|e| format!("không đọc được trạng thái: {}", one_line(e)))?;
                print_presets(&state.presets, "");
            }
            PresetCommand::Apply(name) => {
                proxy
                    .apply_preset(name)
                    .await
                    .map_err(|e| format!("không áp dụng được preset: {}", one_line(e)))?;
                let state = proxy
                    .get_state()
                    .await
                    .map_err(|e| format!("không đọc được trạng thái: {}", one_line(e)))?;
                println!("Áp dụng preset '{}':", name);
                print_state(&state);
            }
            PresetCommand::Save {
                name,
                spl,
                sppt,
                fppt,
                profile,
            } => {
                let dto = PresetDto {
                    name: name.clone(),
                    spl: *spl,
                    sppt: *sppt,
                    fppt: *fppt,
                    profile: profile.as_str().to_owned(),
                };
                proxy
                    .save_preset(dto)
                    .await
                    .map_err(|e| format!("không lưu được preset: {}", one_line(e)))?;
                println!(
                    "Đã lưu preset '{}': spl={}W sppt={}W fppt={}W profile={}",
                    name,
                    spl,
                    sppt,
                    fppt,
                    profile.as_str()
                );
            }
            PresetCommand::Delete(name) => {
                proxy
                    .delete_preset(name)
                    .await
                    .map_err(|e| format!("không xoá được preset: {}", one_line(e)))?;
                println!("Đã xoá preset '{name}'");
            }
        },
    }
    Ok(())
}

fn main() -> ExitCode {
    let cli = match parse_args(std::env::args().skip(1)) {
        Ok(cli) => cli,
        Err(msg) => {
            eprintln!("lỗi: {msg}");
            return ExitCode::from(2);
        }
    };

    match zbus::block_on(run(&cli)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(msg) => {
            eprintln!("lỗi: {msg}");
            ExitCode::from(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Cli, String> {
        parse_args(args.iter().map(|s| s.to_string()))
    }

    fn ok(args: &[&str]) -> Cli {
        parse(args).unwrap_or_else(|e| panic!("không parse được {args:?}: {e}"))
    }

    #[test]
    fn help_flag() {
        assert_eq!(ok(&["--help"]).command, Command::Help);
        assert_eq!(ok(&["tdp", "15", "--help"]).command, Command::Help);
    }

    #[test]
    fn global_flags() {
        let cli = ok(&["--session-bus", "--sysfs-root", "/tmp/fake", "status"]);
        assert!(cli.session_bus);
        assert_eq!(cli.sysfs_root, Some(PathBuf::from("/tmp/fake")));
        assert_eq!(cli.command, Command::Status);
    }

    #[test]
    fn flags_after_command() {
        let cli = ok(&["status", "--session-bus"]);
        assert!(cli.session_bus);
        assert_eq!(cli.command, Command::Status);
    }

    #[test]
    fn simple_commands() {
        assert_eq!(ok(&["tdp", "15"]).command, Command::Tdp(15));
        assert_eq!(
            ok(&["limits", "10", "15", "25"]).command,
            Command::Limits {
                spl: 10,
                sppt: 15,
                fppt: 25
            }
        );
        assert_eq!(
            ok(&["profile", "low-power"]).command,
            Command::Profile(Profile::LowPower)
        );
        assert_eq!(
            ok(&["profile", "balanced"]).command,
            Command::Profile(Profile::Balanced)
        );
        assert_eq!(ok(&["charge", "80"]).command, Command::Charge(80));
    }

    #[test]
    fn charge_bounds() {
        assert_eq!(ok(&["charge", "40"]).command, Command::Charge(40));
        assert_eq!(ok(&["charge", "100"]).command, Command::Charge(100));
        assert!(parse(&["charge", "39"]).is_err());
        assert!(parse(&["charge", "101"]).is_err());
        assert!(parse(&["charge", "abc"]).is_err());
    }

    #[test]
    fn presets() {
        assert_eq!(
            ok(&["preset", "list"]).command,
            Command::Preset(PresetCommand::List)
        );
        assert_eq!(
            ok(&["preset", "apply", "Turbo"]).command,
            Command::Preset(PresetCommand::Apply("Turbo".into()))
        );
        assert_eq!(
            ok(&["preset", "save", "Custom", "10", "15", "20", "performance"]).command,
            Command::Preset(PresetCommand::Save {
                name: "Custom".into(),
                spl: 10,
                sppt: 15,
                fppt: 20,
                profile: Profile::Performance,
            })
        );
        assert_eq!(
            ok(&["preset", "delete", "Turbo"]).command,
            Command::Preset(PresetCommand::Delete("Turbo".into()))
        );
    }

    #[test]
    fn syntax_errors() {
        assert!(parse(&[]).is_err());
        assert!(parse(&["unknown"]).is_err());
        assert!(parse(&["tdp"]).is_err());
        assert!(parse(&["tdp", "abc"]).is_err());
        assert!(parse(&["tdp", "15", "20"]).is_err());
        assert!(parse(&["limits", "10", "15"]).is_err());
        assert!(parse(&["profile", "turbo"]).is_err());
        assert!(parse(&["preset"]).is_err());
        assert!(parse(&["preset", "save", "X", "1", "2", "3"]).is_err());
        assert!(parse(&["--bogus"]).is_err());
        assert!(parse(&["--sysfs-root"]).is_err());
    }
}
