//! Limits for how often somebody may do something.

use std::collections::HashMap;
use std::hash::Hash;
use std::sync::{Mutex, PoisonError};
use std::time::Instant;

/// Too many requests, and after how many seconds the next one can work.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("too many requests, the next one in {0} seconds")]
pub struct Wait(pub u64);

/// Counts from the start of the server, and from zero again after so many
/// seconds.
pub struct Counter<K> {
    started: Instant,
    seconds: u64,
    counts: Mutex<(u64, HashMap<K, u32>)>,
}

impl<K: Copy + Eq + Hash> Counter<K> {
    #[must_use]
    pub fn new(seconds: u64) -> Self {
        Self {
            started: Instant::now(),
            seconds,
            counts: Mutex::new((0, HashMap::new())),
        }
    }

    /// Counts one more for each of these, unless one of them is at its limit.
    /// Then it notes nothing, so that many names do not fill the memory.
    pub fn count(&self, limits: &[(K, u32)]) -> Result<(), Wait> {
        let passed = self.started.elapsed().as_secs();
        let now = passed / self.seconds;
        let mut counts = self.counts.lock().unwrap_or_else(PoisonError::into_inner);
        if counts.0 != now {
            *counts = (now, HashMap::new());
        }
        let count = |key| counts.1.get(key).copied().unwrap_or(0);
        if limits.iter().any(|(key, limit)| count(key) >= *limit) {
            return Err(Wait(self.seconds - passed % self.seconds));
        }
        for (key, _) in limits {
            *counts.1.entry(*key).or_default() += 1;
        }
        Ok(())
    }
}
