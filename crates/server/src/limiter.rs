//! Slows down guessing of account keys.
//!
//! Wrong keys for a user name lock sign-in for that name, for longer each
//! time. A name is locked on its own: no amount of wrong guesses for one name,
//! or for names that do not exist, keeps another user from signing in.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Wrong keys that cost nothing. The next one locks the name.
const FREE_FAILURES: u32 = 2;
/// The first lock. Every further wrong key doubles it.
const FIRST_LOCK: Duration = Duration::from_secs(60);
const LONGEST_LOCK: Duration = Duration::from_secs(60 * 60);
/// A name with no wrong key for this long starts over.
const FORGET_AFTER: Duration = Duration::from_secs(24 * 60 * 60);
/// Most names remembered at once, so made-up names cannot fill the memory.
const MAX_NAMES: usize = 4096;

struct Record {
    failures: u32,
    last: Instant,
    locked_until: Option<Instant>,
}

#[derive(Default)]
pub struct Limiter {
    names: Mutex<HashMap<String, Record>>,
}

/// How long the lock is after this many wrong keys in a row.
fn lock_after(failures: u32) -> Option<Duration> {
    let doublings = failures.checked_sub(FREE_FAILURES + 1)?;
    let lock = FIRST_LOCK.saturating_mul(1u32.checked_shl(doublings).unwrap_or(u32::MAX));
    Some(lock.min(LONGEST_LOCK))
}

impl Limiter {
    /// Says whether a sign-in for this user name may be tried now. If not,
    /// the error is how long the name is still locked.
    ///
    /// The try is counted as a wrong key right away, and [`Self::succeeded`]
    /// takes that back. So tries that run at the same time cannot all slip
    /// through before the first of them is known to be wrong.
    pub fn attempt(&self, name: &str) -> Result<(), Duration> {
        self.attempt_at(name, Instant::now())
    }

    fn attempt_at(&self, name: &str, now: Instant) -> Result<(), Duration> {
        let mut names = self.names.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(record) = names.get_mut(name) {
            if let Some(until) = record.locked_until
                && until > now
            {
                return Err(until - now);
            }
            if now.duration_since(record.last) >= FORGET_AFTER {
                record.failures = 0;
            }
            record.failures += 1;
            record.last = now;
            record.locked_until = lock_after(record.failures).map(|lock| now + lock);
            return Ok(());
        }

        if names.len() >= MAX_NAMES {
            names.retain(|_, record| now.duration_since(record.last) < FORGET_AFTER);
        }
        if names.len() >= MAX_NAMES {
            let oldest = names
                .iter()
                .min_by_key(|(_, record)| record.last)
                .map(|(name, _)| name.clone());
            if let Some(oldest) = oldest {
                names.remove(&oldest);
            }
        }
        names.insert(
            name.to_owned(),
            Record {
                failures: 1,
                last: now,
                locked_until: lock_after(1).map(|lock| now + lock),
            },
        );
        Ok(())
    }

    /// The key was right: the name starts over.
    pub fn succeeded(&self, name: &str) {
        let mut names = self.names.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        names.remove(name);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECOND: Duration = Duration::from_secs(1);
    const MINUTE: Duration = Duration::from_secs(60);

    /// Tries with a wrong key until the name is locked, and returns the lock.
    fn fail_until_locked(limiter: &Limiter, name: &str, now: Instant) -> Duration {
        loop {
            assert_eq!(limiter.attempt_at(name, now), Ok(()));
            if let Err(lock) = limiter.attempt_at(name, now) {
                return lock;
            }
        }
    }

    #[test]
    fn the_third_wrong_key_locks_the_name() {
        let limiter = Limiter::default();
        let now = Instant::now();
        assert_eq!(limiter.attempt_at("rey", now), Ok(()));
        assert_eq!(limiter.attempt_at("rey", now), Ok(()));
        assert_eq!(limiter.attempt_at("rey", now), Ok(()));
        assert_eq!(limiter.attempt_at("rey", now), Err(MINUTE));
        assert_eq!(limiter.attempt_at("rey", now + 20 * SECOND), Err(40 * SECOND));
    }

    #[test]
    fn tries_while_locked_do_not_make_the_lock_longer() {
        let limiter = Limiter::default();
        let now = Instant::now();
        assert_eq!(fail_until_locked(&limiter, "rey", now), MINUTE);
        for second in 1..60 {
            assert!(limiter.attempt_at("rey", now + second * SECOND).is_err());
        }
        assert_eq!(limiter.attempt_at("rey", now + MINUTE), Ok(()));
    }

    #[test]
    fn every_further_wrong_key_doubles_the_lock_up_to_an_hour() {
        let limiter = Limiter::default();
        let mut now = Instant::now();
        let mut locks = vec![fail_until_locked(&limiter, "rey", now)];
        for _ in 0..8 {
            now += *locks.last().unwrap();
            assert_eq!(limiter.attempt_at("rey", now), Ok(()));
            locks.push(limiter.attempt_at("rey", now).unwrap_err());
        }
        let minutes: Vec<u64> = locks.iter().map(|lock| lock.as_secs() / 60).collect();
        assert_eq!(minutes, [1, 2, 4, 8, 16, 32, 60, 60, 60]);
    }

    #[test]
    fn the_right_key_starts_the_name_over() {
        let limiter = Limiter::default();
        let now = Instant::now();
        assert_eq!(limiter.attempt_at("rey", now), Ok(()));
        assert_eq!(limiter.attempt_at("rey", now), Ok(()));
        // The third try has the right key.
        assert_eq!(limiter.attempt_at("rey", now), Ok(()));
        limiter.succeeded("rey");
        assert_eq!(limiter.attempt_at("rey", now), Ok(()));
        assert_eq!(limiter.attempt_at("rey", now), Ok(()));
        assert_eq!(limiter.attempt_at("rey", now), Ok(()));
        assert!(limiter.attempt_at("rey", now).is_err());
    }

    #[test]
    fn a_quiet_day_starts_the_name_over() {
        let limiter = Limiter::default();
        let now = Instant::now();
        assert_eq!(limiter.attempt_at("rey", now), Ok(()));
        assert_eq!(limiter.attempt_at("rey", now), Ok(()));
        // Two wrong keys yesterday do not count against a wrong one today.
        let later = now + FORGET_AFTER;
        assert_eq!(limiter.attempt_at("rey", later), Ok(()));
        assert_eq!(limiter.attempt_at("rey", later), Ok(()));
        assert_eq!(limiter.attempt_at("rey", later), Ok(()));
        assert_eq!(limiter.attempt_at("rey", later), Err(MINUTE));
    }

    #[test]
    fn a_locked_name_does_not_lock_another() {
        let limiter = Limiter::default();
        let now = Instant::now();
        fail_until_locked(&limiter, "rey", now);
        for index in 0..500 {
            fail_until_locked(&limiter, &format!("guess{index}"), now);
        }
        assert_eq!(limiter.attempt_at("sam", now), Ok(()));
    }

    #[test]
    fn made_up_names_do_not_fill_the_memory() {
        let limiter = Limiter::default();
        let now = Instant::now();
        fail_until_locked(&limiter, "rey", now);
        for index in 0..MAX_NAMES * 2 {
            let _ = limiter.attempt_at(&format!("guess{index}"), now + SECOND);
        }
        assert_eq!(limiter.names.lock().unwrap().len(), MAX_NAMES);
        // A day on, the old names make room without any being pushed out.
        let later = now + FORGET_AFTER + SECOND;
        assert_eq!(limiter.attempt_at("sam", later), Ok(()));
        assert_eq!(limiter.names.lock().unwrap().len(), 1);
    }
}
