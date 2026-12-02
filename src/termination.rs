//! Termination requests (SIGTERM at logout or from `kill`, SIGINT, SIGHUP) take
//! the same path as closing the window: the event loop returns and `main`'s
//! bounded shutdown runs. A second request while that shutdown is running ends
//! the process with the signal's default action, so a stuck shutdown can still
//! be stopped.
use std::{io, os::raw::c_int};
use tokio::{
    runtime::Handle,
    signal::unix::{SignalKind, signal},
    sync::mpsc,
};

/// The signals that ask Heya to shut down.
pub const REQUESTS: [c_int; 3] = [libc::SIGTERM, libc::SIGINT, libc::SIGHUP];

pub fn name(signal: c_int) -> &'static str {
    match signal {
        libc::SIGTERM => "SIGTERM",
        libc::SIGINT => "SIGINT",
        libc::SIGHUP => "SIGHUP",
        _ => "a termination signal",
    }
}

/// Handles `signals` from now on: the first calls `shutdown`, the next calls
/// `force`. Handlers are installed before this returns, so a signal sent
/// afterwards is never handled by the default action.
pub fn watch(
    runtime: &Handle,
    signals: &[c_int],
    shutdown: impl FnOnce(c_int) + Send + 'static,
    force: impl FnOnce(c_int) + Send + 'static,
) -> io::Result<()> {
    let _context = runtime.enter();
    let (sender, mut received) = mpsc::channel(4);
    for &number in signals {
        let mut stream = signal(SignalKind::from_raw(number))?;
        let sender = sender.clone();
        runtime.spawn(async move {
            while stream.recv().await.is_some() {
                // A full channel already holds a request that will act.
                let _ = sender.try_send(number);
            }
        });
    }
    drop(sender);
    runtime.spawn(async move {
        let Some(first) = received.recv().await else {
            return;
        };
        shutdown(first);
        if let Some(second) = received.recv().await {
            force(second);
        }
    });
    Ok(())
}

/// Ends the process as the signal's default action would, without cleanup.
#[allow(unsafe_code)]
pub fn default_action(number: c_int) {
    // SAFETY: restoring the default disposition and re-raising the signal are
    // async-signal-safe libc calls with no Rust-side invariants; this runs on
    // an ordinary task, not inside a signal handler.
    unsafe {
        libc::signal(number, libc::SIG_DFL);
        libc::raise(number);
    }
    std::process::exit(128 + number);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::mpsc as std_mpsc, time::Duration};

    #[test]
    #[allow(unsafe_code)]
    fn first_signal_shuts_down_and_second_forces() {
        // SIGUSR2 only: TERM/INT/HUP handlers would stay installed for the whole
        // test process, keeping Ctrl+C from stopping `cargo test`.
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let (events, received) = std_mpsc::channel();
        let forced = events.clone();
        watch(
            runtime.handle(),
            &[libc::SIGUSR2],
            move |n| events.send(("shutdown", n)).unwrap(),
            move |n| forced.send(("force", n)).unwrap(),
        )
        .unwrap();
        let wait = || received.recv_timeout(Duration::from_secs(5));
        // SAFETY: the handler for SIGUSR2 is installed above.
        assert_eq!(unsafe { libc::raise(libc::SIGUSR2) }, 0);
        assert_eq!(wait(), Ok(("shutdown", libc::SIGUSR2)));
        assert!(
            received.recv_timeout(Duration::from_millis(100)).is_err(),
            "one request shuts down once"
        );
        // SAFETY: as above; the handler stays installed.
        assert_eq!(unsafe { libc::raise(libc::SIGUSR2) }, 0);
        assert_eq!(wait(), Ok(("force", libc::SIGUSR2)));
        assert_eq!(name(libc::SIGTERM), "SIGTERM");
    }
}
