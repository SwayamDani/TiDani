//! Every tunable of the governor in one serialisable struct. All defaults are
//! meant to be right for an ordinary PC the owner is using; every field can be
//! overridden from the node's settings file.

use serde::{Deserialize, Serialize};

/// All governor settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Worker and thread counts.
    pub budget: BudgetSettings,
    /// Per-job limits.
    pub limits: LimitSettings,
    /// When to run, slow down or pause.
    pub policy: PolicySettings,
    /// Most jobs waiting at once (running jobs not counted). Back-pressure
    /// starts here. Jobs hold paths and ids, never file contents, so this is
    /// a count of small records.
    pub queue_capacity: usize,
    /// Seconds between signal samples.
    pub sample_interval_secs: u64,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            budget: BudgetSettings::default(),
            limits: LimitSettings::default(),
            policy: PolicySettings::default(),
            queue_capacity: 4096,
            sample_interval_secs: 5,
        }
    }
}

/// How many threads background work may use.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BudgetSettings {
    /// Never derive more than this many workers or embedding threads from the
    /// core count. Explicit overrides below are not limited by it.
    pub ceiling: usize,
    /// Exact worker count; `None` derives it from the physical core count.
    pub workers: Option<usize>,
    /// Exact ONNX Runtime intra-op thread count; `None` derives it.
    pub embed_threads: Option<usize>,
    /// While the machine is idle and plugged in (see
    /// `PolicySettings::boost_when_idle_on_ac`), derived counts rise to half the
    /// physical cores, but never above this. Explicit `workers` and
    /// `embed_threads` are exact and never boosted.
    pub boost_ceiling: usize,
}

impl Default for BudgetSettings {
    fn default() -> Self {
        BudgetSettings { ceiling: 2, workers: None, embed_threads: None, boost_ceiling: 4 }
    }
}

/// Limits one job may not exceed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LimitSettings {
    /// Memory one job may reserve with `JobContext::reserve`, in bytes.
    pub memory_bytes: u64,
    /// Wall-clock seconds one job may take. 0 disables the limit.
    pub timeout_secs: u64,
}

impl Default for LimitSettings {
    fn default() -> Self {
        LimitSettings { memory_bytes: 256 * 1024 * 1024, timeout_secs: 600 }
    }
}

/// The throttle policy (RFC 0002 section 5.5). Thresholds come in pairs: a
/// condition starts at `enter` and ends only past `exit`, so a signal hovering
/// near a threshold does not flap. State changes additionally wait out the
/// two delays.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PolicySettings {
    /// Pause while the operating system's battery saver / low power mode is on.
    pub pause_on_battery_saver: bool,
    /// Slow down while running on battery.
    pub slow_on_battery: bool,
    /// Pause on battery below this charge percentage. `None` disables.
    pub pause_below_battery_percent: Option<u8>,
    /// Use the boosted thread counts (`Budget::boost_workers`,
    /// `Budget::boost_embed_threads`) while the PC is on mains power, the
    /// owner has been away for `away_if_idle_above_secs` (idle must be known,
    /// so never on a platform that cannot tell) and nothing else holds work
    /// back. Ends at the next sample after the owner returns, power goes to
    /// battery or any slow/pause condition starts.
    pub boost_when_idle_on_ac: bool,
    /// Slow down while the owner is using the computer.
    pub slow_when_user_active: bool,
    /// The user counts as active when idle for less than this many seconds.
    pub active_if_idle_below_secs: u64,
    /// ...and as away again once idle for at least this many seconds.
    pub away_if_idle_above_secs: u64,
    /// Treat "cannot tell whether the user is active" as active.
    pub unknown_idle_is_active: bool,
    /// Slow down when other programs use this share (0..1) of the CPU.
    pub slow_cpu: Threshold,
    /// Pause when other programs use this share (0..1) of the CPU.
    pub pause_cpu: Threshold,
    /// Slow down at this memory pressure (percent of time stalled, 0..100).
    pub slow_memory_pressure: Threshold,
    /// Pause at this memory pressure.
    pub pause_memory_pressure: Threshold,
    /// Slow down when less than this fraction of memory is available. The
    /// condition is `below`, so `enter` is the lower number.
    pub slow_memory_available: Threshold,
    /// Pause when less than this fraction of memory is available.
    pub pause_memory_available: Threshold,
    /// Slow down while the machine reports elevated thermal state, pause when
    /// it reports critical.
    pub respect_thermal: bool,
    /// A worse state is taken only after its condition has held this long.
    pub escalate_after_secs: u64,
    /// A better state is taken only after it has held this long.
    pub relax_after_secs: u64,
    /// While slowed, a worker waits this multiple of each job's duration
    /// before the next one (1.0 is a 50% duty cycle), and only one worker
    /// runs.
    pub slow_gap_ratio: f32,
    /// The longest single wait between jobs while slowed, in seconds.
    pub slow_gap_max_secs: u64,
}

/// Enter and exit values of one condition.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Threshold {
    /// The condition starts here.
    pub enter: f32,
    /// The condition ends here (on the far side of `enter`).
    pub exit: f32,
}

impl Default for PolicySettings {
    fn default() -> Self {
        PolicySettings {
            pause_on_battery_saver: true,
            slow_on_battery: true,
            pause_below_battery_percent: Some(20),
            boost_when_idle_on_ac: true,
            slow_when_user_active: true,
            active_if_idle_below_secs: 60,
            away_if_idle_above_secs: 120,
            unknown_idle_is_active: false,
            slow_cpu: Threshold { enter: 0.60, exit: 0.45 },
            pause_cpu: Threshold { enter: 0.85, exit: 0.70 },
            slow_memory_pressure: Threshold { enter: 5.0, exit: 2.0 },
            pause_memory_pressure: Threshold { enter: 15.0, exit: 8.0 },
            slow_memory_available: Threshold { enter: 0.15, exit: 0.20 },
            pause_memory_available: Threshold { enter: 0.08, exit: 0.12 },
            respect_thermal: true,
            escalate_after_secs: 5,
            relax_after_secs: 30,
            slow_gap_ratio: 1.0,
            slow_gap_max_secs: 5,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_round_trip_and_partial_files_fill_in() {
        let s = Settings::default();
        let json = serde_json::to_string(&s).unwrap_or_default();
        assert_eq!(serde_json::from_str::<Settings>(&json).ok(), Some(s));
        let partial: Settings = serde_json::from_str(r#"{"policy":{"slow_on_battery":false}}"#).unwrap_or_default();
        assert!(!partial.policy.slow_on_battery);
        assert!(partial.policy.pause_on_battery_saver);
        assert_eq!(partial.queue_capacity, 4096);
    }
}
