use std::{
    cmp::Ordering,
    collections::BinaryHeap,
    io,
    sync::{Arc, OnceLock, mpsc},
    time::{Duration, Instant},
};

use futures_channel::oneshot;
use futures_util::{
    future::{Either, select},
    pin_mut,
    stream::StreamExt,
};
use zbus::{Connection, MatchRule, MessageStream, message::Type as MessageType};

use crate::{intercept::name_has_owner, service::Service};

/// Puts SIGTERM/SIGINT in the blocked set of the calling thread so a wait thread can consume them.
/// Must run before the zbus runtime spawns threads.
pub fn block_shutdown_signals() -> io::Result<()> {
    let set = shutdown_signal_set();
    let rc = unsafe { libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut()) };
    if rc != 0 {
        return Err(io::Error::from_raw_os_error(rc));
    }
    Ok(())
}

fn shutdown_signal_set() -> libc::sigset_t {
    let mut set: libc::sigset_t = unsafe { std::mem::zeroed() };
    unsafe {
        libc::sigemptyset(&mut set);
        libc::sigaddset(&mut set, libc::SIGTERM);
        libc::sigaddset(&mut set, libc::SIGINT);
    }
    set
}

/// Resolves when SIGTERM or SIGINT arrives.
pub fn shutdown_signal() -> impl std::future::Future<Output = ()> + Send + 'static {
    let (tx, rx) = oneshot::channel();
    std::thread::spawn(move || {
        let set = shutdown_signal_set();
        unsafe {
            libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
        }
        loop {
            let mut sig: libc::c_int = 0;
            let rc = unsafe { libc::sigwait(&set, &mut sig) };
            if rc != 0 {
                break;
            }
            if sig == libc::SIGTERM || sig == libc::SIGINT {
                let _ = tx.send(());
                break;
            }
        }
    });
    async move {
        let _ = rx.await;
    }
}

struct TimerEntry {
    deadline: Instant,
    seq: u64,
    tx: oneshot::Sender<()>,
}

impl PartialEq for TimerEntry {
    fn eq(&self, other: &Self) -> bool {
        self.deadline == other.deadline && self.seq == other.seq
    }
}

impl Eq for TimerEntry {}

impl PartialOrd for TimerEntry {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for TimerEntry {
    fn cmp(&self, other: &Self) -> Ordering {
        // Reverse so the BinaryHeap (a max-heap) keeps the earliest deadline on top.
        other
            .deadline
            .cmp(&self.deadline)
            .then_with(|| other.seq.cmp(&self.seq))
    }
}

fn timer_sender() -> &'static mpsc::Sender<TimerEntry> {
    static SENDER: OnceLock<mpsc::Sender<TimerEntry>> = OnceLock::new();
    SENDER.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<TimerEntry>();
        let _ = std::thread::Builder::new()
            .name("deckpaneld-timer".into())
            .spawn(move || {
                let mut heap: BinaryHeap<TimerEntry> = BinaryHeap::new();
                let mut seq = 0u64;
                loop {
                    if heap.is_empty() {
                        match rx.recv() {
                            Ok(mut entry) => {
                                entry.seq = seq;
                                seq = seq.wrapping_add(1);
                                heap.push(entry);
                            }
                            Err(_) => break,
                        }
                    } else {
                        let now = Instant::now();
                        let Some(next) = heap.peek().map(|entry| entry.deadline) else {
                            continue;
                        };
                        if now >= next {
                            while heap.peek().is_some_and(|entry| entry.deadline <= now) {
                                if let Some(entry) = heap.pop() {
                                    let _ = entry.tx.send(());
                                }
                            }
                            continue;
                        }
                        match rx.recv_timeout(next - now) {
                            Ok(mut entry) => {
                                entry.seq = seq;
                                seq = seq.wrapping_add(1);
                                heap.push(entry);
                            }
                            Err(mpsc::RecvTimeoutError::Timeout) => {}
                            Err(mpsc::RecvTimeoutError::Disconnected) => break,
                        }
                    }
                }
            });
        tx
    })
}

/// Sleeps without spawning a thread per call: a single timer thread serves all waits.
pub async fn sleep(duration: Duration) {
    if duration.is_zero() {
        return;
    }
    let (tx, rx) = oneshot::channel();
    let entry = TimerEntry {
        deadline: Instant::now() + duration,
        seq: 0,
        tx,
    };
    if timer_sender().send(entry).is_err() {
        std::thread::sleep(duration);
        return;
    }
    let _ = rx.await;
}

/// Watches the bus for the intercept owner disappearing.
pub async fn watch_name_owner_changed(service: Arc<Service>, conn: Connection) {
    loop {
        if let Err(err) = watch_name_owner_changed_once(&service, &conn).await {
            eprintln!("deckpaneld: NameOwnerChanged watcher: {err}");
        }
        sleep(Duration::from_secs(1)).await;
    }
}

async fn watch_name_owner_changed_once(service: &Service, conn: &Connection) -> zbus::Result<()> {
    let rule = MatchRule::builder()
        .msg_type(MessageType::Signal)
        .sender("org.freedesktop.DBus")
        .interface("org.freedesktop.DBus")
        .member("NameOwnerChanged")
        .build()?;
    let mut stream = MessageStream::for_match_rule(rule, conn, None).await?;
    if let Err(err) = service.sweep_intercept_owners().await {
        eprintln!("deckpaneld: releasing stale input intercept failed: {err}");
    }
    while let Some(message) = stream.next().await {
        let message = message?;
        let Ok((name, _old_owner, new_owner)) =
            message.body().deserialize::<(String, String, String)>()
        else {
            continue;
        };
        if name == INPUTPLUMBER_BUS && !new_owner.is_empty() {
            // Its devices appear a moment after the name does.
            sleep(INPUTPLUMBER_SETTLE).await;
            if let Err(err) = service.rearm_intercept().await {
                eprintln!("deckpaneld: restoring input intercept failed: {err}");
            }
        }
        if new_owner.is_empty()
            && let Err(err) = service.on_name_owner_changed(&name, &new_owner).await
        {
            eprintln!("deckpaneld: releasing input intercept for {name} failed: {err}");
        }
    }
    Ok(())
}

const INPUTPLUMBER_BUS: &str = "org.shadowblip.InputPlumber";
const INPUTPLUMBER_SETTLE: Duration = Duration::from_secs(2);
const RESUME_SETTLE: Duration = Duration::from_millis(1500);

/// Re-applies settings when systemd-logind reports resume.
/// Keeps the battery light effect current. Recolors when the charge crosses a
/// threshold; the call does nothing unless that effect is selected.
pub async fn watch_battery_rgb(service: Arc<Service>) {
    loop {
        sleep(Duration::from_secs(10)).await;
        if service.is_resuming() {
            continue;
        }
        if let Err(err) = service.refresh_battery_rgb().await {
            eprintln!("deckpaneld: battery light update failed: {err}");
        }
    }
}

pub async fn watch_prepare_for_sleep(service: Arc<Service>, conn: Connection) {
    loop {
        if let Err(err) = watch_prepare_for_sleep_once(&service, &conn).await {
            eprintln!("deckpaneld: PrepareForSleep watcher: {err}");
        }
        sleep(Duration::from_secs(1)).await;
    }
}

async fn watch_prepare_for_sleep_once(service: &Service, conn: &Connection) -> zbus::Result<()> {
    let rule = MatchRule::builder()
        .msg_type(MessageType::Signal)
        .sender("org.freedesktop.login1")
        .interface("org.freedesktop.login1.Manager")
        .member("PrepareForSleep")
        .path("/org/freedesktop/login1")
        .build()?;
    let mut stream = MessageStream::for_match_rule(rule, conn, None).await?;
    while let Some(message) = stream.next().await {
        let message = message?;
        let Ok(starting) = message.body().deserialize::<bool>() else {
            continue;
        };
        // true = about to sleep; false = resuming.
        if starting {
            continue;
        }
        // Block AC-policy writes while the firmware and PPD settle.
        service.set_resuming(true);
        // Give the firmware and power-profiles-daemon time to finish resuming.
        sleep(RESUME_SETTLE).await;
        let restore = service.restore_all().await;
        service.set_resuming(false);
        if let Err(err) = restore {
            eprintln!("deckpaneld: restoring settings after resume failed: {err}");
        }
        if let Err(err) = service.reset_input_mode().await {
            eprintln!("deckpaneld: resetting input mode after resume failed: {err}");
        }
        if let Err(err) = service.rearm_intercept().await {
            eprintln!("deckpaneld: restoring input intercept after resume failed: {err}");
        }
    }
    Ok(())
}

const AC_DEBOUNCE: Duration = Duration::from_millis(500);
const AC_RECONCILE: Duration = Duration::from_secs(3);
const UPOWER_BUS: &str = "org.freedesktop.UPower";
const UPOWER_PATH: &str = "/org/freedesktop/UPower";
const PPD_BUS: &str = "org.freedesktop.UPower.PowerProfiles";
const PPD_PATH: &str = "/org/freedesktop/UPower/PowerProfiles";

#[zbus::proxy(
    interface = "org.freedesktop.UPower",
    default_service = "org.freedesktop.UPower",
    default_path = "/org/freedesktop/UPower"
)]
trait UPower {
    #[zbus(property)]
    fn on_battery(&self) -> zbus::Result<bool>;
}

fn properties_changed_relevant(message: &zbus::Message, interface: &str, key: &str) -> bool {
    let Some(signal) = zbus::fdo::PropertiesChanged::from_message(message.clone()) else {
        return false;
    };
    let Ok(args) = signal.args() else {
        return false;
    };
    args.interface_name.as_str() == interface
        && (args.changed_properties.keys().any(|name| *name == key)
            || args.invalidated_properties.contains(&key))
}

/// Watches UPower's `OnBattery` property and switches presets after a short debounce.
pub async fn watch_upower(service: Arc<Service>, conn: Connection) {
    loop {
        if let Err(err) = watch_upower_once(&service, &conn).await {
            eprintln!("deckpaneld: UPower watcher: {err}");
        }
        sleep(Duration::from_secs(1)).await;
    }
}

async fn watch_upower_once(service: &Service, conn: &Connection) -> zbus::Result<()> {
    if !name_has_owner(conn, UPOWER_BUS).await.unwrap_or(false) {
        eprintln!(
            "deckpaneld: UPower is not running; automatic AC/battery preset switching is disabled"
        );
    }
    let rule = MatchRule::builder()
        .msg_type(MessageType::Signal)
        .sender(UPOWER_BUS)
        .interface("org.freedesktop.DBus.Properties")
        .member("PropertiesChanged")
        .path(UPOWER_PATH)
        .build()?;
    let mut stream = MessageStream::for_match_rule(rule, conn, None).await?;
    // Catch a power-source change that happened between startup/resume and
    // subscribing to the signal stream.
    if let Err(err) = service.reconcile_power_source().await {
        eprintln!("deckpaneld: applying AC policy preset failed: {err}");
    }
    loop {
        let reconcile = sleep(AC_RECONCILE);
        pin_mut!(reconcile);
        match select(stream.next(), reconcile).await {
            Either::Left((Some(Ok(message)), _)) => {
                if !properties_changed_relevant(&message, UPOWER_BUS, "OnBattery") {
                    continue;
                }
                // USB-C PD can flicker while negotiating. Wait until the burst
                // has been quiet for AC_DEBOUNCE, swallowing queued OnBattery
                // signals in that window instead of sleeping again for each one.
                let mut deadline = Instant::now() + AC_DEBOUNCE;
                loop {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        break;
                    }
                    let debounce = sleep(remaining);
                    pin_mut!(debounce);
                    match select(stream.next(), debounce).await {
                        Either::Left((Some(Ok(next)), _)) => {
                            if properties_changed_relevant(&next, UPOWER_BUS, "OnBattery") {
                                deadline = Instant::now() + AC_DEBOUNCE;
                            }
                        }
                        Either::Left((Some(Err(err)), _)) => return Err(err),
                        Either::Left((None, _)) => return Ok(()),
                        Either::Right(((), _)) => break,
                    }
                }
                if service.is_resuming() {
                    continue;
                }
                let Some(on_ac) = confirm_on_ac(service, conn).await else {
                    continue;
                };
                if service.is_resuming() {
                    continue;
                }
                if let Err(err) = service.on_power_source_changed(on_ac).await {
                    eprintln!("deckpaneld: applying AC policy preset failed: {err}");
                }
            }
            Either::Left((Some(Err(err)), _)) => return Err(err),
            Either::Left((None, _)) => return Ok(()),
            Either::Right(((), _)) => {
                if let Err(err) = service.reconcile_power_source().await {
                    eprintln!("deckpaneld: applying AC policy preset failed: {err}");
                }
            }
        }
    }
}

async fn confirm_on_ac(service: &Service, conn: &Connection) -> Option<bool> {
    if let Some(on_ac) = service.on_ac() {
        return Some(on_ac);
    }
    let proxy = UPowerProxy::builder(conn)
        .destination(UPOWER_BUS)
        .path(UPOWER_PATH)
        .build()
        .await
        .ok()?;
    let on_battery = proxy.on_battery().await.ok()?;
    Some(!on_battery)
}

/// Watches `ActiveProfile` from power-profiles-daemon to reapply a custom fan curve.
pub async fn watch_power_profiles(service: Arc<Service>, conn: Connection) {
    loop {
        if let Err(err) = watch_power_profiles_once(&service, &conn).await {
            eprintln!("deckpaneld: PowerProfiles watcher: {err}");
        }
        sleep(Duration::from_secs(1)).await;
    }
}

async fn watch_power_profiles_once(service: &Service, conn: &Connection) -> zbus::Result<()> {
    let rule = MatchRule::builder()
        .msg_type(MessageType::Signal)
        .sender(PPD_BUS)
        .interface("org.freedesktop.DBus.Properties")
        .member("PropertiesChanged")
        .path(PPD_PATH)
        .build()?;
    let mut stream = MessageStream::for_match_rule(rule, conn, None).await?;
    while let Some(message) = stream.next().await {
        let message = message?;
        if properties_changed_relevant(&message, PPD_BUS, "ActiveProfile") {
            service.on_external_profile_changed().await;
        }
    }
    Ok(())
}
