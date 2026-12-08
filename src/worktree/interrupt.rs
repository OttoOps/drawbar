//! Signal handling for `worktree prune --apply`.
//!
//! Prune holds a repository's lease while git removes a worktree, and the lease must outlive that
//! git. A `SIGTERM`, `SIGINT`, `SIGHUP` or `SIGQUIT` sent to drawbar therefore does not end it at
//! once: the signal goes on to the git child it waits on, as the shim forwards it, and prune stops
//! once that child exits, before it touches the next worktree.

use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicI32, Ordering};
use std::thread;

use rustix::process::Signal;
use signal_hook::iterator::{Handle, Signals};

use crate::shim::FORWARDED;

/// Catches the forwarded signals until it is dropped.
pub struct Interrupt {
    pending: Arc<AtomicI32>,
    handle: Handle,
}

impl Interrupt {
    /// Starts catching the signals.
    ///
    /// # Errors
    ///
    /// The handlers cannot be installed.
    pub fn start() -> io::Result<Self> {
        let mut signals = Signals::new(FORWARDED.map(Signal::as_raw))?;
        let handle = signals.handle();
        let pending = Arc::new(AtomicI32::new(0));
        let seen = Arc::clone(&pending);
        thread::spawn(move || {
            for signo in signals.forever() {
                seen.store(signo, Ordering::SeqCst);
                running::signal(signo);
            }
        });
        Ok(Self { pending, handle })
    }

    /// The last signal caught, if any.
    #[must_use]
    pub fn pending(&self) -> Option<i32> {
        match self.pending.load(Ordering::SeqCst) {
            0 => None,
            signo => Some(signo),
        }
    }
}

impl Drop for Interrupt {
    fn drop(&mut self) {
        self.handle.close();
    }
}

pub use running::{Guard, track};

#[cfg(target_os = "linux")]
mod running {
    use std::os::fd::OwnedFd;
    use std::process::Child;
    use std::sync::{Mutex, PoisonError};

    use rustix::process::{Pid, PidfdFlags, Signal, pidfd_open, pidfd_send_signal};

    static RUNNING: Mutex<Option<OwnedFd>> = Mutex::new(None);

    /// Clears the tracked child when dropped.
    pub struct Guard;

    impl Drop for Guard {
        fn drop(&mut self) {
            *RUNNING.lock().unwrap_or_else(PoisonError::into_inner) = None;
        }
    }

    /// Marks `child` as the git a caught signal goes to, until the guard is dropped.
    pub fn track(child: &Child) -> Guard {
        let pidfd = i32::try_from(child.id())
            .ok()
            .and_then(Pid::from_raw)
            .and_then(|pid| pidfd_open(pid, PidfdFlags::empty()).ok());
        *RUNNING.lock().unwrap_or_else(PoisonError::into_inner) = pidfd;
        Guard
    }

    pub fn signal(signo: i32) {
        let Some(signal) = Signal::from_named_raw(signo) else { return };
        if let Some(pidfd) = RUNNING.lock().unwrap_or_else(PoisonError::into_inner).as_ref() {
            let _ = pidfd_send_signal(pidfd, signal);
        }
    }
}

#[cfg(not(target_os = "linux"))]
mod running {
    use std::process::Child;

    pub struct Guard;

    pub fn track(_: &Child) -> Guard {
        Guard
    }

    pub fn signal(_: i32) {}
}
