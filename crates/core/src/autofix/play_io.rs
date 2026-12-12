//! Off-thread reads of play events and writes to the play issue log.

use super::{play_events, FixSighting};
use crate::diagnostics::PlayIssues;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::JoinHandle;

enum Request {
    Read,
    RuntimeOnly(Box<FixSighting>),
    NotRedrawn(String, String, Option<usize>),
}

type Events = (Vec<play_events::Event>, Option<(usize, String)>);

pub(super) struct PlayIo {
    requests: Option<Sender<Request>>,
    events: Receiver<Vec<play_events::Event>>,
    places: Receiver<(usize, String)>,
    errors: Receiver<String>,
    reading: bool,
    pub(super) has_issues: bool,
    worker: Option<JoinHandle<()>>,
}

impl PlayIo {
    pub(super) fn start(
        mut feed: play_events::Feed,
        mut issues: Option<PlayIssues>,
        original: PathBuf,
        source: String,
        target: String,
    ) -> Self {
        let has_issues = issues.is_some();
        let (requests, work) = mpsc::channel();
        let (events, rows) = mpsc::channel();
        let (names, map_places) = mpsc::channel();
        let (errors, problems) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let mut places = HashMap::new();
            while let Ok(request) = work.recv() {
                let result = match request {
                    Request::Read => {
                        let rows = feed.read();
                        let latest = rows.iter().rev().find_map(|event| {
                            if let play_events::Event::Map(id) = event {
                                Some(*id)
                            } else {
                                None
                            }
                        });
                        let _ = events.send(rows);
                        if let Some(id) = latest {
                            let place = places
                                .entry(id)
                                .or_insert_with(|| map_place(&original, &source, &target, id));
                            if let Some(name) = place {
                                let _ = names.send((id, name.clone()));
                            }
                        }
                        continue;
                    }
                    Request::RuntimeOnly(sighting) => {
                        issues.as_mut().map(|issues| issues.runtime_only(&sighting))
                    }
                    Request::NotRedrawn(text, draw, map) => issues
                        .as_mut()
                        .map(|issues| issues.not_redrawn(&text, &draw, map)),
                };
                if let Some(Err(error)) = result {
                    issues = None;
                    let _ = errors.send(format!(
                        "Auto fix: could not write the issue log: {error:#}"
                    ));
                }
            }
        });
        Self {
            requests: Some(requests),
            events: rows,
            places: map_places,
            errors: problems,
            reading: false,
            has_issues,
            worker: Some(worker),
        }
    }

    pub(super) fn poll(&mut self, log: &mut dyn FnMut(&str)) -> Events {
        for error in self.errors.try_iter() {
            self.has_issues = false;
            log(&error);
        }
        let events = self.events.try_recv().ok();
        if events.is_some() {
            self.reading = false;
        }
        if !self.reading {
            self.send(Request::Read);
            self.reading = true;
        }
        (events.unwrap_or_default(), self.places.try_iter().last())
    }

    /// Consume any outstanding poll and read the remaining complete rows
    /// once more after monitoring stops.
    pub(super) fn read_final(&mut self, log: &mut dyn FnMut(&str)) -> Events {
        let (mut events, place) = self.poll(log);
        if let Ok(rows) = self.events.recv() {
            events.extend(rows);
        }
        self.send(Request::Read);
        if let Ok(rows) = self.events.recv() {
            events.extend(rows);
        }
        self.reading = false;
        (events, self.places.try_iter().last().or(place))
    }

    pub(super) fn runtime_only(&self, sighting: &FixSighting) {
        if self.has_issues {
            self.send(Request::RuntimeOnly(Box::new(sighting.clone())));
        }
    }

    pub(super) fn not_redrawn(&self, text: &str, draw: &str, map: Option<usize>) {
        if self.has_issues {
            self.send(Request::NotRedrawn(text.to_owned(), draw.to_owned(), map));
        }
    }

    fn send(&self, request: Request) {
        if let Some(tx) = &self.requests {
            let _ = tx.send(request);
        }
    }

    pub(super) fn finish(self, copy: &Path, translating: bool) {
        drop(self);
        play_events::release(copy, translating);
    }
}

impl Drop for PlayIo {
    fn drop(&mut self) {
        drop(self.requests.take());
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// Keep the mismatch reader with the session so even a slow file read
/// releases the working copy before close is acknowledged.
#[derive(Default)]
pub(super) struct MismatchReader {
    checked_at: Option<std::time::Instant>,
    work: Option<JoinHandle<anyhow::Result<usize>>>,
}

impl MismatchReader {
    pub(super) fn poll(
        &mut self,
        game: &Path,
        copy: &Path,
        now: std::time::Instant,
        log: &mut dyn FnMut(&str),
    ) {
        if self.work.as_ref().is_some_and(JoinHandle::is_finished) {
            self.finish(log);
        }
        if self.work.is_none()
            && self.checked_at.is_none_or(|at| {
                now.saturating_duration_since(at) >= std::time::Duration::from_secs(5)
            })
        {
            self.checked_at = Some(now);
            let (game, copy) = (game.to_owned(), copy.to_owned());
            match std::thread::Builder::new()
                .name("issue log reader".into())
                .spawn(move || {
                    crate::engine::mvmz::translation_file::report_mismatches(&game, &copy)
                }) {
                Ok(work) => self.work = Some(work),
                Err(error) => log(&format!(
                    "Auto fix: could not start the issue log reader: {error}"
                )),
            }
        }
    }

    pub(super) fn finish(&mut self, log: &mut dyn FnMut(&str)) {
        if let Some(work) = self.work.take() {
            match work.join() {
                Ok(Ok(_)) => {}
                Ok(Err(error)) => log(&format!(
                    "Auto fix: could not write the issue log: {error:#}"
                )),
                Err(_) => log("Auto fix: the issue log reader stopped unexpectedly"),
            }
        }
    }
}

impl Drop for MismatchReader {
    fn drop(&mut self) {
        self.finish(&mut |line| eprintln!("{line}"));
    }
}

fn map_place(original: &Path, source: &str, target: &str, id: usize) -> Option<String> {
    let game = crate::detect::Game::detect(original.to_str()?).ok()?;
    let name = crate::engine::mvmz::play_order::map_place(&game, id)?;
    let translated = crate::cache::TranslationCache::for_game(original, source, target)
        .ok()
        .and_then(|cache| cache.get(&name).map(str::to_owned));
    Some(translated.unwrap_or(name))
}
