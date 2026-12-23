//! The stop this process is asked for, by SIGTERM or SIGINT on Unix, Ctrl-C elsewhere, or by its own
//! caller: heard while it serves, and kept until it ends or becomes another program.
use std::sync::atomic::{AtomicBool, Ordering};

static ASKED: AtomicBool = AtomicBool::new(false);

#[cfg(unix)]
const STOPS: [libc::c_int; 2] = [libc::SIGTERM, libc::SIGINT];

#[cfg(unix)]
pub fn signalled() -> std::io::Result<impl Future<Output = ()>> {
    use tokio::signal::unix::{SignalKind, signal};
    for stop in STOPS {
        // SAFETY: the handler only stores into an atomic
        unsafe { signal_hook_registry::register(stop, stop_asked) }?;
    }
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    Ok(async move {
        tokio::select! {
            _ = terminate.recv() => {}
            _ = interrupt.recv() => {}
        }
    })
}

#[cfg(not(unix))]
pub fn signalled() -> std::io::Result<impl Future<Output = ()>> {
    Ok(async {
        let _ = tokio::signal::ctrl_c().await;
        stop_asked();
    })
}

pub fn stop_asked() {
    ASKED.store(true, Ordering::SeqCst);
}

/// Whether a stop was asked before now; one asked from now on ends this process at once.
#[cfg(unix)]
pub fn was_asked() -> bool {
    for stop in STOPS {
        // SAFETY: the signal's default action takes the place of a handler nothing waits on any more
        unsafe { libc::signal(stop, libc::SIG_DFL) };
    }
    ASKED.load(Ordering::SeqCst)
}

#[cfg(all(test, unix))]
mod tests {
    #[tokio::test]
    async fn a_stop_signalled_while_it_is_heard_is_kept_for_whoever_asks_last() {
        let asked = super::signalled().unwrap();
        // SAFETY: the handlers above take the signal
        assert_eq!(unsafe { libc::raise(libc::SIGTERM) }, 0);
        asked.await;
        assert!(super::was_asked());
    }
}
