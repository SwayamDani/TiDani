//! The throttle policy: a three-state machine (run / slow / pause) fed with
//! [`Sample`]s. It does no I/O and reads no clock of its own; callers pass the
//! time, so every transition is testable.
//!
//! Anti-flapping has two layers. Each numeric condition is a latch with
//! separate enter and exit thresholds, so a value hovering at a threshold does
//! not toggle it. And a state change must be wanted continuously for
//! `escalate_after` (towards a more restrictive state) or `relax_after`
//! (towards a freer one) before it happens; a change of mind restarts the
//! wait. The owner's override skips both.

use std::fmt;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::settings::{PolicySettings, Threshold};
use crate::signals::{Power, Sample, Thermal};

/// What background work may do. Ordered by restriction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// Full budget.
    Run,
    /// One worker, with a gap after each job.
    Slow,
    /// No new jobs start. A running job finishes.
    Pause,
}

/// Why the state is what it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    /// Nothing is holding work back.
    None,
    /// The owner paused work.
    OwnerPaused,
    /// The owner said run now, ignoring the signals.
    OwnerRunNow,
    /// The operating system's battery saver is on.
    BatterySaver,
    /// On battery and nearly empty.
    BatteryLow,
    /// On battery.
    OnBattery,
    /// The owner is using the computer.
    UserActive,
    /// Other programs are using the CPU.
    CpuBusy,
    /// The system is under memory pressure.
    MemoryPressure,
    /// Little memory is free.
    LowMemory,
    /// The machine is hot.
    Thermal,
}

impl fmt::Display for Reason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Reason::None => "no limits",
            Reason::OwnerPaused => "by owner",
            Reason::OwnerRunNow => "owner override",
            Reason::BatterySaver => "battery saver is on",
            Reason::BatteryLow => "battery is low",
            Reason::OnBattery => "on battery",
            Reason::UserActive => "you are using the computer",
            Reason::CpuBusy => "computer is busy",
            Reason::MemoryPressure => "memory pressure",
            Reason::LowMemory => "low memory",
            Reason::Thermal => "computer is hot",
        })
    }
}

/// The owner's manual control.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Override {
    /// Follow the signals.
    None,
    /// Pause now, until cleared.
    PauseNow,
    /// Run at full budget whatever the signals say, until cleared or, if
    /// given, until this time on the governor's clock.
    RunNow {
        /// Clock time (as `Clock::now`) at which the override ends.
        until: Option<Duration>,
    },
}

/// What the local API shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    /// Current state.
    pub state: State,
    /// Why.
    pub reason: Reason,
    /// Whether an owner override is in effect.
    pub owner_override: bool,
    /// Governor clock time at which this state began.
    pub since: Duration,
    /// The PC is idle, plugged in and running freely, so background work may
    /// use the boosted thread counts (`Budget::boost_workers`).
    pub boosted: bool,
}

impl Status {
    /// "paused: on battery", "slowed: you are using the computer", "running".
    pub fn text(&self) -> String {
        match (self.state, self.reason) {
            (State::Run, Reason::None) => "running".to_string(),
            (State::Run, r) => format!("running: {r}"),
            (State::Slow, r) => format!("slowed: {r}"),
            (State::Pause, r) => format!("paused: {r}"),
        }
    }
}

/// The state machine.
#[derive(Debug)]
pub struct Policy {
    cfg: PolicySettings,
    state: State,
    reason: Reason,
    since: Duration,
    pending: Option<(State, Duration)>,
    owner: Override,
    /// Apply the computed state at the next update without waiting.
    immediate: bool,
    latches: Latches,
    boosted: bool,
}

#[derive(Debug, Default)]
struct Latches {
    slow_cpu: bool,
    pause_cpu: bool,
    slow_pressure: bool,
    pause_pressure: bool,
    slow_avail: bool,
    pause_avail: bool,
    battery_low: bool,
    user_active: bool,
}

/// Latch for a value that is bad when high: on at `enter`, off at `exit`
/// (`exit < enter`). An unknown value switches it off.
fn above(on: &mut bool, v: Option<f32>, t: Threshold) -> bool {
    *on = match v {
        None => false,
        Some(v) if *on => v > t.exit,
        Some(v) => v >= t.enter,
    };
    *on
}

/// Latch for a value that is bad when low: on at `enter`, off at `exit`
/// (`exit > enter`).
fn below(on: &mut bool, v: Option<f32>, t: Threshold) -> bool {
    *on = match v {
        None => false,
        Some(v) if *on => v < t.exit,
        Some(v) => v <= t.enter,
    };
    *on
}

impl Policy {
    /// A policy in the run state at time zero.
    pub fn new(cfg: PolicySettings) -> Policy {
        Policy {
            cfg,
            state: State::Run,
            reason: Reason::None,
            since: Duration::ZERO,
            pending: None,
            owner: Override::None,
            immediate: false,
            latches: Latches::default(),
            boosted: false,
        }
    }

    /// The current status.
    pub fn status(&self) -> Status {
        Status {
            state: self.state,
            reason: self.reason,
            owner_override: self.owner != Override::None,
            since: self.since,
            boosted: self.boosted,
        }
    }

    /// Replace the settings. Takes effect at the next update, without waiting.
    pub fn set_settings(&mut self, cfg: PolicySettings) {
        self.cfg = cfg;
        self.immediate = true;
    }

    /// Set or clear the owner override. Takes effect at the next update.
    pub fn set_override(&mut self, o: Override) {
        if self.owner != o {
            self.owner = o;
            self.pending = None;
            self.immediate = true;
        }
    }

    /// The current override.
    pub fn owner_override(&self) -> Override {
        self.owner
    }

    /// Feed one sample taken at `now` and return the resulting status.
    pub fn update(&mut self, now: Duration, s: &Sample) -> Status {
        let (want, why) = self.demand(s);

        if let Override::RunNow { until: Some(t) } = self.owner {
            if now >= t {
                self.owner = Override::None;
                self.immediate = true;
            }
        }
        match self.owner {
            Override::PauseNow => self.enter(State::Pause, Reason::OwnerPaused, now),
            Override::RunNow { .. } => self.enter(State::Run, Reason::OwnerRunNow, now),
            Override::None => self.follow(want, why, now),
        }
        self.boosted = want == State::Run && self.boost_wanted(s);
        self.status()
    }

    /// Idle and plugged in, with the policy otherwise running freely. Taken
    /// from the current state, not delayed: it ends at the first sample that
    /// shows the owner back, battery power or any restriction (even one
    /// still waiting out its dwell: `update` also requires that the signals
    /// ask for the run state right now). Idle must be
    /// known (an unknown idle never boosts). Entering needs the owner away
    /// (`away_if_idle_above_secs`); staying only needs them not active again
    /// (`active_if_idle_below_secs`), so a brief hovering does not flap.
    fn boost_wanted(&self, s: &Sample) -> bool {
        let c = &self.cfg;
        let free = self.state == State::Run && self.reason == Reason::None && self.owner == Override::None;
        let idle = s.user_idle.map(|d| d.as_secs());
        let away = match idle {
            Some(d) if self.boosted => d >= c.active_if_idle_below_secs,
            Some(d) => d >= c.away_if_idle_above_secs,
            None => false,
        };
        c.boost_when_idle_on_ac && free && s.power == Power::Ac && away
    }

    fn enter(&mut self, state: State, reason: Reason, now: Duration) {
        if state != self.state {
            self.since = now;
        }
        self.state = state;
        self.reason = reason;
        self.pending = None;
        self.immediate = false;
    }

    fn follow(&mut self, want: State, why: Reason, now: Duration) {
        if self.immediate {
            self.enter(want, why, now);
            return;
        }
        if want == self.state {
            self.pending = None;
            self.reason = why;
            return;
        }
        let started = match self.pending {
            Some((w, at)) if w == want => at,
            _ => {
                self.pending = Some((want, now));
                now
            }
        };
        let delay = Duration::from_secs(if want > self.state {
            self.cfg.escalate_after_secs
        } else {
            self.cfg.relax_after_secs
        });
        if now.saturating_sub(started) >= delay {
            self.enter(want, why, now);
        }
    }

    /// The state the signals ask for right now, and the first reason for it.
    /// Latches are updated on every call, whatever the override.
    fn demand(&mut self, s: &Sample) -> (State, Reason) {
        let c = &self.cfg;
        let l = &mut self.latches;

        let on_battery = matches!(s.power, Power::Battery { .. });
        let percent = match s.power {
            Power::Battery { percent: Some(p) } => Some(f32::from(p)),
            _ => None,
        };
        let low_t = c.pause_below_battery_percent.map(|p| Threshold { enter: f32::from(p), exit: f32::from(p) + 5.0 });
        let battery_low = match low_t {
            Some(t) => below(&mut l.battery_low, percent, t),
            None => {
                l.battery_low = false;
                false
            }
        };
        let idle = s.user_idle.map(|d| d.as_secs_f32());
        let active_t = Threshold { enter: c.active_if_idle_below_secs as f32, exit: c.away_if_idle_above_secs as f32 };
        let user_active = match idle {
            // Active while idle is below `enter`; away only once it passes `exit`.
            Some(v) => {
                l.user_active = if l.user_active { v < active_t.exit } else { v < active_t.enter };
                l.user_active
            }
            None => {
                l.user_active = c.unknown_idle_is_active;
                l.user_active
            }
        } && c.slow_when_user_active;

        let pause_cpu = above(&mut l.pause_cpu, s.cpu_busy_other, c.pause_cpu);
        let slow_cpu = above(&mut l.slow_cpu, s.cpu_busy_other, c.slow_cpu);
        let pause_press = above(&mut l.pause_pressure, s.memory_pressure, c.pause_memory_pressure);
        let slow_press = above(&mut l.slow_pressure, s.memory_pressure, c.slow_memory_pressure);
        let pause_avail = below(&mut l.pause_avail, s.memory_available, c.pause_memory_available);
        let slow_avail = below(&mut l.slow_avail, s.memory_available, c.slow_memory_available);
        let thermal = if c.respect_thermal { s.thermal } else { None };

        let pauses = [
            (c.pause_on_battery_saver && s.battery_saver == Some(true), Reason::BatterySaver),
            (on_battery && battery_low, Reason::BatteryLow),
            (thermal == Some(Thermal::Critical), Reason::Thermal),
            (pause_press, Reason::MemoryPressure),
            (pause_avail, Reason::LowMemory),
            (pause_cpu, Reason::CpuBusy),
        ];
        if let Some((_, r)) = pauses.iter().find(|(on, _)| *on) {
            return (State::Pause, *r);
        }
        let slows = [
            (c.slow_on_battery && on_battery, Reason::OnBattery),
            (user_active, Reason::UserActive),
            (thermal == Some(Thermal::Elevated), Reason::Thermal),
            (slow_press, Reason::MemoryPressure),
            (slow_avail, Reason::LowMemory),
            (slow_cpu, Reason::CpuBusy),
        ];
        if let Some((_, r)) = slows.iter().find(|(on, _)| *on) {
            return (State::Slow, *r);
        }
        (State::Run, Reason::None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    /// A policy with no dwell, for testing the demand rules alone.
    fn instant() -> Policy {
        Policy::new(PolicySettings { escalate_after_secs: 0, relax_after_secs: 0, ..PolicySettings::default() })
    }

    fn at(p: &mut Policy, t: u64, s: &Sample) -> Status {
        p.update(secs(t), s)
    }

    fn idle_ac() -> Sample {
        Sample { power: Power::Ac, user_idle: Some(secs(600)), ..Sample::calm() }
    }

    #[test]
    fn idle_and_plugged_in_boosts() {
        let mut p = instant();
        let st = at(&mut p, 0, &idle_ac());
        assert_eq!((st.state, st.boosted), (State::Run, true));
    }

    #[test]
    fn idle_on_battery_does_not_boost() {
        let mut p = instant();
        // Battery slows, and even with slow_on_battery off the boost needs mains.
        let batt = Sample { power: Power::Battery { percent: Some(90) }, ..idle_ac() };
        assert!(!at(&mut p, 0, &batt).boosted);
        let mut p = Policy::new(PolicySettings { slow_on_battery: false, ..PolicySettings::default() });
        assert_eq!(at(&mut p, 0, &batt).state, State::Run);
        assert!(!at(&mut p, 1, &batt).boosted);
        let unknown = Sample { power: Power::Unknown, ..idle_ac() };
        assert!(!at(&mut p, 2, &unknown).boosted);
    }

    #[test]
    fn active_user_on_ac_does_not_boost() {
        let mut p = instant();
        let active = Sample { user_idle: Some(secs(5)), ..idle_ac() };
        assert!(!at(&mut p, 0, &active).boosted);
        // Idle but not yet away for long enough to enter.
        let brief = Sample { user_idle: Some(secs(90)), ..idle_ac() };
        assert!(!at(&mut p, 1, &brief).boosted);
        // Unknown idle never boosts (the Linux desktop case).
        let unknown = Sample { user_idle: None, ..idle_ac() };
        assert!(!at(&mut p, 2, &unknown).boosted);
    }

    #[test]
    fn boost_follows_the_owner_and_the_power_cable_immediately() {
        // Default dwell times: the state itself would take seconds to change.
        let mut p = Policy::new(PolicySettings::default());
        assert!(at(&mut p, 0, &idle_ac()).boosted);
        // Owner returns: boost is gone at once, while the state is still Run.
        let back = Sample { user_idle: Some(secs(1)), ..idle_ac() };
        let st = at(&mut p, 1, &back);
        assert_eq!((st.state, st.boosted), (State::Run, false));
        // Away again: needs the full away time to re-enter.
        assert!(!at(&mut p, 2, &Sample { user_idle: Some(secs(100)), ..idle_ac() }).boosted);
        assert!(at(&mut p, 3, &idle_ac()).boosted);
        // Unplugged.
        let batt = Sample { power: Power::Battery { percent: Some(80) }, ..idle_ac() };
        let st = at(&mut p, 4, &batt);
        assert_eq!((st.state, st.boosted), (State::Run, false));
        assert!(at(&mut p, 5, &idle_ac()).boosted);
        // Another program takes the CPU: not boosted even before the slow dwell ends.
        let busy = Sample { cpu_busy_other: Some(0.7), ..idle_ac() };
        let st = at(&mut p, 6, &busy);
        assert_eq!((st.state, st.boosted), (State::Run, false));
    }

    #[test]
    fn staying_boosted_needs_only_that_the_owner_has_not_returned() {
        let mut p = instant();
        assert!(at(&mut p, 0, &idle_ac()).boosted);
        // Between the active and away thresholds the boost holds (hysteresis).
        assert!(at(&mut p, 1, &Sample { user_idle: Some(secs(90)), ..idle_ac() }).boosted);
        assert!(!at(&mut p, 2, &Sample { user_idle: Some(secs(30)), ..idle_ac() }).boosted);
    }

    #[test]
    fn boost_is_off_while_slowed_paused_or_overridden_and_can_be_disabled() {
        let mut p = instant();
        p.update(secs(0), &idle_ac());
        p.set_override(Override::RunNow { until: None });
        assert!(!at(&mut p, 1, &idle_ac()).boosted);
        p.set_override(Override::PauseNow);
        assert!(!at(&mut p, 2, &idle_ac()).boosted);
        p.set_override(Override::None);
        assert!(at(&mut p, 3, &idle_ac()).boosted);
        let saver = Sample { battery_saver: Some(true), ..idle_ac() };
        let st = at(&mut p, 4, &saver);
        assert_eq!((st.state, st.boosted), (State::Pause, false));
        let mut off = Policy::new(PolicySettings { boost_when_idle_on_ac: false, ..PolicySettings::default() });
        assert!(!at(&mut off, 0, &idle_ac()).boosted);
    }

    #[test]
    fn calm_machine_runs() {
        let mut p = instant();
        let st = at(&mut p, 0, &Sample::calm());
        assert_eq!((st.state, st.reason), (State::Run, Reason::None));
        assert_eq!(st.text(), "running");
    }

    #[test]
    fn unknown_everything_runs() {
        let mut p = instant();
        assert_eq!(at(&mut p, 0, &Sample::unknown()).state, State::Run);
    }

    #[test]
    fn battery_saver_pauses_and_battery_slows() {
        let mut p = instant();
        let mut s = Sample::calm();
        s.power = Power::Battery { percent: Some(80) };
        let st = at(&mut p, 0, &s);
        assert_eq!((st.state, st.reason), (State::Slow, Reason::OnBattery));
        s.battery_saver = Some(true);
        let st = at(&mut p, 1, &s);
        assert_eq!((st.state, st.reason), (State::Pause, Reason::BatterySaver));
        assert_eq!(st.text(), "paused: battery saver is on");
        s.battery_saver = Some(false);
        assert_eq!(at(&mut p, 2, &s).state, State::Slow);
        s.power = Power::Ac;
        assert_eq!(at(&mut p, 3, &s).state, State::Run);
    }

    #[test]
    fn on_battery_text_matches_the_api_example() {
        let mut p = instant();
        let mut s = Sample::calm();
        s.power = Power::Battery { percent: Some(80) };
        p.set_settings(PolicySettings {
            escalate_after_secs: 0,
            relax_after_secs: 0,
            slow_on_battery: false,
            ..PolicySettings::default()
        });
        s.power = Power::Battery { percent: Some(10) };
        assert_eq!(at(&mut p, 0, &s).text(), "paused: battery is low");
    }

    #[test]
    fn low_battery_has_hysteresis() {
        let mut p = instant();
        let mut s = Sample::calm();
        s.power = Power::Battery { percent: Some(21) };
        assert_eq!(at(&mut p, 0, &s).reason, Reason::OnBattery);
        s.power = Power::Battery { percent: Some(20) };
        assert_eq!(at(&mut p, 1, &s).reason, Reason::BatteryLow);
        s.power = Power::Battery { percent: Some(24) };
        assert_eq!(at(&mut p, 2, &s).reason, Reason::BatteryLow);
        s.power = Power::Battery { percent: Some(25) };
        assert_eq!(at(&mut p, 3, &s).reason, Reason::OnBattery);
    }

    #[test]
    fn low_battery_on_mains_is_ignored() {
        let mut p = instant();
        let mut s = Sample::calm();
        s.power = Power::Ac;
        assert_eq!(at(&mut p, 0, &s).state, State::Run);
    }

    #[test]
    fn user_activity_slows_with_hysteresis() {
        let mut p = instant();
        let mut s = Sample::calm();
        s.user_idle = Some(secs(10));
        let st = at(&mut p, 0, &s);
        assert_eq!((st.state, st.reason), (State::Slow, Reason::UserActive));
        // Idle for 90 s is above the 60 s entry but below the 120 s exit: still active.
        s.user_idle = Some(secs(90));
        assert_eq!(at(&mut p, 1, &s).state, State::Slow);
        s.user_idle = Some(secs(120));
        assert_eq!(at(&mut p, 2, &s).state, State::Run);
        // And once away, 90 s of idle time does not make the user active again.
        s.user_idle = Some(secs(90));
        assert_eq!(at(&mut p, 3, &s).state, State::Run);
        s.user_idle = Some(secs(59));
        assert_eq!(at(&mut p, 4, &s).state, State::Slow);
    }

    #[test]
    fn unknown_idle_follows_the_setting() {
        let mut s = Sample::calm();
        s.user_idle = None;
        let mut p = instant();
        assert_eq!(at(&mut p, 0, &s).state, State::Run);
        let mut p = Policy::new(PolicySettings {
            unknown_idle_is_active: true,
            escalate_after_secs: 0,
            ..PolicySettings::default()
        });
        assert_eq!(at(&mut p, 0, &s).state, State::Slow);
    }

    #[test]
    fn activity_slowing_can_be_turned_off() {
        let mut p = Policy::new(PolicySettings {
            slow_when_user_active: false,
            escalate_after_secs: 0,
            ..PolicySettings::default()
        });
        let mut s = Sample::calm();
        s.user_idle = Some(secs(1));
        assert_eq!(at(&mut p, 0, &s).state, State::Run);
    }

    #[test]
    fn cpu_load_slows_then_pauses_with_hysteresis() {
        let mut p = instant();
        let mut s = Sample::calm();
        let mut load = |p: &mut Policy, t, v: f32| {
            s.cpu_busy_other = Some(v);
            at(p, t, &s)
        };
        assert_eq!(load(&mut p, 0, 0.59).state, State::Run);
        assert_eq!(load(&mut p, 1, 0.60).state, State::Slow);
        // Between exit (0.45) and enter (0.60): stays slow, not flapping.
        assert_eq!(load(&mut p, 2, 0.50).state, State::Slow);
        assert_eq!(load(&mut p, 3, 0.90).state, State::Pause);
        assert_eq!(load(&mut p, 4, 0.75).state, State::Pause);
        // Below the pause exit (0.70) but still above the slow exit (0.45).
        assert_eq!(load(&mut p, 5, 0.69).state, State::Slow);
        assert_eq!(load(&mut p, 6, 0.45).state, State::Run);
        assert_eq!(load(&mut p, 7, 0.50).state, State::Run);
    }

    #[test]
    fn memory_pressure_and_low_memory() {
        let mut p = instant();
        let mut s = Sample::calm();
        s.memory_pressure = Some(6.0);
        let st = at(&mut p, 0, &s);
        assert_eq!((st.state, st.reason), (State::Slow, Reason::MemoryPressure));
        s.memory_pressure = Some(20.0);
        assert_eq!(at(&mut p, 1, &s).state, State::Pause);
        s.memory_pressure = Some(10.0);
        assert_eq!(at(&mut p, 2, &s).state, State::Pause);
        s.memory_pressure = Some(1.0);
        assert_eq!(at(&mut p, 3, &s).state, State::Run);
        s.memory_available = Some(0.14);
        let st = at(&mut p, 4, &s);
        assert_eq!((st.state, st.reason), (State::Slow, Reason::LowMemory));
        s.memory_available = Some(0.07);
        assert_eq!(at(&mut p, 5, &s).state, State::Pause);
        s.memory_available = Some(0.10);
        assert_eq!(at(&mut p, 6, &s).state, State::Pause);
        s.memory_available = Some(0.13);
        assert_eq!(at(&mut p, 7, &s).state, State::Slow);
        s.memory_available = Some(0.2);
        assert_eq!(at(&mut p, 8, &s).state, State::Run);
    }

    #[test]
    fn thermal_slows_and_pauses_and_can_be_ignored() {
        let mut p = instant();
        let mut s = Sample::calm();
        s.thermal = Some(Thermal::Elevated);
        assert_eq!(at(&mut p, 0, &s).state, State::Slow);
        s.thermal = Some(Thermal::Critical);
        assert_eq!(at(&mut p, 1, &s).state, State::Pause);
        s.thermal = Some(Thermal::Nominal);
        assert_eq!(at(&mut p, 2, &s).state, State::Run);
        let mut p =
            Policy::new(PolicySettings { respect_thermal: false, escalate_after_secs: 0, ..PolicySettings::default() });
        s.thermal = Some(Thermal::Critical);
        assert_eq!(at(&mut p, 0, &s).state, State::Run);
    }

    #[test]
    fn most_restrictive_demand_wins_and_pause_reasons_are_ordered() {
        let mut p = instant();
        let mut s = Sample::calm();
        s.power = Power::Battery { percent: Some(50) };
        s.user_idle = Some(secs(1));
        s.cpu_busy_other = Some(0.9);
        s.memory_pressure = Some(30.0);
        let st = at(&mut p, 0, &s);
        assert_eq!((st.state, st.reason), (State::Pause, Reason::MemoryPressure));
        s.battery_saver = Some(true);
        assert_eq!(at(&mut p, 1, &s).reason, Reason::BatterySaver);
    }

    #[test]
    fn escalation_waits_and_a_blip_does_not_count() {
        let mut p = Policy::new(PolicySettings::default()); // escalate 5 s, relax 30 s
        let mut s = Sample::calm();
        s.power = Power::Battery { percent: Some(80) };
        assert_eq!(at(&mut p, 10, &s).state, State::Run);
        assert_eq!(at(&mut p, 14, &s).state, State::Run);
        // Back to AC before the five seconds are up: the wait is discarded.
        s.power = Power::Ac;
        assert_eq!(at(&mut p, 15, &s).state, State::Run);
        s.power = Power::Battery { percent: Some(80) };
        assert_eq!(at(&mut p, 16, &s).state, State::Run);
        assert_eq!(at(&mut p, 20, &s).state, State::Run);
        let st = at(&mut p, 21, &s);
        assert_eq!((st.state, st.reason, st.since), (State::Slow, Reason::OnBattery, secs(21)));
    }

    #[test]
    fn relaxing_waits_longer_and_restarts_on_a_relapse() {
        let mut p = Policy::new(PolicySettings::default());
        let mut s = Sample::calm();
        s.power = Power::Battery { percent: Some(80) };
        at(&mut p, 0, &s);
        assert_eq!(at(&mut p, 5, &s).state, State::Slow);
        s.power = Power::Ac;
        assert_eq!(at(&mut p, 6, &s).state, State::Slow);
        assert_eq!(at(&mut p, 35, &s).state, State::Slow);
        // A relapse resets the 30 s.
        s.power = Power::Battery { percent: Some(80) };
        assert_eq!(at(&mut p, 36, &s).state, State::Slow);
        s.power = Power::Ac;
        assert_eq!(at(&mut p, 37, &s).state, State::Slow);
        assert_eq!(at(&mut p, 66, &s).state, State::Slow);
        assert_eq!(at(&mut p, 67, &s).state, State::Run);
    }

    #[test]
    fn pause_to_run_goes_through_the_relax_delay_and_can_step_via_slow() {
        let mut p = Policy::new(PolicySettings::default());
        let mut s = Sample::calm();
        s.battery_saver = Some(true);
        at(&mut p, 0, &s);
        assert_eq!(at(&mut p, 5, &s).state, State::Pause);
        s.battery_saver = Some(false);
        s.power = Power::Battery { percent: Some(80) };
        // Wants Slow now; it takes the relax delay.
        assert_eq!(at(&mut p, 6, &s).state, State::Pause);
        assert_eq!(at(&mut p, 36, &s).state, State::Slow);
    }

    #[test]
    fn reason_changes_within_a_state_are_shown_at_once() {
        let mut p = instant();
        let mut s = Sample::calm();
        s.user_idle = Some(secs(1));
        assert_eq!(at(&mut p, 0, &s).reason, Reason::UserActive);
        s.power = Power::Battery { percent: Some(80) };
        let st = at(&mut p, 1, &s);
        assert_eq!((st.state, st.reason, st.since), (State::Slow, Reason::OnBattery, secs(0)));
    }

    #[test]
    fn owner_pause_is_immediate_and_beats_everything() {
        let mut p = Policy::new(PolicySettings::default());
        let s = Sample::calm();
        at(&mut p, 0, &s);
        p.set_override(Override::PauseNow);
        let st = at(&mut p, 1, &s);
        assert_eq!((st.state, st.reason, st.owner_override), (State::Pause, Reason::OwnerPaused, true));
        assert_eq!(st.text(), "paused: by owner");
        // Clearing returns to what the signals say, without a delay.
        p.set_override(Override::None);
        let st = at(&mut p, 2, &s);
        assert_eq!((st.state, st.owner_override), (State::Run, false));
    }

    #[test]
    fn owner_run_now_ignores_signals_and_can_expire() {
        let mut p = Policy::new(PolicySettings::default());
        let mut s = Sample::calm();
        s.battery_saver = Some(true);
        s.power = Power::Battery { percent: Some(5) };
        at(&mut p, 0, &s);
        at(&mut p, 5, &s);
        assert_eq!(p.status().state, State::Pause);
        p.set_override(Override::RunNow { until: Some(secs(100)) });
        let st = at(&mut p, 6, &s);
        assert_eq!((st.state, st.reason), (State::Run, Reason::OwnerRunNow));
        assert_eq!(st.text(), "running: owner override");
        assert_eq!(at(&mut p, 99, &s).state, State::Run);
        // Expiry: back to the signals at once.
        let st = at(&mut p, 100, &s);
        assert_eq!((st.state, st.owner_override), (State::Pause, false));
    }

    #[test]
    fn latches_keep_tracking_during_an_override() {
        let mut p = instant();
        let mut s = Sample::calm();
        p.set_override(Override::RunNow { until: None });
        s.cpu_busy_other = Some(0.9);
        at(&mut p, 0, &s);
        // The load is between pause exit and enter when the override ends:
        // the latch is already on, so it stays paused.
        s.cpu_busy_other = Some(0.75);
        p.set_override(Override::None);
        assert_eq!(at(&mut p, 1, &s).state, State::Pause);
    }

    #[test]
    fn status_serialises_for_the_api() {
        let mut p = instant();
        let mut s = Sample::calm();
        s.battery_saver = Some(true);
        let json = serde_json::to_string(&at(&mut p, 0, &s)).unwrap_or_default();
        assert!(json.contains("\"state\":\"pause\"") && json.contains("\"reason\":\"battery_saver\""), "{json}");
    }
}
