//! Batch sizing, queue ordering and preemption for Auto fix.

use super::BatchResult;
use crate::config::{self, Settings};
use crate::engine::mvmz::shown;
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

/// A trickle of background area lines (less than one request's worth) waits
/// this long after its first line for more to join it.
pub(crate) const BATCH_WAIT: Duration = Duration::from_secs(2);

/// A trickle containing a line the player has seen on screen waits only this
/// long before sending, while background area lines still wait [`BATCH_WAIT`].
pub(crate) const SEEN_BATCH_WAIT: Duration = Duration::from_millis(300);

/// The skip code for a number variant of a line already queued.
pub(crate) const NUMBER_VARIANT: &str = "number_variant";

/// How much one Auto fix batch carries: as many requests as the server has
/// slots, each within the model's lines and characters per request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shape {
    pub slots: usize,
    /// Lines per request.
    pub lines: usize,
    /// Characters per request.
    pub chars: usize,
}

impl Default for Shape {
    fn default() -> Self {
        Self {
            slots: 1,
            lines: 8,
            chars: 1600,
        }
    }
}

impl Shape {
    /// The shape for the selected translator: a Self Host model's profile and
    /// its server's slots (one until it is running), or a connection's batch
    /// settings and parallel requests.
    pub fn for_translator(
        cfg: &Settings,
        session: Option<&crate::runtime::ManagedSession>,
    ) -> Self {
        let count = |value: Option<i64>, default: i64| value.unwrap_or(default).max(1) as usize;
        match config::translator(cfg) {
            Ok(config::Translator::Managed(id)) => {
                let Some(profile) = crate::runtime::catalogue_model(id)
                    .ok()
                    .and_then(|entry| crate::runtime::prompt_profile(&entry.prompt_profile).ok())
                else {
                    return Self::default();
                };
                let expected_slots = if crate::runtime::cpu_only(cfg) {
                    1
                } else {
                    profile
                        .concurrency
                        .as_ref()
                        .and_then(|c| c.cuda_slots.last().copied())
                        .unwrap_or(1)
                };
                Self {
                    slots: session
                        .and_then(|session| session.active_slots(id))
                        .unwrap_or(expected_slots)
                        .max(1),
                    lines: profile.batch_strings.max(1),
                    chars: profile.batch_chars.max(1),
                }
            }
            _ => Self {
                slots: count(
                    cfg.translation.parallel_requests,
                    crate::runtime::request_defaults().endpoint_parallel_requests,
                ),
                lines: count(
                    cfg.translation.batch_strings,
                    crate::runtime::request_defaults().endpoint_batch_strings,
                ),
                chars: count(
                    cfg.translation.batch_chars,
                    crate::runtime::request_defaults().endpoint_batch_chars,
                ),
            },
        }
    }

    /// How many of `lines`, from the front, fill up to four waves of
    /// [`Shape::slots`] requests when multiple slots are available (or one
    /// request on a single slot). At least one line.
    fn take(&self, lines: impl IntoIterator<Item = usize>) -> usize {
        const MAX_WAVES: usize = 4;
        let max_requests = if self.slots > 1 {
            self.slots.saturating_mul(MAX_WAVES)
        } else {
            1
        };
        let (mut requests, mut in_request, mut chars, mut taken) = (1, 0, 0, 0);
        for length in lines {
            if in_request > 0 && (in_request >= self.lines || chars + length > self.chars) {
                if requests == max_requests {
                    break;
                }
                requests += 1;
                in_request = 0;
                chars = 0;
            }
            in_request += 1;
            chars += length;
            taken += 1;
        }
        taken
    }

    /// Whether `lines` fill a backlog worth sending without a wait: one full
    /// wave for one-line models on multi-slot servers when only background
    /// lines are queued, or one request otherwise (a seen line goes at once).
    fn one_request(&self, lines: impl IntoIterator<Item = usize>, has_seen: bool) -> bool {
        let min_lines = if !has_seen && self.lines == 1 && self.slots > 1 {
            self.slots
        } else {
            self.lines
        };
        let (mut count, mut chars) = (0, 0);
        for length in lines {
            count += 1;
            chars += length;
            if count >= min_lines || ((has_seen || self.lines > 1) && chars >= self.chars) {
                return true;
            }
        }
        false
    }
}

/// One line Auto fix will ask for.
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    /// The text as seen, or the extracted line queued for its area.
    pub text: String,
    /// The extracted line the screen monitor resolved a drawn text to.
    pub source: Option<String>,
    pub runtime_only: bool,
    /// The line the player saw, rather than one from its area.
    pub seen: bool,
    /// Where it was drawn, for the translator; on-screen lines only.
    pub shown: Option<shown::Shown>,
}

/// The counts the game page shows: "Auto fix: N queued · N fixed · N couldn't".
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub queued: usize,
    pub fixed: usize,
    pub couldnt: usize,
}

/// Lines Auto fix saw but did not ask, by reason code ([`super::plan::Skip`] and
/// the batch's own reasons). Never part of "couldn't".
pub(crate) type Skipped = BTreeMap<String, usize>;

/// The queue of one play session. Each line is offered once per session; a
/// line that failed is not asked again in the same session.
#[derive(Default)]
pub struct Queue {
    pub(super) offered: HashSet<String>,
    pub(super) pending: VecDeque<Item>,
    pub(super) in_flight: Vec<Item>,
    can_preempt: bool,
    preempt_for: Option<String>,
    /// Extracted lines a running Translate was asked to move forward.
    pub(super) handed: Vec<Item>,
    pub(super) since: Option<Instant>,
    pub(super) fixed: usize,
    pub(super) fixed_lines: Vec<String>,
    pub(super) couldnt: Vec<String>,
    /// Lines not asked this session, by reason.
    skipped: Skipped,
    /// Lines that left the queue: answered, failed or not needed.
    pub(super) done: usize,
    pub(super) screen_done: usize,
    screen_waiting: usize,
    screen_failures: HashSet<String>,
    /// Lines offered since the last [`Queue::take_added`], for the seen list.
    added: Vec<Item>,
    /// The size of the next batch.
    shape: Shape,
}

impl Queue {
    /// Offer one line. The line the player saw goes ahead of area lines
    /// queued earlier, and a seen line already waiting as part of an area
    /// moves up. Returns false when it was already offered (and, for a seen
    /// line, already seen).
    pub(crate) fn offer(&mut self, item: Item, now: Instant) -> bool {
        if !self.offered.insert(item.text.clone()) {
            let waiting = self
                .pending
                .iter()
                .position(|queued| queued.text == item.text && !queued.seen);
            match waiting.filter(|_| item.seen) {
                Some(at) => {
                    self.pending.remove(at);
                }
                None => return false,
            }
        }
        self.added.push(item.clone());
        if self.pending.is_empty() {
            self.since = Some(now);
        }
        if item.seen {
            if self.can_preempt && self.preempt_for.is_none() {
                self.preempt_for = Some(item.text.clone());
            }
            self.screen_waiting += 1;
            let at = self
                .pending
                .iter()
                .position(|queued| !queued.seen)
                .unwrap_or(self.pending.len());
            self.pending.insert(at, item);
        } else {
            self.pending.push_back(item);
        }
        true
    }

    /// Size the next batch for the translator's slots and request limits.
    pub fn set_shape(&mut self, shape: Shape) {
        self.shape = shape;
    }

    /// Whether a line the player saw on screen is waiting in `pending`.
    pub fn has_seen_waiting(&self) -> bool {
        self.pending.iter().any(|item| item.seen)
    }

    /// Request preemption at most once for this batch, when a newly offered
    /// sighting can take the place of an unstarted background request.
    pub fn should_preempt(&mut self) -> bool {
        if self.can_preempt && self.preempt_for.is_some() {
            self.can_preempt = false;
            return true;
        }
        false
    }

    /// One background job at a time. A backlog of one request's worth or
    /// more goes at once (background-only trickles on one-line multi-slot
    /// models coalesce to a full wave); a trickle waits [`SEEN_BATCH_WAIT`]
    /// when a line the player has seen is waiting, or [`BATCH_WAIT`] for
    /// background lines.
    pub(crate) fn ready(&self, now: Instant) -> bool {
        self.batch_at(now).is_some_and(|at| at <= now)
    }

    pub(super) fn batch_at(&self, now: Instant) -> Option<Instant> {
        if !self.in_flight.is_empty() || self.pending.is_empty() {
            return None;
        }
        let has_seen = self.has_seen_waiting();
        if !self.can_preempt && self.preempt_for.is_some()
            || self.shape.one_request(self.lengths(), has_seen)
        {
            return Some(now);
        }
        let wait = if has_seen {
            SEEN_BATCH_WAIT
        } else {
            BATCH_WAIT
        };
        self.since.map(|since| since + wait)
    }

    fn lengths(&self) -> impl Iterator<Item = usize> + '_ {
        self.pending.iter().map(|item| item.text.chars().count())
    }

    /// The next batch from the front of the queue (seen lines first): up to
    /// one request per server slot.
    pub fn take_batch(&mut self) -> Vec<Item> {
        if let Some(front) = self.preempt_for.take() {
            if let Some(at) = self.pending.iter().position(|item| item.text == front) {
                let item = self.pending.remove(at).expect("pending sighting");
                self.pending.push_front(item);
            }
        }
        let count = self.shape.take(self.lengths());
        self.in_flight = self.pending.drain(..count).collect();
        self.can_preempt = self.in_flight.iter().any(|item| !item.seen);
        // The rest of a queued area goes in the next round without a wait.
        self.since = (!self.pending.is_empty()).then(|| Instant::now() - BATCH_WAIT);
        self.in_flight.clone()
    }

    /// While Translate runs, its queue does the work: extracted lines move to
    /// the front of it. Runtime-only lines wait for Auto fix's own turn.
    pub fn hand_to_translate(&mut self) -> Vec<String> {
        let (extracted, runtime): (Vec<_>, Vec<_>) =
            self.pending.drain(..).partition(|item| !item.runtime_only);
        self.pending = runtime.into();
        if self.pending.is_empty() {
            self.since = None;
        }
        let texts = extracted
            .iter()
            .map(|item| item.source.clone().unwrap_or_else(|| item.text.clone()))
            .collect();
        self.handed.extend(extracted);
        texts
    }

    /// Translate ended: what it did not answer comes back to Auto fix, which
    /// counts lines the cache now answers as fixed without asking again.
    pub fn translate_ended(&mut self, now: Instant) {
        let handed = std::mem::take(&mut self.handed);
        if !handed.is_empty() && self.pending.is_empty() {
            self.since = Some(now - BATCH_WAIT);
        }
        for item in handed.into_iter().rev() {
            self.pending.push_front(item);
        }
    }

    /// The lines offered since the last call, for the seen list.
    pub(crate) fn take_added(&mut self) -> Vec<Item> {
        std::mem::take(&mut self.added)
    }

    /// Offer a line that failed earlier this session once more (after a
    /// model switch). False when it is already waiting.
    pub(crate) fn retry(&mut self, item: Item, now: Instant) -> bool {
        if self.is_waiting(&item.text) {
            return false;
        }
        self.offered.remove(&item.text);
        if let Some(at) = self.couldnt.iter().position(|text| *text == item.text) {
            self.couldnt.remove(at);
            self.done = self.done.saturating_sub(1);
            if self.screen_failures.remove(&item.text) {
                self.screen_done = self.screen_done.saturating_sub(1);
            }
        }
        self.offer(item, now)
    }

    /// Take a waiting line out of the queue: a longer step of it arrived.
    /// It stays offered, so it is not queued again. False when it is not
    /// waiting (a batch has it already).
    pub(crate) fn withdraw(&mut self, text: &str) -> bool {
        let Some(at) = self.pending.iter().position(|item| item.text == text) else {
            return false;
        };
        if self.pending.remove(at).is_some_and(|item| item.seen) {
            self.screen_waiting -= 1;
        }
        self.added.retain(|item| item.text != text);
        if self.preempt_for.as_deref() == Some(text) {
            self.preempt_for = None;
        }
        if self.pending.is_empty() {
            self.since = None;
        }
        true
    }

    fn is_waiting(&self, text: &str) -> bool {
        self.pending
            .iter()
            .chain(&self.in_flight)
            .chain(&self.handed)
            .any(|item| item.text == text)
    }

    /// The extracted lines a running Translate holds for Auto fix.
    pub fn handed(&self) -> &[Item] {
        &self.handed
    }

    /// Drop every waiting line ("Forget these lines"). A batch in flight
    /// still reports back.
    pub(crate) fn forget(&mut self) {
        for item in self.pending.drain(..).chain(self.handed.drain(..)) {
            self.screen_waiting -= usize::from(item.seen);
            self.offered.remove(&item.text);
        }
        self.since = None;
        self.preempt_for = None;
    }

    pub(crate) fn finish(&mut self, result: &BatchResult) {
        self.can_preempt = false;
        let deferred: HashSet<&str> = result.deferred.iter().map(String::as_str).collect();
        let mut returned = Vec::new();
        for item in self.in_flight.drain(..) {
            if deferred.contains(item.text.as_str()) {
                returned.push(item);
                continue;
            }
            self.done += 1;
            if item.seen {
                self.screen_done += 1;
                self.screen_waiting -= 1;
                if result.failed.contains(&item.text) {
                    self.screen_failures.insert(item.text.clone());
                }
            }
        }
        // Return unstarted items from a preempted round unchanged, keeping
        // newly seen lines ahead of deferred background items.
        if !returned.is_empty() {
            for item in returned.into_iter().rev() {
                if item.seen {
                    self.pending.push_front(item);
                } else {
                    let at = self
                        .pending
                        .iter()
                        .position(|queued| !queued.seen)
                        .unwrap_or(self.pending.len());
                    self.pending.insert(at, item);
                }
            }
            if self.since.is_none() {
                self.since = Some(Instant::now() - BATCH_WAIT);
            }
        }
        self.fixed += result.fixed.len();
        self.fixed_lines.extend(result.fixed.iter().cloned());
        self.couldnt.extend(result.failed.iter().cloned());
        self.skip_all(&result.skipped);
    }

    /// Count lines that are not asked.
    pub(crate) fn skip(&mut self, reason: &str) {
        *self.skipped.entry(reason.to_owned()).or_default() += 1;
    }

    fn skip_all(&mut self, skipped: &Skipped) {
        for (reason, count) in skipped {
            *self.skipped.entry(reason.clone()).or_default() += count;
        }
    }

    pub(crate) fn skipped(&self) -> &Skipped {
        &self.skipped
    }

    /// A batch that could not start goes back to the front of the queue.
    pub fn requeue(&mut self) {
        self.can_preempt = false;
        let lines = std::mem::take(&mut self.in_flight);
        if !lines.is_empty() && self.pending.is_empty() {
            self.since = Some(Instant::now());
        }
        for item in lines.into_iter().rev() {
            self.pending.push_front(item);
        }
    }

    /// A batch whose job failed outright: its lines stay unanswered.
    /// Returns them.
    pub(crate) fn abandon(&mut self) -> Vec<String> {
        self.can_preempt = false;
        for item in self.in_flight.iter().filter(|item| item.seen) {
            self.screen_done += 1;
            self.screen_waiting -= 1;
            self.screen_failures.insert(item.text.clone());
        }
        let lines: Vec<_> = self.in_flight.drain(..).map(|item| item.text).collect();
        self.done += lines.len();
        self.couldnt.extend(lines.iter().cloned());
        lines
    }

    pub fn counts(&self) -> Counts {
        Counts {
            queued: self.pending.len() + self.in_flight.len() + self.handed.len(),
            fixed: self.fixed,
            couldnt: self.couldnt.len(),
        }
    }
}
