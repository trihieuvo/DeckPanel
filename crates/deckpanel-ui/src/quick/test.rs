use std::{
    collections::HashMap,
    path::Path,
    process::Command,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use deckpanel_core::RfkillState;

use super::fake::FakeState;
use super::system::{
    PactlWatcher, StopLatch, adapter_from_objects, blocked_by_rfkill, bluetooth_retryable,
    bluetooth_rules, bluetooth_state, command_with_timeout, interfaces_changed_relevant,
    properties_changed_relevant, until_stopped, wifi_rules, wifi_state,
};
use super::worker::{LatestWrite, Worker};
use crate::i18n::Lang;

use super::{
    AudioOutput, DisplayState, FakeBackend, MangoHudState, QuickBackend, QuickCommand, QuickEvent,
    QuickSnapshot, ROTATION_CONFIRM_TIMEOUT, RadioState, Rotation, TRANSITION_TIMEOUT,
    VOLUME_DEBOUNCE, VolumeSnapshot, VrrPolicy, WRITE_INTERVAL, WorkerInput, WpctlVolume,
    pactl_sink_event, parse_wpctl_status, parse_wpctl_volume, spawn_with_backend, use_fake_backend,
};

fn fake_display() -> DisplayState {
    crate::display::FakeDisplayBackend::new().snapshot()
}

fn fake_audio_outputs() -> Vec<AudioOutput> {
    vec![
        AudioOutput {
            id: 52,
            name: "Ryzen HD Audio Controller Analog Stereo".into(),
            is_default: true,
        },
        AudioOutput {
            id: 89,
            name: "Radeon High Definition Audio Controller Digital Stereo (HDMI)".into(),
            is_default: false,
        },
    ]
}

fn fake_wifi(enabled: bool) -> RadioState {
    RadioState {
        available: true,
        enabled,
        ..RadioState::default()
    }
}

fn fake_bluetooth(enabled: bool) -> RadioState {
    RadioState {
        available: true,
        enabled,
        ..RadioState::default()
    }
}

#[test]
fn parses_wpctl_volume_variants() {
    let normal = parse_wpctl_volume("Volume: 0.65\n").unwrap();
    assert_eq!(normal.volume, 0.65);
    assert!(!normal.muted);
    assert_eq!(normal.percent(), 65);

    let muted = parse_wpctl_volume("Volume: 0.30 [MUTED]\n").unwrap();
    assert_eq!(muted.volume, 0.30);
    assert!(muted.muted);
    assert_eq!(muted.percent(), 30);

    // Above 1.0 is valid output; the slider clamps it to 100 %.
    let loud = parse_wpctl_volume("Volume: 1.50\n").unwrap();
    assert_eq!(loud.volume, 1.5);
    assert!(!loud.muted);
    assert_eq!(loud.percent(), 100);

    assert_eq!(
        parse_wpctl_volume("Volume: 0.00 [MUTED]").unwrap(),
        WpctlVolume {
            volume: 0.0,
            muted: true
        }
    );

    for broken in [
        "",
        "Volume:\n",
        "Volume: abc\n",
        "Volume: NaN\n",
        "Volume: -0.2\n",
        "Volume: inf\n",
        "Something else 0.5\n",
    ] {
        assert_eq!(parse_wpctl_volume(broken), None, "input: {broken:?}");
    }
}

#[test]
fn filters_pactl_events_for_sink_source_and_server_only() {
    assert!(pactl_sink_event("Event 'change' on sink #52"));
    assert!(pactl_sink_event("Event 'new' on sink #1"));
    assert!(pactl_sink_event("Event 'remove' on sink #3"));
    assert!(pactl_sink_event("Event 'change' on source #53"));
    assert!(pactl_sink_event("Event 'change' on server #1"));
    assert!(pactl_sink_event("Event 'new' on server #1"));

    assert!(!pactl_sink_event("Event 'change' on sink-input #252"));
    assert!(!pactl_sink_event("Event 'change' on source-output #7"));
    assert!(!pactl_sink_event("Event 'change' on card #44"));
    assert!(!pactl_sink_event(""));
    assert!(!pactl_sink_event("garbage"));
}

#[test]
fn parses_wpctl_status_audio_sinks_only() {
    let sample = r#"PipeWire 'pipewire-0' [1.6.12, trihieuvo@HowardVoHandheld, cookie:2442218351]
 └─ Clients:
        32. kwin_wayland                        [1.6.12, trihieuvo@HowardVoHandheld, pid:1525]

Audio
 ├─ Devices:
 │      43. Radeon High Definition Audio Controller [alsa]
 │      44. Ryzen HD Audio Controller           [alsa]
 │  
 ├─ Sinks:
 │  *   52. Ryzen HD Audio Controller Analog Stereo [vol: 0.95]
 │      89. Radeon High Definition Audio Controller Digital Stereo (HDMI) [vol: 0.02]
 │  
 ├─ Sources:
 │  *   53. Ryzen HD Audio Controller Analog Stereo [vol: 0.13]
 │  
 ├─ Filters:
 │  
 └─ Streams:
       119. Brave                                                       

Video
 ├─ Devices:
 │  
 ├─ Sinks:
 │      120. Fake Video Sink [vol: 0.50]
 │  
 ├─ Sources:
 │  
 └─ Streams:

Settings
 └─ Default Configured Devices:
         0. Audio/Sink    bluez_output.25_05_13_B6_3A_E2.1
"#;
    let outputs = parse_wpctl_status(sample);
    assert_eq!(
        outputs,
        vec![
            AudioOutput {
                id: 52,
                name: "Ryzen HD Audio Controller Analog Stereo".into(),
                is_default: true,
            },
            AudioOutput {
                id: 89,
                name: "Radeon High Definition Audio Controller Digital Stereo (HDMI)".into(),
                is_default: false,
            },
        ]
    );
    assert!(parse_wpctl_status("").is_empty());
    assert!(parse_wpctl_status("Video\n ├─ Sinks:\n │ * 1. Nope\n").is_empty());
}

#[test]
fn latest_write_keeps_only_last_and_spaces_writes() {
    let mut queue = LatestWrite::<u8>::new();
    let t0 = Instant::now();
    queue.submit(10);
    assert_eq!(queue.take_due(t0, WRITE_INTERVAL), Some(10));

    // Rapid drag updates: only the last value is kept.
    queue.submit(20);
    queue.submit(30);
    queue.submit(40);
    assert_eq!(
        queue.take_due(t0 + Duration::from_millis(49), WRITE_INTERVAL),
        None
    );
    assert_eq!(
        queue.take_due(t0 + WRITE_INTERVAL, WRITE_INTERVAL),
        Some(40)
    );

    // Another update still waits for the spacing, then flushing at close
    // writes the final value even if the interval has not elapsed.
    queue.submit(55);
    assert_eq!(
        queue.take_due(t0 + Duration::from_millis(70), WRITE_INTERVAL),
        None
    );
    queue.submit(70);
    assert_eq!(queue.take_now(), Some(70));
    assert_eq!(queue.take_now(), None);
}

#[test]
fn timeout_kills_and_reaps_child() {
    let mut command = Command::new("sleep");
    command.arg("10");
    let started = Instant::now();
    let error = command_with_timeout(command, Duration::from_millis(80)).unwrap_err();
    assert!(error.contains("timed out"), "{error}");
    assert!(started.elapsed() < Duration::from_secs(2));
}

#[test]
fn short_command_captures_output() {
    let mut command = Command::new("echo");
    command.arg("xin chào");
    let output = command_with_timeout(command, Duration::from_secs(1)).unwrap();
    assert!(output.status.success());
    assert_eq!(output.stdout.trim(), "xin chào");
    assert!(output.stderr.is_empty());
}

#[test]
fn fake_is_selected_for_session_bus_or_other_sysfs_root() {
    assert!(!use_fake_backend(false, Path::new("/sys")));
    assert!(use_fake_backend(true, Path::new("/sys")));
    assert!(use_fake_backend(false, Path::new("/tmp/fake-sys")));
    assert!(use_fake_backend(true, Path::new("/tmp/fake-sys")));
}

#[test]
fn fake_backend_handles_missing_controls_and_records_writes() {
    let mut fake = FakeBackend::new();
    assert_eq!(fake.brightness(), Some(50));
    assert_eq!(
        fake.volume(),
        Some(VolumeSnapshot {
            percent: 50,
            muted: false
        })
    );
    fake.set_brightness(80).unwrap();
    fake.set_volume(25).unwrap();
    fake.set_mute(true).unwrap();
    assert_eq!(fake.state().brightness, Some(80));
    assert_eq!(
        fake.state().volume,
        Some(VolumeSnapshot {
            percent: 25,
            muted: true
        })
    );
    assert_eq!(
        fake.writes(),
        vec!["brightness:80", "volume:25", "mute:true"]
    );

    let mut no_backlight = FakeBackend::without_brightness();
    assert_eq!(no_backlight.brightness(), None);
    assert!(no_backlight.set_brightness(50).is_err());
    assert!(no_backlight.writes().is_empty());

    let mut no_audio = FakeBackend::without_audio();
    assert_eq!(no_audio.volume(), None);
    assert!(no_audio.set_volume(50).is_err());
    assert!(no_audio.set_mute(true).is_err());
    assert!(no_audio.writes().is_empty());
}

#[test]
fn flush_writes_pending_slider_values_immediately() {
    let fake = FakeBackend::new();
    let probe = fake.clone();
    let (events_tx, events_rx) = mpsc::channel();
    let handle = spawn_with_backend(Box::new(fake), Lang::En, move |event| {
        let _ = events_tx.send(event);
    });
    let _ = events_rx.recv_timeout(Duration::from_secs(1)).unwrap();
    handle.send(QuickCommand::SetVolume(60));
    handle.send(QuickCommand::SetVolume(75));
    handle.send(QuickCommand::SetBrightness(80));
    handle.flush();
    assert_eq!(probe.writes().last().map(String::as_str), Some("volume:75"));
    assert!(probe.writes().contains(&"brightness:80".to_owned()));
    handle.shutdown();
}

#[test]
fn worker_writes_latest_value_on_shutdown_and_acks() {
    let fake = FakeBackend::new();
    let probe = fake.clone();
    let (events_tx, events_rx) = mpsc::channel();
    let handle = spawn_with_backend(Box::new(fake), Lang::En, move |event| {
        let _ = events_tx.send(event);
    });
    let initial = events_rx.recv_timeout(Duration::from_secs(1)).unwrap();
    assert_eq!(
        initial,
        QuickEvent::State(QuickSnapshot {
            brightness: Some(50),
            volume: Some(50),
            volume_muted: false,
            audio_outputs: fake_audio_outputs(),
            mic_muted: Some(false),
            display: fake_display(),
            mangohud: MangoHudState {
                available: true,
                visible: true,
            },
            wifi: fake_wifi(true),
            bluetooth: fake_bluetooth(false),
        })
    );

    handle.send(QuickCommand::SetVolume(60));
    handle.send(QuickCommand::SetVolume(75));
    handle.send(QuickCommand::SetBrightness(80));
    handle.shutdown();

    loop {
        let event = events_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        if event == QuickEvent::ShutdownComplete {
            break;
        }
    }
    assert_eq!(probe.state().brightness, Some(80));
    assert_eq!(probe.state().volume.unwrap().percent, 75);
    assert_eq!(probe.writes().last().map(String::as_str), Some("volume:75"));
    assert!(probe.writes().contains(&"brightness:80".to_owned()));
}

#[test]
fn worker_polls_brightness_and_only_emits_changes() {
    let fake = FakeBackend::new();
    let probe = fake.clone();
    let (events_tx, events_rx) = mpsc::channel();
    let handle = spawn_with_backend(Box::new(fake), Lang::En, move |event| {
        let _ = events_tx.send(event);
    });
    let initial = events_rx.recv_timeout(Duration::from_secs(1)).unwrap();
    assert_eq!(
        initial,
        QuickEvent::State(QuickSnapshot {
            brightness: Some(50),
            volume: Some(50),
            volume_muted: false,
            audio_outputs: fake_audio_outputs(),
            mic_muted: Some(false),
            display: fake_display(),
            mangohud: MangoHudState {
                available: true,
                visible: true,
            },
            wifi: fake_wifi(true),
            bluetooth: fake_bluetooth(false),
        })
    );

    // Same value: no second message.
    handle.poll_brightness();
    assert!(events_rx.recv_timeout(Duration::from_millis(100)).is_err());

    probe.external_brightness(Some(30));
    handle.poll_brightness();
    let changed = events_rx.recv_timeout(Duration::from_secs(1)).unwrap();
    assert_eq!(
        changed,
        QuickEvent::State(QuickSnapshot {
            brightness: Some(30),
            volume: Some(50),
            volume_muted: false,
            audio_outputs: fake_audio_outputs(),
            mic_muted: Some(false),
            display: fake_display(),
            mangohud: MangoHudState {
                available: true,
                visible: true,
            },
            wifi: fake_wifi(true),
            bluetooth: fake_bluetooth(false),
        })
    );
    handle.shutdown();
    loop {
        let event = events_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        if event == QuickEvent::ShutdownComplete {
            break;
        }
    }
}

#[test]
fn worker_ignores_commands_when_control_missing() {
    let fake = FakeBackend::without_audio();
    let probe = fake.clone();
    let (events_tx, events_rx) = mpsc::channel();
    let handle = spawn_with_backend(Box::new(fake), Lang::En, move |event| {
        let _ = events_tx.send(event);
    });
    let initial = events_rx.recv_timeout(Duration::from_secs(1)).unwrap();
    assert_eq!(
        initial,
        QuickEvent::State(QuickSnapshot {
            brightness: Some(50),
            volume: None,
            volume_muted: false,
            audio_outputs: Vec::new(),
            mic_muted: None,
            display: fake_display(),
            mangohud: MangoHudState {
                available: true,
                visible: true,
            },
            wifi: fake_wifi(true),
            bluetooth: fake_bluetooth(false),
        })
    );
    handle.send(QuickCommand::SetVolume(80));
    handle.send(QuickCommand::SetMute(true));
    handle.send(QuickCommand::SetAudioOutput(52));
    handle.send(QuickCommand::SetMicMute(true));
    handle.shutdown();
    loop {
        let event = events_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        if event == QuickEvent::ShutdownComplete {
            break;
        }
    }
    assert!(probe.writes().is_empty());
}

fn started_worker(
    fake: FakeBackend,
) -> (
    Worker,
    mpsc::Receiver<WorkerInput>,
    mpsc::Receiver<QuickEvent>,
) {
    let (input_tx, input_rx) = mpsc::channel();
    let (event_tx, event_rx) = mpsc::channel();
    let mut worker = Worker::new(
        Box::new(fake),
        Lang::En,
        Box::new(move |event| {
            let _ = event_tx.send(event);
        }),
        input_tx,
    );
    worker.start();
    (worker, input_rx, event_rx)
}

#[test]
fn worker_drops_duplicate_radio_commands_while_busy() {
    let fake = FakeBackend::new();
    fake.set_state(FakeState {
        wifi: fake_wifi(false),
        bluetooth: fake_bluetooth(false),
        ..FakeState::default()
    });
    fake.hold_wireless();
    let probe = fake.clone();
    let (mut worker, input_rx, events_rx) = started_worker(fake);
    let _initial = events_rx.recv_timeout(Duration::from_secs(1)).unwrap();

    let t0 = Instant::now();
    worker.handle_command(QuickCommand::SetWifi(true), t0);
    assert_eq!(probe.writes(), vec!["wifi:true"]);
    // Duplicate commands while busy are dropped, including just before 3s.
    worker.handle_command(
        QuickCommand::SetWifi(false),
        t0 + Duration::from_millis(100),
    );
    worker.handle_command(
        QuickCommand::SetWifi(true),
        t0 + TRANSITION_TIMEOUT - Duration::from_millis(1),
    );
    assert_eq!(probe.writes(), vec!["wifi:true"]);

    // Bluetooth obeys the same rule independently.
    worker.handle_command(QuickCommand::SetBluetooth(true), t0);
    worker.handle_command(
        QuickCommand::SetBluetooth(false),
        t0 + Duration::from_secs(1),
    );
    assert_eq!(probe.writes(), vec!["wifi:true", "bluetooth:true"]);

    // After the 3s cap the transition is no longer busy.
    worker.process_due(t0 + TRANSITION_TIMEOUT);
    // A late completion from the timed-out transition is stale and ignored.
    probe.complete_next_wireless(Ok(()));
    let stale = input_rx.recv_timeout(Duration::from_secs(1)).unwrap();
    worker.handle_input(stale, t0 + TRANSITION_TIMEOUT);
    assert_eq!(probe.writes().len(), 2);

    // Bluetooth state is still the real off value in the fake, so a new
    // transition is accepted once the cap expired.
    worker.handle_command(
        QuickCommand::SetBluetooth(true),
        t0 + TRANSITION_TIMEOUT + Duration::from_millis(1),
    );
    assert_eq!(
        probe.writes(),
        vec!["wifi:true", "bluetooth:true", "bluetooth:true"]
    );
}

#[test]
fn worker_ignores_radio_commands_without_adapter_or_hard_block() {
    let fake = FakeBackend::new();
    fake.set_state(FakeState {
        wifi: RadioState::default(),
        bluetooth: RadioState {
            available: true,
            enabled: false,
            hardware_blocked: true,
            ..RadioState::default()
        },
        ..FakeState::default()
    });
    let probe = fake.clone();
    let (mut worker, _input_rx, events_rx) = started_worker(fake);
    let _initial = events_rx.recv_timeout(Duration::from_secs(1)).unwrap();

    let t0 = Instant::now();
    worker.handle_command(QuickCommand::SetWifi(true), t0);
    worker.handle_command(QuickCommand::SetWifi(false), t0);
    worker.handle_command(QuickCommand::SetBluetooth(true), t0);
    worker.handle_command(QuickCommand::SetBluetooth(false), t0);
    assert!(probe.writes().is_empty());

    let mut notices = Vec::new();
    while let Ok(event) = events_rx.try_recv() {
        if let QuickEvent::Notice(notice) = event {
            notices.push(notice);
        }
    }
    assert!(
        notices.iter().any(|notice| notice.contains("Bluetooth")),
        "hard block must be reported: {notices:?}"
    );
}

#[test]
fn worker_reports_radio_error_and_restores_real_state() {
    let fake = FakeBackend::new();
    fake.set_state(FakeState {
        wifi: fake_wifi(true),
        bluetooth: fake_bluetooth(true),
        ..FakeState::default()
    });
    fake.fail_wifi("NetworkManager refused");
    fake.fail_bluetooth("BlueZ refused");
    let probe = fake.clone();
    let (mut worker, input_rx, events_rx) = started_worker(fake);
    let _initial = events_rx.recv_timeout(Duration::from_secs(1)).unwrap();

    let t0 = Instant::now();
    worker.handle_command(QuickCommand::SetWifi(false), t0);
    assert_eq!(probe.writes(), vec!["wifi:false"]);
    assert!(probe.state().wifi.enabled);
    let done = input_rx.recv_timeout(Duration::from_secs(1)).unwrap();
    worker.handle_input(done, t0 + Duration::from_millis(10));

    let mut notice = None;
    let mut state = None;
    while let Ok(event) = events_rx.try_recv() {
        match event {
            QuickEvent::Notice(message) => notice = Some(message),
            QuickEvent::State(snapshot) => state = Some(snapshot),
            QuickEvent::ShutdownComplete => {}
        }
    }
    assert!(
        notice
            .as_deref()
            .is_some_and(|message| message.contains("NetworkManager")),
        "expected Wi-Fi error notice, got {notice:?}"
    );
    let state = state.expect("state after error");
    assert!(state.wifi.enabled, "real state must be restored");
    assert!(!state.wifi.busy);

    // Same rule for Bluetooth, including re-reading the real state.
    worker.handle_command(
        QuickCommand::SetBluetooth(false),
        t0 + Duration::from_secs(1),
    );
    let done = input_rx.recv_timeout(Duration::from_secs(1)).unwrap();
    worker.handle_input(done, t0 + Duration::from_millis(1010));
    let mut notice = None;
    let mut state = None;
    while let Ok(event) = events_rx.try_recv() {
        match event {
            QuickEvent::Notice(message) => notice = Some(message),
            QuickEvent::State(snapshot) => state = Some(snapshot),
            QuickEvent::ShutdownComplete => {}
        }
    }
    assert!(
        notice
            .as_deref()
            .is_some_and(|message| message.contains("BlueZ")),
        "expected Bluetooth error notice, got {notice:?}"
    );
    let state = state.expect("state after error");
    assert!(state.bluetooth.enabled);
    assert!(!state.bluetooth.busy);
}

#[test]
fn worker_soft_blocked_bluetooth_enable_is_sent_and_reports_change() {
    let fake = FakeBackend::new();
    fake.set_state(FakeState {
        bluetooth: RadioState {
            available: true,
            enabled: false,
            soft_blocked: true,
            ..RadioState::default()
        },
        ..FakeState::default()
    });
    let probe = fake.clone();
    let (mut worker, input_rx, events_rx) = started_worker(fake);
    let _initial = events_rx.recv_timeout(Duration::from_secs(1)).unwrap();
    let t0 = Instant::now();
    worker.handle_command(QuickCommand::SetBluetooth(true), t0);
    assert_eq!(probe.writes(), vec!["bluetooth:true"]);
    let done = input_rx.recv_timeout(Duration::from_secs(1)).unwrap();
    worker.handle_input(done, t0 + Duration::from_millis(10));
    let mut state = None;
    while let Ok(event) = events_rx.try_recv() {
        if let QuickEvent::State(snapshot) = event {
            state = Some(snapshot);
        }
    }
    let state = state.expect("state after enabling");
    assert!(state.bluetooth.enabled);
    assert!(!state.bluetooth.soft_blocked);
    assert!(!state.bluetooth.busy);
}

#[test]
fn worker_updates_radio_state_on_backend_notification() {
    let fake = FakeBackend::new();
    let probe = fake.clone();
    let (mut worker, input_rx, events_rx) = started_worker(fake);
    let _initial = events_rx.recv_timeout(Duration::from_secs(1)).unwrap();
    let mut state = probe.state();
    state.wifi = RadioState {
        available: true,
        enabled: false,
        ..RadioState::default()
    };
    probe.set_state(state);
    probe.notify_wireless();
    let notify = input_rx.recv_timeout(Duration::from_secs(1)).unwrap();
    worker.handle_input(notify, Instant::now());
    let event = events_rx.recv_timeout(Duration::from_secs(1)).unwrap();
    let QuickEvent::State(snapshot) = event else {
        panic!("expected state event, got {event:?}");
    };
    assert!(snapshot.wifi.available);
    assert!(!snapshot.wifi.enabled);
}

fn temp_path(tag: &str) -> std::path::PathBuf {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    std::env::temp_dir().join(format!(
        "deckpanel-quick-{tag}-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ))
}

fn wait_for_file(path: &Path) -> String {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if let Ok(text) = std::fs::read_to_string(path)
            && !text.trim().is_empty()
        {
            return text;
        }
        assert!(Instant::now() < deadline, "timeout waiting for {path:?}");
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn fake_backend_handles_audio_outputs_and_mic() {
    let mut fake = FakeBackend::new();
    assert_eq!(fake.audio_outputs(), fake_audio_outputs());
    assert_eq!(fake.mic_muted(), Some(false));
    fake.set_audio_output(89).unwrap();
    let outputs = fake.audio_outputs();
    assert!(!outputs[0].is_default);
    assert!(outputs[1].is_default);
    assert!(fake.set_audio_output(999).is_err());
    fake.set_mic_mute(true).unwrap();
    assert_eq!(fake.mic_muted(), Some(true));
    assert_eq!(fake.writes(), vec!["audio-output:89", "mic-mute:true"]);

    let mut missing = FakeBackend::without_audio();
    assert!(missing.audio_outputs().is_empty());
    assert_eq!(missing.mic_muted(), None);
    assert!(missing.set_audio_output(52).is_err());
    assert!(missing.set_mic_mute(true).is_err());
    assert!(missing.writes().is_empty());
}

#[test]
fn worker_changes_audio_output_and_mic_and_reports_errors() {
    let fake = FakeBackend::new();
    let probe = fake.clone();
    let (mut worker, _input_rx, events_rx) = started_worker(fake);
    let _initial = events_rx.recv_timeout(Duration::from_secs(1)).unwrap();

    let t0 = Instant::now();
    worker.handle_command(QuickCommand::SetAudioOutput(89), t0);
    let mut last = None;
    while let Ok(event) = events_rx.try_recv() {
        if let QuickEvent::State(snapshot) = event {
            last = Some(snapshot);
        }
    }
    let snapshot = last.expect("state after changing output");
    assert!(snapshot.audio_outputs[1].is_default);
    assert_eq!(probe.writes(), vec!["audio-output:89"]);

    worker.handle_command(QuickCommand::SetMicMute(true), t0);
    let mut last = None;
    while let Ok(event) = events_rx.try_recv() {
        if let QuickEvent::State(snapshot) = event {
            last = Some(snapshot);
        }
    }
    assert_eq!(last.expect("state after mic toggle").mic_muted, Some(true));
    assert_eq!(probe.writes().last().map(String::as_str), Some("mic-mute:true"));

    // A failed change reports a notice and keeps the real backend state.
    probe.fail_audio_output("sink unplugged");
    worker.handle_command(QuickCommand::SetAudioOutput(52), t0);
    let mut notice = None;
    let mut last = None;
    while let Ok(event) = events_rx.try_recv() {
        match event {
            QuickEvent::Notice(message) => notice = Some(message),
            QuickEvent::State(snapshot) => last = Some(snapshot),
            QuickEvent::ShutdownComplete => {}
        }
    }
    assert!(notice.as_deref().is_some_and(|m| m.contains("sink unplugged")));
    assert!(last.expect("refreshed state").audio_outputs[1].is_default);

    probe.fail_mic_mute("mic busy");
    worker.handle_command(QuickCommand::SetMicMute(false), t0);
    let mut notice = None;
    let mut last = None;
    while let Ok(event) = events_rx.try_recv() {
        match event {
            QuickEvent::Notice(message) => notice = Some(message),
            QuickEvent::State(snapshot) => last = Some(snapshot),
            QuickEvent::ShutdownComplete => {}
        }
    }
    assert!(notice.as_deref().is_some_and(|m| m.contains("mic busy")));
    assert_eq!(last.expect("refreshed state").mic_muted, Some(true));
}

#[test]
fn worker_refreshes_audio_list_and_mic_after_pactl_event() {
    let fake = FakeBackend::new();
    let probe = fake.clone();
    let (mut worker, input_rx, events_rx) = started_worker(fake);
    let _initial = events_rx.recv_timeout(Duration::from_secs(1)).unwrap();

    let mut state = probe.state();
    state.audio_outputs = vec![AudioOutput {
        id: 90,
        name: "Tai nghe USB".into(),
        is_default: true,
    }];
    state.mic_muted = Some(true);
    probe.set_state(state);
    probe.notify_volume();
    let notify = input_rx.recv_timeout(Duration::from_secs(1)).unwrap();
    let t0 = Instant::now();
    worker.handle_input(notify, t0);
    worker.process_due(t0 + super::VOLUME_DEBOUNCE);
    let mut last = None;
    while let Ok(event) = events_rx.try_recv() {
        if let QuickEvent::State(snapshot) = event {
            last = Some(snapshot);
        }
    }
    let snapshot = last.expect("audio refresh");
    assert_eq!(snapshot.audio_outputs.len(), 1);
    assert_eq!(snapshot.audio_outputs[0].name, "Tai nghe USB");
    assert_eq!(snapshot.mic_muted, Some(true));
}

#[test]
fn volume_pactl_read_is_deferred_past_adjust_suppress_window() {
    let fake = FakeBackend::new();
    let probe = fake.clone();
    let (mut worker, input_rx, events_rx) = started_worker(fake);
    let _initial = events_rx.recv_timeout(Duration::from_secs(1)).unwrap();

    let t0 = Instant::now();
    worker.handle_command(QuickCommand::SetVolume(60), t0);
    worker.process_due(t0);
    // Drain the volume state event from the write.
    while events_rx.try_recv().is_ok() {}

    // A pactl event arrives while the adjustment suppression is active.
    let mut state = probe.state();
    state.audio_outputs = vec![AudioOutput {
        id: 90,
        name: "Tai nghe USB".into(),
        is_default: true,
    }];
    probe.set_state(state);
    probe.notify_volume();
    let notify = input_rx.recv_timeout(Duration::from_secs(1)).unwrap();
    worker.handle_input(notify, t0 + Duration::from_millis(10));

    // Its 40 ms debounce fires inside the 350 ms suppress window. The worker
    // must not call refresh_audio_meta or refresh_audio yet.
    worker.process_due(t0 + VOLUME_DEBOUNCE + Duration::from_millis(5));
    assert!(
        events_rx.try_recv().is_err(),
        "audio must not be refreshed inside the suppress window"
    );

    // Once the suppression window ends, the deferred read runs and sees it.
    worker.process_due(t0 + super::ADJUST_SUPPRESS);
    let mut last = None;
    while let Ok(event) = events_rx.try_recv() {
        if let QuickEvent::State(snapshot) = event {
            last = Some(snapshot);
        }
    }
    let snapshot = last.expect("deferred audio refresh");
    assert_eq!(snapshot.audio_outputs.len(), 1);
    assert_eq!(snapshot.audio_outputs[0].name, "Tai nghe USB");
}

#[test]
fn worker_changes_display_modes_and_reports_errors() {
    let fake = FakeBackend::new();
    let probe = fake.clone();
    let display = probe.display_backend();
    let (mut worker, _input_rx, events_rx) = started_worker(fake);
    let initial = events_rx.recv_timeout(Duration::from_secs(1)).unwrap();
    let QuickEvent::State(initial) = initial else {
        panic!("expected initial state");
    };
    assert_eq!(initial.display, fake_display());
    assert_eq!(initial.display.resolution, "1600x900");

    let t0 = Instant::now();
    worker.handle_command(QuickCommand::SetRefreshRate(60), t0);
    let mut last = None;
    while let Ok(event) = events_rx.try_recv() {
        if let QuickEvent::State(snapshot) = event {
            last = Some(snapshot);
        }
    }
    let snapshot = last.expect("state after refresh change");
    assert_eq!(snapshot.display.resolution, "1600x900");
    assert!(snapshot.display.is_current_hz(60));
    assert_eq!(display.writes(), vec!["refresh:60"]);

    worker.handle_command(QuickCommand::SetVrr(VrrPolicy::Always), t0);
    let mut last = None;
    while let Ok(event) = events_rx.try_recv() {
        if let QuickEvent::State(snapshot) = event {
            last = Some(snapshot);
        }
    }
    assert_eq!(
        last.expect("state after VRR change").display.vrr,
        Some(VrrPolicy::Always)
    );
    assert_eq!(display.writes().last().map(String::as_str), Some("vrr:always"));

    display.fail_refresh("mode busy");
    worker.handle_command(QuickCommand::SetRefreshRate(120), t0);
    let mut notice = None;
    let mut last = None;
    while let Ok(event) = events_rx.try_recv() {
        match event {
            QuickEvent::Notice(message) => notice = Some(message),
            QuickEvent::State(snapshot) => last = Some(snapshot),
            QuickEvent::ShutdownComplete => {}
        }
    }
    assert!(notice.as_deref().is_some_and(|m| m.contains("mode busy")));
    assert!(
        last.expect("refreshed display")
            .display
            .is_current_hz(60)
    );

    display.fail_vrr("VRR busy");
    worker.handle_command(QuickCommand::SetVrr(VrrPolicy::Never), t0);
    let mut notice = None;
    let mut last = None;
    while let Ok(event) = events_rx.try_recv() {
        match event {
            QuickEvent::Notice(message) => notice = Some(message),
            QuickEvent::State(snapshot) => last = Some(snapshot),
            QuickEvent::ShutdownComplete => {}
        }
    }
    assert!(notice.as_deref().is_some_and(|m| m.contains("VRR busy")));
    assert_eq!(
        last.expect("refreshed display").display.vrr,
        Some(VrrPolicy::Always)
    );
}

#[test]
fn pactl_stop_kills_running_child_and_does_not_deadlock() {
    let marker = temp_path("pactl-pid");
    let script = format!("echo $$ > '{}'; exec sleep 10", marker.display());
    let mut watcher = PactlWatcher::spawn_with("sh", &["-c", &script], Box::new(|| {}));
    let pid: u32 = wait_for_file(&marker).trim().parse().unwrap();
    let started = Instant::now();
    watcher.stop();
    assert!(started.elapsed() < Duration::from_secs(1));
    assert!(
        !Path::new("/proc").join(pid.to_string()).exists(),
        "pactl child must be killed and reaped"
    );
    let _ = std::fs::remove_file(marker);
}

#[test]
fn pactl_stop_wakes_restart_wait_immediately() {
    let runs = temp_path("pactl-runs");
    let script = format!("echo run >> '{}'; exit 0", runs.display());
    let mut watcher = PactlWatcher::spawn_with("sh", &["-c", &script], Box::new(|| {}));
    wait_for_file(&runs);
    // Give the watcher time to enter its 2 s restart wait.
    thread::sleep(Duration::from_millis(50));
    let started = Instant::now();
    watcher.stop();
    assert!(started.elapsed() < Duration::from_millis(500));
    let count = std::fs::read_to_string(&runs)
        .unwrap_or_default()
        .lines()
        .count();
    assert_eq!(count, 1, "must not restart during the wait");
    let _ = std::fs::remove_file(runs);
}

#[test]
fn until_stopped_cancels_a_pending_future() {
    let stop = StopLatch::new();
    let stopper = stop.clone();
    let started = Instant::now();
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(20));
        stopper.stop();
    });
    let cancelled = zbus::block_on(until_stopped(&stop, std::future::pending::<()>()));
    assert!(cancelled.is_none());
    assert!(started.elapsed() < Duration::from_secs(1));

    let stop = StopLatch::new();
    let ready = zbus::block_on(until_stopped(&stop, async { 42 }));
    assert_eq!(ready, Some(42));
}

#[test]
fn worker_updates_snapshot_after_writes_so_radio_event_keeps_values() {
    let fake = FakeBackend::new();
    let (mut worker, _input_rx, events_rx) = started_worker(fake);
    let _initial = events_rx.recv_timeout(Duration::from_secs(1)).unwrap();
    let t0 = Instant::now();
    worker.handle_command(QuickCommand::SetBrightness(80), t0);
    worker.handle_command(QuickCommand::SetVolume(65), t0);
    worker.handle_command(QuickCommand::SetMute(true), t0);
    worker.process_due(t0);
    let mut last = None;
    while let Ok(event) = events_rx.try_recv() {
        if let QuickEvent::State(snapshot) = event {
            last = Some(snapshot);
        }
    }
    let snapshot = last.expect("state after writes");
    assert_eq!(snapshot.brightness, Some(80));
    assert_eq!(snapshot.volume, Some(65));
    assert!(snapshot.volume_muted);

    // The next full snapshot (e.g. after pressing Wi-Fi) must not revert the sliders.
    worker.handle_command(QuickCommand::SetWifi(false), t0 + Duration::from_secs(1));
    let mut last = None;
    while let Ok(event) = events_rx.try_recv() {
        if let QuickEvent::State(snapshot) = event {
            last = Some(snapshot);
        }
    }
    let snapshot = last.expect("radio state");
    assert_eq!(snapshot.brightness, Some(80));
    assert_eq!(snapshot.volume, Some(65));
    assert!(snapshot.volume_muted);
    assert!(snapshot.wifi.busy);
}

#[test]
fn worker_write_errors_force_real_values_back_to_the_ui() {
    let fake = FakeBackend::new();
    fake.fail_brightness("write failed");
    fake.fail_volume("write failed");
    fake.fail_mute("write failed");
    let (mut worker, _input_rx, events_rx) = started_worker(fake);
    let _initial = events_rx.recv_timeout(Duration::from_secs(1)).unwrap();

    let mut check = |command: QuickCommand, now: Instant| {
        worker.handle_command(command, now);
        worker.process_due(now);
        let mut forced = None;
        let mut notice = None;
        while let Ok(event) = events_rx.try_recv() {
            match event {
                QuickEvent::State(snapshot) => forced = Some(snapshot),
                QuickEvent::Notice(message) => notice = Some(message),
                QuickEvent::ShutdownComplete => {}
            }
        }
        assert!(notice.is_some(), "failed write must report a notice");
        forced.expect("real state after failed write")
    };
    let t0 = Instant::now();
    let snapshot = check(QuickCommand::SetBrightness(80), t0);
    assert_eq!(snapshot.brightness, Some(50));
    let snapshot = check(QuickCommand::SetVolume(70), t0 + Duration::from_millis(100));
    assert_eq!(snapshot.volume, Some(50));
    assert!(!snapshot.volume_muted);
    let snapshot = check(QuickCommand::SetMute(true), t0 + Duration::from_millis(200));
    assert!(!snapshot.volume_muted);
}

#[test]
fn quick_shutdown_does_not_wait_for_pending_radio_transition() {
    let fake = FakeBackend::new();
    fake.set_state(FakeState {
        wifi: fake_wifi(false),
        bluetooth: fake_bluetooth(false),
        ..FakeState::default()
    });
    fake.hold_wireless();
    let probe = fake.clone();
    let (events_tx, events_rx) = mpsc::channel();
    let handle = spawn_with_backend(Box::new(fake), Lang::En, move |event| {
        let _ = events_tx.send(event);
    });
    let _initial = events_rx.recv_timeout(Duration::from_secs(1)).unwrap();
    handle.send(QuickCommand::SetWifi(true));
    let deadline = Instant::now() + Duration::from_secs(1);
    while probe.writes().is_empty() {
        assert!(Instant::now() < deadline, "radio command was not sent");
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(probe.writes(), vec!["wifi:true"]);
    let started = Instant::now();
    handle.shutdown();
    assert!(started.elapsed() < Duration::from_secs(1));
    loop {
        let event = events_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        if event == QuickEvent::ShutdownComplete {
            break;
        }
    }
}

#[test]
fn wifi_hardware_block_keeps_wifi_disabled() {
    let blocked = wifi_state(true, true, false);
    assert!(blocked.available);
    assert!(!blocked.enabled);
    assert!(blocked.hardware_blocked);

    let enabled = wifi_state(true, true, true);
    assert!(enabled.available);
    assert!(enabled.enabled);
    assert!(!enabled.hardware_blocked);

    let missing = wifi_state(false, true, true);
    assert!(!missing.available);
    assert!(!missing.enabled);
}

#[test]
fn bluetooth_without_adapter_remains_available_when_rfkill_blocks_it() {
    let soft = bluetooth_state(
        None,
        Some(RfkillState {
            soft_blocked: true,
            hard_blocked: false,
        }),
    );
    assert!(soft.available);
    assert!(!soft.enabled);
    assert!(soft.soft_blocked);
    assert!(!soft.hardware_blocked);

    let hard = bluetooth_state(
        None,
        Some(RfkillState {
            soft_blocked: false,
            hard_blocked: true,
        }),
    );
    assert!(hard.available);
    assert!(!hard.enabled);
    assert!(hard.hardware_blocked);

    let unblocked = bluetooth_state(
        None,
        Some(RfkillState {
            soft_blocked: false,
            hard_blocked: false,
        }),
    );
    assert!(!unblocked.available);

    let powered_but_blocked = bluetooth_state(
        Some(true),
        Some(RfkillState {
            soft_blocked: false,
            hard_blocked: true,
        }),
    );
    assert!(powered_but_blocked.available);
    assert!(!powered_but_blocked.enabled);
    assert!(powered_but_blocked.hardware_blocked);
}

#[test]
fn bluetooth_enable_retries_until_rfkill_block_clears() {
    assert!(blocked_by_rfkill("BlueZ: Blocked through rfkill"));
    assert!(bluetooth_retryable(false, None));
    assert!(bluetooth_retryable(true, Some("Blocked through rfkill")));
    assert!(!bluetooth_retryable(true, Some("Permission denied")));
    assert!(!bluetooth_retryable(true, None));
}

#[test]
fn bluetooth_properties_and_interfaces_filters_are_narrow() {
    assert!(properties_changed_relevant(
        "org.bluez.Adapter1",
        &["Powered"],
        &[],
        "org.bluez.Adapter1",
        &["Powered", "PowerState"],
    ));
    assert!(properties_changed_relevant(
        "org.bluez.Adapter1",
        &[],
        &["PowerState"],
        "org.bluez.Adapter1",
        &["Powered", "PowerState"],
    ));
    assert!(!properties_changed_relevant(
        "org.bluez.Adapter1",
        &["Alias"],
        &[],
        "org.bluez.Adapter1",
        &["Powered", "PowerState"],
    ));
    assert!(!properties_changed_relevant(
        "org.bluez.Device1",
        &["Powered"],
        &[],
        "org.bluez.Adapter1",
        &["Powered", "PowerState"],
    ));
    assert!(properties_changed_relevant(
        "org.freedesktop.NetworkManager",
        &["WirelessHardwareEnabled"],
        &[],
        "org.freedesktop.NetworkManager",
        &["WirelessEnabled", "WirelessHardwareEnabled"],
    ));
    assert!(!properties_changed_relevant(
        "org.freedesktop.NetworkManager",
        &["State"],
        &[],
        "org.freedesktop.NetworkManager",
        &["WirelessEnabled", "WirelessHardwareEnabled"],
    ));
    assert!(interfaces_changed_relevant(
        ["org.bluez.Device1", "org.bluez.Adapter1"],
        "org.bluez.Adapter1",
    ));
    assert!(!interfaces_changed_relevant(
        ["org.bluez.Device1"],
        "org.bluez.Adapter1",
    ));
    assert_eq!(wifi_rules().len(), 4);
    assert_eq!(bluetooth_rules().len(), 4);
}

fn adapter_objects(
    paths: &[&str],
) -> HashMap<
    zbus::OwnedObjectPath,
    HashMap<zbus::names::OwnedInterfaceName, HashMap<String, zbus::OwnedVariant>>,
> {
    let interface: zbus::names::OwnedInterfaceName = "org.bluez.Adapter1".try_into().unwrap();
    paths
        .iter()
        .map(|path| {
            let path: zbus::OwnedObjectPath = (*path).try_into().unwrap();
            let interfaces = HashMap::from([(interface.clone(), HashMap::new())]);
            (path, interfaces)
        })
        .collect()
}

#[test]
fn adapter_choice_follows_sorted_path_not_hashmap_order() {
    let objects = adapter_objects(&["/org/bluez/hci2", "/org/bluez/hci0", "/org/bluez/hci1"]);
    let (path, powered) = adapter_from_objects(&objects).unwrap();
    assert_eq!(path.as_str(), "/org/bluez/hci0");
    assert!(!powered);

    let none = adapter_objects(&[]);
    assert!(adapter_from_objects(&none).is_none());
}

struct SlowShutdown {
    started: mpsc::Sender<()>,
    release: Arc<(Mutex<bool>, Condvar)>,
    finished: Arc<AtomicBool>,
}

impl QuickBackend for SlowShutdown {
    fn brightness(&mut self) -> Option<u8> {
        Some(50)
    }
    fn set_brightness(&mut self, _percent: u8) -> Result<(), String> {
        Ok(())
    }
    fn volume(&mut self) -> Option<VolumeSnapshot> {
        Some(VolumeSnapshot {
            percent: 50,
            muted: false,
        })
    }
    fn set_volume(&mut self, _percent: u8) -> Result<(), String> {
        Ok(())
    }
    fn set_mute(&mut self, _muted: bool) -> Result<(), String> {
        Ok(())
    }
    fn audio_outputs(&mut self) -> Vec<AudioOutput> {
        Vec::new()
    }
    fn set_audio_output(&mut self, _id: u32) -> Result<(), String> {
        Ok(())
    }
    fn mic_muted(&mut self) -> Option<bool> {
        None
    }
    fn set_mic_mute(&mut self, _muted: bool) -> Result<(), String> {
        Ok(())
    }
    fn display(&mut self) -> DisplayState {
        DisplayState::default()
    }
    fn set_refresh_rate(&mut self, _hz: u32) -> Result<(), String> {
        Ok(())
    }
    fn set_vrr(&mut self, _policy: VrrPolicy) -> Result<(), String> {
        Ok(())
    }
    fn set_rotation(&mut self, _rotation: Rotation) -> Result<(), String> {
        Ok(())
    }
    fn mangohud(&mut self) -> super::MangoHudState {
        Default::default()
    }
    fn set_mangohud_visible(&mut self, _visible: bool) -> Result<(), String> {
        Ok(())
    }
    fn wifi(&mut self) -> RadioState {
        RadioState::default()
    }
    fn bluetooth(&mut self) -> RadioState {
        RadioState::default()
    }
    fn set_wifi(&mut self, _enabled: bool, done: Box<dyn FnOnce(Result<(), String>) + Send>) {
        done(Ok(()));
    }
    fn set_bluetooth(&mut self, _enabled: bool, done: Box<dyn FnOnce(Result<(), String>) + Send>) {
        done(Ok(()));
    }
    fn shutdown(&mut self) {
        let _ = self.started.send(());
        let (lock, cv) = &*self.release;
        let mut released = lock.lock().unwrap();
        while !*released {
            released = cv.wait(released).unwrap();
        }
        self.finished.store(true, Ordering::SeqCst);
    }
}

#[test]
fn request_shutdown_does_not_block_surface_and_wait_finishes_cleanup() {
    let (started_tx, started_rx) = mpsc::channel();
    let release = Arc::new((Mutex::new(false), Condvar::new()));
    let finished = Arc::new(AtomicBool::new(false));
    let handle = spawn_with_backend(
        Box::new(SlowShutdown {
            started: started_tx,
            release: Arc::clone(&release),
            finished: Arc::clone(&finished),
        }),
        Lang::En,
        |_| {},
    );
    let started = Instant::now();
    handle.request_shutdown();
    started_rx
        .recv_timeout(Duration::from_secs(1))
        .expect("worker entered shutdown");
    assert!(started.elapsed() < Duration::from_millis(500));
    assert!(!finished.load(Ordering::SeqCst));

    // A second request is idempotent and non-blocking.
    let repeated = Instant::now();
    handle.request_shutdown();
    assert!(repeated.elapsed() < Duration::from_millis(100));

    {
        let (lock, cv) = &*release;
        *lock.lock().unwrap() = true;
        cv.notify_all();
    }
    handle.wait_shutdown();
    assert!(finished.load(Ordering::SeqCst));
}

#[test]
fn worker_requires_rotation_confirmation_and_reverts_on_timeout_or_close() {
    let fake = FakeBackend::new();
    let probe = fake.clone();
    let display = probe.display_backend();
    let (mut worker, _input_rx, events_rx) = started_worker(fake);
    let QuickEvent::State(initial) = events_rx.recv_timeout(Duration::from_secs(1)).unwrap() else {
        panic!("expected initial state");
    };
    assert_eq!(initial.display.rotation, Some(Rotation::Normal));
    assert!(!initial.display.rotation_pending);

    let t0 = Instant::now();
    worker.handle_command(QuickCommand::SetRotation(Rotation::Left), t0);
    let mut last = None;
    while let Ok(event) = events_rx.try_recv() {
        if let QuickEvent::State(snapshot) = event {
            last = Some(snapshot);
        }
    }
    let snapshot = last.expect("state after rotation");
    assert_eq!(snapshot.display.rotation, Some(Rotation::Left));
    assert!(snapshot.display.rotation_pending);
    assert_eq!(display.writes(), vec!["rotation:left"]);

    // Nothing happens before the 10 s deadline.
    worker.process_due(t0 + ROTATION_CONFIRM_TIMEOUT - Duration::from_millis(1));
    assert_eq!(display.snapshot().rotation, Some(Rotation::Left));
    assert_eq!(display.writes().len(), 1);

    // Confirming keeps the new orientation.
    worker.handle_command(QuickCommand::ConfirmRotation, t0 + Duration::from_secs(1));
    let mut last = None;
    while let Ok(event) = events_rx.try_recv() {
        if let QuickEvent::State(snapshot) = event {
            last = Some(snapshot);
        }
    }
    assert!(!last.expect("state after confirm").display.rotation_pending);
    worker.process_due(t0 + ROTATION_CONFIRM_TIMEOUT + Duration::from_secs(1));
    assert_eq!(display.snapshot().rotation, Some(Rotation::Left));
    assert_eq!(display.writes(), vec!["rotation:left"]);

    // Without confirming, the old orientation returns after 10 s.
    let t1 = t0 + Duration::from_secs(20);
    worker.handle_command(QuickCommand::SetRotation(Rotation::Right), t1);
    assert_eq!(display.writes().last().map(String::as_str), Some("rotation:right"));
    worker.process_due(t1 + ROTATION_CONFIRM_TIMEOUT);
    assert_eq!(display.snapshot().rotation, Some(Rotation::Left));
    assert_eq!(display.writes().last().map(String::as_str), Some("rotation:left"));
    let mut notice = None;
    let mut last = None;
    while let Ok(event) = events_rx.try_recv() {
        match event {
            QuickEvent::Notice(message) => notice = Some(message),
            QuickEvent::State(snapshot) => last = Some(snapshot),
            QuickEvent::ShutdownComplete => {}
        }
    }
    assert!(notice.as_deref().is_some_and(|m| m.contains("Reverted")));
    assert!(!last.expect("state after revert").display.rotation_pending);

    // Closing the panel while a rotation is unconfirmed also reverts it.
    worker.handle_command(
        QuickCommand::SetRotation(Rotation::Inverted),
        t0 + Duration::from_secs(40),
    );
    assert_eq!(display.snapshot().rotation, Some(Rotation::Inverted));
    worker.shutdown();
    assert_eq!(display.snapshot().rotation, Some(Rotation::Left));
    assert_eq!(display.writes().last().map(String::as_str), Some("rotation:left"));
}

#[test]
fn worker_rotation_errors_restore_state_and_external_output_is_ignored() {
    let fake = FakeBackend::new();
    let probe = fake.clone();
    let display = probe.display_backend();
    let (mut worker, _input_rx, events_rx) = started_worker(fake);
    let _initial = events_rx.recv_timeout(Duration::from_secs(1)).unwrap();

    let t0 = Instant::now();
    display.fail_rotation("rotation busy");
    worker.handle_command(QuickCommand::SetRotation(Rotation::Left), t0);
    let mut notice = None;
    let mut last = None;
    while let Ok(event) = events_rx.try_recv() {
        match event {
            QuickEvent::Notice(message) => notice = Some(message),
            QuickEvent::State(snapshot) => last = Some(snapshot),
            QuickEvent::ShutdownComplete => {}
        }
    }
    assert!(notice.as_deref().is_some_and(|m| m.contains("rotation busy")));
    let snapshot = last.expect("refreshed display");
    assert_eq!(snapshot.display.rotation, Some(Rotation::Normal));
    assert!(!snapshot.display.rotation_pending);

    // External output: rotation is unavailable and no command is sent.
    display.set_state(DisplayState {
        available: true,
        output: "DP-2".into(),
        rotation: None,
        ..DisplayState::default()
    });
    worker.process_due(t0);
    let before = display.writes().len();
    worker.handle_command(QuickCommand::SetRotation(Rotation::Left), t0 + Duration::from_secs(1));
    assert_eq!(display.writes().len(), before);
    assert!(worker.rotation_pending.is_none());
}

#[test]
fn worker_toggles_mangohud_and_reports_write_errors_with_real_state() {
    let fake = FakeBackend::new();
    let probe = fake.clone();
    let (mut worker, _input_rx, events_rx) = started_worker(fake);
    let QuickEvent::State(initial) = events_rx.recv_timeout(Duration::from_secs(1)).unwrap() else {
        panic!("expected initial state");
    };
    assert_eq!(
        initial.mangohud,
        MangoHudState {
            available: true,
            visible: true
        }
    );

    worker.handle_command(QuickCommand::SetMangoHudVisible(false), Instant::now());
    let mut last = None;
    while let Ok(event) = events_rx.try_recv() {
        if let QuickEvent::State(snapshot) = event {
            last = Some(snapshot);
        }
    }
    assert!(!last.expect("state after hide").mangohud.visible);
    assert_eq!(probe.writes(), vec!["mangohud:false"]);

    probe.fail_mangohud("write failed");
    worker.handle_command(QuickCommand::SetMangoHudVisible(true), Instant::now());
    let mut notice = None;
    let mut last = None;
    while let Ok(event) = events_rx.try_recv() {
        match event {
            QuickEvent::Notice(message) => notice = Some(message),
            QuickEvent::State(snapshot) => last = Some(snapshot),
            QuickEvent::ShutdownComplete => {}
        }
    }
    assert!(notice.as_deref().is_some_and(|m| m.contains("MangoHud")));
    assert!(!last.expect("real state after error").mangohud.visible);

    // Missing MangoHud.conf: no command is sent.
    let fake = FakeBackend::new();
    fake.set_mangohud(MangoHudState {
        available: false,
        visible: true,
    });
    let probe = fake.clone();
    let (mut worker, _input_rx, events_rx) = started_worker(fake);
    let QuickEvent::State(initial) = events_rx.recv_timeout(Duration::from_secs(1)).unwrap() else {
        panic!("expected initial state");
    };
    assert!(!initial.mangohud.available);
    worker.handle_command(QuickCommand::SetMangoHudVisible(false), Instant::now());
    assert!(probe.writes().is_empty());
    worker.shutdown();
}
