// macOS signals. COMPILED ONLY: never run, because the author only had Linux.
//
// Everything except load comes from the system's own command-line tools, parsed by
// `mac_parse` (unit-tested on Linux against hand-written samples, not real output). That
// avoids linking IOKit/CoreGraphics/Foundation and any Objective-C bridge, at the price of
// starting up to five short processes per sample; a sample every few seconds is fine, a
// sample every 100 ms would not be.
//
//   power, charge  pmset -g batt
//   low power mode pmset -g              (lowpowermode)
//   user idle      ioreg -c IOHIDSystem  (HIDIdleTime, nanoseconds)
//   thermal        pmset -g therm        (CPU_Speed_Limit)
//   memory         sysctl -n kern.memorystatus_vm_pressure_level
//   cpu            getloadavg(3) divided by the CPU count. This INCLUDES this process's own
//                  load (there is no cheap per-process split without Mach calls), so on a
//                  small Mac the governor's own work counts towards its own load threshold.

#![allow(unsafe_code)]

use std::process::Command;

use super::mac_parse::{
    parse_hid_idle, parse_low_power_mode, parse_pmset_batt, parse_pmset_therm, parse_vm_pressure_level,
};
use super::Sample;

pub struct Platform {
    cpus: f32,
}

impl Platform {
    pub fn new() -> Platform {
        Platform { cpus: std::thread::available_parallelism().map_or(1, usize::from) as f32 }
    }

    pub fn sample(&mut self) -> Sample {
        let mut load = [0f64; 1];
        // SAFETY: `load` has room for the one sample requested.
        let got = unsafe { libc::getloadavg(load.as_mut_ptr(), 1) };
        Sample {
            power: run("pmset", &["-g", "batt"]).map_or(super::Power::Unknown, |t| parse_pmset_batt(&t)),
            battery_saver: run("pmset", &["-g"]).and_then(|t| parse_low_power_mode(&t)),
            cpu_busy_other: (got == 1).then(|| (load[0] as f32 / self.cpus).clamp(0.0, 1.0)),
            memory_pressure: run("sysctl", &["-n", "kern.memorystatus_vm_pressure_level"])
                .and_then(|t| parse_vm_pressure_level(&t)),
            memory_available: None,
            thermal: run("pmset", &["-g", "therm"]).map(|t| parse_pmset_therm(&t)),
            user_idle: run("ioreg", &["-c", "IOHIDSystem"]).and_then(|t| parse_hid_idle(&t)),
        }
    }
}

fn run(cmd: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(cmd).args(args).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}
