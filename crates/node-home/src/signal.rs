//! The stop this process is asked for, by SIGTERM or SIGINT on Unix, Ctrl-C elsewhere, or by its own
//! caller: heard while it serves, and kept until it ends or becomes another program.
#[cfg(unix)]
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

static ASKED: AtomicBool = AtomicBool::new(false);
#[cfg(unix)]
static IS_HEARD: AtomicBool = AtomicBool::new(false);
#[cfg(unix)]
static KEPT: AtomicU32 = AtomicU32::new(0);
#[cfg(unix)]
static HANDED_ON_BEFORE: Mutex<Option<Unheard>> = Mutex::new(None);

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
    IS_HEARD.store(true, Ordering::SeqCst);
    Ok(async move {
        if is_asked() {
            return;
        }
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

#[cfg(unix)]
pub(crate) fn at_a_stop(then: impl FnOnce() + Send + 'static) -> std::io::Result<()> {
    use std::io::Read as _;
    use std::sync::Arc;
    let (mut asked, asks) = std::io::pipe()?;
    let asks = Arc::new(asks);
    for stop in STOPS {
        let asks = asks.clone();
        let hears = move || {
            stop_asked();
            let _ = rustix::io::write(&asks, &stop.to_ne_bytes());
        };
        // SAFETY: the handler stores into an atomic and calls write
        unsafe { signal_hook_registry::register(stop, hears) }?;
    }
    std::thread::spawn(move || {
        let mut stop = libc::c_int::default().to_ne_bytes();
        if asked.read_exact(&mut stop).is_err() {
            return;
        }
        then();
        if !IS_HEARD.load(Ordering::SeqCst) {
            was_asked();
            // SAFETY: the signal, whose action is its default one again, ends this process
            unsafe { libc::raise(libc::c_int::from_ne_bytes(stop)) };
        }
    });
    Ok(())
}

/// While it lasts, each stop this process is asked for goes on to the child it keeps, and is kept as asked; then one
/// ends this process at once.
#[cfg(unix)]
pub(crate) struct HandedOn(());

#[cfg(unix)]
impl HandedOn {
    pub(crate) fn from_now() -> std::io::Result<HandedOn> {
        if let Some(unheard) = handed_on_before().take() {
            drop(unheard);
            return Ok(HandedOn(()));
        }
        let hand_on = || {
            stop_asked();
            stop_the_kept();
        };
        for stop in STOPS {
            // SAFETY: the handler stores into one atomic, reads another and calls kill
            unsafe { signal_hook_registry::register(stop, hand_on) }?;
        }
        Ok(HandedOn(()))
    }
}

#[cfg(unix)]
impl Drop for HandedOn {
    fn drop(&mut self) {
        *handed_on_before() = Some(Unheard::from_now());
    }
}

#[cfg(unix)]
fn handed_on_before() -> std::sync::MutexGuard<'static, Option<Unheard>> {
    HANDED_ON_BEFORE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Names the child each stop from now on goes to, and one asked before it was named.
#[cfg(unix)]
pub(crate) fn keeps(child: Option<u32>) {
    KEPT.store(child.unwrap_or(0), Ordering::SeqCst);
    if is_asked() {
        stop_the_kept();
    }
}

#[cfg(unix)]
fn stop_the_kept() {
    let kept = i32::try_from(KEPT.load(Ordering::SeqCst)).unwrap_or(0);
    if kept > 0 {
        // SAFETY: kill reads no memory of this process
        unsafe { libc::kill(kept, libc::SIGTERM) };
    }
}

#[cfg(unix)]
pub(crate) fn is_asked() -> bool {
    ASKED.load(Ordering::SeqCst)
}

/// Whether a stop was asked before now; one asked from now on ends this process at once.
#[cfg(unix)]
pub fn was_asked() -> bool {
    std::mem::forget(Unheard::from_now());
    is_asked()
}

/// While it lasts, a stop ends this process at once; then each is heard again as before.
#[cfg(unix)]
pub(crate) struct Unheard([libc::sigaction; 2]);

#[cfg(unix)]
impl Unheard {
    pub(crate) fn from_now() -> Unheard {
        Unheard(STOPS.map(|stop| {
            // SAFETY: zeroed, a sigaction is the signal's default one, and each is read and written at its own size
            unsafe {
                let ends: libc::sigaction = std::mem::zeroed();
                let mut before: libc::sigaction = std::mem::zeroed();
                libc::sigaction(stop, &ends, &mut before);
                before
            }
        }))
    }
}

#[cfg(unix)]
impl Drop for Unheard {
    fn drop(&mut self) {
        for (stop, before) in STOPS.into_iter().zip(&self.0) {
            // SAFETY: the action is the one that stood for this signal
            unsafe { libc::sigaction(stop, before, std::ptr::null_mut()) };
        }
    }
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
