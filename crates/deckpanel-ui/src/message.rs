//! UI messages exchanged between background I/O, animation loop, and the view.

use std::{sync::Arc, time::Instant};

use deckpanel_core::{BatteryReading, Telemetry};
use deckpanel_ipc::{
    AcPolicyDto, FanStateDto, FirmwareStateDto, InhibitorDto, InputModeDto, RgbStateDto,
    State as DaemonState, TuningStateDto,
};
use iced::widget::scrollable;

use crate::{
    backdrop::BackdropImage,
    io::IoHandle,
    quick::QuickSnapshot,
    state::{NavAction, UiAction},
};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RenderCaps {
    /// True when rendering with `wgpu` (supports real surface alpha & shadows).
    pub is_gpu: bool,
    /// True when the Wayland compositor advertises blur support.
    pub blur_available: bool,
    /// Logical layer-surface size (used to build the optical glass scene).
    pub surface_w: f32,
    pub surface_h: f32,
}

#[derive(Debug, Clone)]
pub enum Message {
    Ui(UiAction),
    Key(NavAction, bool),
    Pad(NavAction),
    /// A direction held on the gamepad, repeating.
    PadHeld(NavAction),
    DebounceTick,
    AnimTick(Instant),
    Scrolled(scrollable::Viewport),
    WheelScroll(f32),
    TouchDown(f32, Instant),
    TouchMove(f32, Instant),
    TouchUp(Instant),
    TouchCancel,
    RenderCaps(RenderCaps),
    Backdrop(Arc<BackdropImage>),
    IoReady(IoHandle),
    /// The daemon has had long enough to answer.
    SlowConnect,
    /// Closing has taken long enough to have slid out, frames or no frames.
    LeaveDeadline,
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
