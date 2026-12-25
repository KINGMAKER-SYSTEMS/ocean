//! The turn slots of the daemon: how many turns may run at once, and how many of the
//! slots only people get. Whose turn it is says `people.rs`.

use std::sync::Arc;

use tokio::sync::{AcquireError, Notify, OwnedSemaphorePermit, Semaphore, TryAcquireError};

/// The most slots that programs leave to people: four of the usual 24.
pub(crate) const FOR_PEOPLE: usize = 4;

/// How many of `limit` slots only people get. A smaller pool keeps a smaller part,
/// and a pool of one slot is for everybody.
fn kept_for_people(limit: usize) -> usize {
    (limit / 6)
        .clamp(1, FOR_PEOPLE)
        .min(limit.saturating_sub(1))
}

/// Bounded permit pool capping concurrently-running turns (OCEAN-304). Whoever
/// asks for a turn uses one of the `try_` functions, which never wait: a full pool
/// is an instant rejection.
#[derive(Clone)]
pub(crate) struct TurnLimiter {
    slots: Arc<Semaphore>,
    /// What programs may have of the slots. They need a permit of this one first.
    programs: Arc<Semaphore>,
    freed: Arc<Notify>,
}

/// One slot, given back on drop.
#[derive(Debug)]
pub(crate) struct TurnPermit {
    /// Fields are dropped in this order, so the slot is free when `freed` tells.
    _slot: OwnedSemaphorePermit,
    program: Option<OwnedSemaphorePermit>,
    _freed: NotifyOnDrop,
}

impl TurnPermit {
    /// Whether the slot was given to a person.
    pub(crate) fn for_person(&self) -> bool {
        self.program.is_none()
    }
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
            slots: Arc::new(Semaphore::new(limit)),
            programs: Arc::new(Semaphore::new(limit - kept_for_people(limit))),
            freed: Arc::default(),
        }
    }

    fn permit(
        &self,
        slot: OwnedSemaphorePermit,
        program: Option<OwnedSemaphorePermit>,
    ) -> TurnPermit {
        TurnPermit {
            _slot: slot,
            program,
            _freed: NotifyOnDrop(Arc::clone(&self.freed)),
        }
    }

    /// A slot for the turn of a program.
    pub(crate) fn try_acquire_owned(self) -> Result<TurnPermit, TryAcquireError> {
        self.try_acquire_for(false)
    }

    /// A slot for the turn of a person or a program.
    pub(crate) fn try_acquire_for(&self, person: bool) -> Result<TurnPermit, TryAcquireError> {
        let program = (!person).then(|| Arc::clone(&self.programs).try_acquire_owned());
        let program = program.transpose()?;
        let slot = Arc::clone(&self.slots).try_acquire_owned()?;
        Ok(self.permit(slot, program))
    }

    /// [`Self::try_acquire_for`] that waits for the slot.
    pub(crate) async fn acquire_for(&self, person: bool) -> Result<TurnPermit, AcquireError> {
        let program = match person {
            true => None,
            false => Some(Arc::clone(&self.programs).acquire_owned().await?),
        };
        let slot = Arc::clone(&self.slots).acquire_owned().await?;
        Ok(self.permit(slot, program))
    }

    #[cfg(test)]
    pub(crate) async fn acquire_many_owned(self, count: u32) -> Result<TurnPermit, AcquireError> {
        let slots = Arc::clone(&self.slots).acquire_many_owned(count).await?;
        Ok(self.permit(slots, None))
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

    /// Every slot that people or programs still get.
    fn take(limiter: &TurnLimiter, person: bool) -> Vec<TurnPermit> {
        std::iter::from_fn(|| limiter.try_acquire_for(person).ok()).collect()
    }

    #[test]
    fn programs_leave_slots_to_people() {
        for (limit, for_programs) in [(24, 20), (48, 44), (12, 10), (4, 3), (2, 1), (1, 1)] {
            let limiter = TurnLimiter::new(limit);
            let programs = take(&limiter, false);
            assert_eq!(programs.len(), for_programs, "of {limit}");
            let people = take(&limiter, true);
            assert_eq!(people.len(), limit - for_programs, "of {limit}");
            assert!(people.iter().all(TurnPermit::for_person));
            assert!(!programs.iter().any(TurnPermit::for_person));
            // Programs get none of the slots that people give back.
            drop(people);
            assert_eq!(take(&limiter, false).len(), 0, "of {limit}");
            // People may have them all.
            drop(programs);
            let people = take(&limiter, true);
            assert_eq!(people.len(), limit);
            assert_eq!(take(&limiter, false).len(), 0);
        }
    }

    #[tokio::test]
    async fn a_waiting_program_keeps_no_person_waiting() {
        let limiter = TurnLimiter::new(6);
        let programs: Vec<_> = (0..5).map(|_| limiter.try_acquire_for(false)).collect();
        assert!(programs.iter().all(Result::is_ok));
        let next = limiter.clone();
        let next = tokio::spawn(async move { next.acquire_for(false).await });
        tokio::task::yield_now().await;
        let person = limiter.try_acquire_for(true).unwrap();
        drop(person);
        tokio::task::yield_now().await;
        assert!(!next.is_finished(), "it got the slot of a person");
        drop(programs);
        let limit = std::time::Duration::from_secs(20);
        let next = tokio::time::timeout(limit, next).await;
        assert!(!next.unwrap().unwrap().unwrap().for_person());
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
