//! Slows down guessing of account keys.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const WINDOW: Duration = Duration::from_secs(15 * 60);
const MAX_FAILURES_PER_NAME: usize = 5;
const MAX_FAILURES_OVERALL: usize = 50;

#[derive(Default)]
pub struct Limiter {
    failures: Mutex<HashMap<String, Vec<Instant>>>,
}

impl Limiter {
    /// Whether a sign-in for this user name may be tried now.
    pub fn allowed(&self, name: &str) -> bool {
        let mut failures = self.failures.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let now = Instant::now();
        failures.retain(|_, times| {
            times.retain(|time| now.duration_since(*time) < WINDOW);
            !times.is_empty()
        });
        let overall: usize = failures.values().map(Vec::len).sum();
        let for_name = failures.get(name).map_or(0, Vec::len);
        for_name < MAX_FAILURES_PER_NAME && overall < MAX_FAILURES_OVERALL
    }

    pub fn failed(&self, name: &str) {
        let mut failures = self.failures.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        // The overall limit keeps this map small: once it is reached nothing
        // more is tried, so nothing more is recorded.
        failures.entry(name.to_owned()).or_default().push(Instant::now());
    }

    pub fn succeeded(&self, name: &str) {
        let mut failures = self.failures.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        failures.remove(name);
    }
}
