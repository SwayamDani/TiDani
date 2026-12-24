// Windows: THREAD_MODE_BACKGROUND_BEGIN lowers the calling thread's CPU, I/O and memory
// priority; THREAD_MODE_BACKGROUND_END reverses it. COMPILED ONLY (cross-checked with
// `cargo check --target x86_64-pc-windows-gnu`), never run: the author only had Linux.

#![allow(unsafe_code)]

use super::{Applied, PriorityError};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThread, SetPriorityClass, SetThreadPriority, PROCESS_MODE_BACKGROUND_BEGIN,
    THREAD_MODE_BACKGROUND_BEGIN, THREAD_MODE_BACKGROUND_END,
};

/// Nothing to remember: restoring is `THREAD_MODE_BACKGROUND_END`.
#[derive(Debug)]
pub struct Saved;

pub fn enter() -> Result<(Saved, Applied), PriorityError> {
    // SAFETY: the pseudo handle of the calling thread needs no closing.
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN) }
        .map_err(|e| PriorityError::Os(format!("SetThreadPriority: {e}")))?;
    Ok((Saved, Applied { cpu: true, io: true }))
}

pub fn restore(_saved: Saved) -> bool {
    // SAFETY: as above.
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_END) }.is_ok()
}

pub fn lower_process() -> Result<(), PriorityError> {
    // SAFETY: the pseudo handle of the current process needs no closing.
    unsafe { SetPriorityClass(GetCurrentProcess(), PROCESS_MODE_BACKGROUND_BEGIN) }
        .map_err(|e| PriorityError::Os(format!("SetPriorityClass: {e}")))
}
