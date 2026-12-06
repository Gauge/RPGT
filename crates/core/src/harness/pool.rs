//! Shared bounded worker pool for translation batches and their recovery
//! subtasks (batch splits and per-row retries).

use std::collections::VecDeque;
use std::sync::{Condvar, Mutex};

pub(crate) type Subtask = Box<dyn FnOnce() + Send + 'static>;

pub(crate) enum PoolItem {
    Subtask(Subtask),
    Batch(usize),
    Shutdown,
}

struct State {
    subtasks: VecDeque<Subtask>,
    batches: VecDeque<usize>,
    running: usize,
    limit: usize,
    closed: bool,
}

/// A bounded work queue shared by a translation run's worker threads.
///
/// Subtasks (batch splits and per-row retries) have priority over new batches
/// so in-flight batches finish promptly and unblock scan-order publication.
/// Callers always run one piece inline and claim any unstarted piece before
/// waiting, so a full pool cannot deadlock.
pub(crate) struct WorkPool {
    state: Mutex<State>,
    ready: Condvar,
}

pub(crate) struct WorkGuard<'a>(&'a WorkPool);

impl Drop for WorkGuard<'_> {
    fn drop(&mut self) {
        self.0.finish_work();
    }
}

impl WorkPool {
    pub(crate) fn new(limit: usize) -> Self {
        Self {
            state: Mutex::new(State {
                subtasks: VecDeque::new(),
                batches: VecDeque::new(),
                running: 0,
                limit: limit.max(1),
                closed: false,
            }),
            ready: Condvar::new(),
        }
    }

    pub(crate) fn set_limit(&self, limit: usize) {
        let mut state = self.state.lock().expect("work pool lock");
        let next = limit.max(1);
        let grew = next > state.limit;
        state.limit = next;
        if grew {
            self.ready.notify_all();
        }
    }

    pub(crate) fn push_batch(&self, index: usize) {
        let mut state = self.state.lock().expect("work pool lock");
        state.batches.push_back(index);
        self.ready.notify_one();
    }

    pub(crate) fn push_subtask(&self, task: Subtask) {
        let mut state = self.state.lock().expect("work pool lock");
        state.subtasks.push_back(task);
        self.ready.notify_one();
    }

    pub(crate) fn shutdown(&self) {
        let mut state = self.state.lock().expect("work pool lock");
        state.closed = true;
        self.ready.notify_all();
    }

    /// Block until a batch or subtask is available within the current width
    /// limit, or the pool shuts down. Returns a guard that releases the slot
    /// when the item finishes (even on panic).
    pub(crate) fn next_work(&self) -> (PoolItem, Option<WorkGuard<'_>>) {
        let mut state = self.state.lock().expect("work pool lock");
        loop {
            if state.running < state.limit {
                if let Some(task) = state.subtasks.pop_front() {
                    state.running += 1;
                    return (PoolItem::Subtask(task), Some(WorkGuard(self)));
                }
                if let Some(index) = state.batches.pop_front() {
                    state.running += 1;
                    return (PoolItem::Batch(index), Some(WorkGuard(self)));
                }
            }
            if state.closed && state.subtasks.is_empty() && state.batches.is_empty() {
                return (PoolItem::Shutdown, None);
            }
            state = self.ready.wait(state).expect("work pool wait");
        }
    }

    fn finish_work(&self) {
        let mut state = self.state.lock().expect("work pool lock");
        state.running = state.running.saturating_sub(1);
        self.ready.notify_all();
    }
}
