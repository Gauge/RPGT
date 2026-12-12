#![allow(
    clippy::disallowed_methods,
    reason = "Developer-only screenshot fixtures"
)]
//! Opt-in native viewport capture for reviewing the workbench in debug builds.
//! The sample library is read only. Preview states only change in-memory UI state.

use super::first_run::Step;
use super::*;
use crate::activity::{self, ActivityKind, Category};
use unicode_script::{Script, UnicodeScript};

#[derive(Clone, Copy)]
struct SceneSpec {
    id: &'static str,
    page: &'static str,
    state: &'static str,
    width: f32,
    height: f32,
}

const fn spec(id: &'static str, page: &'static str, state: &'static str) -> SceneSpec {
    SceneSpec {
        id,
        page,
        state,
        width: 1280.0,
        height: 800.0,
    }
}

const fn tall(id: &'static str, page: &'static str, state: &'static str, height: f32) -> SceneSpec {
    SceneSpec {
        id,
        page,
        state,
        width: 1280.0,
        height,
    }
}

/// Ordered as a player meets them, grouped by page.
const SCENE_SPECS: &[SceneSpec] = &[
    // First launch
    spec(
        "first-run-language",
        "First launch",
        "Step 1: Choose language",
    ),
    spec(
        "first-run-translator",
        "First launch",
        "Step 2: Choose translator",
    ),
    spec(
        "first-run-folders",
        "First launch",
        "Step 3: Add game folders",
    ),
    // System check
    spec("system-popup", "System check", "Missing software popup"),
    spec(
        "system-vc-prompt",
        "System check",
        "Missing Visual C++ runtime prompt",
    ),
    tall(
        "system-guide",
        "System check",
        "Install guide viewer",
        920.0,
    ),
    // Library
    spec("library-empty", "Library", "Empty library"),
    spec("library-no-match", "Library", "Search with no matches"),
    spec("library", "Library", "No game selected"),
    spec("library-list", "Library", "Game list with progress"),
    tall(
        "library-unsupported",
        "Library",
        "Not supported folders expanded",
        940.0,
    ),
    spec("unsupported", "Library", "Unsupported folder in list"),
    spec("long-names", "Library", "Long game titles"),
    spec("korean", "Library", "Korean title"),
    spec("japanese", "Library", "Japanese title"),
    spec("chinese", "Library", "Traditional Chinese title"),
    spec("cyrillic", "Library", "Russian title"),
    // Game page
    spec("untranslated", "Game page", "Ready to translate"),
    tall(
        "translating",
        "Game page",
        "Translating (progress in sections)",
        860.0,
    ),
    tall(
        "translating-switch",
        "Game page",
        "Translating while switching models",
        860.0,
    ),
    spec("translated", "Game page", "Fully translated"),
    spec(
        "launch-preparing",
        "Game page",
        "Copying game before launch",
    ),
    spec("launch-starting", "Game page", "Starting game"),
    spec(
        "unity-mono",
        "Game page",
        "Unity game (Mono, ready to translate)",
    ),
    spec(
        "unity-il2cpp-off",
        "Game page",
        "Unity IL2CPP game (setting off)",
    ),
    spec(
        "unity-il2cpp-on",
        "Game page",
        "Unity IL2CPP game (setting on, play first)",
    ),
    spec("split-menu", "Game page", "Translate split menu open"),
    spec("more-menu", "Game page", "More menu open"),
    spec(
        "disabled-copy",
        "Game page",
        "Open working copy disabled (tooltip)",
    ),
    spec("rebuild", "Game page", "Rebuild working copy dialog"),
    spec("clear", "Game page", "Clear translations dialog"),
    spec(
        "confirm-forget",
        "Game page",
        "Forget Auto fix lines dialog",
    ),
    tall(
        "untranslated-left",
        "Game page",
        "Lines left untranslated report",
        960.0,
    ),
    tall("error", "Game page", "Error banner", 860.0),
    tall(
        "error-details",
        "Game page",
        "Error banner with details",
        920.0,
    ),
    tall(
        "boot-warnings",
        "Game page",
        "Game popups and warnings",
        920.0,
    ),
    spec(
        "connection-privacy",
        "Game page",
        "External connection privacy notice",
    ),
    spec(
        "system-no-proton",
        "Game page",
        "Proton missing on game page",
    ),
    spec("coverage", "Game page", "Lines queued from playing"),
    spec("autofix-fresh", "Game page", "Auto fix off on fresh game"),
    tall(
        "autofix-translating",
        "Game page",
        "Auto fix while translating",
        860.0,
    ),
    spec("autofix-playing", "Game page", "Game running with Auto fix"),
    tall(
        "autofix-working",
        "Game page",
        "Auto fix translating live lines",
        860.0,
    ),
    tall(
        "autofix-stopped",
        "Game page",
        "Auto fix stopped with lines waiting",
        860.0,
    ),
    tall(
        "autofix-finishing",
        "Game page",
        "Auto fix finishing after game closed",
        860.0,
    ),
    tall(
        "autofix-later",
        "Game page",
        "Auto fix lines left from earlier session",
        860.0,
    ),
    tall(
        "autofix-together",
        "Game page",
        "Auto fix and Translate running together",
        860.0,
    ),
    spec("autofix-done", "Game page", "Auto fix session done"),
    spec("autofix-finished", "Game page", "Auto fix finished summary"),
    spec("mode-menu", "Game page", "More menu (game copy tooltip)"),
    spec(
        "mode-menu-draw-time",
        "Game page",
        "More menu (on screen only)",
    ),
    spec("mode-menu-copy", "Game page", "More menu (full game copy)"),
    spec(
        "mode-read-only",
        "Game page",
        "Read-only game folder notice",
    ),
    spec("mode-switching", "Game page", "Switching translation mode"),
    spec(
        "mode-switch-confirm",
        "Game page",
        "Switch mode with edited files dialog",
    ),
    // Translation editor
    spec("editor-browse", "Translation editor", "Browsing lines"),
    spec("editor-failed", "Translation editor", "Failed lines filter"),
    spec("editor-edit", "Translation editor", "Editing a translation"),
    spec(
        "editor-improve",
        "Translation editor",
        "AI Improve suggestion",
    ),
    // Translator
    tall("translator", "Translator", "Self Host catalogue", 1160.0),
    tall("translator-ready", "Translator", "Self Host ready", 1160.0),
    tall(
        "translator-pair-ja-fr",
        "Translator",
        "Japanese to French models",
        1160.0,
    ),
    tall(
        "translator-pair-warning",
        "Translator",
        "Model cannot translate selected pair",
        1160.0,
    ),
    tall(
        "translator-downloading",
        "Translator",
        "Downloading a model",
        1320.0,
    ),
    tall(
        "translator-licence",
        "Translator",
        "Model licence confirmation",
        1120.0,
    ),
    spec("translator-local", "Translator", "Local AI services"),
    spec(
        "translator-local-empty",
        "Translator",
        "Local AI services (none running)",
    ),
    spec("translator-external", "Translator", "External connections"),
    spec(
        "translator-external-empty",
        "Translator",
        "External connections (none saved)",
    ),
    spec("translator-thinking", "Translator", "Thinking level menu"),
    tall(
        "translator-add-connection",
        "Translator",
        "Add external connection form",
        1020.0,
    ),
    tall(
        "translator-network-scan",
        "Translator",
        "Scanning local network",
        920.0,
    ),
    // Settings
    tall("settings", "Settings", "All settings", 1160.0),
    spec(
        "settings-language-menu",
        "Settings",
        "Top-bar interface language menu open",
    ),
    tall(
        "settings-advanced",
        "Settings",
        "Advanced settings expanded",
        1360.0,
    ),
    tall(
        "settings-game-device",
        "Settings",
        "Game display GPU menu open",
        1160.0,
    ),
    tall(
        "disabled-gpu",
        "Settings",
        "Game display GPU disabled (tooltip)",
        1160.0,
    ),
    tall(
        "system-no-gamescope",
        "Settings",
        "Gamescope missing notice",
        1160.0,
    ),
    tall(
        "system-settings",
        "Settings",
        "System check section",
        1160.0,
    ),
    tall(
        "settings-delete-activity",
        "Settings",
        "Delete saved activity dialog",
        1160.0,
    ),
    // Activity
    spec("activity", "Activity", "All events"),
    spec("activity-translations", "Activity", "Translations filter"),
    spec("activity-ai", "Activity", "AI requests filter"),
    spec("activity-gameplay", "Activity", "Gameplay filter"),
    spec("activity-problems", "Activity", "Problems filter"),
    spec("activity-app", "Activity", "App filter"),
    spec("activity-search", "Activity", "Search filter"),
    spec("activity-badge", "Activity", "Unread problems badge"),
];

pub(super) struct Capture {
    output: PathBuf,
    scenes: Vec<SceneSpec>,
    index: usize,
    frame: u8,
    requested: bool,
    target_height: f32,
    grew: u8,
    captured_sizes: Vec<(u32, u32)>,
    entries: Option<Vec<Entry>>,
    activity_seeded: bool,
    original_translator: Option<crate::config::Settings>,
    /// Senders that keep a staged job's channel open while its scene is on
    /// screen; dropping one would end the job the screenshot is meant to show.
    preview_jobs: Vec<Sender<Msg>>,
}

/// Returns whether the capture needs the normal library refresh.
pub(super) fn setup(app: &mut App) -> bool {
    let Some(output) = std::env::var_os("RPGMRT_DEV_GUI_SHOTS") else {
        return true;
    };
    let scene = std::env::var("RPGMRT_DEV_GUI_SCENE").ok();
    let scenes: Vec<_> = SCENE_SPECS
        .iter()
        .copied()
        .filter(|spec| {
            let name = spec.id;
            scene.as_deref().is_none_or(|scene| {
                scene == name
                    || (scene == "gpu-settings" && is_gpu_settings_scene(name))
                    || (scene == "editor-suite" && name.starts_with("editor-"))
                    || (scene == "activity-suite" && name.starts_with("activity"))
                    || (scene == "disabled-suite" && name.starts_with("disabled-"))
                    || (scene == "system-suite" && name.starts_with("system-"))
                    || (scene == "autofix-suite" && name.starts_with("autofix-"))
                    || (scene == "progress-sections"
                        && matches!(
                            name,
                            "translating"
                                | "autofix-together"
                                | "autofix-working"
                                | "autofix-stopped"
                        ))
                    || (scene == "mode-suite" && name.starts_with("mode-"))
                    || (scene == "translator-suite" && is_translator_scene(name))
                    || (scene == "connections-suite"
                        && matches!(
                            name,
                            "translator-local"
                                | "translator-external"
                                | "translator-add-connection"
                                | "translator-network-scan"
                                | "connection-privacy"
                        ))
            })
        })
        .collect();
    if scenes.is_empty() {
        eprintln!("Unknown RPGMRT_DEV_GUI_SCENE.");
        return true;
    }
    let output = PathBuf::from(output);
    if let Err(error) = std::fs::create_dir_all(&output) {
        eprintln!("Could not create {}: {error}", output.display());
        return true;
    }
    let has_library_env = std::env::var_os("RPGMRT_DEV_GUI_LIBRARY").is_some();
    let load_library = has_library_env
        && scenes.iter().any(|spec| {
            let name = spec.id;
            !is_translator_scene(name)
                && !name.starts_with("library-")
                && !is_gpu_settings_scene(name)
                && !name.starts_with("activity")
                && !name.starts_with("editor-")
                && !name.starts_with("disabled-")
                && !name.starts_with("system-")
                && name != "connection-privacy"
        });
    let paths = if let Some(root) = std::env::var_os("RPGMRT_DEV_GUI_LIBRARY") {
        if load_library {
            serde_json::json!([PathBuf::from(root)])
        } else {
            serde_json::json!(["/home/player/Games"])
        }
    } else {
        serde_json::json!(["/home/player/Games"])
    };
    app.cfg.insert("library_paths".into(), paths);
    app.data_size = Some(Ok(2_450_000_000));
    app.set_detected_hardware(crate::runtime::Hardware::preview_devices().into());
    app.screenshot = Some(Capture {
        output,
        scenes,
        index: 0,
        frame: 0,
        requested: false,
        target_height: 800.0,
        grew: 0,
        captured_sizes: Vec::new(),
        entries: None,
        activity_seeded: false,
        original_translator: None,
        preview_jobs: Vec::new(),
    });
    load_library
}

impl App {
    pub(super) fn screenshot_scene(&self, expected: &str) -> bool {
        self.screenshot
            .as_ref()
            .and_then(|s| s.scenes.get(s.index))
            .is_some_and(|scene| scene.id == expected)
    }
}

pub(super) fn before_draw(app: &mut App, ctx: &egui::Context) {
    let Some(mut capture) = app.screenshot.take() else {
        return;
    };
    if capture.entries.is_none() {
        if app.busy() || app.library_ctl.is_some() {
            app.screenshot = Some(capture);
            return;
        }
        let entries = if app.entries.is_empty() {
            synthetic_base_entries()
        } else {
            app.entries.clone()
        };
        capture.entries = Some(entries);
    }
    if capture.frame == 0 {
        if let Some(spec) = capture.scenes.get(capture.index).copied() {
            let scene = spec.id;
            capture.target_height = spec.height;
            capture.grew = 0;
            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::vec2(
                spec.width,
                spec.height,
            )));
            let reason = match scene {
                "disabled-gpu" => i18n::tr("settings-playing-no-game-gpu"),
                "disabled-copy" => i18n::tr("game-more-open-copy-disabled"),
                "system-no-proton" => i18n::tr("system-check-no-proton"),
                _ => String::new(),
            };
            ctx.data_mut(|data| {
                data.clear();
                data.insert_temp(disabled_tooltip_id(), reason);
                data.insert_temp(
                    egui::Id::new("confirm_delete_saved_activity"),
                    scene == "settings-delete-activity",
                );
            });
            app.entries = capture.entries.as_ref().unwrap().clone();
            ctx.memory_mut(|memory| memory.close_popup());
            if let Some(cfg) = capture.original_translator.take() {
                app.cfg = cfg;
                app.read_settings();
                app.translator = translator::TranslatorPage::default();
            }
            if is_translator_scene(scene)
                || scene.starts_with("activity")
                || scene.starts_with("editor-")
                || scene == "connection-privacy"
                || scene.starts_with("unity-")
            {
                capture.original_translator = Some(app.cfg.clone());
            }
            app.cfg.insert(
                "library_paths".into(),
                serde_json::json!(["/home/player/Games"]),
            );
            app.data_size = Some(Ok(2_450_000_000));
            app.set_detected_hardware(crate::runtime::Hardware::preview_devices().into());
            app.system = Default::default();
            app.licence_prompt = None;
            app.confirm_forget = false;
            app.boot_reports.clear();
            capture.preview_jobs.clear();
            stage(app, scene, &mut capture.preview_jobs);
            if scene.starts_with("system-") {
                stage_system(app, scene);
            }
            if scene.starts_with("activity") {
                app.cfg
                    .insert("api_url".into(), "http://127.0.0.1:11434".into());
                app.cfg.insert("model".into(), "Qwen3.5 2B".into());
                stage_activity(app, scene, &mut capture.activity_seeded);
            }
        }
    }
    app.screenshot = Some(capture);
    ctx.request_repaint();
}

/// A synthetic Linux system with no Proton and no gamescope.
fn stage_system(app: &mut App, scene: &str) {
    use crate::requirements::{evaluate, Facts};

    let items = evaluate(&Facts {
        protons: Some(Vec::new()),
        gamescope: Some(false),
        vc_runtime: None,
        gpu_backends: None,
        free_space: Ok(212_000_000_000),
    });
    app.system.checked = Some("14:02:00".into());
    app.system.popup = (scene == "system-popup" || scene == "system-guide").then(|| {
        items
            .iter()
            .filter(|item| item.needs_attention())
            .cloned()
            .collect()
    });
    app.system.items = items;
    #[cfg(target_os = "linux")]
    app.protons.clear();
    match scene {
        "system-guide" => app.system.guide = Some("proton".into()),
        "system-vc-prompt" => {
            app.tab = Tab::Library;
            app.system.popup = None;
            app.system.vc_prompt = Some(None);
        }
        "system-settings" => app.tab = Tab::Settings,
        "system-no-gamescope" => {
            app.tab = Tab::Settings;
            app.gamescope = true;
            app.system.gamescope_notice = Some(true);
        }
        "system-no-proton" => {
            app.tab = Tab::Library;
            let path = PathBuf::from("/home/player/Games/Forest Promise");
            app.system
                .proton_needed
                .borrow_mut()
                .insert(path.clone(), true);
            app.entries = vec![Entry {
                path,
                name: "Forest Promise".into(),
                title: "Forest Promise".into(),
                engine: crate::engine::EngineKind::Mz,
                source: Some("Japanese".into()),
                target: app.target.clone(),
                progress: Some(library::Progress {
                    total: 986,
                    ..Default::default()
                }),
                supported: true,
                note: String::new(),
                status: library::Status::NeedTranslate,
                copy: None,
                is_copy: false,
                started: false,
                last_started: None,
                package_nw: false,
                native_linux: false,
                il2cpp: false,
            }];
            app.selected = Some(0);
        }
        _ => app.tab = Tab::Library,
    }
}

fn disabled_tooltip_id() -> egui::Id {
    egui::Id::new("screenshot disabled reason")
}

pub(super) fn show_disabled_tooltip(response: &egui::Response, reason: &str) -> bool {
    if response
        .ctx
        .data(|data| data.get_temp::<String>(disabled_tooltip_id()))
        .as_deref()
        .is_some_and(|want| !want.is_empty() && want == reason)
    {
        response.show_tooltip_text(reason);
        true
    } else {
        false
    }
}

fn is_gpu_settings_scene(scene: &str) -> bool {
    matches!(scene, "settings-game-device")
}

fn is_translator_scene(scene: &str) -> bool {
    matches!(
        scene,
        "translator"
            | "translator-ready"
            | "translator-pair-french"
            | "translator-pair-ja-en"
            | "translator-pair-ja-fr"
            | "translator-pair-warning"
            | "translator-licence"
            | "translator-local"
            | "translator-local-empty"
            | "translator-external"
            | "translator-external-empty"
            | "translator-thinking"
            | "translator-add-connection"
            | "translator-network-scan"
            | "translator-downloading"
            | "first-run-translator"
    )
}

fn preview_translator(app: &mut App, scene: &str) {
    use crate::runtime::{recommendation, Hardware};
    use translator::{LocalService, SourceTab};

    if scene == "translator-pair-french" {
        app.source = "English".into();
        app.target = "French".into();
    } else {
        app.source = "Japanese".into();
    }
    // Pair-specific models: listed but disabled for another pair.
    match scene {
        "translator-pair-ja-en" => app.target = "English".into(),
        "translator-pair-ja-fr" | "translator-pair-warning" => app.target = "French".into(),
        _ => {}
    }
    let name = std::env::var("RPGMRT_DEV_GUI_HARDWARE").unwrap_or_default();
    let hardware = Hardware::preview(&name);
    let (recommended, fast) = recommendation(&hardware, false).expect("catalogue for preview");
    app.translator.hardware = Some(hardware.into());
    app.translator.local = Some(if scene == "translator-local-empty" {
        Vec::new()
    } else {
        vec![LocalService {
            name: "Ollama",
            address: "http://127.0.0.1:11434".into(),
            models: vec![
                "fixture-quick".into(),
                "fixture-large".into(),
                "fixture-small".into(),
            ],
        }]
    });
    app.translator.tab = match scene {
        "translator-local" | "translator-local-empty" => SourceTab::Local,
        "translator-external"
        | "translator-external-empty"
        | "translator-thinking"
        | "translator-add-connection"
        | "translator-network-scan" => SourceTab::External,
        _ => SourceTab::SelfHost,
    };
    if scene == "translator-thinking" {
        // Use the connection and measured provider profile in the capture home.
        app.translator.tested = true;
        return;
    }
    if scene == "first-run-translator" {
        app.translator.preview_downloaded = None;
        app.translator.last_speed = None;
        app.cfg.insert(
            config::TRANSLATOR_KEY.into(),
            config::Translator::Endpoint.setting(),
        );
        app.cfg.remove("api_url");
        return;
    }
    let model = recommended.expect("recommended preview model");
    app.cfg.insert(
        config::TRANSLATOR_KEY.into(),
        config::Translator::Managed(&model.id).setting(),
    );
    if scene == "translator" {
        app.translator.preview_downloaded = None;
        app.translator.tested = false;
    } else {
        app.translator.preview_downloaded = Some(&model.id);
        app.translator.tested = true;
    }
    if matches!(scene, "translator-pair-warning" | "translator-licence") {
        let plamo = crate::runtime::catalogue_model("plamo-3-translate-0-8b")
            .expect("pair-specific preview model");
        if scene == "translator-licence" {
            app.licence_prompt = Some(translator::DownloadRequest {
                model: plamo,
                finish_setup: false,
            });
        } else {
            app.cfg.insert(
                config::TRANSLATOR_KEY.into(),
                config::Translator::Managed(&plamo.id).setting(),
            );
            app.translator.preview_downloaded = Some(&plamo.id);
        }
    }
    app.translator.last_speed = Some(match name.as_str() {
        "cpu" => 9,
        "laptop" => 30,
        _ => 38,
    });
    if scene == "translator-downloading" {
        let downloading = fast.expect("fast preview model");
        app.translator.download = Some(downloading);
        let total = usize::try_from(downloading.download.bytes).unwrap();
        let ctl = Ctl::default();
        ctl.set_progress(total * 63 / 100, total);
        app.ctl = Some(ctl);
        app.job = Some(JobKind::Download);
        app.phase = JobKind::Download;
    }
    if app.translator.tab == SourceTab::External {
        if scene == "translator-external-empty" {
            app.translator.online_connections.clear();
            app.cfg.insert("connections".into(), serde_json::json!([]));
        } else {
            let profile = crate::connections::Connection {
                id: "fixture-lan".into(),
                name: "Living-room PC".into(),
                address: "http://192.168.1.50:8080".into(),
                model: "fixture-large".into(),
                price_per_million: None,
                has_key: false,
                thinking: None,
            };
            app.translator.online_connections.insert(profile.id.clone());
            app.cfg
                .insert("connections".into(), serde_json::json!([profile]));
        }
    }
    if scene == "translator-add-connection" {
        app.translator.connecting = true;
        app.translator.draft_name = "Hosted API".into();
        app.api_url = "https://api.example.com".into();
        app.model.clear();
    }
    if scene == "translator-network-scan" {
        let ctl = Ctl::default();
        ctl.set_progress(614, 1518);
        app.translator.scan = Some(ctl);
    }
}

fn stage(app: &mut App, scene: &str, keep: &mut Vec<Sender<Msg>>) {
    app.job = None;
    app.game_jobs.clear();
    app.launch_jobs.clear();
    app.ctl = None;
    app.cancel = None;
    app.scan = None;
    app.run_progress = progress::RunProgress::default();
    app.started = Some(std::time::Instant::now() - std::time::Duration::from_secs(42));
    app.first_run = None;
    app.error = None;
    app.error_details = false;
    app.confirm_clear = false;
    app.confirm_rebuild = false;
    app.confirm_switch = None;
    app.activity.set_open(false);
    app.tab = Tab::Library;
    app.source = "Auto".into();
    app.target = flow::target_language(&app.cfg);
    app.filter.clear();
    app.editor = None;
    // A preview session owns no files; dropping it touches nothing.
    app.auto_fix = None;
    app.auto_fix_last.clear();
    app.handed_done = None;
    app.untranslated.clear();
    app.gamescope = false;
    app.cfg.playing.games = None;
    app.cfg.playing.unity_il2cpp = None;
    if scene.starts_with("editor-") {
        editor::stage(app, scene);
        return;
    }
    if scene == "library-empty" {
        app.entries.clear();
        app.selected = None;
        return;
    }
    if scene == "library-no-match" {
        stage_library(app, scene);
        app.filter = "zzzz-no-match".into();
        app.selected = None;
        return;
    }
    if scene.starts_with("library-") {
        stage_library(app, scene);
        return;
    }
    let script = match scene {
        "japanese" => Script::Hiragana,
        "chinese" => Script::Han,
        "cyrillic" => Script::Cyrillic,
        _ => Script::Hangul,
    };
    let find = |script| {
        app.entries.iter().position(|entry| {
            entry.is_game()
                && entry.title.chars().any(|c| c.script() == script)
                && (script != Script::Han
                    || !entry.title.chars().any(|c| {
                        matches!(
                            c.script(),
                            Script::Hiragana | Script::Katakana | Script::Hangul
                        )
                    }))
        })
    };
    let requested = find(script).or_else(|| {
        (script == Script::Hiragana)
            .then(|| find(Script::Katakana))
            .flatten()
    });
    let override_folder = std::env::var("RPGMRT_DEV_GUI_FOLDER").ok();
    let override_index =
        override_folder.and_then(|folder| app.entries.iter().position(|e| e.name == folder));
    let representative = override_index
        .or(requested)
        .or_else(|| find(Script::Hangul))
        .or_else(|| app.entries.iter().position(Entry::is_game));
    let languages = matches!(scene, "korean" | "japanese" | "chinese" | "cyrillic");
    if languages {
        if let Some(index) = representative {
            if let Ok(title) = std::env::var("RPGMRT_DEV_GUI_TITLE") {
                app.entries[index].title = title;
            } else if requested.is_none() {
                eprintln!("Native preview {scene}: no supported title in that script.");
            }
            app.filter.clone_from(&app.entries[index].name);
        }
    }

    let selected = representative.map(|i| app.entries[i].path.clone());
    if scene != "library" && !languages {
        // A small window on the sample library leaves room to see each group
        // in the same frame. Only these preview counts are simulated.
        let mut count = 0;
        app.entries.retain(|entry| {
            if entry.is_game() && selected.as_ref() != Some(&entry.path) {
                count += 1;
                count <= 4
            } else {
                true
            }
        });
    }
    app.selected = if matches!(scene, "library" | "unsupported") || scene.starts_with("first-run") {
        None
    } else {
        selected.as_ref().and_then(|path| {
            app.entries
                .iter()
                .position(|entry| entry.is_game() && &entry.path == path)
        })
    };
    let mut auto_fix_game = None;
    for (index, entry) in app
        .entries
        .iter_mut()
        .enumerate()
        .filter(|(_, e)| e.is_game())
    {
        if Some(index) != app.selected {
            let translated = match index {
                0 => 2190,
                1 => 1000,
                _ => 0,
            };
            if !matches!(
                scene,
                "library" | "korean" | "japanese" | "chinese" | "cyrillic"
            ) {
                entry.progress = Some(library::Progress {
                    total: 2190,
                    translated,
                    ..Default::default()
                });
            }
            continue;
        }
        let source = match scene {
            "japanese" | "coverage" => "Japanese",
            scene if scene.starts_with("mode-") => "Japanese",
            scene if scene.starts_with("autofix-") => "Japanese",
            "chinese" => "Chinese Traditional",
            "cyrillic" => "Russian",
            _ => "Korean",
        };
        entry.source = Some(source.into());
        app.source = source.into();
        let pair = PairKey::new(entry.path.clone(), source, &app.target);
        entry.progress = Some(library::Progress {
            total: 2190,
            translated: match scene {
                "translated" | "more-menu" | "clear" | "untranslated-left" => 2190,
                scene if scene.starts_with("mode-") => 2190,
                "translating" | "translating-switch" | "error" | "error-details" => 1000,
                "autofix-translating" => 3100,
                "autofix-together" => 3100,
                scene if scene.starts_with("autofix-") && scene != "autofix-fresh" => 5000,
                _ => 0,
            },
            title: Some("A translated sample title".into()),
            refused: 0,
            ..Default::default()
        });
        // Pressing Translate puts the game under Translated at once
        // (`translate_selected` marks it started), so a translating preview does too.
        if matches!(
            scene,
            "translating" | "translating-switch" | "autofix-translating"
        ) {
            entry.started = true;
            entry.last_started = Some(std::time::SystemTime::now());
        }
        if scene.starts_with("autofix-") {
            let progress = entry.progress.as_mut().expect("set above");
            progress.total = 5000;
            let path = entry.path.clone();
            let (queued, fixed, couldnt) = match scene {
                "autofix-translating" => (12, 9, 1),
                _ => (3, 27, 2),
            };
            if matches!(scene, "autofix-translating" | "autofix-playing") {
                app.auto_fix_preview = Some(AutoFixState {
                    session: crate::autofix::Session::preview(path.clone(), queued, fixed, couldnt),
                });
            }
            auto_fix_game = Some(path.clone());
            if scene == "autofix-done" {
                app.auto_fix_last.insert(
                    path.clone(),
                    crate::autofix::Summary {
                        skipped: Default::default(),
                        fixed: 36,
                        couldnt: vec![
                            "\\C[2]封印の書\\C[0]を手に入れた！".into(),
                            "……っ、\\N[1]……！".into(),
                            "宝箱は空っぽだ。".into(),
                        ],
                        left: 0,
                        ..Default::default()
                    },
                );
            }
            // Auto fix is on for these previews except the untranslated one.
            if let Ok(key) = crate::cache::game_key(&path) {
                let on = scene != "autofix-fresh";
                app.cfg
                    .playing
                    .games
                    .get_or_insert_default()
                    .entry(key)
                    .or_default()
                    .auto_fix = Some(on);
            }
        }
        if scene.starts_with("mode-") {
            // Each game remembers its mode: a game copy for these two.
            let mode = match scene {
                "mode-copy" | "mode-switching" | "mode-menu-copy" => "copy",
                "mode-menu-draw-time" | "mode-draw-time" => "draw_time",
                _ => "load_time",
            };
            if let Ok(key) = crate::cache::game_key(&entry.path) {
                app.cfg
                    .playing
                    .games
                    .get_or_insert_default()
                    .entry(key)
                    .or_default()
                    .mode = crate::game_mode::GameMode::parse(mode).ok();
            }
            if scene == "mode-switch-confirm" {
                app.confirm_switch = Some((
                    entry.path.clone(),
                    ["data/Map004.json", "data/Map017.json", "data/System.json"]
                        .map(String::from)
                        .to_vec(),
                ));
            }
        }
        if scene == "untranslated-left" {
            let left = [
                "\\C[2]封印の書\\C[0]を手に入れた！\\I[176]",
                "\\V[12]ゴールドを支払いますか？",
                "……っ、\\N[1]……！",
                "宝箱は空っぽだ。",
            ]
            .into_iter()
            .map(String::from)
            .collect();
            app.untranslated.insert(pair, left);
        }
        if scene == "long-names" {
            entry.name = "The Extraordinary Chronicles of the Clockwork Observatory in the Northern Archipelago (Director's Cut)".into();
            entry.title = "北方群島の時計仕掛けの天文台をめぐる驚くべき年代記・完全版".into();
            entry.source = Some("Japanese".into());
            app.source = "Japanese".into();
            if let Some(progress) = entry.progress.as_mut() {
                progress.title = Some(
                    "The Extraordinary Chronicles of the Clockwork Observatory in the Northern Archipelago"
                        .into(),
                );
                progress.translated = 1480;
            }
        }
        if matches!(scene, "unity-mono" | "unity-il2cpp-off" | "unity-il2cpp-on") {
            entry.engine = crate::engine::EngineKind::Unity;
            entry.name = "Clockwork Harbor".into();
            entry.title = "時計仕掛けの港".into();
            entry.source = Some("Japanese".into());
            app.source = "Japanese".into();
            entry.il2cpp = scene != "unity-mono";
            app.cfg.playing.unity_il2cpp = Some(scene == "unity-il2cpp-on");
            entry.progress = Some(library::Progress {
                total: if scene == "unity-mono" { 1420 } else { 0 },
                translated: 0,
                unscanned: false,
                ..Default::default()
            });
        }
        if scene == "confirm-forget" {
            app.confirm_forget = true;
        }
        if scene == "rebuild" {
            app.confirm_rebuild = true;
        }
        if scene == "clear" {
            app.confirm_clear = true;
        }
        if matches!(scene, "error" | "error-details") {
            app.error = Some((
                "Could not reach the translator at http://127.0.0.1:11434.\n\nCaused by:\n    connection refused (os error 111)"
                    .into(),
                JobKind::Translate,
            ));
            app.error_details = scene == "error-details";
        }
        if scene == "boot-warnings" {
            let copy = workdir::copy_path_for(&entry.path, &app.target);
            let mut report = runner::BootReport::default();
            report.problems.push(
                "The game reported a missing plugin asset at startup: img/system/Window_Alt.png"
                    .into(),
            );
            report
                .problems
                .push("Could not load optional audio bank: audio/se/se_wind.ogg".into());
            app.boot_reports.insert(copy, report);
        }
    }

    if let Some(path) = auto_fix_game {
        stage_auto_fix_progress(app, scene, &path);
    }
    if is_translator_scene(scene) {
        preview_translator(app, scene);
    }
    // Keep the staged Translate job alive until its scene has been captured.
    if matches!(
        scene,
        "translating" | "translating-switch" | "autofix-translating" | "autofix-together"
    ) {
        if let Some(path) = app
            .selected
            .and_then(|index| app.entries.get(index))
            .map(|entry| entry.path.clone())
        {
            let (tx, messages) = channel();
            let ctl = Ctl::default();
            ctl.stage("batch 13/27");
            ctl.set_progress(12, 27);
            ctl.bump(12, 27, 0);
            if scene == "translating-switch" {
                let mut chosen = app.cfg.clone();
                chosen.insert(
                    config::TRANSLATOR_KEY.into(),
                    config::Translator::Managed("index-translate-9b").setting(),
                );
                ctl.request_switch(chosen.clone(), "Index-Translate 9B".into());
                app.cfg = chosen;
            }
            let preview_lpm = if matches!(scene, "autofix-together" | "autofix-translating") {
                1_030
            } else {
                890
            };
            app.game_jobs.insert(
                path,
                GameJob {
                    kind: JobKind::Translate,
                    ctl,
                    started: std::time::Instant::now() - std::time::Duration::from_secs(83),
                    progress: progress::RunProgress::preview(preview_lpm, 12),
                    messages,
                    base_translated: 0,
                    base_total: 0,
                },
            );
            keep.push(tx);
        }
    }
    // These scenes show the Play button in place of a launching panel.
    if matches!(scene, "launch-preparing" | "launch-starting") {
        if let Some(path) = app
            .selected
            .and_then(|index| app.entries.get(index))
            .map(|entry| entry.path.clone())
        {
            let (tx, messages) = channel();
            let ctl = Ctl::default();
            if scene == "launch-preparing" {
                ctl.stage(flow::PREPARING_COPY);
                ctl.set_progress(1_840, 4_372);
            } else {
                ctl.stage(flow::STARTING_GAME);
            }
            app.launch_jobs.insert(
                path,
                GameJob {
                    kind: JobKind::Launch,
                    ctl,
                    started: std::time::Instant::now(),
                    progress: progress::RunProgress::default(),
                    messages,
                    base_translated: 0,
                    base_total: 0,
                },
            );
            keep.push(tx);
        }
    }
    match scene {
        "settings"
        | "settings-language-menu"
        | "settings-advanced"
        | "settings-delete-activity"
        | "autofix-settings"
        | "mode-settings" => app.tab = Tab::Settings,
        "settings-game-device" => {
            app.tab = Tab::Settings;
            // A fixed machine, so captures never show the capturing PC's hardware.
            app.set_detected_hardware(crate::runtime::Hardware::preview_devices().into());
        }
        "disabled-gpu" => {
            app.tab = Tab::Settings;
            app.set_detected_hardware(crate::runtime::Hardware::preview("cpu").into());
        }
        "translator"
        | "translator-ready"
        | "translator-pair-french"
        | "translator-pair-ja-en"
        | "translator-pair-ja-fr"
        | "translator-pair-warning"
        | "translator-licence"
        | "translator-local"
        | "translator-local-empty"
        | "translator-external"
        | "translator-external-empty"
        | "translator-thinking"
        | "translator-add-connection"
        | "translator-network-scan"
        | "translator-downloading" => app.tab = Tab::Translator,
        "connection-privacy" | "disabled-copy" => {
            app.cfg.insert(
                "api_url".into(),
                if scene == "connection-privacy" {
                    "https://api.example.com"
                } else {
                    "http://127.0.0.1:1234"
                }
                .into(),
            );
            app.cfg.insert("model".into(), "fixture-hosted".into());
            app.cfg.insert(
                config::TRANSLATOR_KEY.into(),
                config::Translator::Endpoint.setting(),
            );
            app.entries = vec![Entry {
                path: PathBuf::from("/home/player/Games/Cellar"),
                name: "Cellar".into(),
                title: "Cellar".into(),
                engine: crate::engine::EngineKind::Mz,
                source: Some("French".into()),
                target: app.target.clone(),
                progress: Some(library::Progress {
                    total: 42,
                    translated: 10,
                    tokens: crate::connections::TokenEstimate {
                        input: 963,
                        output: 186,
                    },
                    ..Default::default()
                }),
                supported: true,
                note: String::new(),
                status: library::Status::NeedTranslate,
                copy: None,
                is_copy: false,
                started: false,
                last_started: None,
                package_nw: false,
                native_linux: false,
                il2cpp: false,
            }];
            app.selected = Some(0);
        }
        "first-run-language" => app.first_run = Some(Step::Language),
        "first-run-translator" => app.first_run = Some(Step::Translator),
        "first-run-folders" => app.first_run = Some(Step::Folders),
        _ => (),
    }
}

/// The six states of Auto fix's progress card, with the mockup's numbers.
fn stage_auto_fix_progress(app: &mut App, scene: &str, path: &Path) {
    use crate::autofix::Session;
    use crate::engine::Area;
    let areas = [Area::Map(4), Area::Scene("Scene_Item".into())];
    let second = std::time::Duration::from_secs(1);
    let session = match scene {
        "autofix-working" => {
            let mut session = Session::preview(path.to_owned(), 58, 48, 0);
            session.preview_place(4, "Old Harbor", 22);
            session.preview_state(false, false, (0, 0, 0), 48 * second, &areas);
            session
        }
        "autofix-stopped" => {
            let mut session = Session::preview(path.to_owned(), 58, 48, 0);
            session.preview_place(4, "Old Harbor", 22);
            session.preview_state(false, true, (0, 0, 0), 48 * second, &areas);
            // Seen since Stop: Queued goes up, the card stays still.
            session.preview_offer(3);
            session
        }
        "autofix-finishing" => {
            let mut session = Session::preview(path.to_owned(), 38, 34, 1);
            session.preview_state(true, false, (12, 12, 0), 72 * second, &[]);
            session
        }
        "autofix-together" => {
            let mut session = Session::preview(path.to_owned(), 14, 6, 0);
            session.preview_handed();
            app.handed_done = Some((path.to_owned(), 6));
            session
        }
        "autofix-finished" => {
            app.auto_fix_last.insert(
                path.to_owned(),
                crate::autofix::Summary {
                    fixed: 59,
                    couldnt: vec!["preview failed 0".into(), "preview failed 1".into()],
                    finished: true,
                    ..Default::default()
                },
            );
            return;
        }
        _ => return,
    };
    app.auto_fix_preview = Some(AutoFixState { session });
}

pub(super) fn translation_preview(playing: bool) -> pipeline::Snapshot {
    use pipeline::{CurrentWork, Section, Sections};
    let mut sections = Sections::with_sections([
        Section::OnScreen,
        Section::Menus,
        Section::Story,
        Section::Other,
    ]);
    *sections.count(Section::Menus) = pipeline::SectionProgress {
        section: Section::Menus,
        done: 310,
        total: 310,
        queued: 0,
        failed: 0,
    };
    *sections.count(Section::Story) = pipeline::SectionProgress {
        section: Section::Story,
        done: if playing { 2_050 } else { 1_860 },
        total: 4_900,
        queued: if playing { 9 } else { 0 },
        failed: if playing { 3 } else { 0 },
    };
    sections.count(Section::Other).total = 2_300;
    sections.current = Some(CurrentWork {
        section: if playing {
            Section::OnScreen
        } else {
            Section::Story
        },
        place: None,
        time_left: Some(std::time::Duration::from_secs(if playing {
            300
        } else {
            360
        })),
    });
    if playing {
        *sections.count(Section::OnScreen) = pipeline::SectionProgress {
            section: Section::OnScreen,
            done: 6,
            total: 9,
            queued: 3,
            failed: 0,
        };
    }
    pipeline::Snapshot {
        stage: "batch 13/27".into(),
        done: 12,
        total: 27,
        translated: 27,
        failed: 0,
        parallelism: 4,
        processed: 27,
        pending: 6_400,
        title: None,
        sections,
    }
}

pub(super) fn after_draw(app: &mut App, ctx: &egui::Context) {
    let Some(capture) = app.screenshot.as_mut() else {
        return;
    };
    if capture.entries.is_none() {
        return;
    }
    if let Some(spec) = capture.scenes.get(capture.index).copied() {
        let image = ctx.input(|input| {
            input.events.iter().find_map(|event| {
                if let egui::Event::Screenshot { image, .. } = event {
                    Some(image.clone())
                } else {
                    None
                }
            })
        });
        if capture.requested {
            if let Some(image) = image {
                let path = capture.output.join(format!("{}.ppm", spec.id));
                if let Err(error) = write_image(&path, &image) {
                    eprintln!("Could not write {}: {error}", path.display());
                }
                if let Err(error) = write_scene_json(&capture.output, spec, &image, ctx) {
                    eprintln!("Could not write {}.json: {error}", spec.id);
                }
                capture
                    .captured_sizes
                    .push((image.width() as u32, image.height() as u32));
                capture.frame = 0;
                capture.requested = false;
                capture.index += 1;
            }
        } else {
            let screen = ctx.screen_rect();
            let resized = (screen.width() - spec.width).abs() < 4.0
                && (screen.height() - capture.target_height).abs() < 4.0;
            let keep_scrollable = spec.id.starts_with("editor-") || spec.id.starts_with("activity");
            if capture.frame >= 4 && resized && !keep_scrollable && capture.grew < 2 {
                let overflow = measure_vertical_overflow(ctx);
                if overflow > 2.0 && capture.target_height < 1960.0 {
                    let next = (capture.target_height + overflow.ceil() + 28.0).min(1960.0);
                    eprintln!(
                        "[audit-grow] {}: overflow +{:.0}px ({:.0} -> {:.0})",
                        spec.id, overflow, capture.target_height, next
                    );
                    capture.target_height = next;
                    capture.grew += 1;
                    capture.frame = 1;
                    ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::vec2(
                        spec.width,
                        capture.target_height,
                    )));
                    ctx.request_repaint();
                    return;
                }
            }
            if (capture.frame >= 4 && resized) || capture.frame >= 24 {
                ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::UserData::default()));
                capture.requested = true;
            }
            capture.frame = capture.frame.saturating_add(1);
        }
    }
    if capture.index == capture.scenes.len() {
        if let Err(error) =
            write_index_json(&capture.output, &capture.scenes, &capture.captured_sizes)
        {
            eprintln!("Could not write index.json: {error}");
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }
}

fn measure_shape_overflow(
    clip_rect: egui::Rect,
    shape: &egui::Shape,
    viewport: egui::Rect,
    max_overflow: &mut f32,
) {
    match shape {
        egui::Shape::Vec(children) => {
            for child in children {
                measure_shape_overflow(clip_rect, child, viewport, max_overflow);
            }
        }
        egui::Shape::Rect(rect_shape) if rect_shape.blur_width > 0.0 => {}
        egui::Shape::Rect(_) | egui::Shape::Text(_) => {
            // Only consider scroll areas reaching near the bottom of the window
            // (page / main panel scroll areas, not small fixed-height dialogs).
            if clip_rect.max.y < viewport.max.y - 64.0 || clip_rect.max.y > viewport.max.y + 4.0 {
                return;
            }
            let raw = shape.visual_bounding_rect();
            if !raw.is_finite() || raw.height() <= 1.0 || raw.height() >= viewport.height() * 0.95 {
                return;
            }
            let overflow = raw.max.y - clip_rect.max.y;
            if overflow > 2.0 && overflow < 2000.0 {
                *max_overflow = max_overflow.max(overflow);
            }
        }
        _ => {}
    }
}

fn measure_vertical_overflow(ctx: &egui::Context) -> f32 {
    let viewport = ctx.screen_rect();
    let layers: Vec<egui::LayerId> = ctx.memory(|m| m.layer_ids().collect());
    let mut max_overflow = 0.0_f32;
    ctx.graphics(|graphics| {
        for layer_id in layers {
            if layer_id.order == egui::Order::Debug {
                continue;
            }
            let Some(paint_list) = graphics.get(layer_id) else {
                continue;
            };
            for clipped in paint_list.all_entries() {
                measure_shape_overflow(
                    clipped.clip_rect,
                    &clipped.shape,
                    viewport,
                    &mut max_overflow,
                );
            }
        }
    });
    max_overflow
}

fn write_image(path: &Path, image: &egui::ColorImage) -> std::io::Result<()> {
    use std::io::{BufWriter, Write as _};
    let mut output = BufWriter::new(std::fs::File::create(path)?);
    write!(output, "P6\n{} {}\n255\n", image.width(), image.height())?;
    for pixel in &image.pixels {
        output.write_all(&[pixel.r(), pixel.g(), pixel.b()])?;
    }
    output.flush()
}

fn synthetic_base_entries() -> Vec<Entry> {
    let game = |name: &str, title: &str, source: &str, engine| Entry {
        path: PathBuf::from("/home/player/Games").join(name),
        name: name.into(),
        engine,
        title: title.into(),
        progress: Some(library::Progress {
            total: 2190,
            translated: 0,
            ..Default::default()
        }),
        source: Some(source.into()),
        target: "English".into(),
        supported: true,
        note: String::new(),
        status: library::Status::NeedTranslate,
        copy: None,
        is_copy: false,
        started: false,
        last_started: None,
        package_nw: false,
        native_linux: false,
        il2cpp: false,
    };
    vec![
        game(
            "Sample A",
            "유령 아파트",
            "Korean",
            crate::engine::EngineKind::Mz,
        ),
        game(
            "Sample B",
            "森の約束",
            "Japanese",
            crate::engine::EngineKind::Mz,
        ),
        game(
            "Sample C",
            "星辰物語",
            "Chinese Traditional",
            crate::engine::EngineKind::Mv,
        ),
        game(
            "Sample D",
            "Ночной поезд",
            "Russian",
            crate::engine::EngineKind::Mz,
        ),
        game(
            "Sample E",
            "Lumière du Lac",
            "French",
            crate::engine::EngineKind::Mv,
        ),
        Entry {
            path: PathBuf::from("/home/player/Games/SampleVN"),
            name: "SampleVN".into(),
            engine: crate::engine::EngineKind::RenPy,
            title: String::new(),
            progress: None,
            source: None,
            target: String::new(),
            supported: false,
            note: "Ren'Py — not supported".into(),
            status: library::Status::Unsupported,
            copy: None,
            is_copy: false,
            started: false,
            last_started: None,
            package_nw: false,
            native_linux: false,
            il2cpp: false,
        },
    ]
}

#[derive(serde::Serialize)]
struct SceneMap<'a> {
    scene: &'a str,
    page: &'a str,
    state: &'a str,
    width: usize,
    height: usize,
    elements: Vec<ElementEntry>,
}

#[derive(serde::Serialize)]
struct ElementEntry {
    role: &'static str,
    label: String,
    rect: [u32; 4],
    disabled: bool,
}

#[derive(serde::Serialize)]
struct IndexPage<'a> {
    page: &'a str,
    scenes: Vec<IndexScene<'a>>,
}

#[derive(serde::Serialize)]
struct IndexScene<'a> {
    scene: &'a str,
    state: &'a str,
    image: String,
    elements: String,
    width: u32,
    height: u32,
}

fn write_index_json(
    output: &Path,
    scenes: &[SceneSpec],
    captured_sizes: &[(u32, u32)],
) -> std::io::Result<()> {
    let mut pages: Vec<IndexPage<'_>> = Vec::new();
    for (idx, spec) in scenes.iter().enumerate() {
        let (width, height) = captured_sizes.get(idx).copied().unwrap_or((
            spec.width.round().max(0.0) as u32,
            spec.height.round().max(0.0) as u32,
        ));
        let entry = IndexScene {
            scene: spec.id,
            state: spec.state,
            image: format!("{}.png", spec.id),
            elements: format!("{}.json", spec.id),
            width,
            height,
        };
        if let Some(last) = pages.last_mut().filter(|p| p.page == spec.page) {
            last.scenes.push(entry);
        } else {
            pages.push(IndexPage {
                page: spec.page,
                scenes: vec![entry],
            });
        }
    }
    let payload = serde_json::json!({
        "pages": pages,
        "total_scenes": scenes.len(),
    });
    let json = serde_json::to_string_pretty(&payload).map_err(std::io::Error::other)?;
    std::fs::write(output.join("index.json"), json)
}

struct CapturedBox {
    rect: egui::Rect,
    corner_radius: u8,
    fill: egui::Color32,
    order: egui::Order,
}

struct CapturedText {
    rect: egui::Rect,
    text: String,
    font_size: f32,
    disabled: bool,
    order: egui::Order,
}

struct LayerShapes {
    order: egui::Order,
    boxes: Vec<CapturedBox>,
    texts: Vec<CapturedText>,
    occluders: Vec<egui::Rect>,
}

fn is_faded_color(c: egui::Color32, fade: egui::Color32) -> bool {
    if c == egui::Color32::TRANSPARENT {
        return false;
    }
    const BASES: &[egui::Color32] = &[
        theme::INK,
        theme::ACCENT,
        theme::MUTED,
        theme::ERROR,
        theme::WARN,
        theme::OK,
        theme::SURFACE,
        theme::SELECTED,
        theme::POPUP_FILL,
        theme::BORDER,
    ];
    BASES
        .iter()
        .any(|&base| egui::ecolor::tint_color_towards(base, fade) == c)
}

fn flatten_shape(
    clip_rect: egui::Rect,
    shape: &egui::Shape,
    viewport: egui::Rect,
    fade: egui::Color32,
    layer: &mut LayerShapes,
) {
    let order = layer.order;
    match shape {
        egui::Shape::Vec(children) => {
            for child in children {
                flatten_shape(clip_rect, child, viewport, fade, layer);
            }
        }
        egui::Shape::Rect(rect_shape) => {
            // Skip drop shadows (blur_width > 0) so dialogs/menus don't emit duplicate boxes.
            if rect_shape.blur_width > 0.0 {
                return;
            }
            let visible_fill = rect_shape.fill.a() > 0;
            let visible_stroke = rect_shape.stroke.width > 0.0 && rect_shape.stroke.color.a() > 0;
            if !visible_fill && !visible_stroke {
                return;
            }
            let rect = rect_shape
                .visual_bounding_rect()
                .intersect(clip_rect)
                .intersect(viewport);
            if rect.width() < 6.0 || rect.height() < 6.0 {
                return;
            }
            // Opaque shapes on higher layers occlude elements painted underneath.
            // Semi-transparent modal backdrops (alpha ~140-154) are NOT occluders.
            if order != egui::Order::Background
                && rect_shape.fill.a() >= 200
                && rect.width() >= 16.0
                && rect.height() >= 16.0
            {
                layer.occluders.push(rect);
            }
            if rect.width() >= viewport.width() * 0.90 && rect.height() >= viewport.height() * 0.85
            {
                return;
            }
            if rect.height() >= viewport.height() * 0.85 && rect.width() >= viewport.width() * 0.22
            {
                return;
            }
            layer.boxes.push(CapturedBox {
                rect,
                corner_radius: rect_shape.corner_radius.nw,
                fill: rect_shape.fill,
                order,
            });
        }
        egui::Shape::Text(text_shape) => {
            let text = text_shape.galley.text().trim();
            if text.is_empty() {
                return;
            }
            let rect = text_shape
                .visual_bounding_rect()
                .intersect(clip_rect)
                .intersect(viewport);
            if rect.width() <= 1.0 || rect.height() <= 1.0 {
                return;
            }
            let font_size = text_shape
                .galley
                .job
                .sections
                .iter()
                .map(|s| s.format.font_id.size)
                .fold(0.0_f32, f32::max);
            let font_size = if font_size > 0.0 { font_size } else { 13.0 };
            let disabled = text_shape.opacity_factor < 0.75
                || is_faded_color(text_shape.fallback_color, fade)
                || text_shape
                    .override_text_color
                    .is_some_and(|c| is_faded_color(c, fade));
            layer.texts.push(CapturedText {
                rect,
                text: truncate_label(text, 120),
                font_size,
                disabled,
                order,
            });
        }
        _ => {}
    }
}

fn truncate_label(text: &str, max_chars: usize) -> String {
    let cleaned: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = cleaned.chars();
    let short: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{short}…")
    } else {
        short
    }
}

fn to_pixel_rect(
    rect: egui::Rect,
    scale_x: f32,
    scale_y: f32,
    img_w: u32,
    img_h: u32,
) -> Option<[u32; 4]> {
    let x0 = (rect.min.x * scale_x).round().clamp(0.0, img_w as f32) as u32;
    let y0 = (rect.min.y * scale_y).round().clamp(0.0, img_h as f32) as u32;
    let x1 = (rect.max.x * scale_x).round().clamp(0.0, img_w as f32) as u32;
    let y1 = (rect.max.y * scale_y).round().clamp(0.0, img_h as f32) as u32;
    if x1 <= x0 || y1 <= y0 {
        None
    } else {
        Some([x0, y0, x1 - x0, y1 - y0])
    }
}

/// Subtract opaque rects from higher layers, returning the largest remaining
/// visible rectangle or `None` if the element is fully covered.
fn subtract_occluders(rect: egui::Rect, occluders: &[egui::Rect]) -> Option<egui::Rect> {
    if occluders.is_empty() {
        return Some(rect);
    }
    let mut pieces = vec![rect];
    for &occ in occluders {
        let mut next = Vec::with_capacity(pieces.len());
        for p in pieces {
            let inter = p.intersect(occ);
            if !inter.is_positive() {
                next.push(p);
                continue;
            }
            // Top strip
            if inter.min.y > p.min.y + 1.0 {
                next.push(egui::Rect::from_min_max(
                    p.min,
                    egui::pos2(p.max.x, inter.min.y),
                ));
            }
            // Bottom strip
            if p.max.y > inter.max.y + 1.0 {
                next.push(egui::Rect::from_min_max(
                    egui::pos2(p.min.x, inter.max.y),
                    p.max,
                ));
            }
            // Left strip
            if inter.min.x > p.min.x + 1.0 {
                next.push(egui::Rect::from_min_max(
                    egui::pos2(p.min.x, inter.min.y),
                    egui::pos2(inter.min.x, inter.max.y),
                ));
            }
            // Right strip
            if p.max.x > inter.max.x + 1.0 {
                next.push(egui::Rect::from_min_max(
                    egui::pos2(inter.max.x, inter.min.y),
                    egui::pos2(p.max.x, inter.max.y),
                ));
            }
        }
        pieces = next;
        if pieces.is_empty() {
            return None;
        }
    }
    let best = pieces
        .into_iter()
        .max_by(|a, b| (a.width() * a.height()).total_cmp(&(b.width() * b.height())))?;
    if best.width() < 4.0 || best.height() < 4.0 {
        None
    } else {
        Some(best)
    }
}

fn nearby_row_label(b: &CapturedBox, texts: &[CapturedText]) -> String {
    texts
        .iter()
        .filter(|t| {
            (t.rect.center().y - b.rect.center().y).abs() <= 16.0
                && (t.rect.max.x <= b.rect.min.x + 8.0 || t.rect.min.x >= b.rect.max.x - 8.0)
                && (t.rect.center().x - b.rect.center().x).abs() <= 360.0
        })
        .min_by(|a, c| {
            (a.rect.center().x - b.rect.center().x)
                .abs()
                .total_cmp(&(c.rect.center().x - b.rect.center().x).abs())
        })
        .map(|t| t.text.clone())
        .unwrap_or_default()
}

fn write_scene_json(
    output: &Path,
    spec: SceneSpec,
    image: &egui::ColorImage,
    ctx: &egui::Context,
) -> std::io::Result<()> {
    let viewport = ctx.screen_rect();
    let img_w = image.width() as u32;
    let img_h = image.height() as u32;
    let scale_x = if viewport.width() > 0.0 {
        img_w as f32 / viewport.width()
    } else {
        ctx.pixels_per_point()
    };
    let scale_y = if viewport.height() > 0.0 {
        img_h as f32 / viewport.height()
    } else {
        ctx.pixels_per_point()
    };

    let fade = ctx.style().visuals.fade_out_to_color();
    let faded_bg = egui::ecolor::tint_color_towards(theme::BACKGROUND, fade);
    let layers: Vec<egui::LayerId> = ctx.memory(|m| m.layer_ids().collect());
    let mut layer_shapes: Vec<LayerShapes> = Vec::new();

    ctx.graphics(|graphics| {
        for layer_id in layers {
            if layer_id.order == egui::Order::Debug {
                continue;
            }
            let Some(paint_list) = graphics.get(layer_id) else {
                continue;
            };
            let mut layer = LayerShapes {
                order: layer_id.order,
                boxes: Vec::new(),
                texts: Vec::new(),
                occluders: Vec::new(),
            };
            for clipped in paint_list.all_entries() {
                flatten_shape(
                    clipped.clip_rect,
                    &clipped.shape,
                    viewport,
                    fade,
                    &mut layer,
                );
            }
            layer_shapes.push(layer);
        }
    });

    let mut elements: Vec<ElementEntry> = Vec::new();

    for (layer_idx, layer) in layer_shapes.iter().enumerate() {
        let higher_occluders: Vec<egui::Rect> = layer_shapes[layer_idx + 1..]
            .iter()
            .filter(|upper| upper.order != egui::Order::Background)
            .flat_map(|upper| upper.occluders.iter().copied())
            .collect();

        let boxes = &layer.boxes;
        let texts = &layer.texts;
        let mut consumed_text = vec![false; texts.len()];

        let is_dialog_layer = match layer.order {
            egui::Order::Foreground => {
                boxes.iter().any(|b| b.rect.width() > 360.0)
                    || texts.iter().any(|t| t.font_size >= 17.0)
            }
            egui::Order::Middle => boxes.iter().any(|b| {
                b.fill == theme::POPUP_FILL && b.rect.width() > 200.0 && b.rect.height() > 80.0
            }),
            _ => false,
        };

        for b in boxes {
            let mut inside: Vec<usize> = texts
                .iter()
                .enumerate()
                .filter(|(_, t)| b.rect.expand(1.5).contains(t.rect.center()))
                .map(|(i, _)| i)
                .collect();
            inside.sort_by(|&a, &c| {
                texts[a]
                    .rect
                    .min
                    .y
                    .total_cmp(&texts[c].rect.min.y)
                    .then_with(|| texts[a].rect.min.x.total_cmp(&texts[c].rect.min.x))
            });

            // Pill toggle switch (no text inside).
            if inside.is_empty()
                && (28.0..=48.0).contains(&b.rect.width())
                && (14.0..=26.0).contains(&b.rect.height())
                && b.corner_radius >= 7
            {
                if let Some(vis) = subtract_occluders(b.rect, &higher_occluders) {
                    if let Some(rect) = to_pixel_rect(vis, scale_x, scale_y, img_w, img_h) {
                        elements.push(ElementEntry {
                            role: "toggle",
                            label: nearby_row_label(b, texts),
                            rect,
                            disabled: is_faded_color(b.fill, fade) || b.fill.a() < 160,
                        });
                    }
                }
                continue;
            }

            // Text inputs (singleline or multiline TextEdit use extreme_bg_color == BACKGROUND).
            let is_text_field = (b.fill == theme::BACKGROUND || b.fill == faded_bg)
                && b.rect.height() >= 22.0
                && b.rect.width() >= 48.0
                && b.rect.height() <= 260.0;
            if is_text_field {
                let label = if inside.is_empty() {
                    nearby_row_label(b, texts)
                } else {
                    for &i in &inside {
                        consumed_text[i] = true;
                    }
                    truncate_label(
                        &inside
                            .iter()
                            .map(|&i| texts[i].text.as_str())
                            .collect::<Vec<_>>()
                            .join(" "),
                        120,
                    )
                };
                let disabled = b.fill == faded_bg;
                if let Some(vis) = subtract_occluders(b.rect, &higher_occluders) {
                    if let Some(rect) = to_pixel_rect(vis, scale_x, scale_y, img_w, img_h) {
                        elements.push(ElementEntry {
                            role: "field",
                            label,
                            rect,
                            disabled,
                        });
                    }
                }
                continue;
            }

            if inside.is_empty() {
                continue;
            }

            let is_small_control = b.rect.height() <= 46.0 && b.rect.width() <= 460.0;
            if is_small_control {
                let label = truncate_label(
                    &inside
                        .iter()
                        .map(|&i| texts[i].text.as_str())
                        .collect::<Vec<_>>()
                        .join(" "),
                    120,
                );
                let disabled =
                    is_faded_color(b.fill, fade) || inside.iter().all(|&i| texts[i].disabled);
                let role = match b.order {
                    egui::Order::Tooltip => "tooltip",
                    egui::Order::Foreground if !is_dialog_layer => "menu_item",
                    _ => "button",
                };
                for &i in &inside {
                    consumed_text[i] = true;
                }
                if let Some(vis) = subtract_occluders(b.rect, &higher_occluders) {
                    if let Some(rect) = to_pixel_rect(vis, scale_x, scale_y, img_w, img_h) {
                        elements.push(ElementEntry {
                            role,
                            label,
                            rect,
                            disabled,
                        });
                    }
                }
            } else {
                let role = match b.order {
                    egui::Order::Tooltip => "tooltip",
                    egui::Order::Foreground => {
                        if is_dialog_layer {
                            "dialog"
                        } else {
                            "menu"
                        }
                    }
                    egui::Order::Middle if is_dialog_layer && b.fill == theme::POPUP_FILL => {
                        "dialog"
                    }
                    _ if (50.0..=92.0).contains(&b.rect.height())
                        && (100.0..=320.0).contains(&b.rect.width()) =>
                    {
                        "stat"
                    }
                    _ => "card",
                };
                let label = inside
                    .iter()
                    .find(|&&i| texts[i].font_size >= 16.0)
                    .or_else(|| inside.first())
                    .map(|&i| texts[i].text.clone())
                    .unwrap_or_default();
                let disabled =
                    is_faded_color(b.fill, fade) || inside.iter().all(|&i| texts[i].disabled);
                if let Some(vis) = subtract_occluders(b.rect, &higher_occluders) {
                    if let Some(rect) = to_pixel_rect(vis, scale_x, scale_y, img_w, img_h) {
                        elements.push(ElementEntry {
                            role,
                            label,
                            rect,
                            disabled,
                        });
                    }
                }
            }
        }

        for (i, t) in texts.iter().enumerate() {
            if consumed_text[i] {
                continue;
            }
            let role = match t.order {
                egui::Order::Tooltip => "tooltip",
                _ if t.font_size >= 17.0 => "heading",
                _ => "text",
            };
            if let Some(vis) = subtract_occluders(t.rect, &higher_occluders) {
                if let Some(rect) = to_pixel_rect(vis, scale_x, scale_y, img_w, img_h) {
                    elements.push(ElementEntry {
                        role,
                        label: t.text.clone(),
                        rect,
                        disabled: t.disabled,
                    });
                }
            }
        }
    }

    // Deduplicate identical (role, label, rect) entries.
    let mut seen = std::collections::HashSet::new();
    elements.retain(|el| seen.insert((el.role, el.label.clone(), el.rect)));

    // Sort by area descending so smaller nested elements come after containers.
    elements.sort_by(|a, b| {
        let area_a = u64::from(a.rect[2]) * u64::from(a.rect[3]);
        let area_b = u64::from(b.rect[2]) * u64::from(b.rect[3]);
        area_b
            .cmp(&area_a)
            .then_with(|| a.rect[1].cmp(&b.rect[1]))
            .then_with(|| a.rect[0].cmp(&b.rect[0]))
    });

    let map = SceneMap {
        scene: spec.id,
        page: spec.page,
        state: spec.state,
        width: image.width(),
        height: image.height(),
        elements,
    };
    let json = serde_json::to_string_pretty(&map).map_err(std::io::Error::other)?;
    std::fs::write(output.join(format!("{}.json", spec.id)), json)
}

fn stage_activity(app: &mut App, scene: &str, seeded: &mut bool) {
    use activity::{
        AiEvent, AppEvent, Disposition, GameRef, GameplayEvent, Location, Problem, RejectedLine,
        Severity, Translation, TranslationResult, TranslatorDevice, TranslatorSource,
    };
    let sample = |original: &str, title: Option<&str>, suffix: &str, done: usize| Entry {
        path: PathBuf::from("/home/player/Games").join(suffix),
        name: suffix.into(),
        engine: crate::engine::EngineKind::Mv,
        title: original.into(),
        progress: Some(library::Progress {
            total: 3011,
            translated: done,
            title: title.map(str::to_owned),
            ..Default::default()
        }),
        source: Some("French".into()),
        target: app.target.clone(),
        supported: true,
        note: String::new(),
        status: if done == 0 {
            library::Status::NeedTranslate
        } else {
            library::Status::Translated
        },
        copy: None,
        is_copy: false,
        started: false,
        last_started: None,
        package_nw: false,
        native_linux: false,
        il2cpp: false,
    };
    app.entries = vec![
        sample("Lumière du Lac", Some("Lake Light"), "Sample A", 1264),
        sample(
            "Bibliothèque d'ambre",
            Some("Amber Library"),
            "Sample B",
            3011,
        ),
        sample("Les Trois Horloges", None, "Sample C", 0),
    ];
    app.selected = Some(0);
    app.source = "French".into();
    app.job = Some(JobKind::Translate);
    app.phase = JobKind::Translate;
    app.cancel = Some(Ctl::silent().cancel_trigger());
    app.run_progress = progress::RunProgress::preview(890, 12);
    let game_ref = |index: usize| GameRef {
        path: app.entries[index].path.clone(),
        title: app.entries[index].title.clone(),
    };
    let a = game_ref(0);
    let b = game_ref(1);
    let location = |file: &str, path: &str| Location {
        file: file.into(),
        path: path.into(),
        script_offset: None,
    };
    let translate = |source: &str, translation: &str, file: &str, path: &str, result| {
        activity::emit(Some(&a), || {
            ActivityKind::Translation(Translation {
                source: source.into(),
                translation: Some(translation.into()),
                location: location(file, path),
                result,
            })
        });
    };
    let problem = || {
        activity::emit(Some(&a), || {
            ActivityKind::Problem(Problem {
                severity: Severity::Error,
                detail: "placeholder %1 missing".into(),
                next: "re-asking alone".into(),
                line: Some(RejectedLine {
                    source: "Vous avez gagné %1 jetons !".into(),
                    answer: Some("You won tokens!".into()),
                    location: location("CommonEvents", "/5/list/2"),
                }),
            })
        });
    };
    let server_problem = || {
        activity::problem(
            Some(&a),
            Severity::Error,
            "Request #32 gave up after 3 tries: model server stopped",
            "Restarting it (attempt 1 of 3)",
        )
    };
    if !*seeded {
        *seeded = true;
        activity::emit(None, || {
            ActivityKind::App(AppEvent::LibraryLoaded {
                games: 3,
                unsupported: 0,
            })
        });
        activity::emit(Some(&a), || {
            ActivityKind::Ai(AiEvent::Translator {
                model: "Qwen3.5 2B".into(),
                quantization: Some("Q4_K_M".into()),
                source: TranslatorSource::SelfHost,
                device: Some(TranslatorDevice::Gpu {
                    id: None,
                    name: "RTX 5080".into(),
                    backend: "CUDA".into(),
                }),
                prompt_profile: Some("compact-v1".into()),
                exact_count: true,
                free_length: false,
            })
        });
        activity::emit(Some(&a), || {
            ActivityKind::App(AppEvent::ScanDone {
                positions: 3011,
                unique: 3011,
                already_translated: Some(1264),
                pending: Some(1747),
                seconds: 1.1,
            })
        });
        activity::emit(Some(&a), || {
            ActivityKind::Ai(AiEvent::Request {
                id: 31,
                batch_size: 40,
                bytes: 4198,
                timeout_seconds: 600,
                attempt: 1,
                label: None,
                in_flight: None,
            })
        });
        activity::emit(Some(&a), || {
            ActivityKind::Ai(AiEvent::Response {
                id: 31,
                status: Some(200),
                seconds: 41.2,
                tokens_in: Some(1180),
                tokens_out: Some(390),
                finish_reason: Some("finished".into()),
            })
        });
        translate(
            r"La barque est prête, \N[1].",
            r"The boat is ready, \N[1].",
            "Map012",
            "/events/2/list/4",
            TranslationResult::Accepted,
        );
        translate(
            "Emprunter",
            "Borrow",
            "System",
            "/terms",
            TranslationResult::Accepted,
        );
        translate(
            "Pont des Cyprès",
            "Pont des Cyprès",
            "Map003",
            "/displayName",
            TranslationResult::KeptUnchanged {
                reason: "place name, re-checked once".into(),
            },
        );
        problem();
        translate(
            "Vous avez gagné %1 jetons !",
            "You won %1 tokens!",
            "CommonEvents",
            "/5/list/2",
            TranslationResult::FixedOnRetry,
        );
        for (text, file, path, disposition) in [
            (
                "La lanterne est éteinte…",
                "Map007",
                "event 12",
                Disposition::NextTranslate,
            ),
            (
                "[picture text]",
                "",
                "drawn by a plugin",
                Disposition::CoverageReport,
            ),
        ] {
            activity::emit(Some(&b), || {
                ActivityKind::Gameplay(GameplayEvent::Untranslated {
                    text: text.into(),
                    location: location(file, path),
                    disposition,
                })
            });
        }
        server_problem();
    } else if scene == "activity-badge" {
        problem();
        server_problem();
    }
    app.activity.preview_filter(
        match scene {
            "activity-translations" => Some(Category::Translation),
            "activity-ai" => Some(Category::Ai),
            "activity-gameplay" => Some(Category::Gameplay),
            "activity-problems" => Some(Category::Problem),
            "activity-app" => Some(Category::App),
            _ => None,
        },
        if scene == "activity-search" {
            "jetons"
        } else {
            ""
        },
    );
    app.activity.set_open(scene != "activity-badge");
}

/// A synthetic library with complete, started (partial and
/// empty) and untouched games, and unsupported folders labelled by engine.
fn stage_library(app: &mut App, scene: &str) {
    let minutes =
        |ago: u64| Some(std::time::SystemTime::now() - std::time::Duration::from_secs(ago * 60));
    let game = |name: &str,
                original: &str,
                title: Option<&str>,
                (done, total): (usize, usize),
                source: &str,
                started: Option<u64>| Entry {
        path: PathBuf::from("/home/player/Games").join(name),
        name: name.into(),
        engine: crate::engine::EngineKind::Mz,
        title: original.into(),
        progress: Some(library::Progress {
            total,
            translated: done,
            title: title.map(str::to_owned),
            ..Default::default()
        }),
        source: Some(source.into()),
        target: "English".into(),
        supported: true,
        note: String::new(),
        status: if started.is_some() {
            library::Status::Translated
        } else {
            library::Status::NeedTranslate
        },
        copy: None,
        is_copy: false,
        started: started.is_some(),
        last_started: started.and_then(minutes),
        package_nw: false,
        native_linux: false,
        il2cpp: false,
    };
    let folder = |name: &str, engine, note: &str| Entry {
        path: PathBuf::from("/home/player/Games").join(name),
        name: name.into(),
        engine,
        title: String::new(),
        progress: None,
        source: None,
        target: String::new(),
        supported: false,
        note: note.into(),
        status: library::Status::Unsupported,
        copy: None,
        is_copy: false,
        started: false,
        last_started: None,
        package_nw: false,
        native_linux: false,
        il2cpp: false,
    };
    app.entries = vec![
        game(
            "Sample A",
            "유령 아파트",
            Some("Ghost Apartment"),
            (986, 986),
            "Korean",
            Some(2880),
        ),
        game(
            "Sample B",
            "森の約束",
            Some("The Forest Promise"),
            (2104, 2104),
            "Japanese",
            Some(3),
        ),
        game(
            "Sample C",
            "Lumière du Nord",
            Some("Northern Light"),
            (1264, 3011),
            "French",
            Some(4320),
        ),
        game(
            "Sample D",
            "Ночной поезд",
            Some("Midnight Express"),
            (3100, 5000),
            "Russian",
            Some(12),
        ),
        game(
            "Sample F",
            "星降る丘",
            None,
            (0, 2400),
            "Japanese",
            Some(25),
        ),
        game("Sample G", "海辺の灯台", None, (0, 1800), "Japanese", None),
        game(
            "Sample H",
            "Каменный город",
            None,
            (120, 2950),
            "Russian",
            None,
        ),
        folder(
            "SampleUnityGame",
            crate::engine::EngineKind::Unity,
            "Unity — not supported",
        ),
        folder(
            "SampleVN",
            crate::engine::EngineKind::RenPy,
            "Ren'Py — not supported",
        ),
        folder(
            "SampleXp",
            crate::engine::EngineKind::Xp,
            "RPG Maker XP — not supported",
        ),
        folder(
            "audacity-win-3.7.7",
            crate::engine::EngineKind::Unknown,
            "Not a game",
        ),
    ];
    app.entries[5].package_nw = true;
    app.selected = Some(3);
    app.source = "Russian".into();
    if scene == "library-unsupported" {
        app.selected = Some(0);
        app.source = "Korean".into();
    }
}

/// Render every scene in `SCENE_SPECS` headlessly for i18n verification tests.
#[cfg(test)]
pub(super) fn render_all_scenes_for_test() -> Vec<(&'static str, egui::FullOutput)> {
    let mut app = App::default();
    app.read_settings();
    app.screenshot = Some(Capture {
        output: PathBuf::new(),
        scenes: SCENE_SPECS.to_vec(),
        index: 0,
        frame: 0,
        requested: false,
        target_height: 800.0,
        grew: 0,
        captured_sizes: Vec::new(),
        entries: Some(synthetic_base_entries()),
        activity_seeded: false,
        original_translator: None,
        preview_jobs: Vec::new(),
    });
    let ctx = egui::Context::default();
    theme::install(&ctx);
    let mut results = Vec::with_capacity(SCENE_SPECS.len());
    for (idx, spec) in SCENE_SPECS.iter().enumerate() {
        if let Some(capture) = app.screenshot.as_mut() {
            capture.index = idx;
            capture.frame = 0;
        }
        let screen = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(spec.width, spec.height),
            )),
            ..Default::default()
        };
        let _ = ctx.run(screen.clone(), |ctx| {
            before_draw(&mut app, ctx);
            app.draw(ctx);
        });
        if let Some(capture) = app.screenshot.as_mut() {
            capture.frame = 1;
        }
        let out = ctx.run(screen, |ctx| {
            before_draw(&mut app, ctx);
            app.draw(ctx);
        });
        results.push((spec.id, out));
    }
    results
}

#[cfg(all(test, feature = "full-tests"))]
mod layout_tests {
    use super::*;

    fn is_ui_chrome_text(text: &str) -> bool {
        let trimmed = text.trim();
        trimmed.starts_with('[') || trimmed.starts_with('「')
    }

    struct TextRowRect {
        rect: egui::Rect,
        text: String,
    }

    fn inspect_shape(
        clip_rect: egui::Rect,
        shape: &egui::Shape,
        viewport: egui::Rect,
        order: egui::Order,
        out_of_bounds: &mut Vec<String>,
        elided_chrome: &mut Vec<String>,
        row_rects: &mut Vec<TextRowRect>,
    ) {
        match shape {
            egui::Shape::Vec(children) => {
                for child in children {
                    inspect_shape(
                        clip_rect,
                        child,
                        viewport,
                        order,
                        out_of_bounds,
                        elided_chrome,
                        row_rects,
                    );
                }
            }
            egui::Shape::Text(text_shape) => {
                let text = text_shape.galley.text().trim();
                if text.is_empty() {
                    return;
                }
                let raw = text_shape.visual_bounding_rect();
                let clipped = raw.intersect(clip_rect).intersect(viewport);
                if clipped.width() <= 1.0 || clipped.height() <= 1.0 {
                    return;
                }
                // Check horizontal overflow past the 1280px screen edge.
                if raw.left() < viewport.left() - 1.5 || raw.right() > viewport.right() + 1.5 {
                    out_of_bounds.push(format!(
                        "horiz-overflow {:?} ({:.0}..{:.0}): {:?}",
                        order,
                        raw.left(),
                        raw.right(),
                        truncate_label(text, 60)
                    ));
                }
                // Check vertical overflow for floating overlays/dialogs/popups.
                if order != egui::Order::Background
                    && (raw.top() < viewport.top() - 1.5 || raw.bottom() > viewport.bottom() + 1.5)
                {
                    out_of_bounds.push(format!(
                        "vert-overflow {:?} ({:.0}..{:.0}): {:?}",
                        order,
                        raw.top(),
                        raw.bottom(),
                        truncate_label(text, 60)
                    ));
                }
                // Check elided UI chrome labels (game data is allowed to truncate).
                if text_shape.galley.elided && is_ui_chrome_text(text) {
                    elided_chrome.push(format!("{:?}: {:?}", order, truncate_label(text, 60)));
                }
                // Record individual rendered line rects for exact overlap checks
                // (avoids false positives when an inline link follows a wrapped paragraph).
                let offset = text_shape.pos.to_vec2();
                for row in &text_shape.galley.rows {
                    let raw_line = row.text();
                    let line_text = raw_line.trim();
                    if line_text.is_empty() {
                        continue;
                    }
                    let r = row
                        .rect
                        .translate(offset)
                        .intersect(clip_rect)
                        .intersect(viewport);
                    if r.width() > 2.0 && r.height() > 2.0 {
                        row_rects.push(TextRowRect {
                            rect: r,
                            text: truncate_label(line_text, 60),
                        });
                    }
                }
            }
            _ => {}
        }
    }

    #[test]
    fn every_scene_fits_at_minimum_size_in_long_locales() {
        let viewport = egui::Rect::from_min_size(egui::Pos2::ZERO, window_state::MIN_SIZE);
        let mut all_failures = Vec::new();

        // Both pseudo-locales, then every shipped translation.
        let locales = [i18n::PSEUDO_TAG, i18n::PSEUDO_CJK_TAG]
            .into_iter()
            .chain(i18n::LOCALES.iter().skip(1).map(|entry| entry.tag));
        for locale in locales {
            let _guard = i18n::ScopedLocale::new(locale);
            for spec in SCENE_SPECS {
                let ctx = egui::Context::default();
                theme::install(&ctx);
                let mut app = App::default();
                app.read_settings();
                app.entries = synthetic_base_entries();
                app.translator.hardware = Some(std::sync::Arc::new(
                    crate::runtime::Hardware::preview("desktop"),
                ));
                app.screenshot = Some(Capture {
                    output: PathBuf::new(),
                    scenes: vec![*spec],
                    index: 0,
                    frame: 0,
                    requested: false,
                    target_height: 0.0,
                    grew: 0,
                    captured_sizes: Vec::new(),
                    entries: Some(synthetic_base_entries()),
                    activity_seeded: false,
                    original_translator: None,
                    preview_jobs: Vec::new(),
                });

                let input = egui::RawInput {
                    screen_rect: Some(viewport),
                    ..Default::default()
                };
                let mut layer_shapes: Vec<LayerShapes> = Vec::new();
                let mut layer_rows: Vec<(egui::Order, Vec<TextRowRect>)> = Vec::new();
                let mut out_of_bounds = Vec::new();
                let mut elided_chrome = Vec::new();
                for frame_idx in 0..3 {
                    let is_last = frame_idx == 2;
                    let _ = ctx.run(input.clone(), |ctx| {
                        before_draw(&mut app, ctx);
                        app.draw(ctx);
                        if let Some(capture) = app.screenshot.as_mut() {
                            capture.frame = capture.frame.saturating_add(1);
                        }
                        if is_last {
                            let fade = ctx.style().visuals.fade_out_to_color();
                            let layers: Vec<egui::LayerId> =
                                ctx.memory(|m| m.layer_ids().collect());
                            ctx.graphics(|graphics| {
                                for layer_id in layers {
                                    if layer_id.order == egui::Order::Debug {
                                        continue;
                                    }
                                    let Some(paint_list) = graphics.get(layer_id) else {
                                        continue;
                                    };
                                    let mut layer = LayerShapes {
                                        order: layer_id.order,
                                        boxes: Vec::new(),
                                        texts: Vec::new(),
                                        occluders: Vec::new(),
                                    };
                                    let mut rows = Vec::new();
                                    for clipped in paint_list.all_entries() {
                                        flatten_shape(
                                            clipped.clip_rect,
                                            &clipped.shape,
                                            viewport,
                                            fade,
                                            &mut layer,
                                        );
                                        inspect_shape(
                                            clipped.clip_rect,
                                            &clipped.shape,
                                            viewport,
                                            layer_id.order,
                                            &mut out_of_bounds,
                                            &mut elided_chrome,
                                            &mut rows,
                                        );
                                    }
                                    layer_shapes.push(layer);
                                    layer_rows.push((layer_id.order, rows));
                                }
                            });
                        }
                    });
                }

                let total_texts: usize = layer_shapes.iter().map(|l| l.texts.len()).sum();
                assert!(
                    total_texts > 0,
                    "[{locale}] {} rendered 0 text shapes",
                    spec.id
                );

                let mut overlaps = Vec::new();
                for (layer_idx, (order, rows)) in layer_rows.iter().enumerate() {
                    let higher_occluders: Vec<egui::Rect> = layer_shapes[layer_idx + 1..]
                        .iter()
                        .filter(|upper| upper.order != egui::Order::Background)
                        .flat_map(|upper| upper.occluders.iter().copied())
                        .collect();
                    let visible: Vec<&TextRowRect> = rows
                        .iter()
                        .filter(|r| {
                            subtract_occluders(r.rect, &higher_occluders)
                                .is_some_and(|rem| rem.width() > 2.0 && rem.height() > 2.0)
                        })
                        .collect();
                    for i in 0..visible.len() {
                        for j in (i + 1)..visible.len() {
                            let a = visible[i];
                            let b = visible[j];
                            let inter = a.rect.intersect(b.rect);
                            if inter.width() > 2.0 && inter.height() > 2.0 {
                                overlaps.push(format!(
                                    "overlap {:?} ({:.0}x{:.0}): {:?} vs {:?}",
                                    order,
                                    inter.width(),
                                    inter.height(),
                                    a.text,
                                    b.text
                                ));
                            }
                        }
                    }
                }

                if !out_of_bounds.is_empty() || !elided_chrome.is_empty() || !overlaps.is_empty() {
                    all_failures.push(format!(
                        "[{locale}] {}:\n  oob: {:?}\n  elided: {:?}\n  overlap: {:?}",
                        spec.id, out_of_bounds, elided_chrome, overlaps
                    ));
                }
            }
        }

        assert!(
            all_failures.is_empty(),
            "{} scene/locale layout failures at 1280x800:\n{}",
            all_failures.len(),
            all_failures.join("\n")
        );
    }
}
