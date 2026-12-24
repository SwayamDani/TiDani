// Windows signals. COMPILED ONLY (cross-checked with `cargo check --target
// x86_64-pc-windows-gnu`): never run, because the author only had Linux.
//
//   power, saver  GetSystemPowerStatus (ACLineStatus, BatteryLifePercent, SystemStatusFlag =
//                 Battery Saver on)
//   user idle     GetLastInputInfo against GetTickCount. Input is per session: a process in
//                 session 0 (a Windows service) sees no input at all, and the node agent must
//                 run in the user's session for this to mean anything.
//   cpu           GetSystemTimes deltas minus GetProcessTimes deltas for this process
//   memory        GlobalMemoryStatusEx available/total physical (no pressure measure)
//   thermal       not available without WMI; always unknown

#![allow(unsafe_code)]

use windows::Win32::Foundation::FILETIME;
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::System::SystemInformation::{GetTickCount, GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes, GetSystemTimes};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};

use super::{cpu_share_other, Power, Sample};

pub struct Platform {
    prev: Option<Times>,
}

#[derive(Clone, Copy)]
struct Times {
    total: u64,
    busy: u64,
    own: u64,
}

fn ticks(t: FILETIME) -> u64 {
    (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime)
}

impl Platform {
    pub fn new() -> Platform {
        Platform { prev: None }
    }

    fn times() -> Option<Times> {
        let (mut idle, mut kernel, mut user) = (FILETIME::default(), FILETIME::default(), FILETIME::default());
        let (mut created, mut exited, mut own_kernel, mut own_user) =
            (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
        // SAFETY: all out pointers are valid for the duration of the calls.
        unsafe {
            GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)).ok()?;
            GetProcessTimes(GetCurrentProcess(), &mut created, &mut exited, &mut own_kernel, &mut own_user).ok()?;
        }
        // Kernel time includes idle time.
        let total = ticks(kernel) + ticks(user);
        Some(Times { total, busy: total.saturating_sub(ticks(idle)), own: ticks(own_kernel) + ticks(own_user) })
    }

    pub fn sample(&mut self) -> Sample {
        let now = Self::times();
        let cpu_busy_other = match (self.prev, now) {
            (Some(p), Some(n)) => cpu_share_other(
                n.total.saturating_sub(p.total),
                n.busy.saturating_sub(p.busy),
                n.own.saturating_sub(p.own),
            ),
            _ => None,
        };
        self.prev = now;

        let mut power = Power::Unknown;
        let mut battery_saver = None;
        let mut status = SYSTEM_POWER_STATUS::default();
        // SAFETY: `status` is a valid out struct.
        if unsafe { GetSystemPowerStatus(&mut status) }.is_ok() {
            power = match status.ACLineStatus {
                1 => Power::Ac,
                0 => {
                    Power::Battery { percent: (status.BatteryLifePercent <= 100).then_some(status.BatteryLifePercent) }
                }
                _ => Power::Unknown,
            };
            battery_saver = Some(status.SystemStatusFlag == 1);
        }

        let mut mem = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
        // SAFETY: `mem` is a valid out struct with dwLength set.
        let memory_available = unsafe { GlobalMemoryStatusEx(&mut mem) }
            .is_ok()
            .then(|| (mem.ullAvailPhys as f64 / mem.ullTotalPhys.max(1) as f64) as f32);

        let mut last = LASTINPUTINFO { cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
        // SAFETY: `last` is a valid out struct with cbSize set.
        let user_idle = unsafe { GetLastInputInfo(&mut last) }
            .as_bool()
            // GetTickCount wraps after 49 days; wrapping subtraction is right for the difference.
            .then(|| std::time::Duration::from_millis(u64::from(unsafe { GetTickCount() }.wrapping_sub(last.dwTime))));

        Sample {
            power,
            battery_saver,
            cpu_busy_other,
            memory_pressure: None,
            memory_available,
            thermal: None,
            user_idle,
        }
    }
}
