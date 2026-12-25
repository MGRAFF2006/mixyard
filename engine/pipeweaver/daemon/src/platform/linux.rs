use crate::stop::Stop;
use anyhow::Result;
use log::info;
use tokio::select;
use tokio::signal::ctrl_c;
use tokio::signal::unix::{Signal, SignalKind, signal};

/// Mixyard: the signals are handled from this call on, not only once the returned future runs.
pub fn spawn_platform_runtime(mut stop: Stop) -> Result<impl Future<Output = Result<()>>> {
    // This one's a little odd, because Windows doesn't directly support SIGTERM, we're going
    // to monitor for it here, and trigger a shutdown if one is received.
    let mut stream = signal(SignalKind::terminate())?;
    // Mixyard: closing the terminal the daemon runs in sends SIGHUP, which would kill it before
    // it removes its devices and socket (#196). Handling it would undo an inherited "ignore"
    // (`nohup mixyard-daemon`), so leave that alone.
    let mut hangup = if signal_ignored(libc::SIGHUP) {
        None
    } else {
        Some(signal(SignalKind::hangup())?)
    };

    Ok(async move {
        select! {
            Ok(()) = ctrl_c() => {
                    info!("[Platform] Got Ctrl+C, Stopping...");
                    stop.trigger();
            }
            Some(_) = stream.recv() => {
                // Trigger a Shutdown
                info!("[Platform] Got Signal, Stopping...");
                stop.trigger();
            },
            () = received(&mut hangup) => {
                info!("[Platform] The terminal closed (SIGHUP), Stopping...");
                stop.trigger();
            },
            () = stop.recv() => {
                stop.trigger();
            }
        }
        info!("[Platform] Stopped");
        Ok(())
    })
}

/// Waits for the signal, for ever if it is not handled.
async fn received(signal: &mut Option<Signal>) {
    if let Some(signal) = signal
        && signal.recv().await.is_some()
    {
        return;
    }
    std::future::pending().await
}

/// Whether this process ignores `signal`, as it does when started that way.
fn signal_ignored(signal: libc::c_int) -> bool {
    // SAFETY: sigaction only writes the current action to `action`, which outlives the call; a
    // zeroed sigaction is a valid value.
    let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
    let read = unsafe { libc::sigaction(signal, std::ptr::null(), &mut action) };
    read == 0 && action.sa_sigaction == libc::SIG_IGN
}
