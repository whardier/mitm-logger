//! mitm-clock: the clock adapter. It implements the `Clock` Port on the system clock and
//! `tokio::time`, and is the only crate that calls `Instant::now`.
#![forbid(unsafe_code)]

use std::time::{Duration, Instant, SystemTime};

use mitm_ports::Clock;

/// The production clock. `monotonic` counts from the moment of construction.
#[derive(Debug, Clone, Copy)]
pub struct SystemClock {
    origin: Instant,
}

impl SystemClock {
    /// Creates a clock whose monotonic origin is now.
    pub fn new() -> Self {
        SystemClock {
            origin: Instant::now(),
        }
    }
}

impl Default for SystemClock {
    fn default() -> Self {
        Self::new()
    }
}

impl Clock for SystemClock {
    fn now(&self) -> SystemTime {
        SystemTime::now()
    }

    fn monotonic(&self) -> Duration {
        self.origin.elapsed()
    }

    fn sleep(&self, duration: Duration) -> impl std::future::Future<Output = ()> + Send {
        tokio::time::sleep(duration)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn monotonic_never_decreases() {
        let clock = SystemClock::new();
        let first = clock.monotonic();
        let second = clock.monotonic();
        assert!(second >= first);
    }

    #[test]
    fn now_is_after_unix_epoch() {
        let clock = SystemClock::default();
        assert!(clock.now() > SystemTime::UNIX_EPOCH);
    }

    #[tokio::test]
    async fn sleep_advances_monotonic_by_at_least_duration() {
        let clock = SystemClock::new();
        let before = clock.monotonic();
        clock.sleep(Duration::from_millis(20)).await;
        assert!(clock.monotonic() - before >= Duration::from_millis(20));
    }
}
