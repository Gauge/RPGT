//! Translate keeps the translator for minutes. Between its batches it lends
//! it to a running game, whose player is waiting for a few lines.

use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

const CANCEL_POLL: Duration = Duration::from_millis(50);

/// Shared by the jobs that use one translator. Coordinates both exclusive
/// ownership of the translator (`lock_turn`) and lending it to waiting guests
/// between Translate's batches (`serve` / `open` / `close`), waking waiters
/// immediately via a condition variable.
#[derive(Default)]
pub struct Guests {
    state: Mutex<State>,
    changed: Condvar,
}

#[derive(Default)]
struct State {
    turn_held: bool,
    waiting: usize,
    open: bool,
    busy: bool,
    progress: Option<Arc<super::ProgressInner>>,
    finished: Tally,
}

/// Exclusive ownership of the translator turn. Dropping it immediately wakes
/// any waiting job or guest.
pub struct TurnGuard<'a> {
    guests: &'a Guests,
}

impl Drop for TurnGuard<'_> {
    fn drop(&mut self) {
        self.guests.state().turn_held = false;
        self.guests.changed.notify_all();
    }
}

pub(crate) enum TurnWait<'a> {
    Turn(TurnGuard<'a>, bool),
    Served,
    Interrupted,
    Cancelled,
}

#[derive(Clone, Copy, Default)]
pub(super) struct Tally {
    pub(super) done: usize,
    pub(super) failed: usize,
}

pub(super) struct Progress {
    pub(super) finished: Tally,
    pub(super) active: Option<(super::Sections, usize)>,
}

impl Guests {
    pub(super) fn progress(&self) -> Option<Progress> {
        let (finished, live) = {
            let state = self.state.lock().ok()?;
            (state.finished, state.progress.clone())
        };
        let active = live.and_then(|p| {
            let sections = p.sections.lock().ok()?.clone();
            Some((
                sections,
                p.failed.load(std::sync::atomic::Ordering::Relaxed),
            ))
        });
        Some(Progress { finished, active })
    }

    pub(super) fn completed(&self) -> Tally {
        self.state().finished
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Acquires exclusive ownership of the translator, waiting until it is free.
    pub fn lock_turn(&self) -> TurnGuard<'_> {
        let mut state = self.state();
        while state.turn_held {
            state = self
                .changed
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
        state.turn_held = true;
        TurnGuard { guests: self }
    }

    /// Acquires exclusive ownership of the translator, returning `None` if
    /// `cancelled()` becomes true while waiting.
    pub fn lock_turn_cancellable(&self, cancelled: impl Fn() -> bool) -> Option<TurnGuard<'_>> {
        let mut state = self.state();
        while state.turn_held {
            if cancelled() {
                return None;
            }
            let (guard, _) = self
                .changed
                .wait_timeout(state, CANCEL_POLL)
                .unwrap_or_else(PoisonError::into_inner);
            state = guard;
        }
        if cancelled() {
            return None;
        }
        state.turn_held = true;
        Some(TurnGuard { guests: self })
    }

    /// Wakes any waiter checking external state (e.g. cancellation or new batches).
    pub(crate) fn notify(&self) {
        let _state = self.state();
        self.changed.notify_all();
    }

    pub(crate) fn waiting(&self) -> bool {
        self.state().waiting > 0
    }

    /// Lets guests in until `close`.
    pub(super) fn open(&self) {
        self.state().open = true;
        self.changed.notify_all();
    }

    /// Lets nobody else in, and waits for the one who is.
    pub(super) fn close(&self) {
        let mut state = self.state();
        state.open = false;
        while state.busy {
            state = self
                .changed
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Lets in everyone who is waiting.
    pub(super) fn serve(&self, cancelled: impl Fn() -> bool) {
        let mut state = self.state();
        state.open = true;
        self.changed.notify_all();
        while state.waiting > 0 && !cancelled() {
            let (guard, _) = self
                .changed
                .wait_timeout(state, CANCEL_POLL)
                .unwrap_or_else(PoisonError::into_inner);
            state = guard;
        }
        state.open = false;
        while state.busy {
            state = self
                .changed
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    pub(crate) fn enter(self: &Arc<Self>) -> Guest {
        self.state().waiting += 1;
        Guest {
            guests: self.clone(),
            served: false,
        }
    }
}

/// Waits, or uses the translator, until it is dropped.
pub(crate) struct Guest {
    guests: Arc<Guests>,
    served: bool,
}

impl Guest {
    pub(crate) fn track(&self, ctl: &super::Ctl) {
        if self.served {
            self.guests.state().progress = Some(ctl.progress.clone());
        }
    }

    /// Whether the translator is this guest's now.
    #[cfg(test)]
    pub fn served(&mut self) -> bool {
        let mut state = self.guests.state();
        if !self.served && state.open && !state.busy {
            state.busy = true;
            self.served = true;
        }
        self.served
    }

    /// Waits until either the exclusive turn is free, Translate lends it via
    /// `open()`, `interrupted()` returns true, or `cancelled()` returns true.
    pub(crate) fn wait_for_turn<'a>(
        &mut self,
        guests: &'a Guests,
        cancelled: impl Fn() -> bool,
        mut interrupted: impl FnMut() -> bool,
    ) -> TurnWait<'a> {
        let mut state = guests.state();
        let mut waited = false;
        loop {
            if cancelled() {
                return TurnWait::Cancelled;
            }
            if self.served {
                return TurnWait::Served;
            }
            if !state.turn_held {
                state.turn_held = true;
                return TurnWait::Turn(TurnGuard { guests }, waited);
            }
            if state.open && !state.busy {
                state.busy = true;
                self.served = true;
                return TurnWait::Served;
            }
            if interrupted() {
                return TurnWait::Interrupted;
            }
            waited = true;
            let (guard, _) = guests
                .changed
                .wait_timeout(state, CANCEL_POLL)
                .unwrap_or_else(PoisonError::into_inner);
            state = guard;
        }
    }
}

impl Drop for Guest {
    fn drop(&mut self) {
        let mut state = self.guests.state();
        state.waiting -= 1;
        if self.served {
            state.busy = false;
            if let Some(held) = state.progress.take() {
                let done = held.sections.lock().ok().and_then(|sections| {
                    sections
                        .progress
                        .iter()
                        .find(|p| p.section == super::Section::OnScreen)
                        .map(|row| row.done)
                });
                if let Some(done) = done {
                    state.finished.done += done;
                    state.finished.failed += held.failed.load(std::sync::atomic::Ordering::Relaxed);
                }
            }
        }
        self.guests.changed.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guest_progress_is_current_then_kept_in_the_host_snapshot() {
        use super::super::{Ctl, Section::OnScreen, Sections};

        let guests = Arc::new(Guests::default());
        let host = Ctl {
            guests: Some(guests.clone()),
            ..Ctl::default()
        };
        assert!(host.snapshot().sections.progress.is_empty());
        let ctl = Ctl::default();
        let mut live = Sections::with_sections([OnScreen]);
        live.count(OnScreen).total = 3;
        live.work(OnScreen, None, None);
        *ctl.progress.sections.lock().unwrap() = live;
        let mut guest = guests.enter();
        guests.open();
        assert!(guest.served());
        guest.track(&ctl);
        let active = host.snapshot().sections;
        assert_eq!(active.current.unwrap().section, OnScreen);
        assert_eq!(active.progress[0].total, 3);
        ctl.progress.sections.lock().unwrap().count(OnScreen).done = 3;
        ctl.bump(1, 2, 1);
        drop(guest);
        let snapshot = host.snapshot();
        assert_eq!(snapshot.failed, 1);
        let finished = snapshot.sections;
        assert!(finished.current.is_none());
        assert_eq!(finished.progress[0].done, 3);
        assert_eq!(finished.progress[0].total, 3);
    }

    #[test]
    fn guests_are_served_one_at_a_time_while_the_translator_is_lent() {
        let guests = Arc::new(Guests::default());
        let (mut first, mut second) = (guests.enter(), guests.enter());
        assert!(!first.served(), "not lent yet");
        guests.open();
        assert!(first.served() && !second.served());
        drop(first);
        assert!(second.served());
        let host = guests.clone();
        let closing = std::thread::spawn(move || host.close());
        std::thread::sleep(Duration::from_millis(40));
        assert!(!closing.is_finished(), "it waits for the guest");
        drop(second);
        closing.join().unwrap();
        assert!(!guests.enter().served());
    }

    #[test]
    fn waiting_batch_wakes_under_10ms_when_turn_is_released() {
        use std::time::Instant;

        // Case 1: releasing the exclusive turn wakes a waiting guest immediately.
        let guests = Arc::new(Guests::default());
        let turn = guests.lock_turn();
        let worker_guests = guests.clone();
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let waiter = std::thread::spawn(move || {
            let mut guest = worker_guests.enter();
            entered_tx.send(()).unwrap();
            let outcome = guest.wait_for_turn(&worker_guests, || false, || false);
            let woke = Instant::now();
            assert!(matches!(outcome, TurnWait::Turn(_, true)));
            woke
        });
        entered_rx.recv().unwrap();
        // Let the waiter enter Condvar::wait_timeout.
        std::thread::sleep(Duration::from_millis(15));
        let released = Instant::now();
        drop(turn);
        let woke = waiter.join().unwrap();
        let latency = woke.saturating_duration_since(released);
        assert!(
            latency < Duration::from_millis(10),
            "expected wakeup in < 10 ms after turn release, got {latency:?}"
        );

        // Case 2: opening guests while turn is held wakes a waiting guest in < 10 ms.
        let _turn = guests.lock_turn();
        let worker_guests = guests.clone();
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let waiter = std::thread::spawn(move || {
            let mut guest = worker_guests.enter();
            entered_tx.send(()).unwrap();
            let outcome = guest.wait_for_turn(&worker_guests, || false, || false);
            let woke = Instant::now();
            assert!(matches!(outcome, TurnWait::Served));
            woke
        });
        entered_rx.recv().unwrap();
        std::thread::sleep(Duration::from_millis(15));
        let opened = Instant::now();
        guests.open();
        let woke = waiter.join().unwrap();
        let latency = woke.saturating_duration_since(opened);
        assert!(
            latency < Duration::from_millis(10),
            "expected wakeup in < 10 ms after guests.open(), got {latency:?}"
        );
    }
}
