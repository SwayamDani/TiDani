//! Throttle signals. The policy reads a [`Sample`] from a [`Signals`] source;
//! [`SystemSignals`] reads the real machine, [`FakeSignals`] is set by hand in
//! tests. Every field of a sample can be unknown, because no platform offers
//! all of them; the policy treats unknown as "nothing to react to" (except
//! user activity, which has a setting).

use std::sync::Mutex;
use std::time::Duration;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
use linux::Platform;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
use macos::Platform;

#[cfg(windows)]
mod win;
#[cfg(windows)]
use win::Platform;

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
mod other;
#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
use other::Platform;

// The text formats macOS tools print are parsed by plain functions that are
// compiled and unit-tested everywhere, so they are checked on Linux too.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) mod mac_parse;

/// Where the computer gets its power.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Power {
    /// The platform did not say.
    Unknown,
    /// Mains power (or a machine without a battery).
    Ac,
    /// Running on battery, with the charge if known.
    Battery {
        /// Charge percentage.
        percent: Option<u8>,
    },
}

/// Thermal state, as far as the platform reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Thermal {
    /// No thermal pressure.
    Nominal,
    /// Close to throttling.
    Elevated,
    /// The system is throttling or about to.
    Critical,
}

/// One reading of everything the policy looks at.
#[derive(Debug, Clone, PartialEq)]
pub struct Sample {
    /// Mains or battery.
    pub power: Power,
    /// The operating system's battery saver / low power mode, if it has one.
    pub battery_saver: Option<bool>,
    /// Share (0..1) of the whole CPU used by processes other than this one
    /// since the previous sample. `None` on the first sample.
    pub cpu_busy_other: Option<f32>,
    /// Memory pressure, 0..100 (percent of time stalled on memory).
    pub memory_pressure: Option<f32>,
    /// Fraction (0..1) of physical memory available without swapping.
    pub memory_available: Option<f32>,
    /// Thermal state.
    pub thermal: Option<Thermal>,
    /// Time since the last keyboard or pointer input. A lower bound where the
    /// platform can only say "no input seen since I started watching".
    pub user_idle: Option<Duration>,
}

impl Sample {
    /// Nothing known.
    pub fn unknown() -> Sample {
        Sample {
            power: Power::Unknown,
            battery_saver: None,
            cpu_busy_other: None,
            memory_pressure: None,
            memory_available: None,
            thermal: None,
            user_idle: None,
        }
    }

    /// Everything known and calm: mains power, an idle machine, a user who
    /// has been away for an hour.
    pub fn calm() -> Sample {
        Sample {
            power: Power::Ac,
            battery_saver: Some(false),
            cpu_busy_other: Some(0.05),
            memory_pressure: Some(0.0),
            memory_available: Some(0.6),
            thermal: Some(Thermal::Nominal),
            user_idle: Some(Duration::from_secs(3600)),
        }
    }
}

/// A source of samples.
pub trait Signals: Send + Sync {
    /// Read the signals now. Cheap enough to call every few seconds, and never
    /// blocks for long; a signal that cannot be read is `None`.
    fn sample(&self) -> Sample;
}

/// The real machine.
pub struct SystemSignals {
    platform: Mutex<Platform>,
}

impl SystemSignals {
    /// A sampler for this machine. Sampling is stateful (CPU share and input
    /// idle time are differences between samples), so keep one instance.
    pub fn new() -> SystemSignals {
        SystemSignals { platform: Mutex::new(Platform::new()) }
    }
}

impl Default for SystemSignals {
    fn default() -> Self {
        SystemSignals::new()
    }
}

impl Signals for SystemSignals {
    fn sample(&self) -> Sample {
        match self.platform.lock() {
            Ok(mut p) => p.sample(),
            Err(poisoned) => poisoned.into_inner().sample(),
        }
    }
}

/// Signals set by hand, for tests and for hosts that learn about the machine
/// some other way.
#[derive(Debug)]
pub struct FakeSignals {
    sample: Mutex<Sample>,
}

impl FakeSignals {
    /// Start from `sample`.
    pub fn new(sample: Sample) -> FakeSignals {
        FakeSignals { sample: Mutex::new(sample) }
    }

    /// Change the sample.
    pub fn update(&self, f: impl FnOnce(&mut Sample)) {
        match self.sample.lock() {
            Ok(mut s) => f(&mut s),
            Err(p) => f(&mut p.into_inner()),
        }
    }
}

impl Signals for FakeSignals {
    fn sample(&self) -> Sample {
        match self.sample.lock() {
            Ok(s) => s.clone(),
            Err(p) => p.into_inner().clone(),
        }
    }
}

/// Share of the whole CPU used by others from tick deltas: `busy` and `total`
/// are all processes' busy and total time since the last sample, `own` this
/// process's.
#[cfg_attr(not(any(target_os = "linux", windows)), allow(dead_code))]
pub(crate) fn cpu_share_other(total: u64, busy: u64, own: u64) -> Option<f32> {
    if total == 0 {
        return None;
    }
    let others = busy.saturating_sub(own);
    Some((others as f64 / total as f64).clamp(0.0, 1.0) as f32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fake_signals_follow_updates() {
        let f = FakeSignals::new(Sample::calm());
        assert_eq!(f.sample().power, Power::Ac);
        f.update(|s| s.power = Power::Battery { percent: Some(50) });
        assert_eq!(f.sample().power, Power::Battery { percent: Some(50) });
    }

    #[test]
    fn other_cpu_share_excludes_own_time() {
        assert_eq!(cpu_share_other(0, 0, 0), None);
        assert_eq!(cpu_share_other(1000, 600, 100), Some(0.5));
        assert_eq!(cpu_share_other(1000, 100, 600), Some(0.0));
        assert_eq!(cpu_share_other(1000, 5000, 0), Some(1.0));
    }

    #[test]
    fn the_real_sampler_works_on_this_machine() {
        // Two samples, because CPU share needs a previous one. Values are
        // machine dependent; only their ranges can be checked.
        let s = SystemSignals::new();
        let _ = s.sample();
        let b = s.sample();
        if let Some(c) = b.cpu_busy_other {
            assert!((0.0..=1.0).contains(&c));
        }
        if let Some(m) = b.memory_available {
            assert!((0.0..=1.0).contains(&m));
        }
        if let Some(p) = b.memory_pressure {
            assert!((0.0..=100.0).contains(&p));
        }
    }
}
