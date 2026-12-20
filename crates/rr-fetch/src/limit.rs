//! Shared bandwidth limiter (token bucket).

use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Debug)]
pub struct RateLimiter {
    rate: f64,
    state: Mutex<(Instant, f64)>,
}

impl RateLimiter {
    /// `bytes_per_sec` across all users of this limiter.
    pub fn new(bytes_per_sec: u64) -> Self {
        let rate = bytes_per_sec.max(1) as f64;
        Self { rate, state: Mutex::new((Instant::now(), rate)) }
    }

    /// Waits until `n` bytes may be transferred.
    pub async fn acquire(&self, n: usize) {
        let wait = {
            let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let now = Instant::now();
            let elapsed = now.duration_since(s.0).as_secs_f64();
            // Allow at most one second of burst.
            s.1 = (s.1 + elapsed * self.rate).min(self.rate);
            s.0 = now;
            s.1 -= n as f64;
            if s.1 < 0.0 { Duration::from_secs_f64(-s.1 / self.rate) } else { Duration::ZERO }
        };
        if !wait.is_zero() {
            tokio::time::sleep(wait).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn limits() {
        let l = RateLimiter::new(100_000);
        let t = Instant::now();
        for _ in 0..30 {
            l.acquire(10_000).await; // 300 kB at 100 kB/s, 100 kB burst
        }
        let e = t.elapsed();
        assert!(e >= Duration::from_millis(1800), "{e:?}");
        assert!(e < Duration::from_millis(3500), "{e:?}");
    }
}
