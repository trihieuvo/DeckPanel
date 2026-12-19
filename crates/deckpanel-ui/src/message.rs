//! UI messages, including variants injected by `iced_layershell`.

use deckpanel_core::Telemetry;
use deckpanel_ipc::State as DaemonState;
use iced_layershell::to_layer_message;

use crate::{
    io::IoHandle,
    quick::QuickSnapshot,
    state::{NavAction, UiAction},
};

#[to_layer_message]
#[derive(Debug, Clone)]
pub enum Message {
    Ui(UiAction),
    Key(NavAction, bool),
    Pad(NavAction),
    DebounceTick,
    Redraw,
    IoReady(IoHandle),
    DaemonState(DaemonState),
    DaemonError(String),
    Telemetry(Telemetry),
    QuickState(QuickSnapshot),
    QuickNotice(String),
    QuickShutdownComplete,
    InputReady(Result<(), String>),
    RemoteClose,
    ShutdownComplete,
}
