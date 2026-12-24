//! Resource governor (RFC 0002 section 5.5): one bounded background work
//! queue, explicit thread budgets, per-thread background priority and a
//! throttle policy driven by system signals. See the README.

pub mod budget;
pub mod clock;
pub mod governor;
pub mod job;
pub mod policy;
pub mod priority;
mod queue;
pub mod settings;
pub mod signals;

pub use budget::{physical_cores, Budget};
pub use clock::{Clock, FakeClock, SystemClock};
pub use governor::{Builder, Cancelled, Governor, RejectReason, Rejected, ShutdownReport, Stats, Submitted};
pub use job::{Class, Fail, Interrupt, JobContext, JobSpec, Key, LedgerStatus, Outcome, Priority, Report, Skip, Work};
pub use policy::{Override, Policy, Reason, State, Status};
pub use priority::BackgroundGuard;
pub use settings::{BudgetSettings, LimitSettings, PolicySettings, Settings, Threshold};
pub use signals::{FakeSignals, Power, Sample, Signals, SystemSignals, Thermal};
