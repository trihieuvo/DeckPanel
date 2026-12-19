mod authorizer;
mod daemon;
mod input_mode;
mod intercept;
mod power;
mod profile;
mod service;
mod signals;
mod traits;
mod uinput;

use std::{error::Error, future::Future, path::PathBuf, pin::Pin, sync::Arc};

use authorizer::{AllowAllAuthorizer, PolkitAuthorizer};
use daemon::DaemonInterface;
use deckpanel_core::Sysfs;
use deckpanel_ipc::{BUS_NAME, OBJECT_PATH};
use futures_util::future::select_all;
use input_mode::InputPlumberModeBackend;
use intercept::InputPlumberIntercept;
use power::{FakePowerBackend, LogindPowerBackend};
use profile::SystemProfileBackend;
use service::Service;
use traits::{
    Authorizer, InputModeBackend, InterceptBackend, KeySender, PowerBackend, ProfileBackend,
};
use uinput::{FakeKeySender, UinputKeySender};
use zbus::Connection;

use power::DEFAULT_SYSFS_ROOT;

const DEFAULT_CONFIG_PATH: &str = "/var/lib/deckpanel/config.toml";

const USAGE: &str = "\
Usage: deckpaneld [--session-bus] [--sysfs-root DIR] [--config FILE] [--no-polkit]

  --session-bus       connect to the session bus instead of the system bus (testing)
  --sysfs-root DIR    read/write hardware under DIR (default: /sys)
  --config FILE       configuration file (default: /var/lib/deckpanel/config.toml)
  --no-polkit         skip authorization; only allowed together with --session-bus";

#[derive(Debug, Clone, PartialEq, Eq)]
struct Args {
    session_bus: bool,
    sysfs_root: PathBuf,
    config: PathBuf,
    no_polkit: bool,
}

fn parse_args<I>(args: I) -> Result<Args, String>
where
    I: IntoIterator<Item = String>,
{
    let mut parsed = Args {
        session_bus: false,
        sysfs_root: PathBuf::from(DEFAULT_SYSFS_ROOT),
        config: PathBuf::from(DEFAULT_CONFIG_PATH),
        no_polkit: false,
    };
    let mut iter = args.into_iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--session-bus" => parsed.session_bus = true,
            "--no-polkit" => parsed.no_polkit = true,
            "--sysfs-root" => {
                let value = iter
                    .next()
                    .ok_or_else(|| "--sysfs-root requires a directory".to_owned())?;
                parsed.sysfs_root = PathBuf::from(value);
            }
            "--config" => {
                let value = iter
                    .next()
                    .ok_or_else(|| "--config requires a file".to_owned())?;
                parsed.config = PathBuf::from(value);
            }
            "--help" | "-h" => return Err("help".into()),
            other => {
                if let Some(value) = other.strip_prefix("--sysfs-root=") {
                    parsed.sysfs_root = PathBuf::from(value);
                } else if let Some(value) = other.strip_prefix("--config=") {
                    parsed.config = PathBuf::from(value);
                } else {
                    return Err(format!("unknown argument: {other}"));
                }
            }
        }
    }
    if parsed.no_polkit && !parsed.session_bus {
        return Err("--no-polkit is only allowed together with --session-bus".into());
    }
    Ok(parsed)
}

fn main() {
    let args = match parse_args(std::env::args().skip(1)) {
        Ok(args) => args,
        Err(msg) => {
            if msg != "help" {
                eprintln!("deckpaneld: {msg}");
            }
            eprintln!("{USAGE}");
            if msg == "help" {
                std::process::exit(0);
            }
            std::process::exit(2);
        }
    };
    if let Err(err) = signals::block_shutdown_signals() {
        eprintln!("deckpaneld: cannot block signals: {err}");
        std::process::exit(1);
    }
    if let Err(err) = zbus::block_on(run(args)) {
        eprintln!("deckpaneld: {err}");
        std::process::exit(1);
    }
}

async fn run(args: Args) -> Result<(), Box<dyn Error>> {
    let conn = if args.session_bus {
        Connection::session().await?
    } else {
        Connection::system().await?
    };

    let use_fake_power = power::use_fake_backend(args.session_bus, &args.sysfs_root);
    let sysfs = Sysfs::new(args.sysfs_root);
    let authorizer: Box<dyn Authorizer> = if args.no_polkit {
        Box::new(AllowAllAuthorizer)
    } else {
        Box::new(PolkitAuthorizer::new(conn.clone()))
    };
    let profile: Box<dyn ProfileBackend> =
        Box::new(SystemProfileBackend::new(conn.clone(), sysfs.clone()));
    let intercept: Box<dyn InterceptBackend> = Box::new(InputPlumberIntercept::new(conn.clone()));
    let input_mode: Box<dyn InputModeBackend> =
        Box::new(InputPlumberModeBackend::new(conn.clone()));
    let power: Box<dyn PowerBackend> = if use_fake_power {
        Box::new(FakePowerBackend::new())
    } else {
        Box::new(LogindPowerBackend::new(conn.clone()))
    };
    let key_sender: Box<dyn KeySender> = if use_fake_power {
        Box::new(FakeKeySender)
    } else {
        Box::new(UinputKeySender::new())
    };

    let service = Arc::new(Service::load(
        sysfs,
        args.config,
        authorizer,
        profile,
        intercept,
        input_mode,
        power,
        key_sender,
    )?);

    if let Err(err) = service.restore_all().await {
        eprintln!("deckpaneld: restoring settings on startup failed: {err}");
    }

    let existing = conn
        .object_server()
        .at(
            OBJECT_PATH,
            DaemonInterface {
                service: service.clone(),
            },
        )
        .await?;
    if existing.is_some() {
        return Err(format!("object already registered at {OBJECT_PATH}").into());
    }
    // Best effort: InputPlumber may be absent. Clear a leftover mouse mode
    // from a previous daemon run and put the gamepad profile back.
    if let Err(err) = service.reset_input_mode_on_startup().await {
        eprintln!("deckpaneld: resetting InputPlumber mode on startup failed: {err}");
    }
    let _ = service.reset_intercept().await;
    conn.request_name(BUS_NAME).await?;

    let tasks: Vec<Pin<Box<dyn Future<Output = ()> + Send>>> = vec![
        Box::pin(signals::watch_name_owner_changed(
            service.clone(),
            conn.clone(),
        )),
        Box::pin(signals::watch_prepare_for_sleep(
            service.clone(),
            conn.clone(),
        )),
        Box::pin(signals::watch_upower(service.clone(), conn.clone())),
        Box::pin(signals::watch_power_profiles(service.clone(), conn.clone())),
        Box::pin(signals::watch_battery_rgb(service.clone())),
        Box::pin(signals::shutdown_signal()),
    ];
    select_all(tasks).await;

    if let Err(err) = service.shutdown().await {
        eprintln!("deckpaneld: shutdown cleanup failed: {err}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Args, String> {
        parse_args(args.iter().map(|s| (*s).to_owned()))
    }

    #[test]
    fn defaults_use_system_paths() {
        let args = parse(&[]).unwrap();
        assert!(!args.session_bus);
        assert!(!args.no_polkit);
        assert_eq!(args.sysfs_root, PathBuf::from("/sys"));
        assert_eq!(args.config, PathBuf::from("/var/lib/deckpanel/config.toml"));
    }

    #[test]
    fn test_flags_are_parsed() {
        let args = parse(&[
            "--session-bus",
            "--sysfs-root",
            "/tmp/fake-sys",
            "--config",
            "/tmp/config.toml",
            "--no-polkit",
        ])
        .unwrap();
        assert!(args.session_bus);
        assert!(args.no_polkit);
        assert_eq!(args.sysfs_root, PathBuf::from("/tmp/fake-sys"));
        assert_eq!(args.config, PathBuf::from("/tmp/config.toml"));

        let args = parse(&["--session-bus", "--config=/tmp/c.toml"]).unwrap();
        assert_eq!(args.config, PathBuf::from("/tmp/c.toml"));
    }

    #[test]
    fn no_polkit_requires_session_bus() {
        assert!(parse(&["--no-polkit"]).is_err());
        assert!(parse(&["--sysfs-root", "/tmp/x", "--no-polkit"]).is_err());
    }

    #[test]
    fn fake_power_backend_is_selected_for_test_flags() {
        let default = parse(&[]).unwrap();
        assert!(!power::use_fake_backend(
            default.session_bus,
            &default.sysfs_root
        ));
        let session = parse(&["--session-bus"]).unwrap();
        assert!(power::use_fake_backend(
            session.session_bus,
            &session.sysfs_root
        ));
        let sysfs = parse(&["--sysfs-root", "/tmp/fake-sys"]).unwrap();
        assert!(power::use_fake_backend(
            sysfs.session_bus,
            &sysfs.sysfs_root
        ));
    }

    #[test]
    fn missing_values_and_unknown_flags_are_rejected() {
        assert!(parse(&["--sysfs-root"]).is_err());
        assert!(parse(&["--config"]).is_err());
        assert!(parse(&["--nope"]).is_err());
    }
}
