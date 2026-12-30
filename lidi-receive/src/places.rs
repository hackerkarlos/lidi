//! Limits how much waits in the receiver: each place is taken for as long as its [`Place`] lives,
//! wherever that is

use lidi_protocol as protocol;
use std::{
    ops,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

pub struct Places {
    // Only counts, and guards no other data: hence `Relaxed`.
    taken: Arc<AtomicUsize>,
    /// 0 means none.
    limit: usize,
}

impl Places {
    pub fn new(limit: usize) -> Self {
        Self {
            taken: Arc::default(),
            limit,
        }
    }

    pub const fn limit(&self) -> usize {
        self.limit
    }

    pub fn taken(&self) -> usize {
        self.taken.load(Ordering::Relaxed)
    }

    /// Takes a place, whether one is free or not.
    pub fn take(&self) -> Place {
        self.taken.fetch_add(1, Ordering::Relaxed);
        Place(Arc::clone(&self.taken))
    }

    /// Takes a place if one is free. Dispatch alone takes places, so none can go to somebody
    /// else in between.
    pub fn try_take(&self) -> Option<Place> {
        (self.limit == 0 || self.taken() < self.limit).then(|| self.take())
    }
}

/// A place, given back on drop.
pub struct Place(Arc<AtomicUsize>);

impl Drop for Place {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

/// A block on its way from dispatch to a client.
pub struct QueuedBlock {
    block: protocol::Block,
    _place: Place,
}

impl QueuedBlock {
    pub const fn new(block: protocol::Block, place: Place) -> Self {
        Self {
            block,
            _place: place,
        }
    }
}

impl ops::Deref for QueuedBlock {
    type Target = protocol::Block;

    fn deref(&self) -> &Self::Target {
        &self.block
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_more_places_than_the_limit() {
        let places = Places::new(2);
        let taken = [places.try_take(), places.try_take()];
        assert!(taken.iter().all(Option::is_some));
        assert!(places.try_take().is_none());
    }

    #[test]
    fn a_dropped_place_is_free_again() {
        let places = Places::new(1);
        drop(places.try_take());
        assert_eq!(places.taken(), 0);
        assert!(places.try_take().is_some());
    }

    #[test]
    fn no_limit_with_0() {
        let places = Places::new(0);
        let taken = (0..1000).map(|_| places.try_take()).collect::<Vec<_>>();
        assert!(taken.iter().all(Option::is_some));
        assert_eq!(places.taken(), 1000);
    }

    #[test]
    fn a_place_can_be_taken_beyond_the_limit() {
        let places = Places::new(1);
        let _taken = [places.take(), places.take()];
        assert_eq!(places.taken(), 2);
        assert!(places.try_take().is_none());
    }
}
