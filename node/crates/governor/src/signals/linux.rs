// Linux signals from /sys and /proc. Nothing here needs a display server, D-Bus or a
// helper process.
//
//   power          /sys/class/power_supply/*  (type, online, status, capacity)
//   battery saver  /sys/firmware/acpi/platform_profile == "low-power" (kernel 5.12+, only on
//                  machines whose firmware exposes it; there is no kernel "battery saver")
//   cpu            /proc/stat minus this process's /proc/self/stat
//   memory         PSI /proc/pressure/memory ("some avg10") and /proc/meminfo MemAvailable
//   thermal        /sys/class/thermal/thermal_zone*: temperature against the zone's own trips
//   user idle      /proc/interrupts: input-device interrupt counts (see `InputWatch`); with no
//                  such counts, /run/systemd/sessions: no local user session means nobody is at
//                  the computer (a server or VM), so it has been idle all along

use std::time::{Duration, Instant};

use super::{cpu_share_other, Power, Sample, Thermal};

pub struct Platform {
    prev_cpu: Option<CpuTimes>,
    input: InputWatch,
}

impl Platform {
    pub fn new() -> Platform {
        Platform { prev_cpu: None, input: InputWatch::new() }
    }

    pub fn sample(&mut self) -> Sample {
        let cpu = read("/proc/stat").and_then(|s| parse_proc_stat(&s));
        let own = read("/proc/self/stat").and_then(|s| parse_self_stat(&s));
        let now = cpu.zip(own).map(|(c, o)| CpuTimes { total: c.0, idle: c.1, own: o });
        let cpu_busy_other = match (self.prev_cpu, now) {
            (Some(p), Some(n)) => {
                let total = n.total.saturating_sub(p.total);
                let busy = total.saturating_sub(n.idle.saturating_sub(p.idle));
                cpu_share_other(total, busy, n.own.saturating_sub(p.own))
            }
            _ => None,
        };
        self.prev_cpu = now;

        let available = read("/proc/meminfo").and_then(|s| parse_meminfo_available(&s));
        let pressure = read("/proc/pressure/memory").and_then(|s| parse_psi_some_avg10(&s));
        let idle = read("/proc/interrupts")
            .and_then(|s| parse_input_interrupts(&s))
            // No input device to count: a computer nobody sits at reads as untouched since we
            // started watching. One with a local session stays unknown (USB input is not counted).
            .or_else(|| (local_sessions() == Some(0)).then_some(0));

        Sample {
            power: read_power(),
            battery_saver: read("/sys/firmware/acpi/platform_profile").map(|s| s.trim() == "low-power"),
            cpu_busy_other,
            memory_pressure: pressure,
            memory_available: available,
            thermal: read_thermal(),
            user_idle: self.input.observe(idle, Instant::now()),
        }
    }
}

fn read(path: &str) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

#[derive(Debug, Clone, Copy)]
struct CpuTimes {
    total: u64,
    idle: u64,
    own: u64,
}

/// `(total, idle)` ticks of the aggregate "cpu" line. Idle includes iowait.
fn parse_proc_stat(text: &str) -> Option<(u64, u64)> {
    let line = text.lines().find(|l| l.starts_with("cpu "))?;
    let f: Vec<u64> = line.split_whitespace().skip(1).take(8).filter_map(|v| v.parse().ok()).collect();
    if f.len() < 5 {
        return None;
    }
    // user nice system idle iowait irq softirq steal (guest time is already in user).
    Some((f.iter().sum(), f[3] + f[4]))
}

/// utime + stime of the whole process, in ticks.
fn parse_self_stat(text: &str) -> Option<u64> {
    // The command name may contain spaces and parentheses; the fields after
    // the last ')' start with the state (field 3).
    let rest = &text[text.rfind(')')? + 1..];
    let f: Vec<&str> = rest.split_whitespace().collect();
    let utime: u64 = f.get(11)?.parse().ok()?;
    let stime: u64 = f.get(12)?.parse().ok()?;
    Some(utime + stime)
}

/// "some avg10" of a PSI file, percent.
fn parse_psi_some_avg10(text: &str) -> Option<f32> {
    let line = text.lines().find(|l| l.starts_with("some "))?;
    let v = line.split_whitespace().find_map(|t| t.strip_prefix("avg10="))?;
    v.parse().ok()
}

fn parse_meminfo_available(text: &str) -> Option<f32> {
    let kb = |key: &str| -> Option<f64> {
        text.lines().find_map(|l| l.strip_prefix(key)?.trim().trim_end_matches("kB").trim().parse().ok())
    };
    let total = kb("MemTotal:")?;
    let avail = kb("MemAvailable:")?;
    (total > 0.0).then(|| (avail / total).clamp(0.0, 1.0) as f32)
}

/// One power supply as /sys describes it.
#[derive(Debug, Clone, Default)]
struct Supply {
    kind: String,
    online: Option<bool>,
    status: String,
    capacity: Option<u8>,
}

fn read_power() -> Power {
    let Ok(dir) = std::fs::read_dir("/sys/class/power_supply") else { return Power::Unknown };
    let supplies: Vec<Supply> = dir
        .flatten()
        .map(|e| {
            let p = e.path();
            let f = |n: &str| std::fs::read_to_string(p.join(n)).ok().map(|s| s.trim().to_string());
            Supply {
                kind: f("type").unwrap_or_default(),
                online: f("online").map(|v| v == "1"),
                status: f("status").unwrap_or_default(),
                capacity: f("capacity").and_then(|v| v.parse().ok()),
            }
        })
        .collect();
    classify_power(&supplies)
}

/// Mains wins over everything (a full battery that reports "Not charging" on
/// AC is on AC). With no mains source online, a battery means battery power;
/// no battery at all means a desktop, which is on mains.
fn classify_power(supplies: &[Supply]) -> Power {
    let mains = |s: &Supply| {
        matches!(s.kind.as_str(), "Mains" | "USB_C" | "USB_PD" | "USB_PD_DRP" | "USB_DCP" | "USB_CDP" | "USB_ACA")
            && s.online == Some(true)
    };
    if supplies.iter().any(mains) {
        return Power::Ac;
    }
    match supplies.iter().find(|s| s.kind == "Battery") {
        Some(b) if b.status == "Charging" => Power::Ac,
        Some(b) => Power::Battery { percent: b.capacity },
        None => Power::Ac,
    }
}

#[derive(Debug, Clone, Default)]
struct Zone {
    temp_mc: i64,
    /// (type, temperature in millidegrees) of every enabled trip.
    trips: Vec<(String, i64)>,
}

fn read_thermal() -> Option<Thermal> {
    let dir = std::fs::read_dir("/sys/class/thermal").ok()?;
    let mut zones = Vec::new();
    for e in dir.flatten() {
        if !e.file_name().to_string_lossy().starts_with("thermal_zone") {
            continue;
        }
        let p = e.path();
        let num = |n: &str| std::fs::read_to_string(p.join(n)).ok()?.trim().parse::<i64>().ok();
        let Some(temp_mc) = num("temp") else { continue };
        let mut trips = Vec::new();
        for i in 0..16 {
            let (Some(t), Ok(kind)) =
                (num(&format!("trip_point_{i}_temp")), std::fs::read_to_string(p.join(format!("trip_point_{i}_type"))))
            else {
                break;
            };
            trips.push((kind.trim().to_string(), t));
        }
        zones.push(Zone { temp_mc, trips });
    }
    classify_thermal(&zones)
}

/// Judge each zone against its own trip points: critical once the zone is at
/// its passive trip (the kernel is throttling) or within 5 degrees of a hot or
/// critical trip; elevated within 10 degrees of the passive trip. Trips at or
/// below zero are disabled ones (many zones report -274000). A machine whose
/// zones have no usable trips gives `None` rather than a guess from a bare
/// temperature.
fn classify_thermal(zones: &[Zone]) -> Option<Thermal> {
    let mut worst: Option<Thermal> = None;
    for z in zones {
        let usable: Vec<&(String, i64)> = z.trips.iter().filter(|(_, t)| *t > 0).collect();
        if usable.is_empty() {
            continue;
        }
        let mut state = Thermal::Nominal;
        for (kind, t) in usable {
            match kind.as_str() {
                "passive" if z.temp_mc >= *t => state = state.max(Thermal::Critical),
                "passive" if z.temp_mc >= t - 10_000 => state = state.max(Thermal::Elevated),
                "hot" | "critical" if z.temp_mc >= t - 5_000 => state = state.max(Thermal::Critical),
                _ => {}
            }
        }
        worst = Some(worst.map_or(state, |w| w.max(state)));
    }
    worst
}

/// Sum of the interrupt counts of input devices that /proc/interrupts shows.
/// `None` when no such line exists.
///
/// Honest limits: this sees the laptop's built-in keyboard and PS/2 pointer
/// (i8042) and I2C/HID touchpads that name themselves. USB and Bluetooth
/// keyboards and mice share the USB controller's interrupt with everything
/// else and are invisible, so on a typical desktop this returns `None` and the
/// policy's `unknown_idle_is_active` decides. Reading /dev/input would see
/// everything but needs the `input` group; logind's idle hint is only
/// maintained by some desktop environments and needs D-Bus.
fn parse_input_interrupts(text: &str) -> Option<u64> {
    const NAMES: [&str; 6] = ["i8042", "i2c_hid", "ELAN", "SYNA", "Synaptics", "touchpad"];
    let mut total = None;
    for line in text.lines() {
        let Some((irq, rest)) = line.split_once(':') else { continue };
        if irq.trim().is_empty() || !irq.trim().bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let mut count = 0u64;
        let mut desc = rest.split_whitespace().peekable();
        while let Some(n) = desc.peek().and_then(|t| t.parse::<u64>().ok()) {
            count += n;
            desc.next();
        }
        let desc: Vec<&str> = desc.collect();
        if NAMES.iter().any(|n| desc.iter().any(|d| d.contains(n))) {
            total = Some(total.unwrap_or(0) + count);
        }
    }
    total
}

/// How many user sessions sit at a seat (a local screen and keyboard), from logind's state
/// files. `None` when logind keeps none (not systemd), so absence is never taken as "nobody".
fn local_sessions() -> Option<usize> {
    let dir = std::fs::read_dir("/run/systemd/sessions").ok()?;
    Some(dir.flatten().filter(|e| read(&e.path().to_string_lossy()).is_some_and(|t| is_local_user_session(&t))).count())
}

/// A logind session file for a person at this computer: a user session on a seat.
fn is_local_user_session(text: &str) -> bool {
    let field = |k: &str| text.lines().find_map(|l| l.strip_prefix(k)?.strip_prefix('='));
    field("CLASS") == Some("user") && field("SEAT").is_some_and(|s| !s.is_empty())
}

/// Turns successive interrupt totals into an idle time.
struct InputWatch {
    last_total: Option<u64>,
    last_change: Option<Instant>,
}

impl InputWatch {
    fn new() -> InputWatch {
        InputWatch { last_total: None, last_change: None }
    }

    /// `total` is `None` when the machine shows no input interrupts. The first
    /// observation starts the clock, so before any input is seen the idle time
    /// is "at least as long as we have been watching".
    fn observe(&mut self, total: Option<u64>, now: Instant) -> Option<Duration> {
        let total = total?;
        if self.last_total != Some(total) {
            self.last_total = Some(total);
            self.last_change = Some(now);
        }
        self.last_change.map(|t| now.saturating_duration_since(t))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proc_stat_total_and_idle() {
        let t = "cpu  100 10 50 800 40 5 5 0 0 0\ncpu0 1 1 1 1 1 1 1 0 0 0\n";
        assert_eq!(parse_proc_stat(t), Some((1010, 840)));
        assert_eq!(parse_proc_stat("garbage"), None);
    }

    #[test]
    fn self_stat_survives_awkward_command_names() {
        let t = "123 (we ird) name) S 1 2 3 4 5 6 7 8 9 10 111 222 0 0 20 0 1";
        assert_eq!(parse_self_stat(t), Some(333));
    }

    #[test]
    fn psi_and_meminfo() {
        let psi = "some avg10=1.50 avg60=0.26 avg300=1.41 total=3\nfull avg10=0.00 avg60=0.00 avg300=0.00 total=0\n";
        assert_eq!(parse_psi_some_avg10(psi), Some(1.5));
        assert_eq!(parse_psi_some_avg10(""), None);
        let mi = "MemTotal:       16000000 kB\nMemFree: 1 kB\nMemAvailable:    4000000 kB\n";
        assert_eq!(parse_meminfo_available(mi), Some(0.25));
    }

    fn supply(kind: &str, online: Option<bool>, status: &str, cap: Option<u8>) -> Supply {
        Supply { kind: kind.into(), online, status: status.into(), capacity: cap }
    }

    #[test]
    fn only_a_user_session_on_a_seat_is_someone_at_the_computer() {
        assert!(is_local_user_session("ACTIVE=1\nTYPE=wayland\nCLASS=user\nSEAT=seat0\n"));
        // An ssh login, and the session manager, have no seat.
        assert!(!is_local_user_session("TYPE=tty\nCLASS=user\nREMOTE=1\n"));
        assert!(!is_local_user_session("TYPE=unspecified\nCLASS=manager\n"));
        assert!(!is_local_user_session("CLASS=greeter\nSEAT=seat0\n"));
    }

    #[test]
    fn power_classification() {
        let bat = |s: &str| supply("Battery", None, s, Some(60));
        let ac = |on| supply("Mains", Some(on), "", None);
        // No power supply at all: a desktop, server or VM, on mains.
        assert_eq!(classify_power(&[]), Power::Ac);
        assert_eq!(classify_power(&[ac(true), bat("Not charging")]), Power::Ac);
        assert_eq!(classify_power(&[ac(false), bat("Discharging")]), Power::Battery { percent: Some(60) });
        assert_eq!(classify_power(&[bat("Charging")]), Power::Ac);
        assert_eq!(classify_power(&[ac(true)]), Power::Ac);
        assert_eq!(classify_power(&[supply("USB_PD", Some(true), "", None), bat("Discharging")]), Power::Ac);
        // A plain USB port with something attached is not the charger.
        assert_eq!(
            classify_power(&[supply("USB", Some(true), "", None), bat("Discharging")]),
            Power::Battery { percent: Some(60) }
        );
    }

    #[test]
    fn thermal_classification() {
        let zone = |temp, trips: &[(&str, i64)]| Zone {
            temp_mc: temp,
            trips: trips.iter().map(|(k, t)| (k.to_string(), *t)).collect(),
        };
        assert_eq!(classify_thermal(&[]), None);
        // Disabled trips: no judgement.
        assert_eq!(classify_thermal(&[zone(97_000, &[("passive", -274_000)])]), None);
        assert_eq!(classify_thermal(&[zone(50_000, &[("passive", 90_000)])]), Some(Thermal::Nominal));
        assert_eq!(classify_thermal(&[zone(82_000, &[("passive", 90_000)])]), Some(Thermal::Elevated));
        assert_eq!(classify_thermal(&[zone(90_000, &[("passive", 90_000)])]), Some(Thermal::Critical));
        assert_eq!(classify_thermal(&[zone(96_000, &[("critical", 100_000)])]), Some(Thermal::Critical));
        // The worst zone wins.
        assert_eq!(
            classify_thermal(&[zone(50_000, &[("passive", 90_000)]), zone(95_000, &[("passive", 90_000)])]),
            Some(Thermal::Critical)
        );
    }

    #[test]
    fn input_interrupts_are_summed_for_input_devices_only() {
        let t = "           CPU0       CPU1\n  1:         10          5  IR-IO-APIC    1-edge      i8042\n 12:          0          3  IR-IO-APIC   12-edge      i8042\n 27:       1034          0  IR-IO-APIC  27-fasteoi   idma64.0, i2c_designware.0\n NMI:          0          0  Non-maskable interrupts\n";
        assert_eq!(parse_input_interrupts(t), Some(18));
        assert_eq!(parse_input_interrupts("  9:  1 2 IO-APIC acpi\n"), None);
    }

    #[test]
    fn idle_time_is_measured_from_the_last_change() {
        let t0 = Instant::now();
        let mut w = InputWatch::new();
        assert_eq!(w.observe(None, t0), None);
        assert_eq!(w.observe(Some(5), t0), Some(Duration::ZERO));
        let t1 = t0 + Duration::from_secs(40);
        assert_eq!(w.observe(Some(5), t1), Some(Duration::from_secs(40)));
        assert_eq!(w.observe(Some(9), t1), Some(Duration::ZERO));
    }
}
