use std::{io, sync::Arc, time::Duration};

use futures_channel::oneshot;
use futures_util::stream::StreamExt;
use zbus::{Connection, MatchRule, MessageStream, message::Type as MessageType};

use crate::service::Service;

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

/// Sleeps without tokio by handing the wait to a small helper thread.
pub async fn sleep(duration: Duration) {
    if duration.is_zero() {
        return;
    }
    let (tx, rx) = oneshot::channel();
    std::thread::spawn(move || {
        std::thread::sleep(duration);
        let _ = tx.send(());
    });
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

/// Re-applies the active preset when systemd-logind reports resume.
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
        // Give the firmware and power-profiles-daemon time to finish resuming.
        sleep(RESUME_SETTLE).await;
        if let Err(err) = service.restore_active().await {
            eprintln!("deckpaneld: restoring active preset after resume failed: {err}");
        }
        if let Err(err) = service.rearm_intercept().await {
            eprintln!("deckpaneld: restoring input intercept after resume failed: {err}");
        }
    }
    Ok(())
}
