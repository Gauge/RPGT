use std::{
    sync::mpsc::{self, Receiver, TryRecvError},
    time::{Duration, Instant},
};

mod render;

use super::{
    chips::DraftText,
    model::{manual, EditorModel, Filtered, Query},
};
use crate::{
    cache::{EditSnapshot, Entry, Pass, Provenance},
    codes::EscapeBoundaries,
    gui::{self, App},
    improve, pipeline,
};

type Task<T> = Receiver<Result<T, String>>;

fn task<T: Send + 'static>(
    ctx: &egui::Context,
    work: impl FnOnce() -> anyhow::Result<T> + Send + 'static,
) -> Task<T> {
    let (tx, rx) = mpsc::channel();
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        // The receiver can go away when the editor closes while loading.
        let _ = tx.send(work().map_err(|error| format!("{error:#}")));
        ctx.request_repaint();
    });
    rx
}

fn poll<T>(receiver: &Task<T>) -> Option<Result<T, String>> {
    match receiver.try_recv() {
        Ok(result) => Some(result),
        Err(TryRecvError::Empty) => None,
        Err(TryRecvError::Disconnected) => Some(Err(gui::i18n::tr("editor-worker-stopped"))),
    }
}

#[derive(Default)]
pub(in crate::gui) struct UndoHistory;

pub(in crate::gui) struct Editor {
    path: std::path::PathBuf,
    auto_fix_access: Option<std::sync::Arc<gui::jobs::AutoFixAccess>>,
    source: String,
    target: String,
    loading: Option<Task<EditorModel>>,
    pub(super) model: Option<EditorModel>,
    pub(super) query: Query,
    rendered_query: Query,
    filtered: Option<Filtered>,
    filtering: Option<Filtered>,
    pub(super) selected: Option<usize>,
    pub(super) draft: Option<Draft>,
    saving: Option<Task<Saved>>,
    improving: Option<(usize, Task<improve::ResultLine>, String)>,
    pending_improve: Option<(usize, improve::Suggestion)>,
    improve_note: Option<(usize, String)>,
    error: Option<String>,
    save_error: Option<String>,
    leave: Option<Leave>,
    reselect: bool,
}

pub(super) struct Draft {
    pub(super) row: usize,
    pub(super) text: DraftText,
    last_saved: String,
    pub(super) focused: bool,
    suggested: Option<(String, Provenance)>,
}

impl Draft {
    pub(super) fn new(row: usize, boundaries: &EscapeBoundaries, source: &str, text: &str) -> Self {
        Self {
            row,
            text: DraftText::new(boundaries, source, text),
            last_saved: text.into(),
            focused: false,
            suggested: None,
        }
    }

    pub(super) fn dirty(&self) -> bool {
        self.text.text() != self.last_saved
    }
}

struct Saved {
    index: usize,
    local: bool,
    after: EditSnapshot,
}

#[derive(Clone, Copy)]
enum Leave {
    Back,
    Select(usize),
    Close,
}

impl Editor {
    pub(in crate::gui) fn start(
        ctx: &egui::Context,
        entry: &gui::Entry,
        source: String,
        target: String,
        cfg: crate::config::Settings,
        positions: Option<std::sync::Arc<super::Sources>>,
        _undo: UndoHistory,
    ) -> Self {
        let mut editor = Self::new(entry.path.clone(), source, target);
        let (path, source, target) = (
            editor.path.clone(),
            editor.source.clone(),
            editor.target.clone(),
        );
        editor.loading = Some(task(ctx, move || {
            let game = crate::detect::Game::detect(path.to_str().ok_or_else(|| {
                anyhow::anyhow!(gui::i18n::tr("editor-error-invalid-game-path"))
            })?)?;
            match positions {
                Some(positions) => EditorModel::from_scan(&game, source, target, &positions),
                None => EditorModel::open(&game, &cfg, source, target),
            }
        }));
        editor
    }

    pub(super) fn new(path: std::path::PathBuf, source: String, target: String) -> Self {
        Self {
            path,
            auto_fix_access: None,
            source,
            target,
            loading: None,
            model: None,
            query: Query::default(),
            rendered_query: Query::default(),
            filtered: None,
            filtering: None,
            selected: None,
            draft: None,
            saving: None,
            improving: None,
            pending_improve: None,
            improve_note: None,
            error: None,
            save_error: None,
            leave: None,
            reselect: true,
        }
    }

    pub(in crate::gui) fn coordinate_auto_fix(
        &mut self,
        access: std::sync::Arc<gui::jobs::AutoFixAccess>,
    ) {
        self.auto_fix_access = Some(access);
    }

    #[cfg(any(debug_assertions, test))]
    pub(super) fn preview_draft(&mut self, index: usize, text: &str) {
        self.selected = Some(index);
        self.ensure_draft();
        let row = &self.model.as_ref().unwrap().rows[index];
        if let Some(draft) = &mut self.draft {
            draft.text = DraftText::new(&row.boundaries, &row.original, text);
        }
    }

    pub(in crate::gui) fn close(self) -> (gui::PairKey, UndoHistory) {
        (
            gui::PairKey::new(self.path, &self.source, &self.target),
            UndoHistory,
        )
    }

    pub(in crate::gui) fn working(&self) -> bool {
        self.improving.is_some()
    }

    fn busy(&self) -> bool {
        self.saving.is_some() || self.working()
    }

    pub(super) fn ensure_draft(&mut self) {
        let (Some(index), Some(model)) = (self.selected, self.model.as_ref()) else {
            self.draft = None;
            return;
        };
        let row = &model.rows[index];
        if !self.draft.as_ref().is_some_and(|draft| draft.row == index) {
            let answer_text = row.answer.as_ref().map_or("", |answer| &answer.t);
            self.draft = Some(Draft::new(
                index,
                &row.boundaries,
                &row.original,
                answer_text,
            ));
            self.save_error = None;
        }
        if self
            .pending_improve
            .as_ref()
            .is_some_and(|(row_index, _)| *row_index == index)
        {
            if let Some((_, suggestion)) = self.pending_improve.take() {
                if let Some(draft) = &mut self.draft {
                    draft.text =
                        DraftText::new(&row.boundaries, &row.original, &suggestion.entry.t);
                    draft.suggested = Some((suggestion.entry.t, suggestion.entry.meta));
                    self.save_error = None;
                }
            }
        }
    }

    fn update_filter(&mut self, ctx: &egui::Context) {
        if self.query != self.rendered_query
            || (self.filtering.is_none() && self.filtered.is_none())
        {
            let query_changed = self.query != self.rendered_query;
            self.reselect |= query_changed;
            self.rendered_query = self.query.clone();
            self.filtering = Some(Filtered::new(&self.query));
        }
        let Some(result) = self.filtering.as_mut() else {
            return;
        };
        let model = self.model.as_ref().expect("filter has a model");
        let start = Instant::now();
        loop {
            if result.step(model, &self.query, 512) {
                self.filtered = self.filtering.take();
                let dirty = self.draft.as_ref().is_some_and(Draft::dirty);
                if self.reselect && !dirty && !self.busy() {
                    let indices = &self.filtered.as_ref().expect("filter finished").rows;
                    if self
                        .selected
                        .is_none_or(|i| indices.binary_search(&i).is_err())
                    {
                        self.selected = indices.first().copied();
                        self.draft = None;
                        self.save_error = None;
                    }
                    self.reselect = false;
                }
                break;
            }
            if start.elapsed() > Duration::from_millis(2) {
                ctx.request_repaint();
                break;
            }
        }
    }

    fn request_leave(&mut self, to: Leave) {
        self.leave = Some(to);
    }

    fn finish_leave(&mut self, ctx: &egui::Context) -> bool {
        let Some(to) = self.leave else {
            return false;
        };
        if self.saving.is_some() || (self.working() && !matches!(to, Leave::Select(_))) {
            return false;
        }
        if self.draft.as_ref().is_some_and(Draft::dirty) {
            let discard = egui::Modal::new(egui::Id::new("editor-discard")).show(ctx, |ui| {
                ui.heading(gui::i18n::tr("editor-discard-title"));
                ui.label(gui::i18n::tr("editor-discard-body"));
                ui.horizontal(|ui| {
                    if ui
                        .button(gui::i18n::tr("editor-discard-continue"))
                        .clicked()
                    {
                        self.leave = None;
                    }
                    ui.button(gui::i18n::tr("editor-discard-confirm")).clicked()
                })
                .inner
            });
            if !discard.inner {
                if discard.should_close() {
                    self.leave = None;
                }
                return false;
            }
        }
        self.leave = None;
        self.draft = None;
        self.save_error = None;
        self.improve_note = None;
        match to {
            Leave::Back => true,
            Leave::Select(i) => {
                self.selected = Some(i);
                false
            }
            Leave::Close => {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                false
            }
        }
    }

    pub(super) fn save_draft(&mut self, ctx: &egui::Context) -> bool {
        let (Some(index), Some(draft), Some(model)) = (self.selected, &self.draft, &self.model)
        else {
            return false;
        };
        if draft.row != index || !draft.dirty() {
            return false;
        }
        let text = draft.text.text();
        let row = &model.rows[index];
        let original = row.original.clone();
        let boundaries = row.boundaries.clone();
        if text.trim().is_empty() {
            self.save_error = Some(gui::i18n::tr("editor-save-empty"));
            return false;
        }
        if !boundaries.raw_ok(&original, &text) {
            self.save_error = Some(gui::i18n::tr("editor-save-codes-mismatch"));
            return false;
        }
        let local = row
            .snapshot
            .local
            .as_ref()
            .is_some_and(|local| local.source == row.source_hash);
        let suggested = draft
            .suggested
            .as_ref()
            .filter(|(suggested_text, _)| suggested_text == &text)
            .map(|(_, meta)| {
                let mut meta = meta.clone();
                if local {
                    meta.reviewed = row.answer.as_ref().is_some_and(|answer| {
                        answer.meta.reviewed || answer.meta.pass == Pass::Manual
                    });
                }
                meta
            });
        let before = row.snapshot.clone();
        let target = model.target(index);
        self.error = None;
        self.save_error = None;
        let access = self.auto_fix_access.clone();
        let game = self.path.clone();
        self.saving = Some(task(ctx, move || {
            let _access = access.map(|access| access.job(Some(game), None));
            let entry = match suggested {
                Some(meta) => {
                    anyhow::ensure!(
                        boundaries.raw_ok(&original, &text),
                        "{}",
                        gui::i18n::tr("editor-save-codes-mismatch-before-save")
                    );
                    Entry::new(&text, meta)
                }
                None => manual(
                    &boundaries,
                    &original,
                    &text,
                    false,
                    (&target.source, &target.target),
                )?,
            };
            let mut after = before.clone();
            after.replace(&target.source_hash, local, entry);
            target.write(&before, &after, local)?;
            Ok(Saved {
                index,
                local,
                after,
            })
        }));
        true
    }

    pub(in crate::gui) fn pump(&mut self, _ctx: &egui::Context) {
        if let Some(result) = self.loading.as_ref().and_then(poll) {
            self.loading = None;
            match result {
                Ok(model) => self.model = Some(model),
                Err(error) => self.error = Some(error),
            }
        }
        if let Some(result) = self.saving.as_ref().and_then(poll) {
            self.saving = None;
            self.updated(result);
        }
        if let Some((index, result)) = self
            .improving
            .as_ref()
            .and_then(|(index, reply, _)| poll(reply).map(|result| (*index, result)))
        {
            self.improving = None;
            match result {
                Ok(result) => self.receive_suggestion(index, result),
                Err(error) => self.error = Some(error),
            }
        }
    }

    fn updated(&mut self, result: Result<Saved, String>) {
        let saved = match result {
            Ok(saved) => saved,
            Err(error) => {
                self.save_error = Some(error);
                return;
            }
        };
        let model = self.model.as_mut().expect("saved row has a model");
        model.apply(saved.index, &saved.after, saved.local);
        let row = &model.rows[saved.index];
        if let (Some(draft), Some(answer)) = (&mut self.draft, &row.answer) {
            if draft.row == saved.index {
                draft.last_saved.clone_from(&answer.t);
                draft.suggested = None;
            }
        }
        self.save_error = None;
        self.filtering = Some(Filtered::new(&self.query));
    }

    fn improve(&mut self, ctx: &egui::Context, app: &App, index: usize) {
        let model = self.model.as_ref().expect("selected row has a model");
        let target = model.target(index);
        let cfg = app.cfg_form();
        let session = app.translator.session.clone();
        let hardware = app.translator.hardware.clone();
        let guests = app.translate_guests.clone();
        let access = app.auto_fix_access.clone();
        let name = app.translator_name();
        self.error = None;
        self.save_error = None;
        self.pending_improve = None;
        self.improve_note = None;
        let receiver = task(ctx, move || {
            let _access = access.job(None, None);
            let _turn = guests.lock_turn();
            let game = crate::detect::Game::detect(&target.game.to_string_lossy())?;
            let hardware =
                hardware.unwrap_or_else(|| std::sync::Arc::new(crate::runtime::Hardware::detect()));
            let request = improve::Request {
                selector: target.location_hash,
                window: None,
            };
            improve::run(
                &game,
                &cfg,
                (&target.source, &target.target),
                improve::Input::Locations(&[request]),
                improve::Use::Suggest,
                Some((&session, &hardware)),
                &mut |_| (),
                &pipeline::Ctl::silent(),
                |_| (),
            )?
            .pop()
            .ok_or_else(|| anyhow::anyhow!(gui::i18n::tr("editor-improve-missing-line")))
        });
        self.improving = Some((index, receiver, name));
    }

    fn receive_suggestion(&mut self, index: usize, result: improve::ResultLine) {
        let row = &self.model.as_ref().expect("Improve row has a model").rows[index];
        if result.snapshot() != &row.snapshot {
            self.error = Some(gui::i18n::tr("editor-improve-line-changed"));
            return;
        }
        match result.outcome {
            improve::Outcome::Suggestion(suggestion) => {
                if self.selected == Some(index) {
                    self.ensure_draft();
                    let row = &self.model.as_ref().expect("Improve row has a model").rows[index];
                    if let Some(draft) = &mut self.draft {
                        draft.text =
                            DraftText::new(&row.boundaries, &row.original, &suggestion.entry.t);
                        draft.suggested = Some((suggestion.entry.t, suggestion.entry.meta));
                    }
                    self.save_error = None;
                } else {
                    self.pending_improve = Some((index, suggestion));
                }
            }
            improve::Outcome::Kept(reason) => self.improve_note = Some((index, reason)),
            improve::Outcome::Failed(reason) => self.error = Some(reason),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::{fs, process::Command};

    #[test]
    fn editor_improve_fills_draft_without_saving_and_save_persists_across_restart() {
        let home = crate::test_home::TestHome::new();
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "gui::editor::view::tests::editor_save_and_improve_child",
                "--nocapture",
            ])
            .env("RPGMRT_HOME", home.path())
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    }

    #[test]
    #[ignore = "runs as a child with an isolated app home"]
    fn editor_save_and_improve_child() {
        use crate::gui::test_server::{Reply, Script};
        let mut script = Script::default();
        script.chat(Reply::chat(r#"["uno","dos","tres","cuatro"]"#));
        script.chat(Reply::chat(r#"{"a":"ok"}"#));
        script.chat(Reply::chat("Please open the cellar door."));
        script.chat(Reply::chat("Open the basement door, please."));
        script.chat(Reply::chat(r#"{"best":1,"reason":"This fits the scene."}"#));
        let server = script.start();
        let home = crate::config::app_dir();
        let path = home.join("synthetic");
        fs::create_dir_all(path.join("data")).unwrap();
        fs::create_dir(path.join("js")).unwrap();
        fs::write(path.join("js/rmmz_core.js"), "// synthetic engine").unwrap();
        let original = "地下室の扉を開けてください。";
        let with_code = r"\N[1]なら直せるかもしれないね。";
        fs::write(
            path.join("data/Map001.json"),
            json!({"events":[null,{"pages":[{"list":[{"code":401,"parameters":[original]},{"code":401,"parameters":[with_code]}]}]}]})
                .to_string(),
        )
        .unwrap();
        let game = crate::detect::Game::detect(path.to_str().unwrap()).unwrap();
        let mut cfg = crate::config::defaults();
        cfg.insert("api_url".into(), server.url().into());
        cfg.insert("model".into(), crate::gui::test_server::MODEL.into());
        cfg.insert(
            "connections".into(),
            json!([{"id":"t","name":"Test","address":server.url(),"model":crate::gui::test_server::MODEL}]),
        );
        cfg.insert("active_connection".into(), "t".into());

        let reopen =
            || EditorModel::open(&game, &cfg, "Japanese".into(), "English".into()).unwrap();
        let ctx = egui::Context::default();
        let wait_save = |editor: &mut Editor| {
            let start = Instant::now();
            while editor.saving.is_some() && start.elapsed() < Duration::from_secs(3) {
                std::thread::sleep(Duration::from_millis(10));
                editor.pump(&ctx);
            }
            assert!(editor.saving.is_none(), "saving did not finish");
        };

        let mut editor = Editor::new(game.path.clone(), "Japanese".into(), "English".into());
        editor.model = Some(reopen());
        editor.selected = Some(0);
        editor.ensure_draft();

        // Improve puts the suggestion in the TRANSLATION box without saving.
        let request = improve::Request {
            selector: editor.model.as_ref().unwrap().rows[0].location_hash.clone(),
            window: None,
        };
        let mut results = improve::run(
            &game,
            &cfg,
            ("Japanese", "English"),
            improve::Input::Locations(&[request]),
            improve::Use::Suggest,
            None,
            &mut |_| {},
            &pipeline::Ctl::silent(),
            |_| {},
        )
        .unwrap();
        editor.receive_suggestion(0, results.pop().unwrap());
        server.finish();

        assert_eq!(
            editor.draft.as_ref().unwrap().text.text(),
            "Please open the cellar door."
        );
        assert!(editor.draft.as_ref().unwrap().dirty());
        // Pumping does NOT auto-save; disk and model remain unchanged until Save.
        editor.pump(&ctx);
        assert!(editor.saving.is_none());
        assert!(reopen().rows[0].answer.is_none());
        assert!(editor.model.as_ref().unwrap().rows[0].answer.is_none());

        // Clicking Save persists the suggestion and survives a restart.
        assert!(editor.save_draft(&ctx));
        wait_save(&mut editor);
        assert!(editor.save_error.is_none(), "{:?}", editor.save_error);
        assert!(!editor.draft.as_ref().unwrap().dirty());
        let after_restart = reopen();
        let answer = after_restart.rows[0].answer.clone().unwrap();
        assert_eq!(answer.t, "Please open the cellar door.");
        assert_eq!(answer.meta.pass, Pass::Improved);

        // Manual edit + Save persists across a restart as Manual.
        {
            let row = &editor.model.as_ref().unwrap().rows[0];
            editor.draft.as_mut().unwrap().text =
                DraftText::new(&row.boundaries, &row.original, "Open the cellar, please.");
        }
        assert!(editor.draft.as_ref().unwrap().dirty());
        assert!(editor.save_draft(&ctx));
        wait_save(&mut editor);
        assert!(editor.save_error.is_none(), "{:?}", editor.save_error);
        let after_manual = reopen();
        let answer = after_manual.rows[0].answer.clone().unwrap();
        assert_eq!(answer.t, "Open the cellar, please.");
        assert_eq!(answer.meta.pass, Pass::Manual);

        // A translation that breaks control codes is refused and nothing is written.
        editor.selected = Some(1);
        editor.draft = None;
        editor.ensure_draft();
        {
            let row = &editor.model.as_ref().unwrap().rows[1];
            editor.draft.as_mut().unwrap().text =
                DraftText::new(&row.boundaries, &row.original, "Missing the actor code.");
        }
        assert!(!editor.save_draft(&ctx));
        assert!(editor
            .save_error
            .as_deref()
            .is_some_and(|msg| msg.contains("Codes must match")));
        assert!(reopen().rows[1].answer.is_none());

        // Restoring the control code allows Save and persists across a restart.
        {
            let row = &editor.model.as_ref().unwrap().rows[1];
            editor.draft.as_mut().unwrap().text =
                DraftText::new(&row.boundaries, &row.original, r"Maybe \N[1] could fix it.");
        }
        assert!(editor.save_draft(&ctx));
        wait_save(&mut editor);
        assert!(editor.save_error.is_none(), "{:?}", editor.save_error);
        assert_eq!(
            reopen().rows[1].answer.as_ref().unwrap().t,
            r"Maybe \N[1] could fix it."
        );
    }
}
