mod anim;
mod backdrop;
mod cli;
mod desktop;
mod display;
mod glass;
mod i18n;
mod icons;
mod input;
mod io;
mod layer_host;
mod message;
mod quick;
mod runtime;
mod screen;
mod single;
mod sleep;
mod state;
mod surface;
mod theme;
mod ui;

use std::{path::PathBuf, sync::Mutex};

use cli::{Cli, ResolvedBackend, resolve_backend};
use runtime::RunConfig;

fn main() {
    let cli = match Cli::parse(std::env::args().skip(1)) {
        Ok(cli) => cli,
        Err(error) => {
            eprintln!("deckpanel-ui: {error}");
            eprintln!("{}", cli::help_text());
            std::process::exit(2);
        }
    };

    if cli.help {
        print!("{}", cli::help_text());
        return;
    }

    let backend = resolve_backend(cli.backend, &|key| std::env::var(key).ok());
    let lang = i18n::resolve_lang(cli.lang, &|key| std::env::var(key).ok());
    let socket_path = single::socket_path_from_env();
    let (listener, socket_path) = match single::acquire(&socket_path) {
        Ok(single::Acquired::Primary { listener, path }) => (listener, path),
        // The running instance received the "toggle" notification and will close.
        Ok(single::Acquired::Secondary) => return,
        Err(error) => {
            eprintln!(
                "deckpanel-ui: failed to create socket {}: {error}",
                socket_path.display()
            );
            std::process::exit(1);
        }
    };

    let sysfs_root = cli
        .sysfs_root
        .unwrap_or_else(|| PathBuf::from(runtime::DEFAULT_SYSFS_ROOT));
    let connectors = screen::connectors(&sysfs_root);
    let screen = screen::load();
    let target = screen.target(&connectors);
    let config = RunConfig {
        lang,
        use_session_bus: cli.session_bus,
        sysfs_root: sysfs_root.clone(),
        connectors,
        screen,
        listener: Mutex::new(Some(listener)),
        quick: Mutex::new(None),
    };
    if runtime::install(config).is_err() {
        eprintln!("deckpanel-ui: runtime was already configured");
        std::process::exit(1);
    }

    let result = match backend {
        ResolvedBackend::LayerShell => ui::run_layer_shell(target),
        ResolvedBackend::Floating => ui::run_floating(),
    };
    // The surface is gone; finish stopping helper processes (pactl) before exit.
    runtime::shutdown_quick();
    let _ = std::fs::remove_file(&socket_path);
    if let Some(action) = runtime::take_post_close_action() {
        std::thread::sleep(action.settle());
        let mut actions = desktop::backend_for(cli.session_bus, &sysfs_root);
        if let Err(error) = desktop::run(action, actions.as_mut()) {
            eprintln!("deckpanel-ui: {error}");
        }
    }
    if let Err(error) = result {
        eprintln!("deckpanel-ui: {error}");
        std::process::exit(1);
    }
}
