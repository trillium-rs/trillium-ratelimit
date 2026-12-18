//! The in-memory, concurrent per-partition bucket store, backed by moka.
//!
//! The `consume` signature is the seam a future distributed backend would reimplement as a single
//! atomic round-trip.

use crate::{
    Quota,
    bucket::{Bucket, Decision},
};
use moka::{ops::compute::Op, sync::Cache};
use std::{
    hash::Hash,
    time::{Duration, Instant},
};

/// The longest idle expiry moka accepts; its builder panics on anything longer.
const MAX_IDLE_EXPIRY: Duration = Duration::from_secs(1_000 * 365 * 24 * 60 * 60);

/// A concurrent map of partition key to token [`Bucket`], with size-bounded TinyLFU eviction and
/// idle expiry tuned to the quota's refill time.
///
/// Cloning yields another handle onto the same buckets, not a copy of them.
#[derive(Clone)]
pub(crate) struct Store<K> {
    cache: Cache<K, Bucket>,
    quota: Quota,
}

impl<K> Store<K>
where
    K: Hash + Eq + Clone + Send + Sync + 'static,
{
    /// Builds a store for `quota`, holding at most `max_partitions` buckets.
    ///
    /// Idle buckets expire once they are certain to have refilled (see [`idle_expiry`]), so
    /// dropping them is lossless. The capacity cap is the memory backstop against a
    /// high-cardinality flood; TinyLFU keeps the hot (abusive) keys and evicts one-shot ones.
    pub(crate) fn new(quota: Quota, max_partitions: u64) -> Self {
        let mut builder = Cache::builder().max_capacity(max_partitions);
        if let Some(idle_expiry) = idle_expiry(quota) {
            builder = builder.time_to_idle(idle_expiry);
        }
        Self {
            cache: builder.build(),
            quota,
        }
    }

    /// Atomically refills and consumes `cost` from `key`'s bucket, returning the [`Decision`].
    ///
    /// The read-modify-write runs inside moka's per-key compute lock, so concurrent calls on the
    /// same key cannot over-admit.
    pub(crate) fn consume(&self, key: K, cost: u64) -> Decision {
        let quota = self.quota;
        let now = Instant::now();
        let mut decision = None;

        self.cache.entry(key).and_compute_with(|entry| {
            let mut bucket = entry
                .map(|entry| entry.into_value())
                .unwrap_or_else(|| Bucket::new(now, quota));
            decision = Some(bucket.try_consume(now, quota, cost));
            Op::Put(bucket)
        });

        decision.expect("and_compute_with always runs the compute closure")
    }
}

/// How long a bucket must sit untouched before dropping it loses nothing: the time an empty bucket
/// takes to refill to its full burst, since a reconstructed bucket starts full.
///
/// That is one window when the burst is no larger than the quota count, and proportionally longer
/// when it is larger: a burst of 50 against 10 per second takes five seconds to earn back.
/// Expiring such a bucket after a single window would hand a client that drained it the whole
/// burst again every window. `None` means never expire on idleness, either because the bucket
/// never refills (a zero count) or because the wait is longer than moka can express.
fn idle_expiry(quota: Quota) -> Option<Duration> {
    let window = quota.window();
    let refill = if quota.burst() <= quota.count() {
        window
    } else {
        let windows_to_full = quota.burst() as f64 / quota.count() as f64;
        Duration::try_from_secs_f64(window.as_secs_f64() * windows_to_full).ok()?
    };
    (refill <= MAX_IDLE_EXPIRY).then_some(refill)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        sync::{
            Arc,
            atomic::{AtomicU64, Ordering},
        },
        thread,
    };

    #[test]
    fn concurrent_consume_admits_exactly_burst() {
        // A long window makes refill negligible over the test's runtime, so the admitted count is
        // exactly the initial burst (100) regardless of scheduling. Each thread consumes through
        // its own clone of the store, so this also covers clones contending for one bucket.
        let store = Store::new(Quota::per_hour(100), 1000);
        let admitted = Arc::new(AtomicU64::new(0));

        let threads: Vec<_> = (0..16)
            .map(|_| {
                let store = store.clone();
                let admitted = Arc::clone(&admitted);
                thread::spawn(move || {
                    for _ in 0..50 {
                        if store.consume("shared-key", 1).allowed {
                            admitted.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                })
            })
            .collect();

        for thread in threads {
            thread.join().unwrap();
        }

        assert_eq!(admitted.load(Ordering::Relaxed), 100);
    }

    #[test]
    fn idle_expiry_is_the_time_to_refill_from_empty() {
        let second = Duration::from_secs(1);

        // Burst at or below the count refills within one window.
        assert_eq!(idle_expiry(Quota::per_second(10)), Some(second));
        assert_eq!(
            idle_expiry(Quota::per_second(10).allow_burst(5)),
            Some(second)
        );

        // A larger burst takes proportionally longer to earn back.
        assert_eq!(
            idle_expiry(Quota::per_second(10).allow_burst(50)),
            Some(5 * second)
        );

        // A bucket that never refills must never be dropped for idleness...
        assert_eq!(idle_expiry(Quota::per_second(0).allow_burst(5)), None);
        // ...and neither must one whose refill time is beyond what moka accepts.
        assert_eq!(idle_expiry(Quota::per_hour(1).allow_burst(u64::MAX)), None);
        assert_eq!(idle_expiry(Quota::per(1, Duration::MAX)), None);
    }

    #[test]
    fn unrepresentable_idle_expiry_does_not_panic() {
        let store = Store::new(Quota::per_hour(1).allow_burst(u64::MAX), 1000);
        assert!(store.consume("key", 1).allowed);
    }

    /// A bucket whose burst exceeds its count takes more than one window to refill, so idling for
    /// a single window must not bring it back full.
    #[test]
    fn drained_burst_is_not_restored_after_one_idle_window() {
        // One token per 100ms with a burst of 100: ten seconds to refill from empty.
        let window = Duration::from_millis(100);
        let store = Store::new(Quota::per(1, window).allow_burst(100), 1000);
        for _ in 0..100 {
            assert!(store.consume("key", 1).allowed);
        }
        assert!(!store.consume("key", 1).allowed);

        thread::sleep(window * 3 / 2);

        // Roughly one token has accrued. A full bucket here would report 99 remaining; the bound
        // is loose so that a slow machine oversleeping does not fail the test.
        let decision = store.consume("key", 1);
        assert!(decision.allowed);
        assert!(decision.remaining < 50, "bucket was restored: {decision:?}");
    }

    #[test]
    fn distinct_keys_have_independent_buckets() {
        let store = Store::new(Quota::per_hour(1), 1000);
        assert!(store.consume("a", 1).allowed);
        assert!(store.consume("b", 1).allowed);
        assert!(!store.consume("a", 1).allowed); // a is now exhausted
        assert!(!store.consume("b", 1).allowed);
    }
}
