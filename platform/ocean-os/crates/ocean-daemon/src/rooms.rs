//! The daemon's one way to the room database.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use ocean_store::{RoomReader, RoomWriter};

/// Every clone uses the same database. Closures are synchronous, so nobody holds
/// it across an `.await`; a call from inside a closure waits for itself forever.
#[derive(Clone)]
pub(crate) struct Rooms(Arc<Mutex<RoomWriter>>);

impl Rooms {
    pub(crate) fn new(rooms: RoomWriter) -> Self {
        Self(Arc::new(Mutex::new(rooms)))
    }

    /// For closures that change nothing, in the database or anywhere else, on the
    /// strength of what they read: only [`Self::write`] keeps others from changing
    /// it meanwhile.
    pub(crate) fn read<T>(&self, f: impl FnOnce(&RoomReader) -> T) -> T {
        f(&self.lock())
    }

    /// For changes. A check and the change that it guards belong in one closure.
    pub(crate) fn write<T>(&self, f: impl FnOnce(&mut RoomWriter) -> T) -> T {
        f(&mut self.lock())
    }

    #[cfg(test)]
    pub(crate) fn is_busy(&self) -> bool {
        matches!(self.0.try_lock(), Err(std::sync::TryLockError::WouldBlock))
    }

    /// SQLite rolls back what a panic interrupted, so the lock stays usable.
    fn lock(&self) -> MutexGuard<'_, RoomWriter> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use chrono::Utc;
    use ocean_core::RoomKey;
    use ocean_store::RoomStore as _;

    use super::*;

    #[test]
    fn a_panic_in_a_closure_leaves_the_rooms_usable() {
        let rooms = Rooms::new(RoomWriter::open_in_memory().unwrap());
        let (during, key) = (rooms.clone(), RoomKey::new("floor"));
        std::thread::spawn(move || during.write::<()>(|_| panic!("inside the lock")))
            .join()
            .unwrap_err();

        rooms
            .write(|store| store.create(key.clone(), "Floor", None, Utc::now()))
            .unwrap();
        assert!(rooms.read(|store| store.is_open(&key)).unwrap());
    }
}
