//! The turn slots of the daemon: how many turns may run at once.

use std::sync::Arc;

use tokio::sync::{AcquireError, Notify, OwnedSemaphorePermit, Semaphore, TryAcquireError};

/// Bounded permit pool capping concurrently-running turns (OCEAN-304). Whoever
/// asks for a turn uses `try_acquire_owned`, which never waits: a full pool is an
/// instant rejection.
#[derive(Clone)]
pub(crate) struct TurnLimiter {
    limit: usize,
    slots: Arc<Semaphore>,
    freed: Arc<Notify>,
}

/// One slot, given back on drop.
#[derive(Debug)]
pub(crate) struct TurnPermit {
    /// Fields are dropped in this order, so the slot is free when `freed` tells.
    _slot: OwnedSemaphorePermit,
    _freed: NotifyOnDrop,
}

#[derive(Debug)]
struct NotifyOnDrop(Arc<Notify>);

impl Drop for NotifyOnDrop {
    fn drop(&mut self) {
        self.0.notify_one();
    }
}

impl TurnLimiter {
    pub(crate) fn new(limit: usize) -> Self {
        Self {
            limit,
            slots: Arc::new(Semaphore::new(limit)),
            freed: Arc::default(),
        }
    }

    fn permit(&self, slot: OwnedSemaphorePermit) -> TurnPermit {
        TurnPermit {
            _slot: slot,
            _freed: NotifyOnDrop(Arc::clone(&self.freed)),
        }
    }

    pub(crate) fn try_acquire_owned(self) -> Result<TurnPermit, TryAcquireError> {
        let slot = Arc::clone(&self.slots).try_acquire_owned()?;
        Ok(self.permit(slot))
    }

    /// A slot, unless that would leave fewer than `reserved` of them. A pool that
    /// is not larger than that still gives one out while no turn runs.
    pub(crate) fn try_acquire_leaving(&self, reserved: usize) -> Option<TurnPermit> {
        let reserved = reserved.min(self.limit.saturating_sub(1));
        if self.available_permits() <= reserved {
            return None;
        }
        self.clone().try_acquire_owned().ok()
    }

    pub(crate) async fn acquire_owned(self) -> Result<TurnPermit, AcquireError> {
        let slot = Arc::clone(&self.slots).acquire_owned().await?;
        Ok(self.permit(slot))
    }

    #[cfg(test)]
    pub(crate) async fn acquire_many_owned(self, count: u32) -> Result<TurnPermit, AcquireError> {
        let slots = Arc::clone(&self.slots).acquire_many_owned(count).await?;
        Ok(self.permit(slots))
    }

    pub(crate) fn available_permits(&self) -> usize {
        self.slots.available_permits()
    }

    /// Wait until some slot was given back since the last call. For one caller
    /// that looks at the free slots each time.
    pub(crate) async fn freed(&self) {
        self.freed.notified().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_reserved_slots_are_left_alone() {
        for (limit, given) in [(6, 2), (5, 1), (4, 1), (1, 1)] {
            let limiter = TurnLimiter::new(limit);
            let taken: Vec<_> = std::iter::from_fn(|| limiter.try_acquire_leaving(4)).collect();
            assert_eq!(taken.len(), given, "of {limit}");
            assert_eq!(limiter.available_permits(), limit - given);
            drop(taken);
            let person = limiter.clone().try_acquire_owned().unwrap();
            assert_eq!(limiter.try_acquire_leaving(4).is_some(), limit > 5);
            drop(person);
        }
    }

    #[tokio::test]
    async fn the_slot_is_free_when_its_end_is_told() {
        let limiter = TurnLimiter::new(1);
        let permit = limiter.clone().try_acquire_owned().unwrap();
        drop(permit);
        limiter.freed().await;
        assert_eq!(limiter.available_permits(), 1);
    }
}
