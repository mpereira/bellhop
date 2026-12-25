//! Limits for how often somebody may do something.

use std::collections::HashMap;
use std::hash::Hash;
use std::sync::{Mutex, PoisonError};
use std::time::Instant;

use bellhop_protocol::wire::Refusal;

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
    pub fn count(&self, limits: &[(K, u32)]) -> Result<(), Refusal> {
        let now = self.started.elapsed().as_secs() / self.seconds;
        let mut counts = self.counts.lock().unwrap_or_else(PoisonError::into_inner);
        if counts.0 != now {
            *counts = (now, HashMap::new());
        }
        let count = |key| counts.1.get(key).copied().unwrap_or(0);
        if limits.iter().any(|(key, limit)| count(key) >= *limit) {
            return Err(Refusal::RateLimited);
        }
        for (key, _) in limits {
            *counts.1.entry(*key).or_default() += 1;
        }
        Ok(())
    }
}
