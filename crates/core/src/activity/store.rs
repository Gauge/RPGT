//! Local session files and their index. Disk access runs on a worker in the GUI.

use super::{ActivityEvent, ActivityLog, Category, GameRef};
use crate::config;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc};

const VERSION: u64 = 1;
const DAY_MS: i64 = 86_400_000;

pub(super) fn now() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

#[derive(Clone, Copy)]
pub(super) struct Retention {
    pub days: i64,
    pub bytes: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SavedSession {
    pub id: String,
    pub started_at: i64,
    pub ended_at: Option<i64>,
    pub clean: bool,
    pub games: Vec<GameRef>,
    pub counts: BTreeMap<Category, u64>,
}

impl SavedSession {
    fn new(id: String, started_at: i64) -> Self {
        Self {
            id,
            started_at,
            ended_at: None,
            clean: false,
            games: Vec::new(),
            counts: BTreeMap::new(),
        }
    }

    fn record(&mut self, event: &ActivityEvent) {
        *self.counts.entry(event.kind.category()).or_default() += 1;
        if let Some(game) = &event.game {
            if !self.games.iter().any(|known| known.path == game.path) {
                self.games.push(game.clone());
            }
        }
    }

    pub fn label(&self) -> String {
        let date = chrono::DateTime::from_timestamp_millis(self.started_at)
            .map(|date| {
                date.with_timezone(&chrono::Local)
                    .format("%Y-%m-%d %H:%M:%S")
                    .to_string()
            })
            .unwrap_or_else(|| self.started_at.to_string());
        let games = self
            .games
            .iter()
            .map(|game| game.title.as_str())
            .collect::<Vec<_>>();
        let status = if self.clean {
            ""
        } else {
            " · ended unexpectedly"
        };
        if games.is_empty() {
            format!("{date}{status}")
        } else {
            format!("{date} · {}{status}", games.join(", "))
        }
    }
}

#[derive(Deserialize)]
struct Version {
    v: u64,
}

#[derive(Serialize, Deserialize)]
struct Index {
    v: u64,
    sessions: BTreeMap<String, SavedSession>,
}

impl Default for Index {
    fn default() -> Self {
        Self {
            v: VERSION,
            sessions: BTreeMap::new(),
        }
    }
}

#[derive(Default)]
pub struct Warnings {
    future_version: bool,
    damaged: bool,
}

impl Warnings {
    pub fn message(&self) -> Option<&'static str> {
        match (self.future_version, self.damaged) {
            (true, true) => {
                Some("Skipped saved Activity with an unsupported version or damaged records.")
            }
            (true, false) => Some("Skipped saved Activity with an unsupported version."),
            (false, true) => Some("Skipped damaged records in saved Activity."),
            (false, false) => None,
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Record<T> {
    v: u64,
    event: T,
}

pub struct Store {
    dir: PathBuf,
}

impl Store {
    pub fn new(app_dir: &Path) -> Self {
        Self {
            dir: app_dir.join("activity"),
        }
    }

    fn log_path(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.jsonl"))
    }

    fn lease_path(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.active"))
    }

    fn lock(&self) -> Result<File> {
        config::lock_file(&self.dir.join("index.lock"))
    }

    fn index(&self, warnings: &mut Warnings) -> Result<Index> {
        let bytes = match fs::read(self.dir.join("index.json")) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Index::default()),
            Err(error) => return Err(error).context("reading the Activity index"),
        };
        let version = serde_json::from_slice::<Version>(&bytes)?.v;
        if version != VERSION {
            warnings.future_version = true;
            return Ok(Index {
                v: version,
                ..Index::default()
            });
        }
        serde_json::from_slice(&bytes).context("reading the Activity index")
    }

    fn save_index(&self, index: &Index) -> Result<()> {
        // A new release may still need its index. Session files are independent.
        if index.v == VERSION {
            config::atomic_write(&self.dir.join("index.json"), &serde_json::to_vec(index)?)?;
        }
        Ok(())
    }

    fn files(&self) -> Result<BTreeMap<String, fs::Metadata>> {
        let mut files = BTreeMap::new();
        for entry in fs::read_dir(&self.dir)? {
            let entry = entry?;
            if !entry.file_type()?.is_file() {
                continue;
            }
            let name = entry.file_name();
            if let Some(id) = name.to_str().and_then(|name| name.strip_suffix(".jsonl")) {
                if started_at(id).is_some() {
                    files.insert(id.to_owned(), entry.metadata()?);
                }
            }
        }
        Ok(files)
    }

    fn active(&self, id: &str) -> Result<bool> {
        let path = self.lease_path(id);
        let lease = match OpenOptions::new().read(true).write(true).open(&path) {
            Ok(lease) => lease,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error.into()),
        };
        match lease.try_lock() {
            Ok(()) => {
                drop(lease);
                fs::remove_file(path)?;
                Ok(false)
            }
            Err(std::fs::TryLockError::WouldBlock) => Ok(true),
            Err(std::fs::TryLockError::Error(error)) => Err(error.into()),
        }
    }

    fn reconcile(
        &self,
        index: &mut Index,
        files: &BTreeMap<String, fs::Metadata>,
        warnings: &mut Warnings,
    ) -> Result<bool> {
        let before = index.sessions.len();
        index.sessions.retain(|id, _| files.contains_key(id));
        let mut changed = index.sessions.len() != before;
        for (id, metadata) in files {
            if index
                .sessions
                .get(id)
                .is_some_and(|session| session.ended_at.is_some())
                || self.active(id)?
            {
                continue;
            }
            let start = started_at(id).expect("validated session name");
            let mut session = SavedSession::new(id.clone(), start);
            let mut end = metadata.modified().map_or(start, |mtime| {
                chrono::DateTime::<chrono::Utc>::from(mtime).timestamp_millis()
            });
            self.read_events(id, warnings, |event| {
                end = end.max(event.time);
                session.record(&event);
                Ok(())
            })?;
            session.ended_at = Some(end.max(start));
            index.sessions.insert(id.clone(), session);
            changed = true;
        }
        Ok(changed)
    }

    pub fn list(&self, warnings: &mut Warnings) -> Result<Vec<SavedSession>> {
        if !self.dir.try_exists()? {
            return Ok(Vec::new());
        }
        let _lock = self.lock()?;
        let mut index = self.index(warnings)?;
        if self.reconcile(&mut index, &self.files()?, warnings)? {
            self.save_index(&index)?;
        }
        let mut sessions: Vec<_> = index
            .sessions
            .into_values()
            .filter(|session| session.ended_at.is_some())
            .collect();
        sessions.sort_by_key(|session| std::cmp::Reverse((session.started_at, session.id.clone())));
        Ok(sessions)
    }

    pub fn read_events(
        &self,
        id: &str,
        warnings: &mut Warnings,
        mut accept: impl FnMut(ActivityEvent) -> Result<()>,
    ) -> Result<()> {
        anyhow::ensure!(
            started_at(id).is_some(),
            "invalid Activity session ID: {id}"
        );
        let path = self.log_path(id);
        let mut reader = BufReader::new(
            File::open(&path)
                .with_context(|| format!("opening the Activity session {}", path.display()))?,
        );
        let mut line = Vec::new();
        while reader.read_until(b'\n', &mut line)? != 0 {
            // Only complete appends count when a writer is killed mid-record.
            if line.last() != Some(&b'\n') {
                warnings.damaged = true;
                break;
            }
            match serde_json::from_slice::<Record<Option<serde_json::Value>>>(&line) {
                Ok(Record {
                    v: VERSION,
                    event: Some(event),
                }) => {
                    // The tagged Activity enums use serde's buffered visitor.
                    // With arbitrary_precision, direct slice deserialization
                    // passes floats to it as maps. Value retains the numbers
                    // and emits the typed floats when decoding the event.
                    match serde_json::from_value(event) {
                        Ok(event) => accept(event)?,
                        Err(_) => warnings.damaged = true,
                    }
                }
                Ok(record) if record.v != VERSION => warnings.future_version = true,
                _ => warnings.damaged = true,
            }
            line.clear();
        }
        Ok(())
    }

    fn prune(
        &self,
        index: &mut Index,
        files: &BTreeMap<String, fs::Metadata>,
        retention: Retention,
    ) -> Result<()> {
        let cutoff = now().saturating_sub(retention.days.saturating_mul(DAY_MS));
        let mut total: u64 = files.values().map(fs::Metadata::len).sum();
        let mut ended: Vec<_> = index
            .sessions
            .values()
            .filter(|session| session.ended_at.is_some())
            .map(|session| (session.started_at, session.id.clone()))
            .collect();
        ended.sort_unstable();
        for (start, id) in ended {
            if start >= cutoff && total <= retention.bytes {
                break;
            }
            if let Some(file) = files.get(&id) {
                fs::remove_file(self.log_path(&id))?;
                total -= file.len();
            }
            index.sessions.remove(&id);
        }
        Ok(())
    }

    fn open(
        &self,
        start: i64,
        retention: Retention,
        warnings: &mut Warnings,
    ) -> Result<ActiveSession> {
        fs::create_dir_all(&self.dir)?;
        let _lock = self.lock()?;
        let mut index = self.index(warnings)?;
        let files = self.files()?;
        self.reconcile(&mut index, &files, warnings)?;
        // Leave retention to the newer version if its index is present.
        if index.v == VERSION {
            self.prune(&mut index, &files, retention)?;
        }
        let mut start = start;
        let mut id = format!("{start}-{}", std::process::id());
        while self.log_path(&id).try_exists()? || self.lease_path(&id).try_exists()? {
            start += 1;
            id = format!("{start}-{}", std::process::id());
        }
        let file = OpenOptions::new()
            .append(true)
            .create_new(true)
            .open(self.log_path(&id))?;
        let lease = config::lock_file(&self.lease_path(&id))?;
        let summary = SavedSession::new(id.clone(), start);
        index.sessions.insert(id, summary.clone());
        let active = ActiveSession {
            summary,
            file,
            lease,
        };
        self.save_index(&index)?;
        Ok(active)
    }

    fn close(
        &self,
        active: ActiveSession,
        retention: Option<Retention>,
        clean: bool,
        warnings: &mut Warnings,
    ) -> Result<()> {
        let _lock = self.lock()?;
        let ActiveSession {
            mut summary,
            file,
            lease,
        } = active;
        drop(file);
        drop(lease);
        fs::remove_file(self.lease_path(&summary.id))?;
        summary.clean = clean;
        summary.ended_at = Some(now().max(summary.started_at));
        let mut index = self.index(warnings)?;
        index.sessions.insert(summary.id.clone(), summary);
        if let Some(retention) = retention.filter(|_| index.v == VERSION) {
            self.prune(&mut index, &self.files()?, retention)?;
        }
        self.save_index(&index)
    }

    fn delete(&self, active: &mut Option<ActiveSession>) -> Result<()> {
        if !self.dir.try_exists()? {
            return Ok(());
        }
        let _lock = self.lock()?;
        let files = self.files()?;
        for id in files.keys() {
            if active.as_ref().is_none_or(|own| own.summary.id != *id) && self.active(id)? {
                anyhow::bail!(
                    "Close the other RPGT session that is saving Activity and try again."
                );
            }
        }
        if let Some(own) = active.take() {
            let lease = self.lease_path(&own.summary.id);
            drop(own);
            fs::remove_file(lease)?;
        }
        for id in files.keys() {
            fs::remove_file(self.log_path(id))?;
        }
        // An interrupted atomic index replacement may leave a temporary
        // copy containing game titles. A writer holding index.lock can't
        // leave an in-progress replacement here.
        for entry in fs::read_dir(&self.dir)? {
            let entry = entry?;
            if entry
                .file_name()
                .to_string_lossy()
                .starts_with("index.json.tmp-")
                && entry.file_type()?.is_file()
            {
                fs::remove_file(entry.path())?;
            }
        }
        match fs::remove_file(self.dir.join("index.json")) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.into()),
        }
    }
}

fn started_at(id: &str) -> Option<i64> {
    let (start, pid) = id.split_once('-')?;
    let start = start.parse::<i64>().ok()?;
    let pid = pid.parse::<u32>().ok()?;
    (start >= 0 && format!("{start}-{pid}") == id).then_some(start)
}

struct ActiveSession {
    summary: SavedSession,
    file: File,
    // Lock a separate file so Windows file locks don't interfere with the log.
    lease: File,
}

impl ActiveSession {
    fn append(&mut self, event: &ActivityEvent) -> Result<()> {
        let mut line = serde_json::to_vec(&Record { v: VERSION, event })?;
        line.push(b'\n');
        self.file.write_all(&line)?;
        self.file.flush()?;
        self.summary.record(event);
        Ok(())
    }
}

pub(super) enum WriteCommand {
    Event(Arc<ActivityEvent>),
    Keep(bool),
    UncleanExit,
    Delete(mpsc::Sender<Result<(), String>>),
}

pub(super) fn write_session(
    store: Store,
    start: i64,
    retention: Retention,
    mut keep: bool,
    rx: mpsc::Receiver<WriteCommand>,
    log: &ActivityLog,
) {
    let mut active = None;
    let mut clean = true;
    let mut warnings = Warnings::default();
    if keep {
        match store.open(start, retention, &mut warnings) {
            Ok(session) => active = Some(session),
            Err(error) => {
                keep = false;
                log.storage_problem(&error);
            }
        }
    }
    let mut reported_warning = false;
    for command in rx {
        if !reported_warning {
            if let Some(warning) = warnings.message() {
                log.storage_notice(warning, "Open an available session from the Activity menu.");
                reported_warning = true;
            }
        }
        let result = match command {
            WriteCommand::UncleanExit => {
                clean = false;
                Ok(())
            }
            WriteCommand::Keep(enabled) => {
                keep = enabled;
                match active.take_if(|_| !enabled) {
                    // Switching off only finalizes the current file.
                    Some(session) => store.close(session, None, clean, &mut warnings),
                    None => Ok(()),
                }
            }
            WriteCommand::Delete(reply) => {
                let result = store
                    .delete(&mut active)
                    .map_err(|error| format!("{error:#}"));
                // The settings panel can go away while deletion finishes.
                let _ = reply.send(result);
                Ok(())
            }
            WriteCommand::Event(event) if keep => {
                let session = match active.as_mut() {
                    Some(session) => Ok(session),
                    None => store.open(now(), retention, &mut warnings).map(|session| {
                        clean = true;
                        active.insert(session)
                    }),
                };
                session.and_then(|session| session.append(&event))
            }
            WriteCommand::Event(_) => Ok(()),
        };
        if let Err(error) = result {
            clean = false;
            keep = false;
            log.storage_problem(&error);
        }
    }
    if let Some(session) = active {
        if let Err(error) = store.close(session, keep.then_some(retention), clean, &mut warnings) {
            log.storage_problem(&error);
        }
    }
    if !reported_warning {
        if let Some(warning) = warnings.message() {
            log.storage_notice(warning, "Open an available session from the Activity menu.");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::activity::{ActivityKind, AppEvent, Cursor};
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    const KEEP: Retention = Retention {
        days: 30,
        bytes: u64::MAX,
    };

    struct Home(PathBuf);

    impl Home {
        fn new(name: &str) -> Self {
            let path = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
                .join("target/activity-fixtures")
                .join(format!("{name}-{}", std::process::id()));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Home {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    fn event(port: u16) -> ActivityKind {
        ActivityKind::App(AppEvent::ServerStopped { port })
    }

    fn saved(store: &Store, start: i64) -> (String, u64) {
        let mut warnings = Warnings::default();
        let mut session = store.open(start, KEEP, &mut warnings).unwrap();
        session
            .append(&ActivityEvent {
                time: start,
                game: None,
                working_copy: None,
                kind: event(8181),
            })
            .unwrap();
        let id = session.summary.id.clone();
        let size = session.file.metadata().unwrap().len();
        store.close(session, None, true, &mut warnings).unwrap();
        (id, size)
    }

    fn ports(store: &Store, id: &str, warnings: &mut Warnings) -> Vec<u16> {
        let mut ports = Vec::new();
        store
            .read_events(id, warnings, |row| {
                let ActivityKind::App(AppEvent::ServerStopped { port }) = row.kind else {
                    panic!("unexpected event: {row}");
                };
                ports.push(port);
                Ok(())
            })
            .unwrap();
        ports
    }

    #[test]
    fn a_retired_local_patch_record_reads_cleanly_and_renders() {
        let home = Home::new("retired-patches");
        let store = Store::new(&home.0);
        let (id, _) = saved(&store, 1_764_000_000_000);
        // A record as 1.1.0 wrote it on Play.
        let legacy = r#"{"v":1,"event":{"time":1764000000500,"game":{"title":"Sample","path":"/games/Sample"},"kind":{"type":"app","event":{"action":"local_patches_installed","operation":"Play","files":["Fix.js"]}}}}"#;
        let mut file = fs::OpenOptions::new()
            .append(true)
            .open(store.log_path(&id))
            .unwrap();
        writeln!(file, "{legacy}").unwrap();
        drop(file);

        let mut warnings = Warnings::default();
        let mut rows = Vec::new();
        store
            .read_events(&id, &mut warnings, |row| {
                rows.push(row);
                Ok(())
            })
            .unwrap();
        assert_eq!(warnings.message(), None);
        assert_eq!(rows.len(), 2);
        assert_eq!(
            rows[1].kind,
            ActivityKind::App(AppEvent::RetiredPatchesInstalled {})
        );
        assert_eq!(
            rows[1].kind.to_string(),
            "Local patches installed (no longer supported)"
        );
        assert!(rows[1].to_string().contains("Local patches installed"));

        // Listing the sessions reads every record too.
        let mut warnings = Warnings::default();
        fs::remove_file(store.dir.join("index.json")).unwrap();
        assert_eq!(store.list(&mut warnings).unwrap().len(), 1);
        assert_eq!(warnings.message(), None);
    }

    #[test]
    fn crash_recovers_every_flushed_event() {
        const CRASH_HOME: &str = "RPGMRT_W40_CRASH_HOME";
        if let Some(home) = std::env::var_os(CRASH_HOME) {
            let log = Arc::new(ActivityLog::new(32));
            let _writer = log
                .start_writer(Path::new(&home), now(), KEEP, true)
                .unwrap();
            for port in 8100..8108 {
                log.push(None, event(port));
            }
            // The parent kills the process with the writer still alive.
            std::thread::park_timeout(Duration::from_secs(60));
            return;
        }

        let home = Home::new("crash");
        let store = Store::new(&home.0);
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "--test-threads=1",
                "activity::store::tests::crash_recovers_every_flushed_event",
            ])
            .env(CRASH_HOME, &home.0)
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(45);
        let mut observed = false;
        while Instant::now() < deadline {
            if let Ok(files) = store.files() {
                if let Some((id, _)) = files.first_key_value() {
                    if ports(&store, id, &mut Warnings::default()).last() == Some(&8107) {
                        observed = true;
                        break;
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        child.kill().unwrap();
        assert!(!child.wait().unwrap().success());
        assert!(
            observed,
            "writer never flushed the last event before shutdown"
        );
        let mut warnings = Warnings::default();
        let list = store.list(&mut warnings).unwrap();
        let [session] = list.as_slice() else {
            panic!("expected one interrupted session");
        };
        assert!(!session.clean);
        assert!(session.ended_at.unwrap() >= session.started_at);
        assert!(session.label().contains("ended unexpectedly"));
        assert_eq!(session.counts[&Category::App], 8);
        assert_eq!(
            ports(&store, &session.id, &mut warnings),
            (8100..8108).collect::<Vec<_>>()
        );
        assert_eq!(warnings.message(), None);
        assert!(!store.lease_path(&session.id).exists());
    }

    #[test]
    fn unwinding_counts_as_an_unexpected_exit() {
        let home = Home::new("unwind");
        let outcome = std::panic::catch_unwind(|| {
            let log = Arc::new(ActivityLog::new(32));
            let _writer = log.start_writer(&home.0, now(), KEEP, true).unwrap();
            log.push(None, event(8100));
            panic!("synthetic application panic");
        });
        assert!(outcome.is_err());
        let store = Store::new(&home.0);
        let mut warnings = Warnings::default();
        let sessions = store.list(&mut warnings).unwrap();
        assert_eq!(sessions.len(), 1);
        assert!(!sessions[0].clean);
        assert_eq!(ports(&store, &sessions[0].id, &mut warnings), [8100]);
    }

    #[test]
    fn pruning_by_age_and_size_preserves_the_newest_sessions() {
        let home = Home::new("retention");
        let store = Store::new(&home.0);
        let start = now();
        let (expired, _) = saved(&store, start - 40 * DAY_MS);
        let (older, _) = saved(&store, start - 10 * DAY_MS);
        let newer = saved(&store, start - DAY_MS);
        let mut warnings = Warnings::default();
        let active = store.open(start, KEEP, &mut warnings).unwrap();
        assert!(!store.log_path(&expired).exists());
        assert!(store.log_path(&older).exists());

        let limited = Retention {
            bytes: newer.1,
            ..KEEP
        };
        let concurrent = store.open(start, limited, &mut warnings).unwrap();
        assert!(!store.log_path(&older).exists());
        assert!(store.log_path(&newer.0).exists());
        assert!(store.log_path(&active.summary.id).exists());
        assert_eq!(store.list(&mut warnings).unwrap()[0].id, newer.0);
        store.close(active, None, true, &mut warnings).unwrap();
        store
            .close(concurrent, Some(limited), true, &mut warnings)
            .unwrap();
        assert_eq!(store.list(&mut warnings).unwrap().len(), 3);
    }

    #[test]
    fn switching_off_writes_nothing_new_and_preserves_saved_history() {
        let home = Home::new("disabled");
        let store = Store::new(&home.0);
        let log = Arc::new(ActivityLog::new(32));
        let writer = log.start_writer(&home.0, now(), KEEP, false).unwrap();
        log.push(None, event(8080));
        drop(writer);
        assert_eq!(log.poll(Cursor::default(), 32).events.len(), 1);
        assert!(!store.dir.exists());

        let (old, _) = saved(&store, now() - DAY_MS);
        let index_before = fs::read(store.dir.join("index.json")).unwrap();
        let log = Arc::new(ActivityLog::new(32));
        let writer = log.start_writer(&home.0, now(), KEEP, false).unwrap();
        log.push(None, event(8080));
        drop(writer);
        assert_eq!(
            fs::read(store.dir.join("index.json")).unwrap(),
            index_before
        );
        assert_eq!(store.files().unwrap().len(), 1);
        let writer = log.start_writer(&home.0, now(), KEEP, true).unwrap();
        log.push(None, event(8081));
        log.keep_between_sessions(false);
        log.push(None, event(8082));
        drop(writer);
        let sessions = store.list(&mut Warnings::default()).unwrap();
        assert_eq!(sessions.len(), 2);
        assert_eq!(sessions[1].id, old);
        assert_eq!(
            ports(&store, &sessions[0].id, &mut Warnings::default()),
            [8081]
        );
    }

    #[test]
    fn deletion_clears_the_saved_history_and_future_events_start_a_new_file() {
        let home = Home::new("delete");
        let store = Store::new(&home.0);
        let (old, _) = saved(&store, now() - DAY_MS);
        let abandoned_index = store.dir.join("index.json.tmp-123-0");
        fs::copy(store.dir.join("index.json"), &abandoned_index).unwrap();
        let log = Arc::new(ActivityLog::new(32));
        let writer = log.start_writer(&home.0, now(), KEEP, true).unwrap();
        log.push(None, event(8081));
        log.delete_saved()
            .unwrap()
            .recv_timeout(Duration::from_secs(10))
            .unwrap()
            .unwrap();
        assert!(!store.log_path(&old).exists());
        assert!(!abandoned_index.exists());
        assert!(store.files().unwrap().is_empty());
        log.push(None, event(8082));
        drop(writer);
        let mut warnings = Warnings::default();
        let sessions = store.list(&mut warnings).unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(ports(&store, &sessions[0].id, &mut warnings), [8082]);
        assert_eq!(log.poll(Cursor::default(), 32).events.len(), 2);
    }

    #[test]
    fn future_records_are_skipped_and_the_future_index_is_preserved() {
        let home = Home::new("future");
        let store = Store::new(&home.0);
        let (id, _) = saved(&store, now());
        let mut file = OpenOptions::new()
            .append(true)
            .open(store.log_path(&id))
            .unwrap();
        writeln!(file, r#"{{"v":2,"unknown":[42]}}"#).unwrap();
        writeln!(file, r#"{{"v":3,"event":null}}"#).unwrap();
        drop(file);
        let index_path = store.dir.join("index.json");
        let future_index = br#"{"v":2,"future":"preserve"}"#;
        fs::write(&index_path, future_index).unwrap();
        let mut warnings = Warnings::default();
        assert_eq!(store.list(&mut warnings).unwrap().len(), 1);
        assert_eq!(ports(&store, &id, &mut warnings), [8181]);
        assert_eq!(fs::read(index_path).unwrap(), future_index);
        assert_eq!(
            warnings.message(),
            Some("Skipped saved Activity with an unsupported version.")
        );
    }
}
