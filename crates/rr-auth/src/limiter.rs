//! Login rate limiting with exponential lockout.
//!
//! Failures are counted per key (user name and source address are checked
//! separately). After `max_failures` failures a key is locked for 1 s, and
//! every further failure doubles the lockout up to `max_lockout`. A success
//! clears the key. State is in memory: a restart clears it.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Debug)]
pub struct LoginLimiter {
    max_failures: u32,
    max_lockout: Duration,
    state: Mutex<HashMap<String, Entry>>,
}

#[derive(Debug, Clone, Copy)]
struct Entry {
    failures: u32,
    locked_until: Option<Instant>,
    last: Instant,
}

impl LoginLimiter {
    pub fn new(max_failures: u32, max_lockout: Duration) -> Self {
        Self { max_failures: max_failures.max(1), max_lockout, state: Mutex::new(HashMap::new()) }
    }

    /// Takes over the counters of another limiter (configuration reload).
    pub fn adopt(&self, old: &LoginLimiter) {
        let state = old.state.lock().unwrap_or_else(|e| e.into_inner()).clone();
        *self.state.lock().unwrap_or_else(|e| e.into_inner()) = state;
    }

    /// `Err(wait)` if any of `keys` is locked.
    pub fn check(&self, keys: &[&str]) -> Result<(), Duration> {
        let now = Instant::now();
        let state = self.state.lock().unwrap();
        let wait = keys.iter().filter_map(|k| state.get(*k)?.locked_until).filter(|u| *u > now).map(|u| u - now).max();
        match wait {
            Some(w) => Err(w),
            None => Ok(()),
        }
    }

    /// Records a failed login for all `keys`.
    pub fn failed(&self, keys: &[&str]) {
        let now = Instant::now();
        let mut state = self.state.lock().unwrap();
        // Forget keys idle for longer than the longest lockout.
        if state.len() > 10_000 {
            let horizon = self.max_lockout.max(Duration::from_secs(3600));
            state.retain(|_, e| now.duration_since(e.last) < horizon);
        }
        for k in keys {
            let e = state.entry(k.to_string()).or_insert(Entry { failures: 0, locked_until: None, last: now });
            e.failures += 1;
            e.last = now;
            if e.failures >= self.max_failures {
                let exp = (e.failures - self.max_failures).min(20);
                let lock = Duration::from_secs(1u64 << exp).min(self.max_lockout);
                e.locked_until = Some(now + lock);
            }
        }
    }

    /// Clears the failure count of `keys`.
    pub fn succeeded(&self, keys: &[&str]) {
        let mut state = self.state.lock().unwrap();
        for k in keys {
            state.remove(*k);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locks_after_failures_and_backs_off() {
        let l = LoginLimiter::new(3, Duration::from_secs(4));
        let keys = ["user:alice", "ip:10.0.0.1"];
        l.failed(&keys);
        l.failed(&keys);
        assert!(l.check(&keys).is_ok());
        l.failed(&keys);
        let w = l.check(&keys).unwrap_err();
        assert!(w <= Duration::from_secs(1));
        // The address alone is locked as well.
        assert!(l.check(&["ip:10.0.0.1"]).is_err());
        assert!(l.check(&["ip:10.0.0.2"]).is_ok());
        l.failed(&keys);
        l.failed(&keys);
        l.failed(&keys);
        // 2^3 = 8 s, capped at 4 s.
        let w = l.check(&keys).unwrap_err();
        assert!(w > Duration::from_secs(3) && w <= Duration::from_secs(4));
        l.succeeded(&keys);
        assert!(l.check(&keys).is_ok());
    }
}
