//! Limits how often a problem that can come with every datagram or block is logged.

use std::{sync, time};

#[derive(Default)]
pub struct Throttle {
    unreported: u64,
    last_report: Option<time::Instant>,
}

impl Throttle {
    const INTERVAL: time::Duration = time::Duration::from_secs(1);

    /// Adds `count` occurrences. Returns the number to report, which includes those not
    /// reported yet, at most once per second.
    pub fn add(throttle: &sync::Mutex<Self>, count: u64) -> Option<u64> {
        // Nothing can panic while the lock is held, and the counts stay usable if it did.
        let mut throttle = throttle
            .lock()
            .unwrap_or_else(sync::PoisonError::into_inner);
        throttle.unreported += count;
        if throttle
            .last_report
            .is_some_and(|at| at.elapsed() < Self::INTERVAL)
        {
            return None;
        }
        throttle.last_report = Some(time::Instant::now());
        Some(std::mem::take(&mut throttle.unreported))
    }
}
