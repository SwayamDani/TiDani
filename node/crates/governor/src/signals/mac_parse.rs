// Parsers for the text macOS's own tools print (pmset, ioreg, sysctl). They are plain
// functions so they compile and are tested on every platform. The test inputs are written
// by hand from the documented formats of these tools, NOT captured from a Mac: if a macOS
// release prints something different, these tests will not notice.

use std::time::Duration;

use super::{Power, Thermal};

/// `pmset -g batt`: "Now drawing from 'AC Power'" or "'Battery Power'", and
/// a line with the charge such as "87%; discharging".
pub(crate) fn parse_pmset_batt(text: &str) -> Power {
    let Some(src) = text.lines().find_map(|l| l.strip_prefix("Now drawing from ")) else { return Power::Unknown };
    if src.contains("AC Power") {
        return Power::Ac;
    }
    if src.contains("Battery Power") || src.contains("UPS Power") {
        let percent = text
            .split_whitespace()
            .find_map(|t| t.strip_suffix("%;").or_else(|| t.strip_suffix('%'))?.parse::<u8>().ok());
        return Power::Battery { percent };
    }
    Power::Unknown
}

/// `pmset -g`: the "lowpowermode" line, 1 when Low Power Mode is on.
pub(crate) fn parse_low_power_mode(text: &str) -> Option<bool> {
    text.lines().find_map(|l| {
        let mut t = l.split_whitespace();
        (t.next()? == "lowpowermode").then(|| t.next().map(|v| v == "1"))?
    })
}

/// `ioreg -c IOHIDSystem`: `"HIDIdleTime" = <nanoseconds>`.
pub(crate) fn parse_hid_idle(text: &str) -> Option<Duration> {
    let line = text.lines().find(|l| l.contains("\"HIDIdleTime\""))?;
    let ns: u64 = line.split('=').nth(1)?.trim().parse().ok()?;
    Some(Duration::from_nanos(ns))
}

/// `pmset -g therm`: `CPU_Speed_Limit = 100` means no throttling; less means
/// the system is limiting the CPU.
pub(crate) fn parse_pmset_therm(text: &str) -> Thermal {
    let limit = text.lines().find_map(|l| {
        let (k, v) = l.split_once('=')?;
        (k.trim() == "CPU_Speed_Limit").then(|| v.trim().parse::<u32>().ok())?
    });
    match limit {
        Some(l) if l <= 50 => Thermal::Critical,
        Some(l) if l < 100 => Thermal::Elevated,
        _ => Thermal::Nominal,
    }
}

/// `sysctl -n kern.memorystatus_vm_pressure_level`: 1 normal, 2 warning,
/// 4 critical. Mapped onto the 0..100 pressure scale the policy uses.
pub(crate) fn parse_vm_pressure_level(text: &str) -> Option<f32> {
    match text.trim().parse::<u32>().ok()? {
        1 => Some(0.0),
        2 => Some(10.0),
        4 => Some(30.0),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batt() {
        let ac =
            "Now drawing from 'AC Power'\n -InternalBattery-0 (id=1)\t100%; charged; 0:00 remaining present: true\n";
        assert_eq!(parse_pmset_batt(ac), Power::Ac);
        let bat = "Now drawing from 'Battery Power'\n -InternalBattery-0 (id=1)\t87%; discharging; 4:33 remaining present: true\n";
        assert_eq!(parse_pmset_batt(bat), Power::Battery { percent: Some(87) });
        assert_eq!(parse_pmset_batt("nonsense"), Power::Unknown);
    }

    #[test]
    fn low_power_mode() {
        assert_eq!(
            parse_low_power_mode("System-wide power settings:\n sleep 1\n lowpowermode         1\n"),
            Some(true)
        );
        assert_eq!(parse_low_power_mode(" lowpowermode 0\n"), Some(false));
        assert_eq!(parse_low_power_mode(" sleep 1\n"), None);
    }

    #[test]
    fn hid_idle() {
        let t = "    | |   \"HIDIdleTime\" = 4583432541\n";
        assert_eq!(parse_hid_idle(t), Some(Duration::from_nanos(4_583_432_541)));
        assert_eq!(parse_hid_idle("nothing"), None);
    }

    #[test]
    fn therm() {
        assert_eq!(parse_pmset_therm("Note: No thermal warning level has been recorded\n"), Thermal::Nominal);
        assert_eq!(parse_pmset_therm("CPU_Speed_Limit \t= 100\n"), Thermal::Nominal);
        assert_eq!(parse_pmset_therm("CPU_Speed_Limit \t= 70\n"), Thermal::Elevated);
        assert_eq!(parse_pmset_therm("CPU_Speed_Limit \t= 30\n"), Thermal::Critical);
    }

    #[test]
    fn pressure() {
        assert_eq!(parse_vm_pressure_level("1\n"), Some(0.0));
        assert_eq!(parse_vm_pressure_level("4"), Some(30.0));
        assert_eq!(parse_vm_pressure_level("x"), None);
    }
}
