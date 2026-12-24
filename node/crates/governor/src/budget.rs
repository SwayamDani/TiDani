//! Thread budgets, derived from the physical core count with a low ceiling.
//!
//! Nothing in the node sizes a pool from the core count except this module.
//! The `embed` crate takes exactly the threads it is given and never uses
//! ONNX Runtime's global pool, so the whole thread footprint of background
//! work is `workers + embed_threads`, both visible here.

use crate::settings::BudgetSettings;

/// Thread counts for background work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Budget {
    /// Physical cores the budget was derived from.
    pub physical_cores: usize,
    /// Worker threads of the queue (each runs one job at a time).
    pub workers: usize,
    /// ONNX Runtime intra-op threads for the ingest embedder:
    /// `embed::Options::new(budget.embed_threads)`.
    pub embed_threads: usize,
    /// Workers allowed while the machine is idle and on mains power
    /// (`Governor::boosted`). At least `workers`; equal to it when the
    /// owner set `workers` explicitly or the machine is too small to gain.
    pub boost_workers: usize,
    /// Embedder threads in the same boosted situation, at least `embed_threads`.
    pub boost_embed_threads: usize,
    /// ONNX Runtime inter-op threads: always 1 (sequential graph), which is
    /// `embed::Options::new`'s default, so there is nothing to set.
    pub inter_threads: usize,
    /// Intra-op threads for the query embedder. Queries are short and
    /// latency-sensitive, so they get a small pool of their own on threads
    /// that are never lowered in priority (see the README, "Two embedders").
    pub query_threads: usize,
}

/// Intra-op threads for the query embedder, on every machine. It used to be 1
/// on machines with 4 or fewer physical cores; two keep a warm query's embed
/// step short there too. This cannot starve indexing: background work is
/// `workers + embed_threads` (1 + 1 up to 7 cores) on threads lowered in
/// priority, while query threads stay at normal priority and are mostly idle
/// between queries, so a query simply wins the cores it needs while it runs.
pub const QUERY_THREADS: usize = 2;

impl Budget {
    /// Derive the budget from `physical_cores`: a quarter of them for workers
    /// and for embedding, at least 1 and at most `settings.ceiling`. Explicit
    /// overrides win but are kept to at least 1 and at most `logical_cpus`.
    /// The boosted counts (idle and plugged in) are half the physical cores,
    /// at most `settings.boost_ceiling`.
    pub fn from_cores(settings: &BudgetSettings, physical_cores: usize, logical_cpus: usize) -> Budget {
        let physical = physical_cores.max(1);
        let ceiling = settings.ceiling.max(1);
        let derived = (physical / 4).clamp(1, ceiling);
        let cap = logical_cpus.max(1);
        let pick = |over: Option<usize>| over.map_or(derived, |n| n.clamp(1, cap));
        // Idle and plugged in: half the physical cores, within the boost ceiling
        // and the logical CPUs. Never below the normal count; an explicit
        // override is exact, so it is not boosted.
        let boosted = (physical / 2).clamp(1, settings.boost_ceiling.max(1)).min(cap);
        let boost = |over: Option<usize>, normal: usize| if over.is_some() { normal } else { normal.max(boosted) };
        let (workers, embed_threads) = (pick(settings.workers), pick(settings.embed_threads));
        Budget {
            physical_cores: physical,
            workers,
            embed_threads,
            boost_workers: boost(settings.workers, workers),
            boost_embed_threads: boost(settings.embed_threads, embed_threads),
            inter_threads: 1,
            query_threads: QUERY_THREADS,
        }
    }

    /// Detect this machine's cores and derive the budget.
    pub fn detect(settings: &BudgetSettings) -> Budget {
        let logical = std::thread::available_parallelism().map_or(1, usize::from);
        Budget::from_cores(settings, physical_cores(), logical)
    }
}

/// Physical (not hyper-threaded) cores this process may use. When the
/// platform cannot say, the logical CPU count, which errs towards a larger
/// budget but is still bounded by the ceiling.
pub fn physical_cores() -> usize {
    let usable = std::thread::available_parallelism().map_or(1, usize::from);
    match detect_physical() {
        Some(n) if n >= 1 => n.min(usable),
        _ => usable,
    }
}

#[cfg(target_os = "linux")]
fn detect_physical() -> Option<usize> {
    let mut cores = std::collections::HashSet::new();
    for entry in std::fs::read_dir("/sys/devices/system/cpu").ok()?.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !name.strip_prefix("cpu").is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())) {
            continue;
        }
        let topo = entry.path().join("topology");
        let read = |f: &str| std::fs::read_to_string(topo.join(f)).ok().map(|s| s.trim().to_string());
        if let (Some(pkg), Some(core)) = (read("physical_package_id"), read("core_id")) {
            cores.insert((pkg, core));
        }
    }
    (!cores.is_empty()).then_some(cores.len())
}

#[cfg(target_os = "macos")]
fn detect_physical() -> Option<usize> {
    let out = std::process::Command::new("sysctl").args(["-n", "hw.physicalcpu"]).output().ok()?;
    String::from_utf8_lossy(&out.stdout).trim().parse().ok()
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn detect_physical() -> Option<usize> {
    use windows::Win32::System::SystemInformation::{
        GetLogicalProcessorInformation, RelationProcessorCore, SYSTEM_LOGICAL_PROCESSOR_INFORMATION,
    };
    let mut len = 0u32;
    // SAFETY: the first call only reports the needed size (it fails with
    // ERROR_INSUFFICIENT_BUFFER); the second writes at most `len` bytes into a
    // buffer of exactly that many bytes.
    unsafe {
        let _ = GetLogicalProcessorInformation(None, &mut len);
        let n = len as usize / std::mem::size_of::<SYSTEM_LOGICAL_PROCESSOR_INFORMATION>();
        if n == 0 {
            return None;
        }
        let mut buf = vec![SYSTEM_LOGICAL_PROCESSOR_INFORMATION::default(); n];
        GetLogicalProcessorInformation(Some(buf.as_mut_ptr()), &mut len).ok()?;
        let count = buf.iter().filter(|i| i.Relationship == RelationProcessorCore).count();
        Some(count)
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn detect_physical() -> Option<usize> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s() -> BudgetSettings {
        BudgetSettings::default()
    }

    #[test]
    fn derived_counts_scale_slowly_and_stop_at_the_ceiling() {
        let b = |p| Budget::from_cores(&s(), p, p * 2);
        assert_eq!((b(1).workers, b(1).embed_threads), (1, 1));
        assert_eq!((b(4).workers, b(4).embed_threads), (1, 1));
        assert_eq!((b(8).workers, b(8).embed_threads), (2, 2));
        assert_eq!((b(64).workers, b(64).embed_threads), (2, 2));
        for p in [1, 2, 4, 5, 8, 64] {
            assert_eq!(b(p).query_threads, 2, "{p} cores");
        }
        assert_eq!(b(8).inter_threads, 1);
    }

    #[test]
    fn boosted_counts_are_half_the_cores_within_the_boost_ceiling() {
        let b = |p| Budget::from_cores(&s(), p, p * 2);
        let pairs = |b: Budget| (b.workers, b.embed_threads, b.boost_workers, b.boost_embed_threads);
        assert_eq!(pairs(b(1)), (1, 1, 1, 1));
        assert_eq!(pairs(b(2)), (1, 1, 1, 1));
        assert_eq!(pairs(b(4)), (1, 1, 2, 2));
        assert_eq!(pairs(b(8)), (2, 2, 4, 4));
        assert_eq!(pairs(b(64)), (2, 2, 4, 4));
        // Bounded by the logical CPUs and by a lower boost ceiling.
        assert_eq!(Budget::from_cores(&s(), 8, 3).boost_workers, 3);
        let low = BudgetSettings { boost_ceiling: 1, ..s() };
        assert_eq!(Budget::from_cores(&low, 64, 128).boost_workers, 2);
        let zero = BudgetSettings { boost_ceiling: 0, ..s() };
        assert_eq!(Budget::from_cores(&zero, 64, 128).boost_workers, 2);
    }

    #[test]
    fn explicit_overrides_are_never_boosted() {
        let set = BudgetSettings { workers: Some(1), ..s() };
        let b = Budget::from_cores(&set, 16, 32);
        assert_eq!((b.workers, b.boost_workers), (1, 1));
        assert_eq!((b.embed_threads, b.boost_embed_threads), (2, 4));
        let set = BudgetSettings { embed_threads: Some(3), ..s() };
        let b = Budget::from_cores(&set, 16, 32);
        assert_eq!((b.embed_threads, b.boost_embed_threads), (3, 3));
    }

    #[test]
    fn ceiling_is_a_setting() {
        let set = BudgetSettings { ceiling: 4, ..s() };
        assert_eq!(Budget::from_cores(&set, 64, 128).workers, 4);
        let zero = BudgetSettings { ceiling: 0, ..s() };
        assert_eq!(Budget::from_cores(&zero, 64, 128).workers, 1);
    }

    #[test]
    fn overrides_win_but_stay_in_range() {
        let set = BudgetSettings { workers: Some(6), embed_threads: Some(0), ..s() };
        let b = Budget::from_cores(&set, 4, 8);
        assert_eq!((b.workers, b.embed_threads), (6, 1));
        let big = BudgetSettings { workers: Some(100), ..s() };
        assert_eq!(Budget::from_cores(&big, 4, 8).workers, 8);
    }

    #[test]
    fn detection_gives_at_least_one_core() {
        let n = physical_cores();
        assert!(n >= 1);
        assert!(n <= std::thread::available_parallelism().map_or(1, usize::from));
    }
}
