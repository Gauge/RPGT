//! Workbench for choosing, translating and playing games.

mod activity_drawer;
pub mod editor;
mod first_run;
mod frame_time;
mod game_page;
mod game_sections;
pub(super) mod i18n;
#[cfg(test)]
mod i18n_tests;
mod jobs;
mod library_panel;
mod own_models;
mod picker;
mod platform;
mod progress;
#[cfg(any(debug_assertions, test))]
mod screenshots;
mod settings;
mod shell;
mod system_check;
#[cfg(test)]
pub(crate) use rpgt_test_support as test_server;
pub use shell::run;
mod theme;
mod translator;
mod update_notice;
mod widgets;
mod window_state;

use self::platform::reveal_path;
use self::widgets::*;
use crate::cache;
use crate::config::Settings;
use crate::config::{self};
use crate::flow;
use crate::library::{self, Entry};
use crate::llm;
use crate::observe;
use crate::pipeline::{self, Ctl};
use crate::provider;
use crate::runner;
use crate::workdir;
use serde_json::{Map, Value};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender};

/// The kinds of work a worker thread can be doing.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum JobKind {
    Scan,
    Translate,
    /// One Auto fix batch while the game runs.
    AutoFix,
    Inject,
    Rebuild,
    Launch,
    ClearCache,
    Probe,
    /// Download a Self Host model.
    Download,
    /// Check and add a GGUF file of the user's own.
    AddModel,
    /// Switch a game between load-time translation and a game copy.
    Switch,
}

impl JobKind {
    fn label(self) -> &'static str {
        tr_static(match self {
            JobKind::Scan => "game-job-scan",
            JobKind::Translate => "game-job-translate",
            JobKind::AutoFix => "game-job-autofix",
            JobKind::Inject => "game-job-inject",
            JobKind::Rebuild => "game-job-rebuild",
            JobKind::Launch => "game-job-launch",
            JobKind::ClearCache => "game-job-clear-cache",
            JobKind::Probe => "game-job-probe",
            JobKind::Download => "game-job-download",
            JobKind::AddModel => "game-job-add-model",
            JobKind::Switch => "game-job-switch",
        })
    }

    /// Whether a running job can be stopped part way. Launching cannot be
    /// unwound once the process is up, and the rest take seconds.
    fn stoppable(self) -> bool {
        matches!(self, JobKind::Scan | JobKind::Translate)
    }

    /// What a finished job is called in the log, so a run reads the same
    /// whatever the button that started it was labelled.
    fn past(self) -> &'static str {
        match self {
            JobKind::Scan => "scan",
            JobKind::Translate => "translate",
            JobKind::AutoFix => "auto fix",
            JobKind::Inject => "inject",
            JobKind::Rebuild => "working copy",
            JobKind::Launch => "launch",
            JobKind::ClearCache => "cache",
            JobKind::Probe => "endpoint",
            JobKind::Download => "download",
            JobKind::AddModel => "model file check",
            JobKind::Switch => "switch",
        }
    }
}

enum Msg {
    Line(String),
    SettingsProblem(String),
    LibraryFolderChecked(String, Result<(), String>),
    Done(JobKind, Result<String, String>),
    Library(Vec<Entry>),
    LibraryProgress(usize, usize),
    LibraryDone(Result<(), String>),
    EntryProgress(Box<Entry>),
    /// A library game title translated at the start of a Translate run.
    LibraryTitle(PathBuf, String),
    DataSize(Result<u64, String>),
    Hardware(std::sync::Arc<crate::runtime::Hardware>),
    Local(Vec<translator::LocalService>),
    ConnectionSaved(Map<String, Value>),
    ConnectionSelected(Map<String, Value>),
    ConnectionModels(String, Vec<String>),
    PickerAvailability(bool),
    FolderPicked(Option<PathBuf>),
    GgufPicked(Option<PathBuf>),
    EndpointReady,
    NetworkScan(Result<Vec<translator::LocalService>, String>, bool),
    Speed(usize),
    /// The lines a finished Translate left untranslated, for the report.
    Untranslated(PairKey, Vec<String>),
    Scan(ScanInfo),
    /// Inject's one-line game-page notice for a game, or none.
    TranslationNotice(PathBuf, Option<String>),
    TranslationReady(Box<flow::PendingInjection>),
    AutoFixChanged,
    AutoFixError(PathBuf, String),
    /// How many of the lines Auto fix handed to a running Translate it has
    /// answered.
    HandedDone(PathBuf, usize),
    /// What a running game's error log says now; `exited` with its last one.
    BootReport {
        path: PathBuf,
        report: runner::BootReport,
        exited: bool,
    },
    /// The plugin's mode in a working copy could not be changed: the mode to
    /// go back to, and why.
    ModeKept(PathBuf, crate::game_mode::GameMode, String),
    /// The data files changed outside RPGT, before a switch to load-time.
    OutsideChanges(PathBuf, Result<Vec<String>, String>),
    /// What a game's working copy says about its mode: a game copy or not.
    ExistingMode(PathBuf, bool),
    /// Clear translations emptied this game's translations for `(source, target)`.
    GameCleared(PathBuf, String, String),
    Launched {
        process: runner::RunningGame,
        game: String,
        path: PathBuf,
        watch: Option<Box<WatchLaunch>>,
    },
    /// What the endpoint at `base` offered when it was listed. Carries the base it
    /// describes, because a model list belongs to one endpoint and nothing else.
    Models {
        request: u64,
        base: String,
        result: Result<Vec<provider::EndpointModel>, String>,
    },
}

/// What a scan found, in the shape the Game tab shows.
#[derive(Clone, Default)]
pub struct ScanInfo {
    positions: Option<std::sync::Arc<editor::Sources>>,
    pub source: Option<String>,
    pub target: String,
    pub translated_title: Option<String>,
    pub path: PathBuf,
    pub unique: usize,
    pub cached: usize,
    pub pending: usize,
    /// Script literals this tool could not prove are display text, so it left
    /// them exactly as the author wrote them — the most interesting number a scan
    /// produces, and the one that used to be dropped before it reached here.
    pub refused: usize,
    pub unscanned: bool,
    pub tokens: crate::connections::TokenEstimate,
    pub sections: crate::pipeline::Sections,
}

/// Library filter.
#[derive(PartialEq, Eq, Clone, Copy)]
pub enum Group {
    All,
    Translated,
    Todo,
}

#[derive(PartialEq, Eq, Clone, Copy)]
enum Tab {
    Library,
    Translator,
    Settings,
}

/// The game this window launched. The runner reaps the child on exit.
struct Running {
    game: String,
    path: PathBuf,
    process: jobs::FollowedGame,
}

struct WatchLaunch {
    /// Auto fix's choice for this launch, decided when Play was pressed.
    auto_fix: bool,
    game_key: Option<String>,
    capture: observe::Capture,
    /// The collector, started on the launch worker: starting it reads the
    /// whole game, which the window must not wait for.
    session: Result<observe::Session, String>,
    src: String,
    tgt: String,
}

struct WatchState {
    path: PathBuf,
    auto_fix: bool,
    session: observe::Session,
    capture: observe::Capture,
    key: PairKey,
}

#[cfg(any(debug_assertions, test))]
struct AutoFixState {
    session: crate::autofix::Session,
}

struct GameJob {
    kind: JobKind,
    ctl: Ctl,
    #[allow(dead_code)]
    started: std::time::Instant,
    progress: progress::RunProgress,
    messages: Receiver<Msg>,
    base_translated: usize,
    base_total: usize,
}

pub struct App {
    cfg: Settings,
    entries: Vec<Entry>,
    filter: String,
    group: Group,
    selected: Option<usize>,
    scan: Option<ScanInfo>,
    tab: Tab,
    focus_game_folders: bool,

    // Settings and shared-cache operations are serialized across the app.
    // Game operations hold one slot per original path.
    game_jobs: std::collections::HashMap<PathBuf, GameJob>,
    launch_jobs: std::collections::HashMap<PathBuf, GameJob>,
    pending_injections: std::collections::HashMap<PathBuf, flow::PendingInjection>,
    /// The last Inject's notice per game (the translation file kept in the
    /// working copy because the game folder can't be written).
    translation_notices: std::collections::HashMap<PathBuf, String>,
    /// Games switching mode: the choice before the switch, put back if the
    /// switch fails.
    switching: std::collections::HashMap<PathBuf, crate::game_mode::GameMode>,
    /// Short work on a game's working copy that is not a job of its own:
    /// closing its monitor, changing the plugin's mode, or comparing its data
    /// files. Nothing else writes that copy until the thread has finished.
    copy_work: std::collections::HashMap<PathBuf, std::thread::JoinHandle<()>>,
    /// Play was pressed during a switch: start the game when it ends.
    play_after_switch: std::collections::HashSet<PathBuf>,
    /// Games whose mode was looked up from their working copy this session.
    mode_checked: std::collections::HashSet<PathBuf>,
    /// Switching to load-time translation would replace data files changed
    /// outside RPGT: the game and those files, until the player answers.
    confirm_switch: Option<(PathBuf, Vec<String>)>,
    retry_injections: std::collections::HashMap<PathBuf, flow::PendingInjection>,
    game_errors: std::collections::HashMap<PathBuf, (String, JobKind)>,
    /// True while a background Self Host prewarm thread is running, so Play
    /// and Auto fix start never launch a duplicate prewarm.
    prewarm_active: std::sync::Arc<std::sync::atomic::AtomicBool>,
    #[cfg(test)]
    prewarm_hook: Option<std::sync::Arc<dyn Fn() + Send + Sync>>,
    #[cfg(test)]
    scan_gate: Option<std::sync::Arc<dyn Fn() + Send + Sync>>,
    /// Coordinates exclusive translator turns and lending to running games.
    translate_guests: std::sync::Arc<crate::pipeline::Guests>,

    job: Option<JobKind>,
    /// The phase the running job is in: a Translate run injects when it has
    /// translated, and the bar should say so rather than lie about the phase.
    phase: JobKind,
    ctl: Option<Ctl>,
    cancel: Option<Box<dyn Fn() + Send + Sync>>,
    started: Option<std::time::Instant>,
    run_progress: progress::RunProgress,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,

    // The game that is playing, and the screen-text feed that goes with it.
    running: Vec<Running>,
    boot_reports: std::collections::HashMap<PathBuf, runner::BootReport>,
    monitor: bool,
    again: bool,
    watch: Option<WatchState>,
    /// The Auto fix session of the watched game.
    auto_fix: Option<jobs::AutoFixLoop>,
    auto_fix_access: std::sync::Arc<jobs::AutoFixAccess>,
    #[cfg(test)]
    auto_fix_hardware_probe: Option<jobs::AutoFixHardwareProbe>,
    model_selection_revision: std::sync::Arc<std::sync::atomic::AtomicU64>,
    #[cfg(any(debug_assertions, test))]
    auto_fix_preview: Option<AutoFixState>,
    auto_fix_io: Option<jobs::AutoFixIo>,
    auto_fix_restart: Option<PathBuf>,
    pair_disk: Option<game_page::PairDisk>,
    pair_read: Option<Receiver<game_page::PairDisk>>,
    /// The last session's summary per game ("Last session").
    auto_fix_last: std::collections::HashMap<PathBuf, crate::autofix::Summary>,
    /// "Forget these lines" waits for its confirmation.
    confirm_forget: bool,
    /// Games whose Translate was stopped together with Auto fix: Continue
    /// starts both again.
    stopped_translate: std::collections::HashSet<PathBuf>,
    /// The handed lines a running Translate has answered.
    handed_done: Option<(PathBuf, usize)>,

    /// The window geometry worth saving.
    window: window_state::Tracker,

    // Output.
    activity: activity_drawer::Drawer,
    error: Option<(String, JobKind)>,
    confirm_clear: bool,
    editor: Option<editor::Editor>,
    editor_undo: std::collections::HashMap<PairKey, editor::UndoHistory>,

    // Settings widgets, mirroring the config file.
    folder_input: String,
    checking_library_folder: bool,
    picker_available: Option<bool>,
    picking_folder: bool,
    picking_gguf: bool,
    library_dirty: bool,
    library_progress: Option<(usize, usize)>,
    library_error: Option<String>,
    library_ctl: Option<Ctl>,
    settings_error: Option<String>,
    data_size: Option<Result<u64, String>>,
    data_size_requested: bool,
    data_size_in_flight: std::sync::Arc<std::sync::atomic::AtomicBool>,
    #[cfg(test)]
    data_size_walks: usize,
    started_at: std::time::Instant,
    first_frame_logged: bool,
    deferred_startup_pending: bool,
    #[cfg(test)]
    deferred_startup_runs: usize,
    first_run: Option<first_run::Step>,
    system: system_check::SystemCheck,
    update: update_notice::UpdateController,
    translator: translator::TranslatorPage,
    confirm_rebuild: bool,
    /// A download waiting for its model's licence to be accepted.
    licence_prompt: Option<translator::DownloadRequest>,
    replace_saves: bool,
    error_details: bool,
    /// The lines each game's last Translate left untranslated.
    untranslated: std::collections::HashMap<PairKey, Vec<String>>,
    pairs: std::collections::HashMap<PathBuf, (String, String)>,
    api_url: String,
    api_key: String,
    model: String,
    /// The models the endpoint at `models_at` offers, as they were last listed.
    /// Empty means *never listed*, which is not the same claim as an endpoint that
    /// serves nothing — the menu says so differently.
    models: Vec<provider::EndpointModel>,
    model_list_request: u64,
    model_list_pending: bool,
    model_list_error: Option<(String, String)>,
    /// Which endpoint [`models`] describes. A list belongs to one server: leaving
    /// another server's models in the menu after the URL is edited would be an
    /// invitation to pick a name this endpoint has never heard of.
    models_at: String,
    /// The text typed into the model menu's filter box. Kept on the window rather
    /// than in the widget so a pick can clear it: a fragment typed to find one model
    /// should not be quietly hiding most of the list tomorrow.
    model_filter: String,
    source: String,
    target: String,
    #[cfg(target_os = "linux")]
    protons: Vec<String>,
    proton: String,
    gamescope: bool,
    gamescope_fullscreen: bool,
    fit_enabled: bool,
    fit_min_font: String,
    tracer: bool,
    frame_times: frame_time::FrameTimes,
    #[cfg(any(debug_assertions, test))]
    screenshot: Option<screenshots::Capture>,
}

/// The timestamp every log line carries. A run that failed at 03:00 in the
/// morning is only findable if the lines know when they happened.
fn clock() -> String {
    chrono::Local::now().format("%H:%M:%S").to_string()
}

/// The window before a config, a font or a library has been seen. A person
/// opening the tool on a fresh machine is in exactly this state, so both tabs
/// have to draw from it — and a test can build it, which is how that is checked
/// without a display.
impl Default for App {
    fn default() -> Self {
        let (tx, rx) = channel();
        App {
            cfg: config::defaults(),
            entries: Vec::new(),
            filter: String::new(),
            group: Group::All,
            selected: None,
            scan: None,
            tab: Tab::Library,
            focus_game_folders: false,
            game_jobs: Default::default(),
            launch_jobs: Default::default(),
            pending_injections: Default::default(),
            translation_notices: Default::default(),
            switching: Default::default(),
            copy_work: Default::default(),
            play_after_switch: Default::default(),
            mode_checked: Default::default(),
            confirm_switch: None,
            retry_injections: Default::default(),
            game_errors: Default::default(),
            prewarm_active: Default::default(),
            #[cfg(test)]
            prewarm_hook: None,
            #[cfg(test)]
            scan_gate: None,
            translate_guests: Default::default(),
            job: None,
            phase: JobKind::Scan,
            ctl: None,
            cancel: None,
            started: None,
            run_progress: progress::RunProgress::default(),
            tx,
            rx,
            running: Vec::new(),
            boot_reports: Default::default(),
            monitor: true,
            again: false,
            watch: None,
            auto_fix: None,
            auto_fix_access: Default::default(),
            #[cfg(test)]
            auto_fix_hardware_probe: None,
            model_selection_revision: Default::default(),
            #[cfg(any(debug_assertions, test))]
            auto_fix_preview: None,
            auto_fix_io: None,
            auto_fix_restart: None,
            pair_disk: None,
            pair_read: None,
            auto_fix_last: Default::default(),
            confirm_forget: false,
            stopped_translate: Default::default(),
            handed_done: None,
            window: window_state::Tracker::default(),
            activity: activity_drawer::Drawer::default(),
            error: None,
            confirm_clear: false,
            editor: None,
            editor_undo: std::collections::HashMap::new(),
            folder_input: String::new(),
            checking_library_folder: false,
            picker_available: None,
            picking_folder: false,
            picking_gguf: false,
            library_dirty: false,
            library_progress: None,
            library_error: None,
            library_ctl: None,
            settings_error: None,
            data_size: None,
            data_size_requested: false,
            data_size_in_flight: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            #[cfg(test)]
            data_size_walks: 0,
            started_at: std::time::Instant::now(),
            first_frame_logged: false,
            deferred_startup_pending: false,
            #[cfg(test)]
            deferred_startup_runs: 0,
            first_run: None,
            system: Default::default(),
            update: Default::default(),
            translator: translator::TranslatorPage::default(),
            confirm_rebuild: false,
            licence_prompt: None,
            replace_saves: false,
            error_details: false,
            untranslated: Default::default(),
            pairs: Default::default(),
            api_url: String::new(),
            api_key: String::new(),
            model: String::new(),
            models: Vec::new(),
            model_list_request: 0,
            model_list_pending: false,
            model_list_error: None,
            models_at: String::new(),
            model_filter: String::new(),
            source: String::new(),
            target: String::new(),
            #[cfg(target_os = "linux")]
            protons: Vec::new(),
            proton: String::new(),
            gamescope: false,
            gamescope_fullscreen: false,
            fit_enabled: true,
            fit_min_font: String::new(),
            tracer: false,
            frame_times: Default::default(),
            #[cfg(any(debug_assertions, test))]
            screenshot: None,
        }
    }
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        Self::init(&cc.egui_ctx, cc.storage)
    }

    pub(super) fn init(ctx: &egui::Context, storage: Option<&dyn eframe::Storage>) -> Self {
        let started_at = std::time::Instant::now();
        theme::install(ctx);
        let (cfg, config_error) = match config::try_load_config() {
            Ok(cfg) => (cfg, None),
            Err(error) => (config::defaults(), Some(format!("{error:#}"))),
        };
        #[cfg(target_os = "linux")]
        let protons = runner::find_protons()
            .iter()
            .map(|p| runner::proton_name(p))
            .collect::<Vec<_>>();
        let mut app = App {
            window: {
                let mut window = window_state::Tracker::default();
                window.start(storage);
                window
            },
            cfg,
            #[cfg(target_os = "linux")]
            protons,
            started_at,
            ..App::default()
        };
        app.read_settings();
        i18n::init(app.cfg.interface.ui_language.as_deref());
        app.push_log("RPGT ready");
        if let Some(error) = config_error {
            app.report_problem(None, &format!("could not load configuration: {error}"));
            app.settings_error = Some(error);
        }
        match first_run::initial_step(&config::config_path()) {
            Ok(step) => {
                app.first_run = step;
            }
            Err(error) => {
                app.report_problem(None, &format!("could not check configuration: {error}"))
            }
        }
        #[cfg(any(debug_assertions, test))]
        let load_library = screenshots::setup(&mut app);
        #[cfg(not(any(debug_assertions, test)))]
        let load_library = true;
        if load_library {
            app.refresh_library();
        }
        #[cfg(any(debug_assertions, test))]
        let discover = app.screenshot.is_none();
        #[cfg(not(any(debug_assertions, test)))]
        let discover = true;
        if discover {
            app.discover_translators(ctx);
            app.deferred_startup_pending = true;
        }
        app
    }

    /// Start background checks that the first screen does not need yet, once
    /// the first frame has been drawn.
    pub(super) fn run_deferred_startup(&mut self, ctx: &egui::Context) {
        if !self.first_frame_logged {
            self.first_frame_logged = true;
            if std::env::var_os("RPGMRT_DEBUG").is_some() {
                crate::telemetry::log_debug(&format!(
                    "ui: first frame in {:.1} ms",
                    self.started_at.elapsed().as_secs_f64() * 1000.0
                ));
            }
        }
        if !self.deferred_startup_pending {
            return;
        }
        self.deferred_startup_pending = false;
        #[cfg(test)]
        {
            self.deferred_startup_runs += 1;
        }
        self.probe_picker(ctx);
        self.run_system_check();
        self.update.start_check(&self.cfg, ctx);
        observe::compact_all_in_background();
    }

    pub(super) fn probe_picker(&self, ctx: &egui::Context) {
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let available = picker::detect_available();
            let _ = tx.send(Msg::PickerAvailability(available));
            ctx.request_repaint();
        });
    }

    pub(super) fn picker_available(&self) -> bool {
        self.picker_available.unwrap_or(false)
    }

    /// Initialize editable settings from the effective configuration.
    fn read_settings(&mut self) {
        let cfg = self.cfg.clone();
        self.api_url = cfg.connection.api_url.unwrap_or_default();
        self.api_key.clear();
        self.model = cfg
            .connection
            .model
            .unwrap_or_else(|| config::DEFAULT_MODEL.to_owned());
        self.source.clear();
        self.target = cfg
            .translation
            .target_language
            .unwrap_or_else(|| "English".to_owned());
        self.proton = cfg.playing.proton.unwrap_or_default();
        self.gamescope = cfg.playing.gamescope.unwrap_or(false);
        self.gamescope_fullscreen = cfg.playing.gamescope_fullscreen.unwrap_or(false);
        self.fit_enabled = cfg.text_fit.text_fit_enabled.unwrap_or(true);
        self.fit_min_font = format_count(
            cfg.text_fit
                .text_fit_min_font_size
                .unwrap_or(config::DEFAULT_TEXT_FIT_MIN_FONT_SIZE)
                .clamp(config::DEFAULT_TEXT_FIT_MIN_FONT_SIZE, 96),
        );
        self.monitor = cfg.diagnostics.measure_coverage.unwrap_or(true);
        self.tracer = cfg.diagnostics.trace_api.unwrap_or(false);
        self.load_model_choices();
    }

    fn push_log(&self, line: &str) {
        static LOG: std::sync::OnceLock<Sender<String>> = std::sync::OnceLock::new();
        let tx = LOG.get_or_init(|| {
            let (tx, rx) = channel::<String>();
            std::thread::spawn(move || {
                for line in rx {
                    println!("{line}");
                    let _ = std::io::stdout().flush();
                }
            });
            tx
        });
        let _ = tx.send(format!("[{}] {line}", clock()));
    }

    fn report_problem(&self, game: Option<&Entry>, line: &str) {
        self.push_log(line);
        let game = game.map(|entry| crate::activity::GameRef {
            path: entry.path.clone(),
            title: library_panel::original_title(entry).into(),
        });
        crate::activity::problem(game.as_ref(), crate::activity::Severity::Error, line, "");
    }

    fn busy(&self) -> bool {
        self.auto_fix_pending()
            || self
                .auto_fix
                .as_ref()
                .and_then(jobs::AutoFixLoop::snapshot)
                .is_some_and(|s| s.running)
            || self.job.is_some()
            || !self.game_jobs.is_empty()
            || !self.launch_jobs.is_empty()
            || !self.pending_injections.is_empty()
            || !self.copy_work.is_empty()
            || self.editor_working()
    }

    pub(super) fn restart_busy(&self) -> bool {
        self.busy() || !self.running.is_empty() || self.auto_fix.is_some()
    }

    fn editor_working(&self) -> bool {
        self.editor.as_ref().is_some_and(editor::Editor::working)
    }

    fn active_game_job(&self) -> Option<&GameJob> {
        let path = &self.selected_entry()?.path;
        self.game_jobs
            .get(path)
            .or_else(|| self.launch_jobs.get(path))
    }

    fn active_game_job_mut(&mut self) -> Option<&mut GameJob> {
        let path = &self.entries.get(self.selected?)?.path;
        self.game_jobs.get_mut(path)
    }

    fn injection_waiting(&self) -> bool {
        self.selected_entry()
            .is_some_and(|entry| self.pending_injections.contains_key(&entry.path))
    }

    fn game_busy_reason(&self) -> Option<&'static str> {
        if self.selected_entry().is_some_and(|entry| {
            self.auto_fix_io
                .as_ref()
                .is_some_and(|work| work.path == entry.path)
                || self
                    .auto_fix
                    .as_ref()
                    .is_some_and(|active| active.path == entry.path && self.auto_fix_pending())
        }) {
            return Some(Self::auto_fix_wait_reason());
        }
        if self.injection_waiting() {
            return Some(tr_static(if self.playing_this() {
                "game-wait-close-for-inject"
            } else {
                "game-wait-updating"
            }));
        }
        if self
            .selected_entry()
            .is_some_and(|entry| self.auto_fix_finishing(&entry.path))
        {
            return Some(tr_static("game-wait-autofix-finishing"));
        }
        self.visible_job()
            .map(job_wait_reason)
            .or_else(|| {
                self.selected_entry()
                    .is_some_and(|entry| self.copy_work.contains_key(&entry.path))
                    .then(|| tr_static("game-wait-current-op"))
            })
            .or_else(|| self.editor_working().then(|| tr_static("game-wait-editor")))
    }

    fn busy_reason(&self) -> Option<&'static str> {
        self.game_busy_reason()
            .or_else(|| {
                self.game_jobs
                    .values()
                    .next()
                    .map(|job| job_wait_reason(job.kind))
            })
            .or_else(|| (!self.launch_jobs.is_empty()).then(|| tr_static("game-wait-game-start")))
            .or_else(|| {
                (!self.pending_injections.is_empty())
                    .then(|| tr_static("game-wait-close-waiting-inject"))
            })
            .or_else(|| (!self.copy_work.is_empty()).then(|| tr_static("game-wait-current-op")))
    }

    /// Why the model can't be changed now. Translate and Auto fix take a new
    /// model between batches, so they never block a switch.
    fn switch_reason(&self) -> Option<&'static str> {
        let switchable = |kind: JobKind| matches!(kind, JobKind::Translate | JobKind::AutoFix);
        self.job
            .filter(|kind| !switchable(*kind))
            .map(job_wait_reason)
            .or_else(|| {
                self.game_jobs
                    .values()
                    .find(|job| !switchable(job.kind))
                    .map(|job| job_wait_reason(job.kind))
            })
            .or_else(|| self.editor_working().then(|| tr_static("game-wait-editor")))
    }

    fn visible_job(&self) -> Option<JobKind> {
        #[cfg(any(debug_assertions, test))]
        if self.screenshot_scene("autofix-translating") || self.screenshot_scene("autofix-together")
        {
            return Some(JobKind::Translate);
        }
        self.active_game_job()
            .map(|job| job.kind)
            .or(self.job)
            .or_else(|| {
                self.selected_entry()
                    .and_then(|entry| self.auto_fix_for(&entry.path))
                    .is_some_and(|s| s.running)
                    .then_some(JobKind::AutoFix)
            })
    }

    fn visible_phase(&self) -> JobKind {
        #[cfg(any(debug_assertions, test))]
        if self.screenshot_scene("autofix-translating") || self.screenshot_scene("autofix-together")
        {
            return JobKind::Translate;
        }
        self.active_game_job().map_or(self.phase, |job| job.kind)
    }

    fn visible_progress(&self) -> &progress::RunProgress {
        self.active_game_job()
            .map_or(&self.run_progress, |job| &job.progress)
    }

    fn selected_entry(&self) -> Option<&Entry> {
        self.selected.and_then(|i| self.entries.get(i))
    }

    /// The game on screen is the one this window launched and it is still up.
    /// Only that greys `Play`: a second copy of the same game is never meant,
    /// while a second game is a perfectly normal thing to be playing.
    fn playing_this(&self) -> bool {
        self.selected_entry()
            .is_some_and(|entry| self.playing(&entry.path))
    }

    fn playing(&self, path: &std::path::Path) -> bool {
        #[cfg(any(debug_assertions, test))]
        if [
            "autofix-translating",
            "autofix-playing",
            "autofix-working",
            "autofix-stopped",
            "autofix-together",
        ]
        .iter()
        .any(|scene| self.screenshot_scene(scene))
        {
            return self
                .selected_entry()
                .is_some_and(|entry| entry.path == path);
        }
        self.running.iter().any(|running| running.path == path)
    }

    /// The config as the screen would run it — the pair on the Game row and the
    /// saved translator. Endpoint form drafts only take effect after testing.
    fn cfg_form(&self) -> Settings {
        self.cfg_with(self.selected_entry(), &self.source, &self.target)
    }

    /// The config for work on one game, whichever game is selected: its own
    /// mode and layout, with the pair that work already has.
    fn cfg_for_game(&self, path: &Path, source: &str, target: &str) -> Settings {
        let entry = self.entries.iter().find(|entry| entry.path == path);
        let mut cfg = self.cfg_with(entry, source, target);
        flow::pin_game_source(&mut cfg, path, source);
        cfg
    }

    fn cfg_with(&self, entry: Option<&library::Entry>, source: &str, target: &str) -> Settings {
        let mut cfg = self.cfg.clone();
        cfg.translation.source_language = Some(source.to_owned());
        cfg.translation.target_language = Some(target.to_owned());
        if let Some(entry) = entry {
            flow::pin_game_source(&mut cfg, &entry.path, source);
            let mode = self.selected_mode(entry);
            cfg.playing.translation_mode = Some(mode);
            if !self.cfg.contains_key("working_copy") {
                let layout = crate::game_mode::layout_for(&cfg, entry.engine.caps(), mode);
                crate::game_mode::apply_mode(&mut cfg, mode, layout);
            }
        }
        cfg
    }

    fn selected_mode(&self, entry: &library::Entry) -> crate::game_mode::GameMode {
        crate::game_mode::library_mode(&self.cfg, &entry.path, entry.engine.caps())
    }

    /// Whether this game is written into a game copy.
    fn game_copy(&self, entry: &library::Entry) -> bool {
        self.selected_mode(entry) == crate::game_mode::GameMode::GameCopy
    }

    /// Whether the selected game is translated as it loads.
    fn load_time_mode(&self) -> bool {
        self.selected_entry()
            .is_some_and(|entry| !self.game_copy(entry))
    }
}

/// Look up a static, argument-free UI message and cache it per locale so
/// callers expecting `&'static str` (shared disabled-control reasons and
/// status labels) stay cheap per frame without changing cross-tab signatures.
pub(super) fn tr_static(key: &'static str) -> &'static str {
    thread_local! {
        static CACHE: std::cell::RefCell<
            std::collections::HashMap<(&'static str, &'static str), &'static str>,
        > = std::cell::RefCell::new(std::collections::HashMap::new());
    }
    let locale = i18n::current_locale();
    CACHE.with(|cache| {
        let mut map = cache.borrow_mut();
        let text: &'static str = map
            .entry((locale, key))
            .or_insert_with(|| Box::leak(i18n::tr(key).into_boxed_str()));
        text
    })
}

fn job_wait_reason(kind: JobKind) -> &'static str {
    tr_static(match kind {
        JobKind::Translate => "game-wait-translate",
        JobKind::Inject => "game-wait-updating",
        JobKind::Launch => "game-wait-game-start",
        JobKind::Switch => "game-wait-switching",
        JobKind::Download => "game-wait-download",
        _ => "game-wait-current-op",
    })
}

#[derive(Clone, Hash, PartialEq, Eq)]
struct PairKey {
    path: PathBuf,
    source: String,
    target: String,
}

impl PairKey {
    fn new(path: PathBuf, source: &str, target: &str) -> Self {
        Self {
            path,
            source: crate::lang::canonical_lang_key(source),
            target: crate::lang::canonical_lang_key(target),
        }
    }
}

/// Settings → Playing games: "Measure coverage" is now Active Translation
/// Monitoring under the same `measure_coverage` key, so an old config keeps
/// its choice. Auto fix's default sits beside it; each game remembers its own.
#[test]
fn the_settings_keep_the_old_key_and_each_game_remembers_auto_fix() {
    use crate::autofix::{enabled_for, DEFAULT_KEY};
    let old: Settings =
        serde_json::from_value(serde_json::json!({"config_version": 4, "measure_coverage": false}))
            .unwrap();
    assert_eq!(old.diagnostics.measure_coverage, Some(false));
    let defaults = config::defaults();
    assert_eq!(defaults.diagnostics.measure_coverage, Some(true));
    assert_eq!(defaults.playing.auto_fix_default, Some(true));

    assert_eq!(settings::MONITORING_LABEL, "Active Translation Monitoring");

    let mut cfg = config::defaults();
    // On for a game with any translation; off for one with none.
    assert!(enabled_for(&cfg, "game-a", true, false));
    assert!(enabled_for(&cfg, "game-a", false, false));
    // Off by default on hardware that cannot run the game and the model.
    assert!(!enabled_for(&cfg, "game-a", true, true));
    cfg.insert(DEFAULT_KEY.into(), false.into());
    assert!(!enabled_for(&cfg, "game-a", true, false));
    cfg.insert(
        "games".into(),
        serde_json::json!({"game-a": {"auto_fix": true}, "game-b": {"auto_fix": false}}),
    );
    assert!(
        enabled_for(&cfg, "game-a", false, true),
        "the game's own choice wins"
    );
    cfg.insert(DEFAULT_KEY.into(), true.into());
    assert!(!enabled_for(&cfg, "game-b", true, false));
}

#[test]
fn storage_size_does_not_walk_until_storage_section_opens() {
    let ctx = egui::Context::default();
    let mut app = App::init(&ctx, None);
    assert_eq!(app.data_size_walks, 0, "startup must not walk app data dir");

    // Draw the initial Library tab and run deferred startup tasks.
    let _ = ctx.run(egui::RawInput::default(), |ctx| {
        app.draw(ctx);
    });
    app.run_deferred_startup(&ctx);
    assert_eq!(
        app.data_size_walks, 0,
        "deferred startup on Library tab must not walk app data dir"
    );

    // Opening Settings and rendering the Storage section triggers one walk.
    app.tab = Tab::Settings;
    let _ = ctx.run(egui::RawInput::default(), |ctx| {
        app.draw(ctx);
    });
    assert_eq!(
        app.data_size_walks, 1,
        "showing the Storage section must start the directory walk"
    );

    // Re-rendering while the walk is in flight or after it completes does not
    // start a duplicate walk.
    let _ = ctx.run(egui::RawInput::default(), |ctx| {
        app.draw(ctx);
    });
    assert_eq!(app.data_size_walks, 1);
}

#[test]
fn deferred_startup_tasks_run_once_after_first_frame() {
    let ctx = egui::Context::default();
    let mut app = App::init(&ctx, None);
    assert!(app.deferred_startup_pending);
    assert_eq!(app.deferred_startup_runs, 0);
    assert!(
        app.system.checked.is_none(),
        "system check must wait until after the first frame"
    );

    // First frame draws, then deferred startup runs once.
    let _ = ctx.run(egui::RawInput::default(), |ctx| {
        app.draw(ctx);
    });
    app.run_deferred_startup(&ctx);
    assert!(!app.deferred_startup_pending);
    assert_eq!(app.deferred_startup_runs, 1);
    assert!(
        app.system.checked.is_some(),
        "system check must run during deferred startup"
    );

    // Subsequent frames must not re-run deferred startup.
    for _ in 0..3 {
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            app.draw(ctx);
        });
        app.run_deferred_startup(&ctx);
    }
    assert_eq!(app.deferred_startup_runs, 1);

    // The picker probe started by deferred startup delivers its result.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while app.picker_available.is_none() && std::time::Instant::now() < deadline {
        app.pump(&ctx);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(
        app.picker_available.is_some(),
        "picker probe must deliver its result after deferred startup"
    );
}

#[cfg(test)]
mod tests;
