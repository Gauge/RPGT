//! Process-wide serial lock for timing-sensitive tests that share a test binary.

use std::sync::{Mutex, MutexGuard};

static SERIAL_LOCK: Mutex<()> = Mutex::new(());

/// Guard that holds the process-wide serial lock until dropped.
#[must_use = "the serial lock is released immediately if the guard is dropped"]
pub struct SerialGuard(#[allow(dead_code)] MutexGuard<'static, ()>);

/// Acquire the process-wide serial lock for tests that start real child
/// processes and assert on wall-clock timing windows.
///
/// Recovers from mutex poisoning so one panicked test does not cascade
/// failures to later tests.
pub fn exclusive() -> SerialGuard {
    SerialGuard(
        SERIAL_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()),
    )
}

#[cfg(test)]
mod tests {
    use super::exclusive;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{mpsc, Arc};
    use std::thread;
    use std::time::Duration;

    #[test]
    fn exclusive_serializes_concurrent_callers() {
        let guard = exclusive();
        let released = Arc::new(AtomicBool::new(false));
        let entered_early = Arc::new(AtomicBool::new(false));
        let (started_tx, started_rx) = mpsc::channel();

        let released_bg = Arc::clone(&released);
        let entered_early_bg = Arc::clone(&entered_early);
        let handle = thread::spawn(move || {
            started_tx.send(()).unwrap();
            let _bg_guard = exclusive();
            if !released_bg.load(Ordering::SeqCst) {
                entered_early_bg.store(true, Ordering::SeqCst);
            }
        });

        started_rx.recv().unwrap();
        thread::sleep(Duration::from_millis(50));
        released.store(true, Ordering::SeqCst);
        drop(guard);

        handle.join().unwrap();
        assert!(
            !entered_early.load(Ordering::SeqCst),
            "second caller entered before the first released the serial lock"
        );
    }

    #[test]
    fn exclusive_recovers_after_a_panicking_holder() {
        let panicked = thread::spawn(|| {
            let _guard = exclusive();
            panic!("intentional panic while holding serial lock");
        })
        .join();
        assert!(panicked.is_err());

        let _recovered = exclusive();
    }
}
