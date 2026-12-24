//! Background priority for the calling thread.
//!
//! [`BackgroundGuard::enter`] lowers the CPU and I/O priority of the thread
//! that calls it, and dropping the guard puts it back. It is per thread on
//! every platform, so a query served by another thread of the same process is
//! not touched: queries "bypass" the throttle by running on threads that never
//! entered a guard, not by a switch that has to be flipped. Per platform:
//!
//! | Platform | CPU | I/O | Reversible |
//! |---|---|---|---|
//! | Linux | `SCHED_IDLE` | I/O class idle (`ioprio_set`) | only with `RLIMIT_NICE` >= 20 or `CAP_SYS_NICE` |
//! | macOS | `setpriority(PRIO_DARWIN_THREAD, PRIO_DARWIN_BG)` | same call | yes |
//! | Windows | `THREAD_MODE_BACKGROUND_BEGIN` | same call | yes (`..._END`) |
//!
//! Why `SCHED_IDLE` rather than nice 19 on Linux: it has a smaller CPU weight
//! than nice 19 (it runs only when nothing else wants the CPU), and it is
//! inherited by threads created afterwards, which is what puts ONNX Runtime's
//! worker threads (created by whichever thread loads the model) in the same
//! class. Nice 19 would be inherited too.
//!
//! Linux does not let an unprivileged thread leave `SCHED_IDLE` (or raise its
//! nice value) unless `RLIMIT_NICE` is at least 20, which is not the default.
//! Restoring is attempted, and [`BackgroundGuard::release`] reports whether
//! it worked, but on Linux a thread that entered stays in the background. So
//! the rule is: enter only on threads the governor owns for that purpose
//! (its workers), never on a shared pool such as tokio's blocking pool, and
//! serve queries on other threads. macOS and Windows reverse cleanly.

use std::cell::Cell;
use std::marker::PhantomData;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
use linux as sys;
#[cfg(target_os = "linux")]
pub use linux::{kernel_state, KernelState};

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
use macos as sys;

#[cfg(windows)]
mod win;
#[cfg(windows)]
use win as sys;

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
mod other;
#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
use other as sys;

/// Why a priority change failed.
#[derive(Debug, thiserror::Error)]
pub enum PriorityError {
    /// This platform has no implementation.
    #[error("background priority is not implemented on this platform")]
    Unsupported,
    /// Neither the CPU nor the I/O change could be applied.
    #[error("could not lower priority: {0}")]
    Os(String),
}

/// What [`BackgroundGuard::enter`] managed to change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Applied {
    /// CPU scheduling priority was lowered.
    pub cpu: bool,
    /// I/O priority was lowered. On Linux this only has an effect with an I/O
    /// scheduler that honours priorities (BFQ); mq-deadline and none ignore it.
    pub io: bool,
}

thread_local! {
    static DEPTH: Cell<u32> = const { Cell::new(0) };
}

/// Whether the calling thread is inside a [`BackgroundGuard`].
pub fn is_background() -> bool {
    DEPTH.with(|d| d.get() > 0)
}

/// The calling thread runs at background priority while this exists.
///
/// Not `Send`: the priority belongs to the thread that entered. Guards nest;
/// only the outermost one changes anything. See the module docs for why
/// restoring can fail on Linux.
#[derive(Debug)]
pub struct BackgroundGuard {
    saved: Option<sys::Saved>,
    applied: Applied,
    _thread_bound: PhantomData<*const ()>,
}

impl BackgroundGuard {
    /// Lower the calling thread to background priority. Succeeds if at least
    /// one of CPU and I/O priority could be lowered; [`applied`](Self::applied)
    /// says which.
    pub fn enter() -> Result<BackgroundGuard, PriorityError> {
        let nested = DEPTH.with(|d| d.get() > 0);
        let (saved, applied) = if nested {
            (None, Applied { cpu: true, io: true })
        } else {
            let (saved, applied) = sys::enter()?;
            (Some(saved), applied)
        };
        DEPTH.with(|d| d.set(d.get() + 1));
        Ok(BackgroundGuard { saved, applied, _thread_bound: PhantomData })
    }

    /// What was changed.
    pub fn applied(&self) -> Applied {
        self.applied
    }
}

impl BackgroundGuard {
    /// Leave background mode now and say whether the thread is back to normal.
    /// A nested guard always reports true (the outer one still holds).
    pub fn release(mut self) -> bool {
        self.finish()
    }

    fn finish(&mut self) -> bool {
        DEPTH.with(|d| d.set(d.get().saturating_sub(1)));
        self.saved.take().is_none_or(sys::restore)
    }
}

impl Drop for BackgroundGuard {
    fn drop(&mut self) {
        self.finish();
    }
}

/// Lower the whole process, for threads this crate did not create and whose
/// priority is not inherited (ONNX Runtime's pool on Windows and macOS is the
/// case in point). Opt-in because it also slows the query threads of this
/// process; a node that runs queries in the same process should not use it.
/// Not available on Linux, where per-thread inheritance covers that case.
pub fn lower_process() -> Result<(), PriorityError> {
    sys::lower_process()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_thread_really_changes_children_inherit_and_restore_works() {
        // A fresh thread, so the test harness thread is untouched.
        let seen = std::thread::spawn(|| {
            let before = kernel_state()?;
            let guard = BackgroundGuard::enter().ok()?;
            let applied = guard.applied();
            let during = kernel_state()?;
            // Threads created from a background thread start in the same class,
            // which is what puts ONNX Runtime's pool in the background.
            let child = std::thread::spawn(kernel_state).join().ok()??;
            let restored = guard.release();
            let after = kernel_state()?;
            Some((before, applied, during, child, after, restored))
        })
        .join()
        .ok()
        .flatten();
        assert!(seen.is_some(), "could not read the kernel state");
        let Some((before, applied, during, child, after, restored)) = seen else { return };
        assert_eq!(before.sched_policy, libc::SCHED_OTHER);
        assert!(applied.cpu);
        assert_eq!(during.sched_policy, libc::SCHED_IDLE);
        assert_eq!(child.sched_policy, libc::SCHED_IDLE);
        // Unprivileged threads cannot leave SCHED_IDLE (RLIMIT_NICE is 0 by
        // default); the release must say so truthfully either way.
        if restored {
            assert_eq!(after.sched_policy, libc::SCHED_OTHER);
        } else {
            assert_eq!(after.sched_policy, libc::SCHED_IDLE);
        }
        if applied.io {
            assert_eq!(during.io_class, 3);
            assert_eq!(child.io_class, 3);
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_other_threads_stay_normal_while_a_worker_is_background() {
        let (tx, rx) = std::sync::mpsc::channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
        let worker = std::thread::spawn(move || {
            let guard = BackgroundGuard::enter();
            let _ = tx.send(guard.is_ok());
            let _ = done_rx.recv();
        });
        assert_eq!(rx.recv().ok(), Some(true));
        let other = std::thread::spawn(kernel_state).join().ok().flatten();
        assert_eq!(other.map(|k| k.sched_policy), Some(libc::SCHED_OTHER));
        let _ = done_tx.send(());
        let _ = worker.join();
    }

    #[test]
    fn guards_nest_and_unwind() {
        assert!(!is_background());
        let outer = BackgroundGuard::enter();
        assert!(outer.is_ok());
        assert!(is_background());
        {
            let inner = BackgroundGuard::enter();
            assert!(inner.is_ok());
            assert!(is_background());
        }
        assert!(is_background());
        drop(outer);
        assert!(!is_background());
    }
}
