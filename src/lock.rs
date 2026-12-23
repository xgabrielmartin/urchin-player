use std::sync::{Mutex, MutexGuard, PoisonError, TryLockError};

pub trait Lock<T> {
    fn locked(&self) -> MutexGuard<'_, T>;
    fn if_free(&self) -> Option<MutexGuard<'_, T>>;
}

impl<T> Lock<T> for Mutex<T> {
    fn locked(&self) -> MutexGuard<'_, T> {
        self.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn if_free(&self) -> Option<MutexGuard<'_, T>> {
        match self.try_lock() {
            Ok(guard) => Some(guard),
            Err(TryLockError::Poisoned(poisoned)) => Some(poisoned.into_inner()),
            Err(TryLockError::WouldBlock) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn a_crash_on_one_thread_never_locks_the_others_out() {
        let shared = Arc::new(Mutex::new(1));
        let theirs = shared.clone();
        let crashed = std::thread::spawn(move || {
            let _guard = theirs.lock().unwrap();
            panic!("on purpose");
        });
        assert!(crashed.join().is_err());
        assert!(shared.is_poisoned());
        *shared.locked() += 1;
        assert_eq!(shared.if_free().map(|n| *n), Some(2));
        let held = shared.locked();
        assert!(shared.if_free().is_none());
        drop(held);
    }
}
