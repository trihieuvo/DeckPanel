mod doctor;

use std::path::PathBuf;
use std::process::ExitCode;

use deckpanel_core::{
    CHARGE_LIMIT_RANGE, FAN_TEMPS, FanMode, FirmwareOption, Profile, Sysfs, parse_rgb_preset, RgbEffect,
};
use deckpanel_ipc::{
    AcPolicyDto, DaemonProxy, FanStateDto, FirmwareStateDto, InputModeDto, PresetDto,
    RgbStateDto, State, TuningStateDto,
};
use zbus::Connection;

const HELP: &str = "\
deckpanelctl - điều khiển DeckPanel

Cách dùng:
  deckpanelctl [TÙY CHỌN] <LỆNH>

Lệnh:
  status                                          Xem trạng thái hiện tại
  doctor                                          Kiểm tra hệ thống (chỉ đọc, không cần sudo)
  tdp <W>                                         Đặt TDP cho cả 3 giới hạn
  limits <spl> <sppt> <fppt>                      Đặt từng giới hạn công suất (W)
  profile <low-power|balanced|performance>        Đổi chế độ điện
  charge <40-100>                                 Đặt giới hạn sạc pin (%)
  fan                                             Xem đường cong quạt
  fan <auto|quiet|cool|custom>                    Đổi chế độ quạt
  fan curve <p1> ... <p8>                         Đặt 8 điểm % (10-100, hoặc temp:pct)
  ac                                              Xem tự đổi preset theo nguồn
  ac <on|off> [preset cắm] [preset pin]           Bật/tắt (dùng - để bỏ gán)
  cpu-boost                                       Xem CPU Boost
  cpu-boost <on|off>                              Bật/tắt CPU Boost
  gpu-clock                                       Xem khoá xung GPU
  gpu-clock <auto|MHz>                            Tự động hoặc khoá xung (MHz)
  rgb                                             Xem đèn RGB
  rgb <on|off>                                    Bật/tắt đèn RGB
  rgb color <tên|RRGGBB>                          Đổi màu (trang, do, xanh-la, xanh-duong, tim, vang)
  rgb effect <tinh|tho|cau-vong|pin>              Hiệu ứng (pin: màu theo % pin)
  rgb brightness <1-100>                          Đặt độ sáng RGB (%)
  firmware                                        Xem công tắc firmware
  firmware <boot-sound|mcu-powersave> <on|off>    Bật/tắt tuỳ chọn firmware
  input-mode                                      Xem chế độ tay cầm / chuột + phím
  input-mode <gamepad|mouse>                      Đổi chế độ (gamepad = trả về tay cầm)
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
    Doctor,
    Tdp(u32),
    Limits { spl: u32, sppt: u32, fppt: u32 },
    Profile(Profile),
    Charge(u8),
    Fan(FanCommand),
    Ac(AcCommand),
    CpuBoost(Option<bool>),
    GpuClock(Option<u32>),
    Rgb(RgbCommand),
    Firmware(Option<(FirmwareOption, bool)>),
    InputMode(Option<String>),
    Preset(PresetCommand),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum FanCommand {
    Show,
    Mode(FanMode),
    Curve([(u8, u8); 8]),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum RgbCommand {
    Show,
    Enabled(bool),
    Color(u32),
    Effect(RgbEffect),
    Brightness(u8),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum AcCommand {
    Show,
    Set {
        enabled: bool,
        ac_preset: Option<String>,
        battery_preset: Option<String>,
    },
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

fn parse_fan_pct(s: &str) -> Result<u8, String> {
    let value = s
        .parse::<u8>()
        .map_err(|_| format!("phần trăm quạt phải là số nguyên 10..=100: {s}"))?;
    if !(10..=100).contains(&value) {
        return Err(format!("phần trăm quạt phải nằm trong 10..=100: {s}"));
    }
    Ok(value)
}

fn parse_fan_curve(args: &[String]) -> Result<[(u8, u8); 8], String> {
    if args.len() != 8 {
        return Err("cách dùng: fan curve <p1> ... <p8> (hoặc temp:pct)".to_owned());
    }
    let mut points = [(0u8, 0u8); 8];
    for (index, raw) in args.iter().enumerate() {
        points[index] = if let Some((temp, pct)) = raw.split_once(':') {
            let temp = temp
                .parse::<u8>()
                .map_err(|_| format!("nhiệt độ quạt phải là số nguyên 0..=255: {temp}"))?;
            (temp, parse_fan_pct(pct)?)
        } else {
            (FAN_TEMPS[index], parse_fan_pct(raw)?)
        };
    }
    Ok(points)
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
            "-" => {
                rest.push(args[i].clone());
                i += 1;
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
        "doctor" => {
            if rest.len() != 1 {
                return Err("doctor không nhận tham số".to_owned());
            }
            Command::Doctor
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
        "fan" => {
            let command = match rest.get(1).map(String::as_str) {
                None => FanCommand::Show,
                Some(mode @ ("auto" | "quiet" | "cool" | "custom")) if rest.len() == 2 => {
                    FanCommand::Mode(mode.parse::<FanMode>().map_err(|e| e.to_string())?)
                }
                Some("curve") => FanCommand::Curve(parse_fan_curve(&rest[2..])?),
                Some(_) => {
                    return Err(
                        "cách dùng: fan [auto|quiet|cool|custom|curve <p1> ... <p8>]".to_owned(),
                    );
                }
            };
            Command::Fan(command)
        }
        "ac" => {
            let command = if rest.len() == 1 {
                AcCommand::Show
            } else if (2..=4).contains(&rest.len()) {
                let enabled = match rest[1].as_str() {
                    "on" => true,
                    "off" => false,
                    _ => {
                        return Err("cách dùng: ac [on|off [preset cắm] [preset pin]]".to_owned());
                    }
                };
                let preset = |value: &str| {
                    if value == "-" {
                        String::new()
                    } else {
                        value.to_owned()
                    }
                };
                AcCommand::Set {
                    enabled,
                    ac_preset: rest.get(2).map(|value| preset(value)),
                    battery_preset: rest.get(3).map(|value| preset(value)),
                }
            } else {
                return Err("cách dùng: ac [on|off [preset cắm] [preset pin]]".to_owned());
            };
            Command::Ac(command)
        }
        "cpu-boost" => {
            let command = match rest.as_slice() {
                [_] => None,
                [_, value] => match value.as_str() {
                    "on" => Some(true),
                    "off" => Some(false),
                    _ => return Err("cách dùng: cpu-boost [on|off]".to_owned()),
                },
                _ => return Err("cách dùng: cpu-boost [on|off]".to_owned()),
            };
            Command::CpuBoost(command)
        }
        "gpu-clock" => {
            let command = match rest.as_slice() {
                [_] => None,
                [_, value] if value == "auto" => Some(0),
                [_, value] => Some(parse_u32(value, "MHz")?),
                _ => return Err("cách dùng: gpu-clock [auto|<MHz>]".to_owned()),
            };
            Command::GpuClock(command)
        }
        "rgb" => {
            let command = match rest.as_slice() {
                [_] => RgbCommand::Show,
                [_, value] if value == "on" => RgbCommand::Enabled(true),
                [_, value] if value == "off" => RgbCommand::Enabled(false),
                [_, sub, value] if sub == "effect" => RgbCommand::Effect(
                    RgbEffect::parse(value)
                        .ok_or_else(|| format!("hiệu ứng RGB không hợp lệ: {value}"))?,
                ),
                [_, sub, value] if sub == "color" => RgbCommand::Color(
                    parse_rgb_preset(value)
                        .ok_or_else(|| format!("màu RGB không hợp lệ: {value}"))?,
                ),
                [_, sub, value] if sub == "brightness" => {
                    let percent = value.parse::<u8>().map_err(|_| {
                        format!("độ sáng RGB phải là số nguyên 1..=100: {value}")
                    })?;
                    if !(1..=100).contains(&percent) {
                        return Err(format!("độ sáng RGB phải nằm trong 1..=100: {value}"));
                    }
                    RgbCommand::Brightness(percent)
                }
                _ => {
                    return Err(
                        "cách dùng: rgb [on|off|color <tên|RRGGBB>|effect <tinh|tho|cau-vong|pin>|brightness <1-100>]".to_owned(),
                    );
                }
            };
            Command::Rgb(command)
        }
        "firmware" => {
            let command = match rest.as_slice() {
                [_] => None,
                [_, option, value] => {
                    let option: FirmwareOption = option
                        .parse()
                        .map_err(|_| format!("tuỳ chọn firmware không hợp lệ: {option}"))?;
                    let enabled = match value.as_str() {
                        "on" => true,
                        "off" => false,
                        _ => {
                            return Err(
                                "cách dùng: firmware [boot-sound|mcu-powersave on|off]".to_owned(),
                            );
                        }
                    };
                    Some((option, enabled))
                }
                _ => {
                    return Err(
                        "cách dùng: firmware [boot-sound|mcu-powersave on|off]".to_owned(),
                    );
                }
            };
            Command::Firmware(command)
        }
        "input-mode" => {
            let command = match rest.as_slice() {
                [_] => None,
                [_, mode] if mode == "gamepad" || mode == "mouse" => Some(mode.clone()),
                _ => {
                    return Err("cách dùng: input-mode [gamepad|mouse]".to_owned());
                }
            };
            Command::InputMode(command)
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

fn format_fan_points(points: &[(u8, u8)]) -> String {
    points
        .iter()
        .map(|(temp, pct)| format!("{temp}°C:{pct}%"))
        .collect::<Vec<_>>()
        .join(" ")
}

fn print_fan_state(state: &FanStateDto) {
    if !state.available {
        println!("Fan: không hỗ trợ đường cong quạt");
        return;
    }
    println!("Fan mode: {}", state.mode);
    println!("Active points: {}", format_fan_points(&state.active_points));
    println!("Custom points: {}", format_fan_points(&state.custom_points));
}

fn preset_or_default(name: &str) -> &str {
    if name.is_empty() {
        "không đổi"
    } else {
        name
    }
}

fn print_cpu_boost(state: &TuningStateDto) {
    if !state.cpu_boost_supported {
        println!("CPU Boost: không hỗ trợ");
    } else if state.cpu_boost {
        println!("CPU Boost: bật");
    } else {
        println!("CPU Boost: tắt");
    }
}

fn print_gpu_clock(state: &TuningStateDto) {
    if !state.gpu_supported {
        println!("GPU clock: không hỗ trợ");
        return;
    }
    if state.gpu_manual {
        println!("GPU clock: khoá {} MHz", state.gpu_clock_mhz);
    } else {
        println!("GPU clock: tự động");
    }
    println!("GPU range: {}–{} MHz", state.gpu_min_mhz, state.gpu_max_mhz);
}

fn print_rgb_state(state: &RgbStateDto) {
    if !state.available {
        println!("RGB: không có LED RGB");
        return;
    }
    println!("RGB: {}", if state.enabled { "bật" } else { "tắt" });
    println!("Màu RGB: #{:06X}", state.color & 0x00FF_FFFF);
    println!("Độ sáng RGB: {}%", state.brightness);
    let effect = match RgbEffect::from_u8(state.effect) {
        Some(RgbEffect::Breathing) => "thở",
        Some(RgbEffect::Cycle) => "cầu vồng",
        Some(RgbEffect::Battery) => "theo % pin",
        _ => "tĩnh",
    };
    println!("Hiệu ứng RGB: {effect}");
}

fn print_firmware_state(state: &FirmwareStateDto) {
    let show = |label: &str, supported: bool, enabled: bool| {
        if !supported {
            println!("{label}: không hỗ trợ");
        } else {
            println!("{label}: {}", if enabled { "bật" } else { "tắt" });
        }
    };
    show("Âm thanh khởi động", state.boot_sound_supported, state.boot_sound);
    show(
        "Tiết kiệm nguồn MCU",
        state.mcu_powersave_supported,
        state.mcu_powersave,
    );
}

fn print_input_mode(mode: &InputModeDto) {
    if !mode.available {
        println!("Chế độ tay cầm: không hỗ trợ InputPlumber");
    } else if mode.mode == "mouse" {
        println!("Chế độ tay cầm: chuột + phím");
    } else {
        println!("Chế độ tay cầm: gamepad");
    }
}

fn print_ac_policy(policy: &AcPolicyDto) {
    println!("AC policy: {}", if policy.enabled { "bật" } else { "tắt" });
    println!("Khi cắm sạc: {}", preset_or_default(&policy.ac_preset));
    println!(
        "Khi dùng pin: {}",
        preset_or_default(&policy.battery_preset)
    );
    let source = match policy.on_ac {
        1 => "đang cắm sạc",
        0 => "đang dùng pin",
        _ => "không rõ",
    };
    println!("Nguồn hiện tại: {source}");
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
        Command::Help | Command::Status | Command::Doctor => unreachable!(),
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
        Command::Fan(cmd) => match cmd {
            FanCommand::Show => {
                let state = proxy
                    .get_fan_state()
                    .await
                    .map_err(|e| format!("không đọc được trạng thái quạt: {}", one_line(e)))?;
                print_fan_state(&state);
            }
            FanCommand::Mode(mode) => {
                proxy
                    .set_fan_mode(mode.as_str())
                    .await
                    .map_err(|e| format!("không đổi được chế độ quạt: {}", one_line(e)))?;
                println!("Fan mode: {}", mode.as_str());
            }
            FanCommand::Curve(points) => {
                let applied = proxy
                    .set_custom_fan_curve(points.to_vec())
                    .await
                    .map_err(|e| format!("không đặt được đường cong quạt: {}", one_line(e)))?;
                println!("Fan curve: {}", format_fan_points(&applied));
            }
        },
        Command::Ac(cmd) => match cmd {
            AcCommand::Show => {
                let policy = proxy
                    .get_ac_policy()
                    .await
                    .map_err(|e| format!("không đọc được chính sách AC: {}", one_line(e)))?;
                print_ac_policy(&policy);
            }
            AcCommand::Set {
                enabled,
                ac_preset,
                battery_preset,
            } => {
                let current = proxy
                    .get_ac_policy()
                    .await
                    .map_err(|e| format!("không đọc được chính sách AC: {}", one_line(e)))?;
                let ac = ac_preset.clone().unwrap_or(current.ac_preset);
                let battery = battery_preset.clone().unwrap_or(current.battery_preset);
                proxy
                    .set_ac_policy(*enabled, &ac, &battery)
                    .await
                    .map_err(|e| format!("không đặt được chính sách AC: {}", one_line(e)))?;
                println!(
                    "AC policy: {} (cắm: {}, pin: {})",
                    if *enabled { "bật" } else { "tắt" },
                    preset_or_default(&ac),
                    preset_or_default(&battery)
                );
            }
        },
        Command::CpuBoost(enabled) => match enabled {
            None => {
                let state = proxy
                    .get_tuning_state()
                    .await
                    .map_err(|e| format!("không đọc được CPU Boost: {}", one_line(e)))?;
                print_cpu_boost(&state);
            }
            Some(enabled) => {
                proxy
                    .set_cpu_boost(*enabled)
                    .await
                    .map_err(|e| format!("không đặt được CPU Boost: {}", one_line(e)))?;
                println!("CPU Boost: {}", if *enabled { "bật" } else { "tắt" });
            }
        },
        Command::GpuClock(mhz) => match mhz {
            None => {
                let state = proxy
                    .get_tuning_state()
                    .await
                    .map_err(|e| format!("không đọc được xung GPU: {}", one_line(e)))?;
                print_gpu_clock(&state);
            }
            Some(mhz) => {
                let applied = proxy
                    .set_gpu_clock(*mhz)
                    .await
                    .map_err(|e| format!("không đặt được xung GPU: {}", one_line(e)))?;
                if applied == 0 {
                    println!("GPU clock: tự động");
                } else {
                    println!("GPU clock: khoá {applied} MHz");
                }
            }
        },
        Command::Rgb(cmd) => match cmd {
            RgbCommand::Show => {
                let state = proxy
                    .get_rgb_state()
                    .await
                    .map_err(|e| format!("không đọc được trạng thái RGB: {}", one_line(e)))?;
                print_rgb_state(&state);
            }
            RgbCommand::Enabled(enabled) => {
                let state = proxy
                    .get_rgb_state()
                    .await
                    .map_err(|e| format!("không đọc được trạng thái RGB: {}", one_line(e)))?;
                proxy
                    .set_rgb(*enabled, state.color, state.brightness, state.effect)
                    .await
                    .map_err(|e| format!("không đặt được đèn RGB: {}", one_line(e)))?;
                println!("RGB: {}", if *enabled { "bật" } else { "tắt" });
            }
            RgbCommand::Effect(effect) => {
                let state = proxy
                    .get_rgb_state()
                    .await
                    .map_err(|e| format!("không đọc được trạng thái RGB: {}", one_line(e)))?;
                proxy
                    .set_rgb(state.enabled, state.color, state.brightness, effect.to_u8())
                    .await
                    .map_err(|e| format!("không đặt được hiệu ứng RGB: {}", one_line(e)))?;
                println!("Đã đổi hiệu ứng RGB");
            }
            RgbCommand::Color(color) => {
                let state = proxy
                    .get_rgb_state()
                    .await
                    .map_err(|e| format!("không đọc được trạng thái RGB: {}", one_line(e)))?;
                proxy
                    .set_rgb(state.enabled, *color, state.brightness, state.effect)
                    .await
                    .map_err(|e| format!("không đặt được màu RGB: {}", one_line(e)))?;
                println!("Màu RGB: #{color:06X}");
            }
            RgbCommand::Brightness(percent) => {
                let state = proxy
                    .get_rgb_state()
                    .await
                    .map_err(|e| format!("không đọc được trạng thái RGB: {}", one_line(e)))?;
                proxy
                    .set_rgb(state.enabled, state.color, *percent, state.effect)
                    .await
                    .map_err(|e| format!("không đặt được độ sáng RGB: {}", one_line(e)))?;
                println!("Độ sáng RGB: {percent}%");
            }
        },
        Command::Firmware(change) => match change {
            None => {
                let state = proxy
                    .get_firmware_state()
                    .await
                    .map_err(|e| format!("không đọc được công tắc firmware: {}", one_line(e)))?;
                print_firmware_state(&state);
            }
            Some((option, enabled)) => {
                proxy
                    .set_firmware_option(option.as_str(), *enabled)
                    .await
                    .map_err(|e| format!("không đặt được công tắc firmware: {}", one_line(e)))?;
                println!(
                    "{}: {}",
                    option.cli_name(),
                    if *enabled { "bật" } else { "tắt" }
                );
            }
        },
        Command::InputMode(change) => match change {
            None => {
                let mode = proxy
                    .get_input_mode()
                    .await
                    .map_err(|e| format!("không đọc được chế độ tay cầm: {}", one_line(e)))?;
                print_input_mode(&mode);
            }
            Some(mode) => {
                proxy
                    .set_input_mode(mode)
                    .await
                    .map_err(|e| format!("không đặt được chế độ tay cầm: {}", one_line(e)))?;
                if mode == "mouse" {
                    println!("Chế độ tay cầm: chuột + phím");
                } else {
                    println!("Chế độ tay cầm: gamepad");
                }
            }
        },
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

    if matches!(cli.command, Command::Doctor) {
        let checks = doctor::run(cli.session_bus, cli.sysfs_root.as_deref());
        doctor::print_checks(&checks);
        return if doctor::has_errors(&checks) {
            ExitCode::from(1)
        } else {
            ExitCode::SUCCESS
        };
    }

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
    fn fan_and_ac_commands() {
        assert_eq!(ok(&["fan"]).command, Command::Fan(FanCommand::Show));
        assert_eq!(
            ok(&["fan", "quiet"]).command,
            Command::Fan(FanCommand::Mode(FanMode::Quiet))
        );
        let Command::Fan(FanCommand::Curve(points)) = ok(&[
            "fan", "curve", "10", "20", "30", "40", "50", "60", "70", "80",
        ])
        .command
        else {
            panic!("expected fan curve");
        };
        assert_eq!(points[0], (FAN_TEMPS[0], 10));
        assert_eq!(points[7], (FAN_TEMPS[7], 80));
        let Command::Fan(FanCommand::Curve(points)) = ok(&[
            "fan", "curve", "40:10", "45:10", "55:18", "65:28", "75:45", "80:60", "85:78", "90:95",
        ])
        .command
        else {
            panic!("expected fan curve");
        };
        assert_eq!(points[0], (40, 10));

        assert_eq!(ok(&["ac"]).command, Command::Ac(AcCommand::Show));
        assert_eq!(
            ok(&["ac", "on", "Turbo", "-"]).command,
            Command::Ac(AcCommand::Set {
                enabled: true,
                ac_preset: Some("Turbo".into()),
                battery_preset: Some(String::new()),
            })
        );
        assert_eq!(
            ok(&["ac", "off"]).command,
            Command::Ac(AcCommand::Set {
                enabled: false,
                ac_preset: None,
                battery_preset: None,
            })
        );
    }

    #[test]
    fn tuning_commands() {
        assert_eq!(ok(&["cpu-boost"]).command, Command::CpuBoost(None));
        assert_eq!(
            ok(&["cpu-boost", "on"]).command,
            Command::CpuBoost(Some(true))
        );
        assert_eq!(
            ok(&["cpu-boost", "off"]).command,
            Command::CpuBoost(Some(false))
        );
        assert_eq!(ok(&["gpu-clock"]).command, Command::GpuClock(None));
        assert_eq!(
            ok(&["gpu-clock", "auto"]).command,
            Command::GpuClock(Some(0))
        );
        assert_eq!(
            ok(&["gpu-clock", "1500"]).command,
            Command::GpuClock(Some(1500))
        );
        assert!(parse(&["cpu-boost", "maybe"]).is_err());
        assert!(parse(&["cpu-boost", "on", "off"]).is_err());
        assert!(parse(&["gpu-clock", "-1"]).is_err());
        assert!(parse(&["gpu-clock", "fast"]).is_err());
        assert!(parse(&["gpu-clock", "100", "200"]).is_err());
    }

    #[test]
    fn rgb_commands() {
        assert_eq!(ok(&["rgb"]).command, Command::Rgb(RgbCommand::Show));
        assert_eq!(
            ok(&["rgb", "on"]).command,
            Command::Rgb(RgbCommand::Enabled(true))
        );
        assert_eq!(
            ok(&["rgb", "off"]).command,
            Command::Rgb(RgbCommand::Enabled(false))
        );
        assert_eq!(
            ok(&["rgb", "color", "red"]).command,
            Command::Rgb(RgbCommand::Color(0xFF_00_00))
        );
        assert_eq!(
            ok(&["rgb", "color", "#00FF00"]).command,
            Command::Rgb(RgbCommand::Color(0x00_FF_00))
        );
        assert_eq!(
            ok(&["rgb", "brightness", "75"]).command,
            Command::Rgb(RgbCommand::Brightness(75))
        );
        assert_eq!(
            ok(&["rgb", "effect", "pin"]).command,
            Command::Rgb(RgbCommand::Effect(RgbEffect::Battery))
        );
        assert!(parse(&["rgb", "effect", "disco"]).is_err());
        assert!(parse(&["rgb", "maybe"]).is_err());
        assert!(parse(&["rgb", "color", "nope"]).is_err());
        assert!(parse(&["rgb", "brightness", "0"]).is_err());
        assert!(parse(&["rgb", "brightness", "101"]).is_err());
        assert!(parse(&["rgb", "on", "extra"]).is_err());
    }

    #[test]
    fn firmware_commands() {
        assert_eq!(ok(&["firmware"]).command, Command::Firmware(None));
        assert_eq!(
            ok(&["firmware", "boot-sound", "off"]).command,
            Command::Firmware(Some((FirmwareOption::BootSound, false)))
        );
        assert_eq!(
            ok(&["firmware", "mcu_powersave", "on"]).command,
            Command::Firmware(Some((FirmwareOption::McuPowersave, true)))
        );
        assert!(parse(&["firmware", "nope", "on"]).is_err());
        assert!(parse(&["firmware", "boot-sound", "maybe"]).is_err());
        assert!(parse(&["firmware", "boot-sound"]).is_err());
    }

    #[test]
    fn input_mode_commands() {
        assert_eq!(ok(&["input-mode"]).command, Command::InputMode(None));
        assert_eq!(
            ok(&["input-mode", "gamepad"]).command,
            Command::InputMode(Some("gamepad".into()))
        );
        assert_eq!(
            ok(&["input-mode", "mouse"]).command,
            Command::InputMode(Some("mouse".into()))
        );
        assert!(parse(&["input-mode", "other"]).is_err());
        assert!(parse(&["input-mode", "gamepad", "extra"]).is_err());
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
        assert!(parse(&["fan", "turbo"]).is_err());
        assert!(parse(&["fan", "curve", "10"]).is_err());
        assert!(parse(&["fan", "curve", "1", "2", "3", "4", "5", "6", "7", "101"]).is_err());
        assert!(parse(&["fan", "curve", "9", "10", "20", "30", "40", "50", "60", "80"]).is_err());
        assert!(parse(&["fan", "curve", "40:9", "45:10", "55:20", "65:30", "75:40", "80:50", "85:60", "90:80"]).is_err());
        assert!(parse(&["ac", "maybe"]).is_err());
        assert!(parse(&["preset"]).is_err());
        assert!(parse(&["preset", "save", "X", "1", "2", "3"]).is_err());
        assert!(parse(&["--bogus"]).is_err());
        assert!(parse(&["--sysfs-root"]).is_err());
    }
}
