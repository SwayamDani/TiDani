//! Keeping the key out of crash dumps.
//!
//! [`no_core_dumps`] is called by `aligner serve` before it reads the key:
//!
//! - Unix: `RLIMIT_CORE` 0, so a crash writes no core file (and no core reaches
//!   `systemd-coredump` or `apport`, which honour the limit for the dumping process).
//! - Linux: also `PR_SET_DUMPABLE` 0. Besides suppressing cores whatever the limit, this
//!   makes `/proc/<pid>/mem`, `environ` and `ptrace` unavailable to other processes of the
//!   same user (they need root). It does not make the node safe from same-user malware,
//!   which can still read the stores' key from the keystore (README, "Threat model").
//! - macOS: the crash reporter writes stack traces, not memory; only the core limit applies.
//! - Windows: nothing yet. Windows Error Reporting may collect a minidump of a crashing
//!   process; excluding the node (`WerAddExcludedApplication`) is not done (README, "Not yet").

/// What was applied, for the start-up log.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Hardened {
    /// The core-size limit is 0.
    pub core_limit_zero: bool,
    /// Linux: the process is not dumpable.
    pub not_dumpable: bool,
}

/// Turns core dumps off for this process (see the module docs). Never fails: what could not
/// be applied is reported as `false`.
pub fn no_core_dumps() -> Hardened {
    // Only Unix sets fields; elsewhere the value stays the default.
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut h = Hardened::default();
    #[cfg(unix)]
    #[allow(unsafe_code)]
    {
        let zero = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
        // SAFETY: setrlimit with a valid, initialised struct.
        h.core_limit_zero = unsafe { libc::setrlimit(libc::RLIMIT_CORE, &zero) } == 0;
    }
    #[cfg(target_os = "linux")]
    #[allow(unsafe_code)]
    {
        // SAFETY: prctl(PR_SET_DUMPABLE, 0) takes no pointers.
        h.not_dumpable = unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) } == 0;
    }
    h
}
