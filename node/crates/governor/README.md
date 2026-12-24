# governor

The aligner's resource governor (RFC 0002 section 5.5, phase 2): one bounded
background work queue, explicit thread budgets, per-thread background priority,
and a throttle policy driven by system signals. It exists so the node can run
for months on an ordinary PC without the owner noticing it.

```rust
use governor::{Class, Governor, JobSpec, Outcome, Priority, Settings};

let gov = Governor::builder(Settings::default())
    .observer(|report| { /* write report.outcome.ledger() to the ledger */ })
    .start();

let budget = gov.budget();                        // workers, embed_threads, ...
let mut opts = embed::Options::new(budget.embed_threads);   // inter_threads = 1, batch 1 are embed's defaults

gov.try_submit(
    JobSpec::new(Class::IndexFile, "src-1/notes/a.md").priority(Priority::High).supersede_running(),
    Box::new(|ctx| {
        // a job carries an id or path, never file contents
        if let Err(e) = ctx.reserve(file_len) { return e.into(); }   // too large -> skipped
        // ... per chunk: ctx.check()? (cancelled / timed out)
        Outcome::Done
    }),
)?;

gov.status().text();   // "paused: battery saver is on", "slowed: on battery", "running"
gov.pause_now(); gov.run_now(Some(Duration::from_secs(3600))); gov.clear_override();
gov.cancel(&Key::new("src-1/notes/a.md"));        // file changed again or was deleted
gov.shutdown();                                   // running jobs finish; queued ones are dropped
```

## Design

**Threads and channels, no async runtime.** The work is blocking end to end:
SQLite transactions, ONNX Runtime forward passes, file reads and conversion.
Putting that on tokio would mean `spawn_blocking` for every job anyway, which
uses tokio's shared blocking pool: a pool we cannot size from the budget, whose
threads we must not lower in priority (see below), and whose queue is
unbounded. The governor therefore owns its worker threads, and depends on
nothing but `std`, `serde` and `thiserror`, so it works under tokio, in a test,
or in a CLI. The agent side stays async and talks to it through calls that
never block: `status()`, `stats()`, `try_submit()`, `cancel()` and the override
methods take a short lock and return, so they can be called from async tasks
directly. Do not call `submit()` (waits for space) or `wait_idle()` or
`shutdown()` from an async task; use `spawn_blocking` for those.

**One queue, bounded by count.** `queue_capacity` (4096) waiting jobs; running
jobs are not counted. A job is a closure over an id or a path: the queue holds
no file contents, so its memory is bounded by `capacity x closure size`. When
full, `try_submit` returns `Rejected { reason: Full, work }` with the work
handed back, and `submit(spec, work, wait)` blocks the producer (real time,
optional timeout) until a worker takes a job. A job running on a worker may not
call the blocking `submit` (every worker doing so would deadlock); it gets
`WouldDeadlock` and should use `try_submit`, or better, process a bounded page
and re-submit itself with a cursor. Reconciliation of a 100k-file source should
be a producer that blocks on `submit` from its own thread, or such a paged job.

**Identity, coalescing, cancellation.** A job is `(class, key)`; the key is
whatever names the subject, usually a file. Submitting the same class and key
while one waits replaces the waiting work (newest wins), keeps its place, and
raises its priority if the new one is more urgent; it needs no queue space.
`cancel(key)` removes waiting jobs of every class for the key and signals
running ones; a running job sees it at `ctx.check()` and stops before its
transaction. `supersede_running()` on a spec does the same to a running job of
the same class and key, for "file changed again". Two jobs with the same key
never run at once, even on different workers or classes.

**Fair draining.** Tiers `High > Normal > Low`, and inside a tier the classes
(`Reconcile`, `IndexFile`, `ReEmbed`, `Compact`, `Promote`, `Demote`) take turns, FIFO within a class, so
a flood of file jobs does not delay a compaction in the same tier. Ageing:
after 8 consecutive jobs from a tier while a lower tier waits, the lower one
gets a job. Low work is slow, never starved.

**Pause happens between jobs.** A job is one file's transaction (RFC section
5.4, `index`'s one-transaction rule). Pausing never suspends a job halfway,
because a suspended thread holding the index writer lock would stall every
other writer. A running job finishes; `shutdown` does the same and drops the
queued jobs (derived work: the next reconciliation finds the files again).

## Budgets

`Budget::detect(&settings.budget)`: physical cores (not hyper-threads; sysfs
topology on Linux, `GetLogicalProcessorInformation` on Windows, `sysctl
hw.physicalcpu` on macOS, capped by `available_parallelism`, which respects
affinity and cgroups) divided by four, at least 1, at most `ceiling` (2). Same
number for `workers` and `embed_threads`. 2 to 7 physical cores gives 1 and 1; 8
or more gives 2 and 2. Settings can set either exactly (clamped to
1..logical CPUs). `query_threads` (always 2) is for the query
embedder.

`embed` takes exactly the threads it is given and uses no global pool, so the
node's background thread footprint is `workers + embed_threads` plus one
sampling thread. The `embed` README's finding that ONNX Runtime threads escape
a process CPU mask is why priority is applied to threads, not affinity to the
process, and why a thread's priority is inherited by the pool it creates (Linux,
tested below).

### Idle and plugged in: more cores

While the PC is on mains power, the owner has been away for at least
`away_if_idle_above_secs` (120 s; idle must be *known*) and nothing slows or
pauses the work, `Status::boosted` is true and the budget rises to
`boost_workers` / `boost_embed_threads`: half the physical cores, at most
`budget.boost_ceiling` (4), never above the logical CPUs and never below the
normal counts (8 physical cores: 2 + 2 normally, 4 + 4 boosted; 4 cores: 1 + 1
and 2 + 2; 1 or 2 cores: no change). `policy.boost_when_idle_on_ac` turns it
off. Explicit `budget.workers` / `budget.embed_threads` are exact and never
boosted. Query threads are untouched (always 2).

It is evaluated on every sample (5 s), without the dwell times, and ends at
the first sample that shows the owner back (idle below
`active_if_idle_below_secs`), battery power or unknown power, any slow/pause
condition, or an owner override. A boosted PC that goes quiet for a moment
stays boosted until the owner is active again (60/120 s hysteresis). On Linux
desktops where idle cannot be read (see "User idle on Linux") it never boosts.

Mechanics: the governor starts `boost_workers` worker threads, and the gate
admits `boost_workers` of them only while boosted (one while slowed, none
while paused); jobs already running finish. ONNX Runtime's pool size is fixed
at creation, so the aligner's ingestor asks `Governor::embed_threads()` before
each job while files are queued and rebuilds the ingest embedder when the
count changed (the last files of a run keep the loaded one); it drops to the
normal count at once when the boost ends.

### Two embedders

ONNX Runtime creates its intra-op pool in the thread that loads the model, and
those threads inherit that thread's scheduling class. Load the **ingest**
embedder inside a governor job (so its pool is in the background) and a
separate **query** embedder from an ordinary thread (so its pool is at normal
priority, `Budget::query_threads` wide). One shared embedder would run query
embedding on idle-class threads and be starved by any busy machine. The model is
tens of MB, so two sessions are cheap. (Not built here: the governor does not
depend on `embed`, to keep ONNX Runtime out of its build; the host wires it.)

## Priority

`BackgroundGuard::enter()` lowers the calling thread; workers hold one for
their whole life. Queries are served by other threads that never enter a guard,
so they bypass the throttle by construction and nothing needs switching back.

| | CPU | I/O | Reversible |
|---|---|---|---|
| Linux | `SCHED_IDLE` | I/O class idle (`ioprio_set`) | Only if `RLIMIT_NICE >= 20` or `CAP_SYS_NICE` |
| macOS | `setpriority(PRIO_DARWIN_THREAD, 0, PRIO_DARWIN_BG)` | same call | yes (`..., 0`) |
| Windows | `SetThreadPriority(THREAD_MODE_BACKGROUND_BEGIN)` | same call (also memory priority) | yes (`..._END`) |

Why these:

- **Linux `SCHED_IDLE` over nice 19**: lower CPU weight than nice 19 (it runs
  only when nothing else wants the core), and the same inheritance by new
  threads. Both are per thread on Linux (`sched_setscheduler(0, ...)` and
  `ioprio_set(IOPRIO_WHO_PROCESS, 0, ...)` act on the calling thread). The
  caveat, found by testing: an unprivileged thread **cannot leave
  `SCHED_IDLE`** (the kernel requires `RLIMIT_NICE` of at least 20, default 0).
  `BackgroundGuard::release()` reports whether the restore worked and the test
  asserts the truth either way. Consequence: only enter on threads dedicated to
  background work, never on a shared pool (tokio's blocking pool would be
  permanently lowered). The I/O class only has an effect with a priority-aware
  scheduler (BFQ); mq-deadline and none ignore it. SCHED_IDLE does mean a
  worker holding the index writer lock can be starved by a busy machine, which
  only delays other writers, never readers (WAL).
- **macOS `PRIO_DARWIN_BG` per thread** rather than QoS: one call sets CPU, disk
  and network throttling together, steers the thread to efficiency cores, and
  is undone by setting 0, whereas QoS cannot be raised again on the same thread.
- **Windows background mode per thread**: the documented way to lower a thread's
  CPU, I/O and memory priority together, undone by `..._END`.
- `priority::lower_process()` (macOS `PRIO_DARWIN_PROCESS`, Windows
  `PROCESS_MODE_BACKGROUND_BEGIN`; unsupported on Linux) exists for pools the
  governor did not create and whose priority is not inherited. Whether ONNX
  Runtime's threads inherit background mode on macOS and Windows is **unknown**;
  it is opt-in because it also slows the process's query threads. The agent
  lowering the whole aligner process (RFC section 14.2) is the other option.

## Signals and policy

`Signals::sample() -> Sample`; every field is optional because no platform has
all of them. `SystemSignals` reads the machine, `FakeSignals` is set by tests.

| Signal | Linux | macOS | Windows |
|---|---|---|---|
| On battery / charge | `/sys/class/power_supply` | `pmset -g batt` | `GetSystemPowerStatus` |
| Battery saver | `platform_profile == low-power` (only where firmware exposes it) | `pmset -g` `lowpowermode` | `SystemStatusFlag` |
| CPU used by others | `/proc/stat` minus own `/proc/self/stat` | `getloadavg / ncpu`, **includes own load** | `GetSystemTimes` minus `GetProcessTimes` |
| Memory pressure | PSI `/proc/pressure/memory` | `sysctl kern.memorystatus_vm_pressure_level` | none |
| Memory available | `/proc/meminfo` | none | `GlobalMemoryStatusEx` |
| Thermal | thermal-zone temp vs the zone's own trips; unknown if trips are disabled (as on the development machine) | `pmset -g therm` `CPU_Speed_Limit` | none |
| User idle | see below | `ioreg` `HIDIdleTime` | `GetLastInputInfo` (needs the user's session, not a service) |

CPU use by others excludes the governor's own threads on purpose: otherwise a
two-core machine would pause itself for its own work.

**User idle on Linux, honestly.** There is no display-server-independent idle
time. Implemented: the interrupt counts of input devices in `/proc/interrupts`
(`i8042` keyboard and PS/2 pointer, `i2c_hid`/ELAN/Synaptics touchpads), reported as the time since the
count last changed (a lower bound before the first input). It sees a laptop's
built-in keyboard; USB and Bluetooth keyboards and mice are invisible, so a
desktop usually reports unknown and the `unknown_idle_is_active` setting
decides (default false: unknown does not slow work). Not implemented: X11 /
Wayland idle (needs a display connection), logind `IdleHint` (needs D-Bus and
is only maintained by some desktops), `/dev/input` (needs the `input` group).

### Policy

`Policy` is a pure state machine: `update(now, &Sample) -> Status`.

| Condition | State |
|---|---|
| Battery saver on; battery below 20% on battery; thermal critical; memory pressure >= 15 (exit 8); available memory < 8% (exit 12%); others use >= 85% CPU (exit 70%) | **pause** |
| On battery; user active (idle < 60 s, away at >= 120 s); thermal elevated; memory pressure >= 5 (exit 2); available < 15% (exit 20%); others use >= 60% CPU (exit 45%) | **slow** |
| none of the above | **run** |

Pause beats slow; the first matching reason in the order above is the one
shown. Slow means one worker, and a gap after each job of `slow_gap_ratio` x
the job's duration (default 1.0, at most 5 s). Pause means no new job starts.

Hysteresis, two layers: each numeric condition is a latch with separate enter
and exit thresholds; and a state change must be wanted continuously for
`escalate_after_secs` (5, towards pause/slow) or `relax_after_secs` (30,
towards run), and a relapse restarts the wait. An unknown signal switches its
condition off.

Owner override: `pause_now()`, `run_now(Some(duration) | None)`,
`clear_override()`. Immediate, skip the delays, and `run_now` ignores every
signal. Clearing returns to the signals at once. `status()` returns `{ state,
reason, owner_override, since }` (serde) and `.text()` for the UI.

## Per-job limits

`JobContext` carries them; the runner cannot stop a thread, so enforcement is
cooperative and a hard limit needs a child process (the `convert` crate's plan;
`ctx.memory_limit()` and `ctx.timeout()` are there to pass on).

- `ctx.reserve(bytes)` / `release(bytes)`: account for memory proportional to
  the file; past `limits.memory_bytes` (256 MiB) it returns
  `Interrupt::TooLarge`, which becomes `Outcome::Skipped(Skip::TooLarge)`,
  ledger `skipped` / `too_large`. It does not allocate or measure real memory.
- `ctx.check()`: `Cancelled` or `TimedOut` (`limits.timeout_secs`, 600, 0 =
  none) -> `Outcome::Cancelled` (nothing to record) or `Failed(TimedOut)`,
  ledger `failed` / `timeout`.
- A job that never checks and finishes late is still reported (`Report::overran`).
- A panic is caught: `Failed(Panicked)`, ledger `failed` /
  `internal_error: ...`, and the worker lives.
- `Outcome::ledger()` gives the `(Skipped | Failed, reason)` pair; the observer
  passed to the builder is the place to write it, since it sees every job.

## Settings (all `serde`, all optional, defaults shown)

```text
queue_capacity 4096, sample_interval_secs 5
budget.ceiling 2, budget.boost_ceiling 4, budget.workers null, budget.embed_threads null
limits.memory_bytes 268435456, limits.timeout_secs 600
policy.pause_on_battery_saver true, slow_on_battery true, boost_when_idle_on_ac true,
       pause_below_battery_percent 20, slow_when_user_active true,
       active_if_idle_below_secs 60, away_if_idle_above_secs 120,
       unknown_idle_is_active false,
       slow_cpu {0.60,0.45}, pause_cpu {0.85,0.70},
       slow_memory_pressure {5,2}, pause_memory_pressure {15,8},
       slow_memory_available {0.15,0.20}, pause_memory_available {0.08,0.12},
       respect_thermal true, escalate_after_secs 5, relax_after_secs 30,
       slow_gap_ratio 1.0, slow_gap_max_secs 5
```

## Status of each piece

| | Linux | macOS | Windows |
|---|---|---|---|
| Queue, policy, budget logic | implemented, tested | same code, **not run** | same code, **not run** |
| Thread priority | implemented, **tested** (policy and I/O class read back from the kernel, inherited by child threads, other threads unaffected, release reports truthfully) | compiled for `aarch64-apple-darwin`, **never run** | compiled for `x86_64-pc-windows-gnu`, **never run** |
| Signals | implemented; parsers unit-tested on fixtures; real sampler smoke-tested on this machine | compiled; command-output parsers unit-tested on Linux against **hand-written** samples, not real `pmset`/`ioreg` output | compiled; **never run** |
| Physical core detection | implemented, run | compiled (`sysctl`), never run | compiled, never run |

Not verifiable on Linux and therefore unverified: everything in the macOS and
Windows columns; thermal on any machine whose zones have no enabled trips (this
one); battery saver on Linux hardware without `platform_profile`; the effect of
the Linux I/O class (depends on the disk's scheduler); whether ORT threads
inherit background mode on macOS and Windows; the Linux idle heuristic on a
machine with only USB input.

## Tests

```sh
cd node
cargo test -p governor
cargo clippy -p governor --all-targets
cargo check -p governor --target x86_64-pc-windows-gnu    # rustup target add first
cargo check -p governor --target aarch64-apple-darwin
```

`tests/governor.rs` drives the whole governor with `FakeSignals` and
`FakeClock` (`manual_ticks()` so the test calls `tick()`): back-pressure
(non-blocking and blocking, work handed back, duplicates need no space, worker
deadlock refused), coalescing, cancellation (queued, running, superseded, all
classes), same-key exclusion, priority order, shutdown (running job finishes,
queued dropped, new work refused), pause between jobs, slow = one worker and
the fake-clock gap, status text, owner override and its expiry, memory and time
limits, overrun, panic, and the Linux priority read-back. Waits are channels
and flags; real time appears only as upper bounds and the 20 ms poll of a
slow-down gap. The policy and the queue have their own unit tests (every
transition, both hysteresis layers, ageing).
