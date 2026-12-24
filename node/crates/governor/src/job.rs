//! What a job is, what it may use, and how it ends.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use crate::clock::Clock;

/// Kinds of background work. A class is a lane: the queue serves the lanes of
/// one priority tier in turn, so a flood of one class cannot starve another.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Class {
    /// Compare the directory listing with the ledger.
    Reconcile,
    /// Read, convert, chunk, embed and store one file.
    IndexFile,
    /// Embed an already stored file again (model change).
    ReEmbed,
    /// Compact or checkpoint the index.
    Compact,
    /// Move a file to the fine tier.
    Promote,
    /// Move a file to the coarse tier.
    Demote,
}

impl Class {
    /// Number of classes.
    pub const COUNT: usize = 6;

    pub(crate) fn index(self) -> usize {
        self as usize
    }
}

/// How urgent a job is. Strict between tiers except for ageing: after a
/// number of consecutive jobs from a higher tier, the next lower tier with
/// work gets one, so `Low` work is slow but never starved.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Priority {
    /// The owner is waiting for it (a file they just changed or opened).
    High,
    /// Ordinary background work.
    Normal,
    /// Housekeeping.
    Low,
}

impl Priority {
    /// Number of tiers.
    pub const COUNT: usize = 3;

    pub(crate) fn index(self) -> usize {
        self as usize
    }
}

/// What a job is about, normally a file's id or path. Cancelling a key
/// cancels every class's job for it; two submissions of the same class and key
/// are one job.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Key(pub String);

impl Key {
    /// A key from anything string-like.
    pub fn new(s: impl Into<String>) -> Key {
        Key(s.into())
    }
}

/// What to run, in which lane, how urgently.
#[derive(Debug, Clone)]
pub struct JobSpec {
    /// Lane.
    pub class: Class,
    /// Urgency.
    pub priority: Priority,
    /// Subject.
    pub key: Key,
    /// A submission of the same class and key while one is running signals the
    /// running one to stop at its next checkpoint, because its result is
    /// already out of date (a file that changed again). Off by default.
    pub supersede_running: bool,
}

impl JobSpec {
    /// A normal-priority job.
    pub fn new(class: Class, key: impl Into<String>) -> JobSpec {
        JobSpec { class, priority: Priority::Normal, key: Key::new(key), supersede_running: false }
    }

    /// Set the priority.
    pub fn priority(mut self, p: Priority) -> JobSpec {
        self.priority = p;
        self
    }

    /// Cancel a running job with the same class and key.
    pub fn supersede_running(mut self) -> JobSpec {
        self.supersede_running = true;
        self
    }
}

/// The work itself. It must carry ids and paths, not file contents: the queue
/// is bounded by count, so memory is bounded only if jobs are small.
pub type Work = Box<dyn FnOnce(&mut JobContext) -> Outcome + Send + 'static>;

/// Why a job could not continue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Interrupt {
    /// Cancelled by key (the file changed or was deleted).
    Cancelled,
    /// Past its wall-clock limit.
    TimedOut {
        /// The limit.
        limit: Duration,
    },
    /// Asked for more memory than the per-job ceiling.
    TooLarge {
        /// What the job would hold including this request.
        needed: u64,
        /// The ceiling.
        limit: u64,
    },
}

/// Which ledger status an outcome maps to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LedgerStatus {
    /// Not indexed on purpose.
    Skipped,
    /// Tried and failed.
    Failed,
}

/// How a job ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Finished and committed.
    Done,
    /// Stopped before committing because it was cancelled. Nothing to record.
    Cancelled,
    /// Not done on purpose: the ledger gets `skipped` with this reason.
    Skipped(Skip),
    /// Failed: the ledger gets `failed` with this reason.
    Failed(Fail),
}

/// Why work was skipped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Skip {
    /// Over the per-job memory ceiling (or too big by the caller's own rule).
    TooLarge {
        /// What it needed.
        needed: u64,
        /// The ceiling.
        limit: u64,
    },
}

/// Why work failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fail {
    /// Over the wall-clock limit.
    TimedOut {
        /// The limit.
        limit: Duration,
    },
    /// The job panicked; the worker survived.
    Panicked(String),
    /// The job's own error.
    Error(String),
}

impl Outcome {
    /// The ledger `(status, reason)` this outcome is recorded as, if it is
    /// recorded at all. Reasons are the ledger's snake_case words.
    pub fn ledger(&self) -> Option<(LedgerStatus, String)> {
        match self {
            Outcome::Done | Outcome::Cancelled => None,
            Outcome::Skipped(Skip::TooLarge { .. }) => Some((LedgerStatus::Skipped, "too_large".into())),
            Outcome::Failed(Fail::TimedOut { .. }) => Some((LedgerStatus::Failed, "timeout".into())),
            Outcome::Failed(Fail::Panicked(m)) => Some((LedgerStatus::Failed, format!("internal_error: {m}"))),
            Outcome::Failed(Fail::Error(m)) => Some((LedgerStatus::Failed, m.clone())),
        }
    }

    /// `Done` for `Ok`, the matching outcome for an interrupt.
    pub fn from_result(r: Result<(), Interrupt>) -> Outcome {
        r.map_or_else(Outcome::from, |()| Outcome::Done)
    }
}

impl From<Interrupt> for Outcome {
    fn from(i: Interrupt) -> Outcome {
        match i {
            Interrupt::Cancelled => Outcome::Cancelled,
            Interrupt::TimedOut { limit } => Outcome::Failed(Fail::TimedOut { limit }),
            Interrupt::TooLarge { needed, limit } => Outcome::Skipped(Skip::TooLarge { needed, limit }),
        }
    }
}

/// What a finished job reports to the observer.
#[derive(Debug, Clone)]
pub struct Report {
    /// The job's lane.
    pub class: Class,
    /// The job's subject.
    pub key: Key,
    /// How it ended.
    pub outcome: Outcome,
    /// Wall-clock time it ran (by the governor's clock).
    pub elapsed: Duration,
    /// It finished (any outcome) after its time limit without having noticed.
    /// A job that checks `check` regularly never overruns.
    pub overran: bool,
}

/// The job's view of its limits and of cancellation. The runner cannot stop a
/// thread, so enforcement is cooperative: call [`check`](Self::check) between
/// steps (per chunk, per batch), and [`reserve`](Self::reserve) before
/// allocating anything proportional to the file. A job that never calls them
/// still has its overrun reported.
pub struct JobContext {
    pub(crate) cancel: Arc<AtomicBool>,
    pub(crate) clock: Arc<dyn Clock>,
    pub(crate) deadline: Option<Duration>,
    pub(crate) timeout: Duration,
    pub(crate) memory_limit: u64,
    pub(crate) reserved: u64,
}

impl JobContext {
    /// Cancelled or out of time? Returns the reason to stop.
    pub fn check(&self) -> Result<(), Interrupt> {
        if self.cancel.load(Ordering::SeqCst) {
            return Err(Interrupt::Cancelled);
        }
        match self.deadline {
            Some(d) if self.clock.now() >= d => Err(Interrupt::TimedOut { limit: self.timeout }),
            _ => Ok(()),
        }
    }

    /// Whether the job was cancelled (cheap, for loops).
    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }

    /// Account for `bytes` the job is about to hold. Fails, without
    /// reserving, if that would pass the per-job memory ceiling. Pair with
    /// [`release`](Self::release) when the memory is dropped, so streaming a
    /// large file in batches stays under the ceiling.
    pub fn reserve(&mut self, bytes: u64) -> Result<(), Interrupt> {
        let needed = self.reserved.saturating_add(bytes);
        if needed > self.memory_limit {
            return Err(Interrupt::TooLarge { needed, limit: self.memory_limit });
        }
        self.reserved = needed;
        Ok(())
    }

    /// Give back memory accounted with `reserve`.
    pub fn release(&mut self, bytes: u64) {
        self.reserved = self.reserved.saturating_sub(bytes);
    }

    /// The per-job memory ceiling in bytes, for passing on to a child process.
    pub fn memory_limit(&self) -> u64 {
        self.memory_limit
    }

    /// The wall-clock limit, if any, for passing on to a child process.
    pub fn timeout(&self) -> Option<Duration> {
        self.deadline.map(|_| self.timeout)
    }
}
