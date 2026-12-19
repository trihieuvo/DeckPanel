//! UI messages, including variants injected by `iced_layershell`.

use deckpanel_core::{BatteryReading, Telemetry};
use deckpanel_ipc::{
    AcPolicyDto, FanStateDto, FirmwareStateDto, InhibitorDto, InputModeDto, RgbStateDto,
    State as DaemonState, TuningStateDto,
};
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
    FanState(FanStateDto),
    AcPolicy(AcPolicyDto),
    TuningState(TuningStateDto),
    RgbState(RgbStateDto),
    FirmwareState(FirmwareStateDto),
    InputMode(InputModeDto),
    DaemonError(String),
    DaemonNotice(String),
    Telemetry(Telemetry),
    UPowerBattery(Option<BatteryReading>),
    QuickState(QuickSnapshot),
    QuickNotice(String),
    QuickShutdownComplete,
    InputReady(Result<(), String>),
    PowerInhibitors {
        request_id: u64,
        inhibitors: Vec<InhibitorDto>,
        pacman_locked: bool,
    },
    PowerInhibitorError {
        request_id: u64,
        error: String,
    },
    PowerDone,
    PowerError(String),
    SystemSleep,
    RemoteClose,
    ShutdownComplete,
}
