//! Full-jitter exponential back-off: the delay after the n-th consecutive failure is uniform in
//! `[0, min(max, base * 2^(n-1))]`, and never below the server's `Retry-After`.

use std::time::Duration;

/// A source of uniform random numbers in `[0, 1)`, injectable so tests are deterministic.
pub trait Rng: Send + Sync {
    /// The next number.
    fn unit(&self) -> f64;
}

impl<F: Fn() -> f64 + Send + Sync> Rng for F {
    fn unit(&self) -> f64 {
        self()
    }
}

/// The system's randomness (0.5 if it has none).
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemRng;

impl Rng for SystemRng {
    fn unit(&self) -> f64 {
        use ring::rand::SecureRandom;
        let mut bytes = [0u8; 8];
        match ring::rand::SystemRandom::new().fill(&mut bytes) {
            Ok(()) => (u64::from_le_bytes(bytes) >> 11) as f64 / (1u64 << 53) as f64,
            Err(_) => 0.5,
        }
    }
}

/// Back-off parameters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Backoff {
    /// The ceiling after the first failure.
    pub base: Duration,
    /// The ceiling never grows past this.
    pub max: Duration,
}

impl Backoff {
    /// The upper bound of the jitter range after `failures` consecutive failures (>= 1).
    pub fn ceiling(&self, failures: u32) -> Duration {
        let shift = failures.saturating_sub(1).min(30);
        self.base.checked_mul(1u32 << shift).unwrap_or(self.max).min(self.max)
    }

    /// The wait after `failures` consecutive failures: full jitter, at least `retry_after`
    /// (itself capped at `max(self.max, 1 h)` so a hostile header cannot park the sync).
    pub fn delay(&self, failures: u32, retry_after: Option<Duration>, rng: &dyn Rng) -> Duration {
        let jitter = self.ceiling(failures).mul_f64(rng.unit().clamp(0.0, 1.0));
        let floor = retry_after.map_or(Duration::ZERO, |r| r.min(self.max.max(Duration::from_secs(3600))));
        jitter.max(floor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const B: Backoff = Backoff { base: Duration::from_secs(30), max: Duration::from_secs(3600) };

    #[test]
    fn ceiling_doubles_and_caps() {
        assert_eq!(B.ceiling(1), Duration::from_secs(30));
        assert_eq!(B.ceiling(2), Duration::from_secs(60));
        assert_eq!(B.ceiling(3), Duration::from_secs(120));
        assert_eq!(B.ceiling(8), Duration::from_secs(3600));
        assert_eq!(B.ceiling(1000), Duration::from_secs(3600));
        assert_eq!(B.ceiling(0), Duration::from_secs(30));
    }

    #[test]
    fn jitter_is_bounded_by_the_ceiling() {
        for unit in [0.0, 0.25, 0.999, 1.5, -1.0] {
            let d = B.delay(3, None, &move || unit);
            assert!(d <= B.ceiling(3), "{d:?}");
        }
        assert_eq!(B.delay(3, None, &|| 0.0), Duration::ZERO);
        assert_eq!(B.delay(3, None, &|| 0.5), Duration::from_secs(60));
    }

    #[test]
    fn retry_after_is_a_floor() {
        let d = B.delay(1, Some(Duration::from_secs(120)), &|| 0.0);
        assert_eq!(d, Duration::from_secs(120));
        let d = B.delay(1, Some(Duration::from_secs(1)), &|| 0.5);
        assert_eq!(d, Duration::from_secs(15));
        let d = B.delay(1, Some(Duration::from_secs(10_000_000)), &|| 0.0);
        assert_eq!(d, Duration::from_secs(3600));
    }

    #[test]
    fn system_rng_is_in_range() {
        for _ in 0..50 {
            let u = SystemRng.unit();
            assert!((0.0..1.0).contains(&u));
        }
    }
}
