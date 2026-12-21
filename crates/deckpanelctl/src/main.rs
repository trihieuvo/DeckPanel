mod doctor;

use std::path::PathBuf;
use std::process::ExitCode;

use deckpanel_core::{
    CHARGE_LIMIT_RANGE, FAN_TEMPS, FanMode, FirmwareOption, Profile, RgbEffect, Sysfs,
    parse_rgb_preset,
};
use deckpanel_ipc::{
    AcPolicyDto, DaemonProxy, FanStateDto, FirmwareStateDto, InputModeDto, PresetDto, RgbStateDto,
    State, TuningStateDto,
};
use zbus::Connection;

const HELP: &str = "\
deckpanelctl - control DeckPanel

Usage:
  deckpanelctl [OPTIONS] <COMMAND>

Commands:
  status                                          Show current status
  doctor                                          Check system health (read-only, no sudo)
  tdp <W>                                         Set TDP for all 3 power limits
  limits <spl> <sppt> <fppt>                      Set individual power limits (W)
  profile <low-power|balanced|performance>        Set power profile
  charge <40-100>                                 Set battery charge limit (%)
  fan                                             Show fan curve
  fan <auto|quiet|cool|custom>                    Set fan mode
  fan curve <p1> ... <p8>                         Set 8 curve points % (10-100, or temp:pct)
  ac                                              Show AC/battery preset policy
  ac <on|off> [ac-preset] [battery-preset]        Enable/disable (use - to clear)
  cpu-boost                                       Show CPU Boost state
  cpu-boost <on|off>                              Enable/disable CPU Boost
  gpu-clock                                       Show GPU clock lock
  gpu-clock <auto|MHz>                            Auto or lock GPU clock (MHz)
  rgb                                             Show RGB ring state
  rgb <on|off>                                    Turn RGB rings on/off
  rgb color <name|RRGGBB>                         Set color (white, red, green, blue, purple, yellow; Vietnamese aliases supported)
  rgb effect <static|breathing|rainbow|battery>   Set effect (aliases: cycle, tinh, tho, cau-vong, pin)
  rgb brightness <1-100>                          Set RGB brightness (%)
  rgb levels [green blue yellow]                  Show/set battery % color thresholds
  firmware                                        Show firmware toggles
  firmware <boot-sound|mcu-powersave> <on|off>    Enable/disable firmware option
  input-mode                                      Show controller mode (gamepad / mouse / deck)
  input-mode <gamepad|mouse|deck>                 Switch controller mode (gamepad = Xbox 360, deck = Steam Deck)
  send-key <f10>                                  Tap an allowed key through the virtual keyboard
  preset list                                     List presets
  preset apply <name>                             Apply a preset
  preset save <name> <spl> <sppt> <fppt> <profile>
                                                  Save preset (add or overwrite)
  preset delete <name>                            Delete a preset
  --help                                          Show this help

Options:
  --session-bus          Use the session bus instead of the system bus (for testing)
  --sysfs-root <dir>     Read sysfs from an alternate root directory (default /sys)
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
    SendKey(String),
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
    Levels(Option<(u8, u8, u8)>),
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
    Reset,
}

fn parse_u32(s: &str, what: &str) -> Result<u32, String> {
    s.parse::<u32>()
        .map_err(|_| format!("{what} must be a non-negative integer: {s}"))
}

fn parse_profile(s: &str) -> Result<Profile, String> {
    s.parse::<Profile>()
        .map_err(|_| format!("invalid profile: {s} (use low-power, balanced, or performance)"))
}

fn parse_charge(s: &str) -> Result<u8, String> {
    let value = s
        .parse::<u8>()
        .map_err(|_| format!("charge must be an integer between 40 and 100: {s}"))?;
    if !CHARGE_LIMIT_RANGE.contains(&value) {
        return Err(format!(
            "charge must be in {}..={}: {s}",
            CHARGE_LIMIT_RANGE.start(),
            CHARGE_LIMIT_RANGE.end()
        ));
    }
    Ok(value)
}

fn parse_fan_pct(s: &str) -> Result<u8, String> {
    let value = s
        .parse::<u8>()
        .map_err(|_| format!("fan percentage must be an integer in 10..=100: {s}"))?;
    if !(10..=100).contains(&value) {
        return Err(format!("fan percentage must be in 10..=100: {s}"));
    }
    Ok(value)
}

fn parse_fan_curve(args: &[String]) -> Result<[(u8, u8); 8], String> {
    if args.len() != 8 {
        return Err("usage: fan curve <p1> ... <p8> (or temp:pct)".to_owned());
    }
    let mut points = [(0u8, 0u8); 8];
    for (index, raw) in args.iter().enumerate() {
        points[index] = if let Some((temp, pct)) = raw.split_once(':') {
            let temp = temp
                .parse::<u8>()
                .map_err(|_| format!("fan temperature must be an integer in 0..=255: {temp}"))?;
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
                    .ok_or_else(|| "missing value for --sysfs-root".to_owned())?;
                sysfs_root = Some(PathBuf::from(value));
                i += 2;
            }
            "-" => {
                rest.push(args[i].clone());
                i += 1;
            }
            arg if arg.starts_with('-') => {
                return Err(format!("invalid option: {arg}"));
            }
            _ => {
                rest.push(args[i].clone());
                i += 1;
            }
        }
    }

    if rest.is_empty() {
        return Err("missing command (see --help)".to_owned());
    }

    let command = match rest[0].as_str() {
        "status" => {
            if rest.len() != 1 {
                return Err("status takes no arguments".to_owned());
            }
            Command::Status
        }
        "doctor" => {
            if rest.len() != 1 {
                return Err("doctor takes no arguments".to_owned());
            }
            Command::Doctor
        }
        "tdp" => {
            if rest.len() != 2 {
                return Err("usage: tdp <W>".to_owned());
            }
            Command::Tdp(parse_u32(&rest[1], "W")?)
        }
        "limits" => {
            if rest.len() != 4 {
                return Err("usage: limits <spl> <sppt> <fppt>".to_owned());
            }
            Command::Limits {
                spl: parse_u32(&rest[1], "spl")?,
                sppt: parse_u32(&rest[2], "sppt")?,
                fppt: parse_u32(&rest[3], "fppt")?,
            }
        }
        "profile" => {
            if rest.len() != 2 {
                return Err("usage: profile <low-power|balanced|performance>".to_owned());
            }
            Command::Profile(parse_profile(&rest[1])?)
        }
        "charge" => {
            if rest.len() != 2 {
                return Err("usage: charge <40-100>".to_owned());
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
                        "usage: fan [auto|quiet|cool|custom|curve <p1> ... <p8>]".to_owned()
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
                        return Err("usage: ac [on|off [ac-preset] [battery-preset]]".to_owned());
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
                return Err("usage: ac [on|off [ac-preset] [battery-preset]]".to_owned());
            };
            Command::Ac(command)
        }
        "cpu-boost" => {
            let command = match rest.as_slice() {
                [_] => None,
                [_, value] => match value.as_str() {
                    "on" => Some(true),
                    "off" => Some(false),
                    _ => return Err("usage: cpu-boost [on|off]".to_owned()),
                },
                _ => return Err("usage: cpu-boost [on|off]".to_owned()),
            };
            Command::CpuBoost(command)
        }
        "gpu-clock" => {
            let command = match rest.as_slice() {
                [_] => None,
                [_, value] if value == "auto" => Some(0),
                [_, value] => Some(parse_u32(value, "MHz")?),
                _ => return Err("usage: gpu-clock [auto|<MHz>]".to_owned()),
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
                        .ok_or_else(|| format!("invalid RGB effect: {value}"))?,
                ),
                [_, sub, value] if sub == "color" => RgbCommand::Color(
                    parse_rgb_preset(value).ok_or_else(|| format!("invalid RGB color: {value}"))?,
                ),
                [_, sub, value] if sub == "brightness" => {
                    let percent = value.parse::<u8>().map_err(|_| {
                        format!("RGB brightness must be an integer in 1..=100: {value}")
                    })?;
                    if !(1..=100).contains(&percent) {
                        return Err(format!("RGB brightness must be in 1..=100: {value}"));
                    }
                    RgbCommand::Brightness(percent)
                }
                [_, sub] if sub == "levels" => RgbCommand::Levels(None),
                [_, sub, green, blue, yellow] if sub == "levels" => {
                    let parse = |value: &str, name: &str| -> Result<u8, String> {
                        let percent = value.parse::<u8>().map_err(|_| {
                            format!("RGB {name} threshold must be an integer in 1..=100: {value}")
                        })?;
                        if !(1..=100).contains(&percent) {
                            return Err(format!(
                                "RGB {name} threshold must be in 1..=100: {value}"
                            ));
                        }
                        Ok(percent)
                    };
                    RgbCommand::Levels(Some((
                        parse(green, "green")?,
                        parse(blue, "blue")?,
                        parse(yellow, "yellow")?,
                    )))
                }
                _ => {
                    return Err(
                        "usage: rgb [on|off|color <name|RRGGBB>|effect <static|breathing|rainbow|battery>|brightness <1-100>|levels [green blue yellow]]".to_owned(),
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
                        .map_err(|_| format!("invalid firmware option: {option}"))?;
                    let enabled = match value.as_str() {
                        "on" => true,
                        "off" => false,
                        _ => {
                            return Err(
                                "usage: firmware [boot-sound|mcu-powersave on|off]".to_owned()
                            );
                        }
                    };
                    Some((option, enabled))
                }
                _ => {
                    return Err("usage: firmware [boot-sound|mcu-powersave on|off]".to_owned());
                }
            };
            Command::Firmware(command)
        }
        "input-mode" => {
            let command = match rest.as_slice() {
                [_] => None,
                [_, mode] if mode == "gamepad" || mode == "mouse" || mode == "deck" => {
                    Some(mode.clone())
                }
                _ => {
                    return Err("usage: input-mode [gamepad|mouse|deck]".to_owned());
                }
            };
            Command::InputMode(command)
        }
        "send-key" => {
            let key = match rest.as_slice() {
                [_, key] if key.eq_ignore_ascii_case("f10") => "f10".to_owned(),
                _ => return Err("usage: send-key <f10>".to_owned()),
            };
            Command::SendKey(key)
        }
        "preset" => {
            if rest.len() < 2 {
                return Err("usage: preset list|apply|save|delete|reset ...".to_owned());
            }
            let sub = match rest[1].as_str() {
                "list" => {
                    if rest.len() != 2 {
                        return Err("usage: preset list".to_owned());
                    }
                    PresetCommand::List
                }
                "apply" => {
                    if rest.len() != 3 {
                        return Err("usage: preset apply <name>".to_owned());
                    }
                    PresetCommand::Apply(rest[2].clone())
                }
                "save" => {
                    if rest.len() != 7 {
                        return Err(
                            "usage: preset save <name> <spl> <sppt> <fppt> <profile>".to_owned()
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
                        return Err("usage: preset delete <name>".to_owned());
                    }
                    PresetCommand::Delete(rest[2].clone())
                }
                "reset" => {
                    if rest.len() != 2 {
                        return Err("usage: preset reset".to_owned());
                    }
                    PresetCommand::Reset
                }
                other => return Err(format!("invalid preset subcommand: {other}")),
            };
            Command::Preset(sub)
        }
        other => return Err(format!("invalid command: {other}")),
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
    result.map_err(|e| format!("failed to connect to D-Bus: {}", one_line(e)))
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
        println!("Charge limit: unsupported");
    } else {
        println!("Charge limit: {}%", state.charge_limit);
    }
    if state.active_preset.is_empty() {
        println!("Active preset: (none)");
    } else {
        println!("Active preset: {}", state.active_preset);
    }
    print_presets(&state.presets, "");
}

fn print_presets(presets: &[PresetDto], indent: &str) {
    if presets.is_empty() {
        println!("{indent}(no presets)");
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
        println!("Fan: fan curve not supported");
        return;
    }
    println!("Fan mode: {}", state.mode);
    println!("Active points: {}", format_fan_points(&state.active_points));
    println!("Custom points: {}", format_fan_points(&state.custom_points));
}

fn preset_or_default(name: &str) -> &str {
    if name.is_empty() { "unchanged" } else { name }
}

fn print_cpu_boost(state: &TuningStateDto) {
    if !state.cpu_boost_supported {
        println!("CPU Boost: unsupported");
    } else if state.cpu_boost {
        println!("CPU Boost: on");
    } else {
        println!("CPU Boost: off");
    }
}

fn print_gpu_clock(state: &TuningStateDto) {
    if !state.gpu_supported {
        println!("GPU clock: unsupported");
        return;
    }
    if state.gpu_manual {
        println!("GPU clock: locked {} MHz", state.gpu_clock_mhz);
    } else {
        println!("GPU clock: auto");
    }
    println!("GPU range: {}–{} MHz", state.gpu_min_mhz, state.gpu_max_mhz);
}

fn print_rgb_state(state: &RgbStateDto) {
    if !state.available {
        println!("RGB: no RGB LED");
        return;
    }
    println!("RGB: {}", if state.enabled { "on" } else { "off" });
    println!("RGB color: #{:06X}", state.color & 0x00FF_FFFF);
    println!("RGB brightness: {}%", state.brightness);
    let effect = match RgbEffect::from_u8(state.effect) {
        Some(RgbEffect::Breathing) => "breathing",
        Some(RgbEffect::Cycle) => "rainbow",
        Some(RgbEffect::Battery) => "battery",
        _ => "static",
    };
    println!("RGB effect: {effect}");
    println!(
        "RGB battery levels: green >= {}%, blue >= {}%, yellow >= {}% (red < {}%)",
        state.battery_green_at,
        state.battery_blue_at,
        state.battery_yellow_at,
        state.battery_yellow_at
    );
}

fn print_firmware_state(state: &FirmwareStateDto) {
    let show = |label: &str, supported: bool, enabled: bool| {
        if !supported {
            println!("{label}: unsupported");
        } else {
            println!("{label}: {}", if enabled { "on" } else { "off" });
        }
    };
    show("Boot sound", state.boot_sound_supported, state.boot_sound);
    show(
        "MCU power save",
        state.mcu_powersave_supported,
        state.mcu_powersave,
    );
}

fn input_mode_label(mode: &str) -> &'static str {
    match mode {
        "mouse" => "mouse + keyboard",
        "deck" => "Steam Deck (deck-uhid)",
        _ => "gamepad (Xbox 360)",
    }
}

fn print_input_mode(mode: &InputModeDto) {
    if !mode.available {
        println!("Controller mode: InputPlumber not supported");
    } else {
        println!("Controller mode: {}", input_mode_label(&mode.mode));
    }
}

fn print_ac_policy(policy: &AcPolicyDto) {
    println!("AC policy: {}", if policy.enabled { "on" } else { "off" });
    println!("On AC: {}", preset_or_default(&policy.ac_preset));
    println!("On battery: {}", preset_or_default(&policy.battery_preset));
    let source = match policy.on_ac {
        1 => "AC power",
        0 => "battery",
        _ => "unknown",
    };
    println!("Power source: {source}");
}

fn run_status_direct(cli: &Cli) -> Result<(), String> {
    let sysfs = Sysfs::new(
        cli.sysfs_root
            .clone()
            .unwrap_or_else(|| PathBuf::from("/sys")),
    );
    let limits = sysfs
        .power_limits()
        .map_err(|e| format!("failed to read power limits from sysfs: {}", one_line(e)))?;
    let profile = sysfs
        .profile()
        .map_err(|e| format!("failed to read profile from sysfs: {}", one_line(e)))?;
    println!("(daemon not running — reading directly from sysfs)");
    println!(
        "TDP: spl={}W sppt={}W fppt={}W",
        limits[0].current, limits[1].current, limits[2].current
    );
    println!("Profile: {}", profile.as_str());
    match sysfs.charge_limit() {
        Ok(0) => println!("Charge limit: unsupported"),
        Ok(v) => println!("Charge limit: {v}%"),
        Err(_) => println!("Charge limit: unsupported"),
    }
    println!("Active preset: unknown (daemon not running)");
    Ok(())
}

async fn run_status(conn: &Connection, cli: &Cli) -> Result<(), String> {
    let proxy = DaemonProxy::new(conn)
        .await
        .map_err(|e| format!("failed to create D-Bus proxy: {}", one_line(e)))?;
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
        .map_err(|e| format!("failed to create D-Bus proxy: {}", one_line(e)))?;

    match &cli.command {
        Command::Help | Command::Status | Command::Doctor => unreachable!(),
        Command::Tdp(watts) => {
            let (spl, sppt, fppt) = proxy
                .set_tdp(*watts)
                .await
                .map_err(|e| format!("failed to set TDP: {}", one_line(e)))?;
            println!("TDP: spl={spl}W sppt={sppt}W fppt={fppt}W");
        }
        Command::Limits { spl, sppt, fppt } => {
            let (spl, sppt, fppt) = proxy
                .set_power_limits(*spl, *sppt, *fppt)
                .await
                .map_err(|e| format!("failed to set power limits: {}", one_line(e)))?;
            println!("TDP: spl={spl}W sppt={sppt}W fppt={fppt}W");
        }
        Command::Profile(profile) => {
            proxy
                .set_profile(profile.as_str())
                .await
                .map_err(|e| format!("failed to set profile: {}", one_line(e)))?;
            println!("Profile: {}", profile.as_str());
        }
        Command::Charge(percent) => {
            proxy
                .set_charge_limit(*percent)
                .await
                .map_err(|e| format!("failed to set charge limit: {}", one_line(e)))?;
            println!("Charge limit: {percent}%");
        }
        Command::Fan(cmd) => match cmd {
            FanCommand::Show => {
                let state = proxy
                    .get_fan_state()
                    .await
                    .map_err(|e| format!("failed to read fan state: {}", one_line(e)))?;
                print_fan_state(&state);
            }
            FanCommand::Mode(mode) => {
                proxy
                    .set_fan_mode(mode.as_str())
                    .await
                    .map_err(|e| format!("failed to set fan mode: {}", one_line(e)))?;
                println!("Fan mode: {}", mode.as_str());
            }
            FanCommand::Curve(points) => {
                let applied = proxy
                    .set_custom_fan_curve(points.to_vec())
                    .await
                    .map_err(|e| format!("failed to set fan curve: {}", one_line(e)))?;
                println!("Fan curve: {}", format_fan_points(&applied));
            }
        },
        Command::Ac(cmd) => match cmd {
            AcCommand::Show => {
                let policy = proxy
                    .get_ac_policy()
                    .await
                    .map_err(|e| format!("failed to read AC policy: {}", one_line(e)))?;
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
                    .map_err(|e| format!("failed to read AC policy: {}", one_line(e)))?;
                let ac = ac_preset.clone().unwrap_or(current.ac_preset);
                let battery = battery_preset.clone().unwrap_or(current.battery_preset);
                proxy
                    .set_ac_policy(*enabled, &ac, &battery)
                    .await
                    .map_err(|e| format!("failed to set AC policy: {}", one_line(e)))?;
                println!(
                    "AC policy: {} (AC: {}, battery: {})",
                    if *enabled { "on" } else { "off" },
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
                    .map_err(|e| format!("failed to read CPU Boost: {}", one_line(e)))?;
                print_cpu_boost(&state);
            }
            Some(enabled) => {
                proxy
                    .set_cpu_boost(*enabled)
                    .await
                    .map_err(|e| format!("failed to set CPU Boost: {}", one_line(e)))?;
                println!("CPU Boost: {}", if *enabled { "on" } else { "off" });
            }
        },
        Command::GpuClock(mhz) => match mhz {
            None => {
                let state = proxy
                    .get_tuning_state()
                    .await
                    .map_err(|e| format!("failed to read GPU clock: {}", one_line(e)))?;
                print_gpu_clock(&state);
            }
            Some(mhz) => {
                let applied = proxy
                    .set_gpu_clock(*mhz)
                    .await
                    .map_err(|e| format!("failed to set GPU clock: {}", one_line(e)))?;
                if applied == 0 {
                    println!("GPU clock: auto");
                } else {
                    println!("GPU clock: locked {applied} MHz");
                }
            }
        },
        Command::Rgb(cmd) => match cmd {
            RgbCommand::Show => {
                let state = proxy
                    .get_rgb_state()
                    .await
                    .map_err(|e| format!("failed to read RGB state: {}", one_line(e)))?;
                print_rgb_state(&state);
            }
            RgbCommand::Enabled(enabled) => {
                let state = proxy
                    .get_rgb_state()
                    .await
                    .map_err(|e| format!("failed to read RGB state: {}", one_line(e)))?;
                proxy
                    .set_rgb(*enabled, state.color, state.brightness, state.effect)
                    .await
                    .map_err(|e| format!("failed to set RGB: {}", one_line(e)))?;
                println!("RGB: {}", if *enabled { "on" } else { "off" });
            }
            RgbCommand::Effect(effect) => {
                let state = proxy
                    .get_rgb_state()
                    .await
                    .map_err(|e| format!("failed to read RGB state: {}", one_line(e)))?;
                proxy
                    .set_rgb(state.enabled, state.color, state.brightness, effect.to_u8())
                    .await
                    .map_err(|e| format!("failed to set RGB effect: {}", one_line(e)))?;
                println!("RGB effect updated");
            }
            RgbCommand::Color(color) => {
                let state = proxy
                    .get_rgb_state()
                    .await
                    .map_err(|e| format!("failed to read RGB state: {}", one_line(e)))?;
                proxy
                    .set_rgb(state.enabled, *color, state.brightness, state.effect)
                    .await
                    .map_err(|e| format!("failed to set RGB color: {}", one_line(e)))?;
                println!("RGB color: #{color:06X}");
            }
            RgbCommand::Brightness(percent) => {
                let state = proxy
                    .get_rgb_state()
                    .await
                    .map_err(|e| format!("failed to read RGB state: {}", one_line(e)))?;
                proxy
                    .set_rgb(state.enabled, state.color, *percent, state.effect)
                    .await
                    .map_err(|e| format!("failed to set RGB brightness: {}", one_line(e)))?;
                println!("RGB brightness: {percent}%");
            }
            RgbCommand::Levels(None) => {
                let state = proxy
                    .get_rgb_state()
                    .await
                    .map_err(|e| format!("failed to read RGB state: {}", one_line(e)))?;
                println!(
                    "RGB battery levels: green >= {}%, blue >= {}%, yellow >= {}% (red < {}%)",
                    state.battery_green_at,
                    state.battery_blue_at,
                    state.battery_yellow_at,
                    state.battery_yellow_at
                );
            }
            RgbCommand::Levels(Some((green, blue, yellow))) => {
                let (green, blue, yellow) = proxy
                    .set_rgb_battery_levels(*green, *blue, *yellow)
                    .await
                    .map_err(|e| format!("failed to set RGB battery levels: {}", one_line(e)))?;
                println!(
                    "RGB battery levels: green >= {green}%, blue >= {blue}%, yellow >= {yellow}% (red < {yellow}%)"
                );
            }
        },
        Command::Firmware(change) => match change {
            None => {
                let state = proxy
                    .get_firmware_state()
                    .await
                    .map_err(|e| format!("failed to read firmware state: {}", one_line(e)))?;
                print_firmware_state(&state);
            }
            Some((option, enabled)) => {
                proxy
                    .set_firmware_option(option.as_str(), *enabled)
                    .await
                    .map_err(|e| format!("failed to set firmware option: {}", one_line(e)))?;
                println!(
                    "{}: {}",
                    option.cli_name(),
                    if *enabled { "on" } else { "off" }
                );
            }
        },
        Command::InputMode(change) => match change {
            None => {
                let mode = proxy
                    .get_input_mode()
                    .await
                    .map_err(|e| format!("failed to read controller mode: {}", one_line(e)))?;
                print_input_mode(&mode);
            }
            Some(mode) => {
                proxy
                    .set_input_mode(mode)
                    .await
                    .map_err(|e| format!("failed to set controller mode: {}", one_line(e)))?;
                println!("Controller mode: {}", input_mode_label(mode));
            }
        },
        Command::SendKey(key) => {
            proxy
                .send_key(key)
                .await
                .map_err(|e| format!("failed to send key: {}", one_line(e)))?;
            println!("Sent key: {key}");
        }
        Command::Preset(cmd) => match cmd {
            PresetCommand::List => {
                let state = proxy
                    .get_state()
                    .await
                    .map_err(|e| format!("failed to read state: {}", one_line(e)))?;
                print_presets(&state.presets, "");
            }
            PresetCommand::Apply(name) => {
                proxy
                    .apply_preset(name)
                    .await
                    .map_err(|e| format!("failed to apply preset: {}", one_line(e)))?;
                let state = proxy
                    .get_state()
                    .await
                    .map_err(|e| format!("failed to read state: {}", one_line(e)))?;
                println!("Applied preset '{name}':");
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
                    .map_err(|e| format!("failed to save preset: {}", one_line(e)))?;
                println!(
                    "Saved preset '{}': spl={}W sppt={}W fppt={}W profile={}",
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
                    .map_err(|e| format!("failed to delete preset: {}", one_line(e)))?;
                println!("Deleted preset '{name}'");
            }
            PresetCommand::Reset => {
                proxy
                    .reset_default_presets()
                    .await
                    .map_err(|e| format!("failed to reset presets: {}", one_line(e)))?;
                println!("Restored default presets (Silent, Performance, Turbo, Custom)");
            }
        },
    }
    Ok(())
}

fn main() -> ExitCode {
    let cli = match parse_args(std::env::args().skip(1)) {
        Ok(cli) => cli,
        Err(msg) => {
            eprintln!("error: {msg}");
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
            eprintln!("error: {msg}");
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
        parse(args).unwrap_or_else(|e| panic!("failed to parse {args:?}: {e}"))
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
            ok(&["rgb", "levels"]).command,
            Command::Rgb(RgbCommand::Levels(None))
        );
        assert_eq!(
            ok(&["rgb", "levels", "75", "50", "25"]).command,
            Command::Rgb(RgbCommand::Levels(Some((75, 50, 25))))
        );
        assert_eq!(
            ok(&["rgb", "effect", "pin"]).command,
            Command::Rgb(RgbCommand::Effect(RgbEffect::Battery))
        );
        assert_eq!(
            ok(&["rgb", "effect", "battery"]).command,
            Command::Rgb(RgbCommand::Effect(RgbEffect::Battery))
        );
        assert_eq!(
            ok(&["rgb", "effect", "rainbow"]).command,
            Command::Rgb(RgbCommand::Effect(RgbEffect::Cycle))
        );
        assert_eq!(
            ok(&["rgb", "color", "vang"]).command,
            Command::Rgb(RgbCommand::Color(0xFF_80_00))
        );
        assert_eq!(
            ok(&["rgb", "color", "yellow"]).command,
            Command::Rgb(RgbCommand::Color(0xFF_80_00))
        );
        assert!(parse(&["rgb", "effect", "disco"]).is_err());
        assert!(parse(&["rgb", "maybe"]).is_err());
        assert!(parse(&["rgb", "color", "nope"]).is_err());
        assert!(parse(&["rgb", "brightness", "0"]).is_err());
        assert!(parse(&["rgb", "brightness", "101"]).is_err());
        assert!(parse(&["rgb", "levels", "75", "50"]).is_err());
        assert!(parse(&["rgb", "levels", "0", "50", "25"]).is_err());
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
        assert_eq!(
            ok(&["input-mode", "deck"]).command,
            Command::InputMode(Some("deck".into()))
        );
        assert!(parse(&["input-mode", "other"]).is_err());
        assert!(parse(&["input-mode", "gamepad", "extra"]).is_err());

        assert_eq!(
            ok(&["send-key", "f10"]).command,
            Command::SendKey("f10".into())
        );
        assert_eq!(
            ok(&["send-key", "F10"]).command,
            Command::SendKey("f10".into())
        );
        assert!(parse(&["send-key"]).is_err());
        assert!(parse(&["send-key", "enter"]).is_err());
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
        assert_eq!(
            ok(&["preset", "reset"]).command,
            Command::Preset(PresetCommand::Reset)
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
        assert!(
            parse(&[
                "fan", "curve", "9", "10", "20", "30", "40", "50", "60", "80"
            ])
            .is_err()
        );
        assert!(
            parse(&[
                "fan", "curve", "40:9", "45:10", "55:20", "65:30", "75:40", "80:50", "85:60",
                "90:80"
            ])
            .is_err()
        );
        assert!(parse(&["ac", "maybe"]).is_err());
        assert!(parse(&["preset"]).is_err());
        assert!(parse(&["preset", "save", "X", "1", "2", "3"]).is_err());
        assert!(parse(&["--bogus"]).is_err());
        assert!(parse(&["--sysfs-root"]).is_err());
    }
}
