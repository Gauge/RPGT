//! Product diagnostic runs and their shareable tier-one reports.

mod batch;
mod compare;
mod explain;
mod issues;
mod lookahead;
mod marker;
mod report;
mod run;
mod runlog;
#[cfg(test)]
pub(crate) use issues::Issue;

/// Size cap for `diagnostics/play/<game>/issues.jsonl` before rotating to
/// `issues.jsonl.1` (replacing an older `.1`).
const MAX_PLAY_ISSUES_BYTES: u64 = 4 * 1024 * 1024;

type PlayIssueKey = (
    String,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
);

/// The local issue log of play sessions: runtime-only lines Auto fix caught
/// during play, in the `issues.jsonl` schema of a diagnostics run. Like that log,
/// it holds game text and stays in the local app home.
pub(crate) struct PlayIssues {
    path: std::path::PathBuf,
    plugins: issues::PluginIds,
    run: String,
    written: usize,
    seen: std::collections::HashSet<PlayIssueKey>,
    cap: u64,
}

impl PlayIssues {
    /// `diagnostics/play/<game key>/issues.jsonl`, appended to by each session.
    pub(crate) fn for_game(
        original: &std::path::Path,
        copy: &std::path::Path,
    ) -> anyhow::Result<Self> {
        let game = crate::detect::Game::detect(&copy.to_string_lossy())?;
        let path = crate::game_store::play_issues(original)?;
        std::fs::create_dir_all(path.parent().expect("issue log has a parent"))?;
        Ok(Self {
            path,
            plugins: issues::PluginIds::new(&game.path.join(&game.js_base).join("plugins")),
            run: format!("play-{}", chrono::Utc::now().format("%Y%m%d-%H%M%S")),
            written: 0,
            seen: std::collections::HashSet::new(),
            cap: MAX_PLAY_ISSUES_BYTES,
        })
    }

    pub(crate) fn runtime_only(
        &mut self,
        sighting: &crate::observe::FixSighting,
    ) -> anyhow::Result<()> {
        let issue = issues::runtime_only(&mut self.plugins, sighting, &self.run, self.written);
        self.append(&issue)
    }

    /// An answer arrived while its text was on screen, and the plugin could
    /// not redraw that draw. It shows at the next draw.
    pub(crate) fn not_redrawn(
        &mut self,
        text: &str,
        draw: &str,
        map: Option<usize>,
    ) -> anyhow::Result<()> {
        let issue = issues::not_redrawn(text, draw, map, &self.run, self.written);
        self.append(&issue)
    }

    /// A translation-file operation skipped because the original changed.
    pub(crate) fn load_time_mismatch(
        &mut self,
        file: &str,
        at: &str,
        op: &str,
        live: bool,
    ) -> anyhow::Result<()> {
        let issue = issues::load_time_mismatch(file, at, op, live, &self.run, self.written);
        self.append(&issue)
    }

    /// Draw-time mode: an original with different answers by location.
    pub(crate) fn draw_time_ambiguous(
        &mut self,
        file: &str,
        at: &str,
        answers: u64,
        locations: u64,
    ) -> anyhow::Result<()> {
        let issue =
            issues::draw_time_ambiguous(file, at, answers, locations, &self.run, self.written);
        self.append(&issue)
    }

    /// The game wrote into a file the copy shared with the original.
    pub(crate) fn written_through_link(&mut self, file: &str) -> anyhow::Result<()> {
        let issue = issues::written_through_link(file, &self.run, self.written);
        self.append(&issue)
    }

    fn rotated_path(&self) -> PathBuf {
        let mut os = self.path.as_os_str().to_os_string();
        os.push(".1");
        PathBuf::from(os)
    }

    fn append(&mut self, issue: &issues::Issue) -> anyhow::Result<()> {
        let key: PlayIssueKey = (
            issue.kind.clone(),
            issue.location.clone(),
            issue.text.source.clone(),
            issue.text.shown.clone(),
            issue.seen.draw.clone(),
        );
        if !self.seen.insert(key) {
            return Ok(());
        }
        let mut record = serde_json::to_value(issue)?;
        record["v"] = issues::VERSION.into();
        let mut line = serde_json::to_vec(&record)?;
        line.push(b'\n');
        let current = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        if current > 0 && current.saturating_add(line.len() as u64) > self.cap {
            match std::fs::rename(&self.path, self.rotated_path()) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => {
                    // On Windows, another reader may briefly hold the file;
                    // keep appending rather than losing the issue.
                }
            }
        }
        crate::game_store::append_jsonl(&self.path, &line)?;
        self.written += 1;
        Ok(())
    }
}

pub(crate) use issues::Seen;

use crate::config::Settings;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;

/// The default run length.
pub const MINUTES: u64 = 20;

/// How the disposable copy's text is prepared.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// Translate the copy with the localhost marker translator.
    Marker,
    /// The user's translated copy (today's behaviour).
    Real,
}

impl Mode {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Marker => "marker",
            Self::Real => "real",
        }
    }
}

/// How the explorer moves through the game.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Driver {
    /// Play from New Game with the engine's own controls for the whole run.
    Play,
    /// The content sweep only: every map and event forced in turn.
    Sweep,
    /// The 1.0 default: the first half of the run plays in
    /// context, then the sweep covers the maps play never reached for breadth.
    #[serde(rename = "play-then-sweep")]
    #[default]
    PlayThenSweep,
}

impl Driver {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Play => "play",
            Self::Sweep => "sweep",
            Self::PlayThenSweep => "play-then-sweep",
        }
    }

    /// The driver's own play phase: play runs, and the sweep may follow it.
    pub(crate) fn plays(self) -> bool {
        !matches!(self, Self::Sweep)
    }

    /// The share of the run the player gets before the sweep takes the rest.
    pub(crate) fn play_share(self) -> f64 {
        match self {
            Self::Play => 1.0,
            Self::PlayThenSweep => 0.5,
            Self::Sweep => 0.0,
        }
    }

    /// Whether the out-of-context sweep follows the playthrough.
    pub(crate) fn sweeps_after(self) -> bool {
        self == Self::PlayThenSweep
    }

    pub(crate) fn parse(name: &str) -> anyhow::Result<Self> {
        match name {
            "play" => Ok(Self::Play),
            "sweep" => Ok(Self::Sweep),
            "play-then-sweep" => Ok(Self::PlayThenSweep),
            other => anyhow::bail!("Unknown driver {other}: use play, sweep or play-then-sweep."),
        }
    }
}

/// One map to replay, for a repro run.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Focus {
    pub map: Option<u64>,
    pub repro_of: String,
}

#[derive(Clone, Debug)]
pub struct RunOptions {
    pub mode: Mode,
    pub minutes: u64,
    pub seed: u32,
    pub driver: Driver,
    pub focus: Option<Focus>,
}

impl Default for RunOptions {
    /// The GUI's run: the real translation, the default length.
    fn default() -> Self {
        Self {
            mode: Mode::Real,
            minutes: MINUTES,
            seed: 1,
            driver: Driver::default(),
            focus: None,
        }
    }
}
/// The report status of a run whose game never reached a scene.
pub const FAILED_TO_START: &str = "failed-to-start";
const DETAIL_LINES: usize = 20;

/// The last error-looking lines of a game's or launcher's output, for the
/// local result only; the shareable report never carries them.
pub(crate) fn error_lines(text: &str) -> Vec<String> {
    static ERROR: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(
            r#"(?i)error|err:|fail|fatal|traceback|exception|cannot|can't|could not|not found|no such|denied|read-only|refused|unhandled|abort|panic|segmentation|^\s*File ""#,
        )
        .expect("fixed error-line pattern")
    });
    // Headless Gamescope's own startup chatter is present in every run.
    static NOISE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?i)^\W*warning\b|keysym|xkbcomp|pipewire|wayland events")
            .expect("fixed noise pattern")
    });
    static ANSI: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"\x1b\[[0-9;?]*[A-Za-z]").expect("fixed escape pattern")
    });
    let lines: Vec<String> = text
        .lines()
        .map(|line| {
            ANSI.replace_all(line, "")
                .chars()
                .filter(|c| !c.is_control() || *c == '\t')
                .take(300)
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .filter(|line| !line.trim().is_empty() && !NOISE.is_match(line))
        .collect();
    let errors: Vec<_> = lines.iter().filter(|line| ERROR.is_match(line)).collect();
    let chosen: Vec<_> = if errors.is_empty() {
        lines.iter().collect()
    } else {
        errors
    };
    chosen[chosen.len().saturating_sub(DETAIL_LINES)..]
        .iter()
        .map(|line| (*line).clone())
        .collect()
}

pub fn disabled_reason(engine: crate::engine::EngineKind) -> Option<&'static str> {
    if !engine.caps().observer {
        return Some("Diagnostics support RPG Maker MV and MZ games.");
    }
    crate::platform::diagnostic::disabled_reason()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Stage {
    Preparing,
    Copying { done: u64, total: u64 },
    Starting,
    DriverStarted,
    Menus { done: u64, total: u64 },
    Playing { done: u64, total: u64 },
    Maps { done: u64, total: u64 },
    Battles { done: u64, total: u64 },
    Writing,
}

impl Stage {
    pub(crate) fn from_event(event: &Value) -> Option<Self> {
        if event["kind"] == "explore-start" {
            return Some(Self::DriverStarted);
        }
        if event["kind"] != "explore-progress" {
            return None;
        }
        let context = &event["context"];
        let total = context["total"].as_u64()?;
        let done = context["done"].as_u64()?.min(total);
        match event["message"].as_str()? {
            "menus" => Some(Self::Menus { done, total }),
            "playing" => Some(Self::Playing { done, total }),
            "maps" => Some(Self::Maps { done, total }),
            "battles" => Some(Self::Battles { done, total }),
            _ => None,
        }
    }

    pub fn label(self) -> String {
        match self {
            Self::Preparing | Self::Copying { .. } => "Preparing the copy".into(),
            Self::Starting | Self::DriverStarted => "Starting".into(),
            Self::Menus { .. } => "Opening the menus".into(),
            Self::Playing { done, total } => format!("Maps reached in play {done} of {total}"),
            Self::Maps { done, total } => format!("Maps swept {done} of {total}"),
            Self::Battles { .. } => "Battles".into(),
            Self::Writing => "Writing the report".into(),
        }
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct GameRun {
    pub events: Vec<Value>,
    pub status: String,
    /// Error lines from a game that did not start; local only.
    #[serde(default)]
    pub detail: Vec<String>,
}

#[derive(Serialize, Deserialize)]
enum ExplorerMessage {
    Progress(Stage),
    Finished(GameRun),
}

#[derive(Clone, Debug)]
pub struct Finished {
    pub path: PathBuf,
    pub crashes: usize,
    pub missed: usize,
    pub overflow: u64,
    pub partial: bool,
    pub status: String,
    /// The reason a run did not start, shown in the GUI and CLI only.
    pub detail: Vec<String>,
    /// Why a run ended early, then key details; local only.
    pub reasons: Vec<String>,
    /// How far the run got, such as menus done and maps swept; local only.
    pub reached: Option<String>,
}

impl Finished {
    pub fn not_started(&self) -> bool {
        matches!(self.status.as_str(), FAILED_TO_START | "boot-timeout")
    }

    pub fn headline(&self) -> &'static str {
        match self.status.as_str() {
            FAILED_TO_START => "Diagnostics failed: the game did not start",
            "boot-timeout" => "Diagnostics failed: the game did not reach its title screen",
            _ if self.partial => "Partial diagnostic report",
            _ => "Diagnostics complete",
        }
    }

    pub fn summary(&self) -> String {
        if self.not_started() {
            let mut text = self.headline().to_owned();
            text.push('.');
            if self.detail.is_empty() {
                text.push_str(" No error output was recorded.");
            }
            for line in &self.detail {
                text.push('\n');
                text.push_str(line);
            }
            return text;
        }
        let mut text = self.counts();
        for line in self.reasons.iter().chain(&self.reached) {
            text.push('\n');
            text.push_str(line);
        }
        text
    }

    pub fn counts(&self) -> String {
        format!(
            "Crashes: {} · Missed text: {} kinds · Overflow: {}",
            self.crashes, self.missed, self.overflow
        )
    }
}

pub struct Request {
    pub original: PathBuf,
    pub source: Option<String>,
    pub target: String,
    pub proton: Option<String>,
    pub translated: bool,
    pub visible: bool,
    pub options: RunOptions,
}

pub fn diagnose(
    request: Request,
    cfg: &Settings,
    cancelled: &dyn Fn() -> bool,
    progress: &mut dyn FnMut(Stage),
) -> anyhow::Result<Finished> {
    run::diagnose(request, cfg, cancelled, progress)
}

/// The lookahead pass's measurement over a finished batch.
#[doc(hidden)]
pub fn lookahead_measure(batch: PathBuf) -> anyhow::Result<()> {
    lookahead::measure_cli(&batch, &crate::config::try_load_config()?)
}

#[doc(hidden)]
pub fn diagnostic_explorer(
    copy: PathBuf,
    proton: Option<String>,
    visible: bool,
    minutes: u64,
    seed: u32,
    driver: &str,
) -> anyhow::Result<()> {
    anyhow::ensure!((1..=240).contains(&minutes), "Choose 1 to 240 minutes.");
    run::diagnostic_explorer(copy, proton, visible, minutes, seed, Driver::parse(driver)?)
}

impl Finished {
    /// The local issue-log folder next to the shareable report.
    pub(crate) fn run_dir(&self) -> PathBuf {
        self.path.with_extension("")
    }
}

/// `rpgt diagnose` and its options.
#[doc(hidden)]
#[derive(Default)]
pub struct DiagnoseArgs {
    pub game: Option<String>,
    pub mode: Option<String>,
    pub minutes: Option<u64>,
    pub seed: Option<u32>,
    pub driver: Option<String>,
    pub repro: Option<String>,
    pub compare: Vec<String>,
    pub batch: Option<PathBuf>,
    pub jobs: usize,
    pub rebuild: Option<String>,
}

fn parse_mode(mode: Option<&str>) -> anyhow::Result<Option<Mode>> {
    Ok(match mode {
        None => None,
        Some("marker") => Some(Mode::Marker),
        Some("real") => Some(Mode::Real),
        Some(other) => anyhow::bail!("Unknown diagnostics mode {other}: use marker or real."),
    })
}

/// The request for one game, with the user's language settings.
pub(crate) fn request_for(
    game: &crate::detect::Game,
    cfg: &Settings,
    mode: Option<Mode>,
    minutes: u64,
    seed: u32,
) -> anyhow::Result<Request> {
    let target = crate::flow::target_language(cfg);
    let source = crate::flow::effective_source_language(cfg, None, &game.path)?;
    let translated = source
        .as_deref()
        .map(|source| {
            crate::cache::games_seen(source, &target).map(|games| {
                games.matches(&game.path, false)
                    || (games.matches(&game.path, true)
                        && crate::library::unique_started_name(
                            &game.path,
                            crate::library::list(cfg).iter(),
                        ))
            })
        })
        .transpose()?
        .unwrap_or(false);
    // Real mode only means something when there is a translation to check;
    // marker mode needs no model and works for any game.
    let mode = mode.unwrap_or(if translated { Mode::Real } else { Mode::Marker });
    let proton = cfg
        .playing
        .proton
        .as_deref()
        .filter(|name| !name.is_empty())
        .map(str::to_owned);
    Ok(Request {
        original: game.path.clone(),
        target,
        source,
        proton,
        translated,
        visible: false,
        options: RunOptions {
            mode,
            minutes,
            seed,
            driver: Driver::default(),
            focus: None,
        },
    })
}

/// Print each stage once.
pub(crate) fn stage_printer() -> impl FnMut(Stage) {
    let mut last = String::new();
    move |stage| {
        let label = stage.label();
        if label != last {
            eprintln!("{label}");
            last = label;
        }
    }
}

/// Print where one run's files went.
pub(crate) fn print_run(result: &Finished) {
    let dir = result.run_dir();
    println!("Report (shareable): {}", result.path.display());
    println!("Issue log (local, contains game text): {}", dir.display());
    println!("  {}", dir.join("issues.jsonl").display());
    println!("  {}", dir.join("issues.md").display());
    println!("{}", result.summary());
}

/// Run the same worker used by the game page from a terminal.
pub fn diagnose_cli(args: DiagnoseArgs) -> anyhow::Result<()> {
    let cfg = crate::config::try_load_config()?;
    let mode = parse_mode(args.mode.as_deref())?;
    let minutes = args.minutes.unwrap_or(MINUTES);
    anyhow::ensure!((1..=240).contains(&minutes), "Choose 1 to 240 minutes.");
    let seed = args.seed.unwrap_or(1);
    let driver = args
        .driver
        .as_deref()
        .map(Driver::parse)
        .transpose()?
        .unwrap_or_default();
    if let Some(run) = args.rebuild {
        return runlog::rebuild_cli(&run, &cfg);
    }
    if !args.compare.is_empty() {
        anyhow::ensure!(args.compare.len() == 2, "--compare takes two runs.");
        return compare::cli(&args.compare[0], &args.compare[1]);
    }
    if let Some(folder) = args.batch {
        return batch::cli(
            &folder,
            &cfg,
            mode.unwrap_or(Mode::Marker),
            minutes,
            seed,
            driver,
            args.jobs.max(1),
        );
    }
    anyhow::ensure!(!crate::platform::diagnostic::needs_visible(),
        "This game needs a visible diagnostics session. Start it from the game page to confirm the spoiler warning.");
    if let Some(issue) = args.repro {
        return runlog::repro_cli(&issue, &cfg, args.minutes);
    }
    let path = args.game.ok_or_else(|| {
        anyhow::anyhow!("Name a game folder, or use --repro, --compare or --batch.")
    })?;
    let game = crate::detect::Game::detect(&path)?;
    if let Some(reason) = disabled_reason(game.engine) {
        anyhow::bail!("{reason}");
    }
    let mut request = request_for(&game, &cfg, mode, minutes, seed)?;
    request.options.driver = driver;
    eprintln!(
        "Mode: {} · driver {} · {} minutes · seed {}",
        request.options.mode.name(),
        driver.name(),
        minutes,
        seed
    );
    let interrupt = crate::platform::InterruptFlag::install()?;
    let result = diagnose(request, &cfg, &|| interrupt.is_set(), &mut stage_printer())?;
    print_run(&result);
    anyhow::ensure!(
        !result.not_started(),
        "The diagnostic game did not start; the report records a failed start."
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn finished(status: &str, detail: Vec<String>) -> Finished {
        Finished {
            path: "report.json".into(),
            crashes: 0,
            missed: 0,
            overflow: 0,
            partial: status != "completed",
            status: status.into(),
            detail,
            reasons: Vec::new(),
            reached: None,
        }
    }

    #[test]
    fn play_then_sweep_is_the_default_and_each_phase_stays_available() {
        assert_eq!(Driver::default(), Driver::PlayThenSweep);
        assert_eq!(RunOptions::default().driver, Driver::PlayThenSweep);
        for (name, driver) in [
            ("play-then-sweep", Driver::PlayThenSweep),
            ("play", Driver::Play),
            ("sweep", Driver::Sweep),
        ] {
            assert_eq!(Driver::parse(name).unwrap(), driver, "{name}");
            assert_eq!(driver.name(), name);
        }
        assert_eq!(
            Driver::parse("play_then_sweep").unwrap_err().to_string(),
            "Unknown driver play_then_sweep: use play, sweep or play-then-sweep."
        );
        // One run, one report: play then the sweep, labelled as they go.
        assert!(Driver::PlayThenSweep.plays() && Driver::PlayThenSweep.sweeps_after());
        assert!((Driver::PlayThenSweep.play_share() - 0.5).abs() < f64::EPSILON);
        // The phases on their own: play keeps the whole run and has no
        // out-of-context fallback; the sweep never plays.
        assert!(Driver::Play.plays() && !Driver::Play.sweeps_after());
        assert_eq!(Driver::Play.play_share(), 1.0);
        assert!(!Driver::Sweep.plays() && !Driver::Sweep.sweeps_after());
        assert_eq!(Driver::Sweep.play_share(), 0.0);
        // A recorded run keeps its driver's name in run.json.
        let json = serde_json::to_value(Driver::PlayThenSweep).unwrap();
        assert_eq!(json, serde_json::json!("play-then-sweep"));
        assert_eq!(
            serde_json::from_value::<Driver>(json).unwrap(),
            Driver::PlayThenSweep
        );
    }

    #[test]
    fn both_phases_report_their_own_progress() {
        let event = |message: &str, done: u64, total: u64| {
            serde_json::json!({"kind": "explore-progress", "message": message,
                "context": {"done": done, "total": total}})
        };
        assert_eq!(
            Stage::from_event(&event("playing", 4, 60)),
            Some(Stage::Playing { done: 4, total: 60 })
        );
        assert_eq!(
            Stage::Playing { done: 4, total: 60 }.label(),
            "Maps reached in play 4 of 60"
        );
        assert_eq!(
            Stage::from_event(&event("maps", 9, 60)),
            Some(Stage::Maps { done: 9, total: 60 })
        );
        assert_eq!(
            Stage::Maps { done: 9, total: 60 }.label(),
            "Maps swept 9 of 60"
        );
    }

    #[test]
    fn error_lines_keep_the_proton_traceback_and_cap_at_twenty() {
        let text = "fsync: up and running.\nTraceback (most recent call last):\n  File \"/s/Proton 10.0/proton\", line 1994, in <module>\n    g_proton.do_steampipe_fixups()\n  File \"/s/Proton 10.0/filelock.py\", line 384, in _acquire\n    fd = os.open(self._lock_file, open_mode)\nOSError: [Errno 30] Read-only file system: '/s/Proton 10.0/dist.lock'\n";
        let lines = error_lines(text);
        assert_eq!(lines.first().unwrap(), "Traceback (most recent call last):");
        assert_eq!(
            lines.last().unwrap(),
            "OSError: [Errno 30] Read-only file system: '/s/Proton 10.0/dist.lock'"
        );
        assert!(!lines.iter().any(|line| line.contains("fsync")));
        let gamescope = "> Warning:          Could not resolve keysym XF86ActionOnSelection\nErrors from xkbcomp are not fatal to the X server\n[gamescope] [\x1b[0;31mError\x1b[0m] \x1b[0;37mpipewire:\x1b[0m pw_context_connect failed\nOSError: [Errno 30] Read-only file system\n";
        assert_eq!(
            error_lines(gamescope),
            ["OSError: [Errno 30] Read-only file system"]
        );
        assert_eq!(error_lines("\x1b[0;31mfatal\x1b[0m: x"), ["fatal: x"]);
        let many: String = (0..50).map(|n| format!("err: line {n}\n")).collect();
        let lines = error_lines(&many);
        assert_eq!(lines.len(), 20);
        assert_eq!(lines[19], "err: line 49");
        // Without any error-looking line, the last lines still explain it.
        assert_eq!(error_lines("one\n\ntwo\n"), ["one", "two"]);
    }

    #[test]
    fn failed_start_summary_is_not_a_clean_report() {
        let failed = finished(FAILED_TO_START, vec!["game folder not found: /x".into()]);
        assert!(failed.not_started());
        let summary = failed.summary();
        assert!(summary.starts_with("Diagnostics failed: the game did not start."));
        assert!(summary.ends_with("game folder not found: /x"));
        assert!(!summary.contains("Crashes: 0"));
        assert!(finished(FAILED_TO_START, Vec::new())
            .summary()
            .contains("No error output was recorded."));
        let done = finished("game-budget", Vec::new());
        assert!(!done.not_started());
        assert_eq!(
            done.summary(),
            "Crashes: 0 · Missed text: 0 kinds · Overflow: 0"
        );
    }

    #[test]
    fn play_issues_deduplicates_per_session_and_rotates_at_cap() {
        if !rpgt_test_support::test_home::in_isolated_home(
            "diagnostics::tests::play_issues_deduplicates_per_session_and_rotates_at_cap",
        ) {
            return;
        }
        let home = crate::config::app_dir();
        let game = home.join("orig");
        let copy = home.join("copy");
        for dir in [&game, &copy] {
            std::fs::create_dir_all(dir.join("data")).unwrap();
            std::fs::create_dir_all(dir.join("js/plugins")).unwrap();
            std::fs::write(dir.join("package.json"), r#"{"main":"index.html"}"#).unwrap();
            std::fs::write(dir.join("index.html"), "<html></html>").unwrap();
            std::fs::write(
                dir.join("data/System.json"),
                r#"{"gameTitle":"CapTest","locale":"ja_JP"}"#,
            )
            .unwrap();
        }
        let mut log = PlayIssues::for_game(&game, &copy).unwrap();
        let path = log.path.clone();
        let rotated = log.rotated_path();

        // Identical issues in the same session are deduplicated.
        for _ in 0..5 {
            log.not_redrawn("同じ文字列", "window Window_Base", Some(1))
                .unwrap();
        }
        for _ in 0..5 {
            log.load_time_mismatch("data/Map001.json", "/events/1", "set", true)
                .unwrap();
        }
        let lines: Vec<String> = std::fs::read_to_string(&path)
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect();
        assert_eq!(
            lines.len(),
            2,
            "duplicate issues in one session must be deduplicated"
        );

        // Writing past the 4 MiB cap rotates to issues.jsonl.1 and keeps
        // issues.jsonl under the cap.
        let pad = "あ".repeat(800);
        for i in 0..2_500 {
            log.not_redrawn(&format!("{pad}-{i}"), "window Window_Base", Some(1))
                .unwrap();
        }
        let active_len = std::fs::metadata(&path).unwrap().len();
        let rotated_len = std::fs::metadata(&rotated).unwrap().len();
        assert!(
            active_len > 0 && active_len <= MAX_PLAY_ISSUES_BYTES,
            "active issues.jsonl must stay under 4 MiB, got {active_len}"
        );
        assert!(
            rotated_len > 0 && rotated_len <= MAX_PLAY_ISSUES_BYTES,
            "rotated issues.jsonl.1 must stay under 4 MiB, got {rotated_len}"
        );
    }
}
