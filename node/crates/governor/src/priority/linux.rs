// Linux: SCHED_IDLE for the CPU, the idle I/O class for the disk, both per thread.
// `sched_setscheduler(0, ...)` and `ioprio_set(IOPRIO_WHO_PROCESS, 0, ...)` act on
// the calling thread, not the thread group, on Linux.

#![allow(unsafe_code)]

use super::{Applied, PriorityError};

const IOPRIO_WHO_PROCESS: libc::c_long = 1;
const IOPRIO_CLASS_SHIFT: i32 = 13;
const IOPRIO_CLASS_IDLE: i32 = 3;

/// What to put back.
#[derive(Debug)]
pub struct Saved {
    policy: Option<libc::c_int>,
    param: libc::sched_param,
    ioprio: Option<libc::c_long>,
}

fn ioprio_get() -> Option<libc::c_long> {
    // SAFETY: plain syscall with integer arguments; no pointers.
    let r = unsafe { libc::syscall(libc::SYS_ioprio_get, IOPRIO_WHO_PROCESS, 0) };
    (r >= 0).then_some(r)
}

fn ioprio_set(value: libc::c_long) -> bool {
    // SAFETY: plain syscall with integer arguments; no pointers.
    unsafe { libc::syscall(libc::SYS_ioprio_set, IOPRIO_WHO_PROCESS, 0, value) == 0 }
}

pub fn enter() -> Result<(Saved, Applied), PriorityError> {
    let mut param = libc::sched_param { sched_priority: 0 };
    // SAFETY: pid 0 is the calling thread; `param` is a valid, initialised struct.
    let old_policy = unsafe {
        let p = libc::sched_getscheduler(0);
        if p >= 0 && libc::sched_getparam(0, &mut param) != 0 {
            None
        } else {
            (p >= 0).then_some(p)
        }
    };
    let old_io = ioprio_get();

    let idle = libc::sched_param { sched_priority: 0 };
    // SAFETY: as above; `idle` is a valid struct.
    let cpu = unsafe { libc::sched_setscheduler(0, libc::SCHED_IDLE, &idle) == 0 };
    let cpu_err = std::io::Error::last_os_error();
    let io = ioprio_set(libc::c_long::from(IOPRIO_CLASS_IDLE << IOPRIO_CLASS_SHIFT));
    let io_err = std::io::Error::last_os_error();
    if !cpu && !io {
        return Err(PriorityError::Os(format!("sched_setscheduler: {cpu_err}; ioprio_set: {io_err}")));
    }
    Ok((
        Saved { policy: if cpu { old_policy } else { None }, param, ioprio: if io { old_io } else { None } },
        Applied { cpu, io },
    ))
}

/// Put the thread back. Returns false if the kernel refused: leaving
/// `SCHED_IDLE` is allowed only if `RLIMIT_NICE` permits nice 0 (limit 20 or
/// more; the default is 0) or the process has `CAP_SYS_NICE`. An ordinary
/// user process therefore cannot undo it, and the thread stays in the
/// background for good. Workers are dedicated threads for that reason.
pub fn restore(saved: Saved) -> bool {
    let mut ok = true;
    if let Some(policy) = saved.policy {
        // SAFETY: pid 0 is the calling thread; the struct was filled by sched_getparam.
        ok &= unsafe { libc::sched_setscheduler(0, policy, &saved.param) == 0 };
    }
    if let Some(io) = saved.ioprio {
        ok &= ioprio_set(io);
    }
    ok
}

pub fn lower_process() -> Result<(), PriorityError> {
    Err(PriorityError::Unsupported)
}

/// The kernel's view of the calling thread, for tests and diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KernelState {
    /// `sched_getscheduler`: `libc::SCHED_OTHER`, `libc::SCHED_IDLE`, ...
    pub sched_policy: i32,
    /// I/O priority class: 0 none, 1 realtime, 2 best-effort, 3 idle.
    pub io_class: i32,
}

/// Ask the kernel what policy and I/O class the calling thread has.
pub fn kernel_state() -> Option<KernelState> {
    // SAFETY: pid 0 is the calling thread.
    let sched_policy = unsafe { libc::sched_getscheduler(0) };
    let io = ioprio_get()?;
    (sched_policy >= 0).then_some(KernelState { sched_policy, io_class: (io >> IOPRIO_CLASS_SHIFT) as i32 })
}
