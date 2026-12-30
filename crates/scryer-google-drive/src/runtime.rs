//! Time and chance, injected so tests neither wait nor depend on luck.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[async_trait::async_trait]
pub(crate) trait Clock: Send + Sync {
    fn now(&self) -> Instant;
    fn unix_seconds(&self) -> u64;
    async fn sleep(&self, duration: Duration);
}

pub(crate) trait Jitter: Send + Sync {
    /// Extra wait added to one backoff step, below one second.
    fn jitter(&self) -> Duration;
}

pub(crate) struct SystemClock;

#[async_trait::async_trait]
impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }

    fn unix_seconds(&self) -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs())
    }

    async fn sleep(&self, duration: Duration) {
        tokio::time::sleep(duration).await;
    }
}

/// Advances retry and pacing time locally without pausing the socket runtime.
#[cfg(feature = "test-endpoints")]
#[derive(Default)]
pub(crate) struct EndpointClock(std::sync::atomic::AtomicU64);

#[cfg(feature = "test-endpoints")]
#[async_trait::async_trait]
impl Clock for EndpointClock {
    fn now(&self) -> Instant {
        Instant::now() + Duration::from_nanos(self.0.load(std::sync::atomic::Ordering::Relaxed))
    }

    fn unix_seconds(&self) -> u64 {
        SystemClock.unix_seconds()
    }

    async fn sleep(&self, duration: Duration) {
        self.0.fetch_add(
            duration.as_nanos() as u64,
            std::sync::atomic::Ordering::Relaxed,
        );
    }
}

pub(crate) struct RandomJitter;

impl Jitter for RandomJitter {
    fn jitter(&self) -> Duration {
        let mut bytes = [0_u8; 2];
        // Without randomness the backoff is still correct, only synchronized.
        if aws_lc_rs::rand::fill(&mut bytes).is_err() {
            return Duration::ZERO;
        }
        Duration::from_millis(u64::from(u16::from_le_bytes(bytes) % 1000))
    }
}
