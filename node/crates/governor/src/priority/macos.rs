// macOS: setpriority(PRIO_DARWIN_THREAD, 0, PRIO_DARWIN_BG) puts the calling thread in the
// background state (lower CPU priority, I/O throttled, eligible for efficiency cores) and
// setpriority(.., 0) takes it out again. COMPILED ONLY: written from sys/resource.h and
// setpriority(2); never run, because the author only had Linux.

#![allow(unsafe_code)]

use super::{Applied, PriorityError};

// From <sys/resource.h>.
const PRIO_DARWIN_THREAD: libc::c_int = 3;
const PRIO_DARWIN_PROCESS: libc::c_int = 4;
const PRIO_DARWIN_BG: libc::c_int = 0x1000;

/// Nothing to remember: restoring is "not background".
#[derive(Debug)]
pub struct Saved;

fn set(which: libc::c_int, value: libc::c_int) -> std::io::Result<()> {
    // SAFETY: integer arguments only. `who` 0 means the calling thread or process.
    let r = unsafe { libc::setpriority(which as _, 0, value) };
    if r == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

pub fn enter() -> Result<(Saved, Applied), PriorityError> {
    set(PRIO_DARWIN_THREAD, PRIO_DARWIN_BG).map_err(|e| PriorityError::Os(format!("setpriority: {e}")))?;
    // One call lowers CPU, disk and (on current systems) network priority together.
    Ok((Saved, Applied { cpu: true, io: true }))
}

pub fn restore(_saved: Saved) -> bool {
    set(PRIO_DARWIN_THREAD, 0).is_ok()
}

pub fn lower_process() -> Result<(), PriorityError> {
    set(PRIO_DARWIN_PROCESS, PRIO_DARWIN_BG).map_err(|e| PriorityError::Os(format!("setpriority: {e}")))
}
