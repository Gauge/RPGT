use super::theme::{self, ACCENT, MUTED, TOUCH, WARN};
use super::*;
#[cfg(test)]
use std::cell::Cell;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Bucket {
    /// Started for this pair or complete. Only Clear
    /// translations moves a started game out.
    Translated,
    Todo,
    Unsupported,
}

impl Bucket {
    fn of(entry: &Entry) -> Self {
        if !entry.is_game() {
            Self::Unsupported
        } else if entry.in_translated() {
            Self::Translated
        } else {
            Self::Todo
        }
    }
}

#[cfg(test)]
thread_local! {
    static LIBRARY_VIEW_REBUILDS: Cell<usize> = const { Cell::new(0) };
}

#[cfg(test)]
pub(in crate::gui) fn library_view_rebuilds() -> usize {
    LIBRARY_VIEW_REBUILDS.with(Cell::get)
}

/// Cached filtered and sorted indices into `App::entries`, keyed by
/// `(entries_gen, filter, group)` so unchanged frames do zero lowercasing,
/// sorting, or `Vec` allocation.
pub(super) struct CachedLibraryView {
    entries_gen: u64,
    filter: String,
    group: Group,
    pub(super) translated: Vec<usize>,
    pub(super) todo: Vec<usize>,
    pub(super) unsupported: Vec<usize>,
}

impl CachedLibraryView {
    fn matches(&self, entries_gen: u64, filter: &str, group: Group) -> bool {
        self.entries_gen == entries_gen && self.filter == filter && self.group == group
    }

    fn is_empty(&self) -> bool {
        self.translated.is_empty() && self.todo.is_empty() && self.unsupported.is_empty()
    }

    pub(super) fn build(entries: &[Entry], entries_gen: u64, filter: &str, group: Group) -> Self {
        #[cfg(test)]
        LIBRARY_VIEW_REBUILDS.with(|n| n.set(n.get() + 1));
        let needle = filter.trim().to_lowercase();
        let mut translated = Vec::new();
        let mut todo = Vec::new();
        let mut unsupported = Vec::new();
        for (i, e) in entries.iter().enumerate() {
            if e.is_copy {
                continue;
            }
            let matched = needle.is_empty()
                || e.name.to_lowercase().contains(&needle)
                || e.title.to_lowercase().contains(&needle)
                || e.progress
                    .as_ref()
                    .and_then(|p| p.title.as_ref())
                    .is_some_and(|title| title.to_lowercase().contains(&needle));
            if !matched {
                continue;
            }
            match Bucket::of(e) {
                Bucket::Translated => translated.push(i),
                Bucket::Todo => todo.push(i),
                Bucket::Unsupported => unsupported.push(i),
            }
        }
        // The latest started game first; entries arrive sorted by name, and the
        // stable sort keeps that order for ties and for the other sections.
        translated.sort_by_key(|&i| std::cmp::Reverse(entries[i].last_started));
        Self {
            entries_gen,
            filter: filter.to_owned(),
            group,
            translated,
            todo,
            unsupported,
        }
    }
}

pub(super) fn entries_generation(entries: &[Entry]) -> u64 {
    let mut hasher = DefaultHasher::new();
    entries.len().hash(&mut hasher);
    for entry in entries {
        entry.is_copy.hash(&mut hasher);
        (Bucket::of(entry) as u8).hash(&mut hasher);
        entry.last_started.hash(&mut hasher);
        entry.name.hash(&mut hasher);
        entry.title.hash(&mut hasher);
        entry
            .progress
            .as_ref()
            .and_then(|p| p.title.as_deref())
            .hash(&mut hasher);
    }
    hasher.finish()
}

fn cached_library_view(
    ctx: &egui::Context,
    entries: &[Entry],
    filter: &str,
    group: Group,
) -> Arc<CachedLibraryView> {
    let entries_gen = entries_generation(entries);
    let id = egui::Id::new("library_panel_view_cache");
    if let Some(cached) = ctx.data(|data| data.get_temp::<Arc<CachedLibraryView>>(id)) {
        if cached.matches(entries_gen, filter, group) {
            return cached;
        }
    }
    let view = Arc::new(CachedLibraryView::build(
        entries,
        entries_gen,
        filter,
        group,
    ));
    ctx.data_mut(|data| data.insert_temp(id, view.clone()));
    view
}

impl App {
    pub(super) fn library_panel(&mut self, ui: &mut egui::Ui) -> (Option<usize>, bool) {
        let selected = self.selected;
        let mut pick = None;
        let mut refresh = false;
        // Reserve the existing band rather than letting the contents set the
        // resizable panel's width. Otherwise its divider moves on every frame.
        let band = ui.available_rect_before_wrap();
        let gap = ui.spacing().item_spacing.x;
        let button = egui::Rect::from_min_size(
            egui::pos2(band.right() - TOUCH, band.top()),
            egui::vec2(TOUCH, TOUCH),
        );
        ui.put(
            egui::Rect::from_min_max(band.min, egui::pos2(button.left() - gap, button.bottom())),
            egui::TextEdit::singleline(&mut self.filter)
                .desired_width(f32::INFINITY)
                .hint_text(i18n::tr("library-search-placeholder")),
        );
        if ui
            .put(button, egui::Button::new("⟳"))
            .on_hover_text(i18n::tr("library-refresh-tooltip"))
            .clicked()
        {
            refresh = true;
        }
        ui.advance_cursor_after_rect(egui::Rect::from_min_max(band.min, button.right_bottom()));

        if let Some((done, total)) = self.library_progress {
            let label = if total == 0 {
                i18n::tr("library-scanning")
            } else {
                i18n::tr_args(
                    "library-scanning-progress",
                    &[
                        ("done", format_count(done).into()),
                        ("total", format_count(total).into()),
                    ],
                )
            };
            ui.label(egui::RichText::new(label).color(MUTED).small());
        }
        if let Some(error) = &self.library_error {
            ui.colored_label(WARN, i18n::tr("library-refresh-error"))
                .on_hover_text(error);
        }

        let view = cached_library_view(ui.ctx(), &self.entries, &self.filter, self.group);
        let done = view.translated.len();
        let todo = view.todo.len();
        ui.horizontal_wrapped(|ui| {
            for (group, key, count) in [
                (Group::All, "library-filter-all", done + todo),
                (Group::Translated, "library-filter-translated", done),
                (Group::Todo, "library-filter-todo", todo),
            ] {
                if ui
                    .add(
                        egui::Button::new(i18n::tr_args(
                            key,
                            &[
                                ("count", count.into()),
                                ("formatted", format_count(count).into()),
                            ],
                        ))
                        .selected(self.group == group),
                    )
                    .clicked()
                {
                    self.group = group;
                }
            }
        });
        ui.separator();
        egui::ScrollArea::vertical()
            .id_salt("games")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for (indices, filter, key, color) in [
                    (
                        view.translated.as_slice(),
                        Group::Translated,
                        "library-section-translated",
                        ACCENT,
                    ),
                    (
                        view.todo.as_slice(),
                        Group::Todo,
                        "library-section-todo",
                        MUTED,
                    ),
                ] {
                    if self.group != Group::All && self.group != filter {
                        continue;
                    }
                    let count = indices.len();
                    if count == 0 {
                        continue;
                    }
                    ui.colored_label(
                        color,
                        egui::RichText::new(i18n::tr_args(
                            key,
                            &[
                                ("count", count.into()),
                                ("formatted", format_count(count).into()),
                            ],
                        ))
                        .size(12.0)
                        .strong(),
                    );
                    for &i in indices {
                        if let Some(entry) = self.entries.get(i) {
                            row(ui, i, entry, selected, &mut pick);
                        }
                    }
                    ui.add_space(8.0);
                }
                let unsupported = view.unsupported.len();
                if self.group == Group::All && unsupported > 0 {
                    let header = egui::CollapsingHeader::new(i18n::tr_args(
                        "library-section-unsupported",
                        &[
                            ("count", unsupported.into()),
                            ("formatted", format_count(unsupported).into()),
                        ],
                    ));
                    #[cfg(any(debug_assertions, test))]
                    let header = if self.screenshot_scene("unsupported")
                        || self.screenshot_scene("library-unsupported")
                        || self.screenshot_scene("japanese")
                        || self.screenshot_scene("chinese")
                        || self.screenshot_scene("cyrillic")
                    {
                        header.id_salt("preview_unsupported").default_open(true)
                    } else {
                        header
                    };
                    header.show(ui, |ui| {
                        for &i in &view.unsupported {
                            if let Some(entry) = self.entries.get(i) {
                                if !entry.title.is_empty() && entry.title != entry.name {
                                    ui.strong(&entry.title);
                                    ui.label(&entry.name);
                                } else {
                                    ui.strong(&entry.name);
                                }
                                ui.label(dim(&entry.note));
                            }
                        }
                    });
                }
                if view.is_empty() {
                    let scanning =
                        self.library_ctl.is_some() && !library::library_paths(&self.cfg).is_empty();
                    ui.add_space(12.0);
                    if !self.filter.trim().is_empty() {
                        ui.label(
                            egui::RichText::new(i18n::tr("library-empty-no-matches")).color(MUTED),
                        );
                    } else if scanning {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(
                                egui::RichText::new(i18n::tr("library-empty-loading")).color(MUTED),
                            );
                        });
                    } else {
                        ui.label(
                            egui::RichText::new(i18n::tr("library-empty-nothing")).color(MUTED),
                        );
                        if ui.link(i18n::tr("library-empty-add-folder")).clicked() {
                            self.tab = Tab::Settings;
                            self.focus_game_folders = true;
                        }
                    }
                }
            });
        (pick, refresh)
    }
}

pub(super) fn row(
    ui: &mut egui::Ui,
    i: usize,
    entry: &Entry,
    selected: Option<usize>,
    pick: &mut Option<usize>,
) {
    let (rect, hit) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 52.0), egui::Sense::click());
    if selected == Some(i) || hit.hovered() {
        ui.painter().rect_filled(
            rect,
            6,
            if selected == Some(i) {
                theme::SELECTED
            } else {
                theme::SURFACE
            },
        );
    }
    let original = original_title(entry);
    let shown = shown_title(entry);
    let progress = entry.progress.as_ref();
    let complete = progress.is_some_and(library::Progress::complete);
    // A started game that is not finished shows how far it has got.
    let partial = progress.filter(|_| entry.started && !complete);
    let percent = if complete {
        "✓ 100%".to_owned()
    } else if entry.progress.is_none() && entry.status == library::Status::Translated {
        "—".into()
    } else {
        format!(
            "{}%",
            format_count(progress.map_or(0, library::Progress::percent))
        )
    };
    let font = egui::FontId::monospace(12.0);
    let label = ui.painter().text(
        rect.right_center() - egui::vec2(7.0, 0.0),
        egui::Align2::RIGHT_CENTER,
        percent,
        font,
        if complete { ACCENT } else { MUTED },
    );
    let mut right = label.left();
    if let Some(progress) = partial {
        let bar = egui::Rect::from_min_size(
            egui::pos2(label.left() - 46.0, rect.center().y - 2.5),
            egui::vec2(40.0, 5.0),
        );
        ui.painter().rect_filled(bar, 3, theme::BORDER);
        let share = if progress.total == 0 {
            0.0
        } else {
            progress.translated as f32 / progress.total as f32
        };
        let mut fill = bar;
        fill.set_width(bar.width() * share.clamp(0.0, 1.0));
        ui.painter().rect_filled(fill, 3, WARN);
        right = bar.left();
    }
    // The rows are text only: no game icon, so the title starts at the panel's
    // own left padding and every row shares one left edge.
    let text = egui::Rect::from_min_max(
        rect.min + egui::vec2(8.0, 4.0),
        egui::pos2(right.min(rect.max.x - 49.0) - 6.0, rect.max.y - 4.0),
    );
    let painter = ui.painter().with_clip_rect(text.intersect(ui.clip_rect()));
    let mut title = title_text(shown, None, 14.0);
    title.wrap = egui::text::TextWrapping {
        max_width: text.width(),
        max_rows: 1,
        break_anywhere: true,
        ..Default::default()
    };
    let galley = ui.fonts(|fonts| fonts.layout_job(title));
    painter.galley(text.min, galley, theme::INK);
    let mut parts = vec![entry.engine.to_string()];
    if entry.package_nw {
        parts.push("package.nw".into());
    }
    if let Some(src) = entry.source.as_deref() {
        parts.push(localized_language_name(src));
    }
    if shown != original {
        parts.push(original.to_owned());
    }
    let detail = parts.join(" · ");
    let line = partial.map_or_else(|| detail.clone(), progress_line);
    let mut metadata = title_text(&line, None, 11.0);
    metadata.sections[0].format.color = MUTED;
    metadata.wrap = egui::text::TextWrapping {
        max_width: text.width(),
        max_rows: 1,
        break_anywhere: true,
        ..Default::default()
    };
    let galley = ui.fonts(|fonts| fonts.layout_job(metadata));
    painter.galley(text.min + egui::vec2(0.0, 22.0), galley, MUTED);
    if hit.clicked() {
        *pick = Some(i);
    }
    hit.on_hover_text(format!("{original}\n{}\n{detail}", entry.path.display()));
}

/// "3,100 / 5,000 lines" for a started game.
pub(super) fn progress_line(progress: &library::Progress) -> String {
    i18n::tr_args(
        "library-row-progress-lines",
        &[
            ("translated", format_count(progress.translated).into()),
            ("total", progress.total.into()),
            ("total_formatted", format_count(progress.total).into()),
        ],
    )
}

pub(super) fn original_title(entry: &Entry) -> &str {
    if entry.title.is_empty() {
        &entry.name
    } else {
        &entry.title
    }
}

/// The translated title once it is cached, whatever the game's progress, so
/// it replaces the original until the pair is cleared.
pub(super) fn translated_title(progress: Option<&library::Progress>) -> Option<&str> {
    progress?.title.as_deref()
}

/// What a list row shows: the translated title, else the original.
pub(super) fn shown_title(entry: &Entry) -> &str {
    translated_title(entry.progress.as_ref()).unwrap_or_else(|| original_title(entry))
}
