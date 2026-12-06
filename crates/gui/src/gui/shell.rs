use super::theme::{self, ACCENT, ERROR, TOUCH};
use super::*;

/// The renderers to try, best first. Windows prefers wgpu on Direct3D 12,
/// which also runs on WARP when there is no GPU driver (VMs, the Microsoft
/// Basic Display Adapter); its OpenGL is often only 1.1. Linux prefers
/// OpenGL. `RPGMRT_RENDERER=glow` or `wgpu` puts that one first.
fn renderers() -> [eframe::Renderer; 2] {
    use eframe::Renderer::{Glow, Wgpu};
    let preferred = match std::env::var("RPGMRT_RENDERER").as_deref() {
        Ok("glow") => Glow,
        Ok("wgpu") => Wgpu,
        _ if cfg!(windows) => Wgpu,
        _ => Glow,
    };
    match preferred {
        Glow => [Glow, Wgpu],
        Wgpu => [Wgpu, Glow],
    }
}

fn native_options(renderer: eframe::Renderer) -> eframe::NativeOptions {
    let mut wgpu_options = eframe::egui_wgpu::WgpuConfiguration::default();
    if let eframe::egui_wgpu::WgpuSetup::CreateNew(setup) = &mut wgpu_options.wgpu_setup {
        // Windows: Direct3D 12, which has WARP; Vulkan and OpenGL are the
        // drivers most often missing. Linux: Vulkan, the fallback for a
        // broken OpenGL; wgpu's own OpenGL backend panics without EGL.
        // WGPU_BACKEND still overrides.
        let backend = if cfg!(windows) {
            eframe::wgpu::Backends::DX12
        } else {
            eframe::wgpu::Backends::VULKAN
        };
        setup.instance_descriptor.backends = eframe::wgpu::Backends::from_env().unwrap_or(backend);
    }
    eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size(super::window_state::MIN_SIZE)
            .with_min_inner_size(super::window_state::MIN_SIZE)
            .with_title(i18n::tr("shell-window-title"))
            // Wayland docks match the window to rpgt.desktop by this ID
            // (X11: WM_CLASS); the icon itself covers X11 and Windows.
            .with_app_id("rpgt")
            .with_icon(window_icon()),
        renderer,
        wgpu_options,
        // The window state lives with the rest of the data, not in eframe's
        // default (the roaming profile on Windows).
        persistence_path: Some(persistence_path()),
        ..Default::default()
    }
}

fn persistence_path() -> std::path::PathBuf {
    config::app_dir().join("data").join("app.ron")
}

/// The 256 px app icon (assets/icons, built by tools/icon/build.py) for the
/// title bar and taskbar. The window still opens if it fails to decode.
fn window_icon() -> egui::IconData {
    eframe::icon_data::from_png_bytes(include_bytes!("../../../../assets/icons/rpgt-256.png"))
        .unwrap_or_default()
}

fn renderer_name(renderer: eframe::Renderer) -> &'static str {
    match renderer {
        eframe::Renderer::Glow => "OpenGL",
        eframe::Renderer::Wgpu if cfg!(windows) => "Direct3D 12",
        eframe::Renderer::Wgpu => "Vulkan",
    }
}

/// Start the GUI. `rpgt` with no subcommand lands here. When a renderer
/// can't start, the next one is tried; the error names every attempt.
pub fn run() -> anyhow::Result<()> {
    super::window_state::sanitize_file(&persistence_path());
    let mut failures = Vec::new();
    for renderer in renderers() {
        let started = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = started.clone();
        let result = eframe::run_native(
            "RPGT",
            native_options(renderer),
            Box::new(move |cc| {
                flag.store(true, std::sync::atomic::Ordering::Relaxed);
                Ok(Box::new(App::new(cc)))
            }),
        );
        match result {
            Ok(()) => return Ok(()),
            // The app ran: don't open a second window after it.
            Err(error) if started.load(std::sync::atomic::Ordering::Relaxed) => {
                anyhow::bail!("the window stopped with an error: {error}")
            }
            Err(error) => {
                eprintln!(
                    "Could not open the window with {}: {error}",
                    renderer_name(renderer)
                );
                failures.push(format!("{}: {error}", renderer_name(renderer)));
            }
        }
    }
    anyhow::bail!("no renderer could start.\n{}", failures.join("\n"))
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let frame_start = std::time::Instant::now();
        self.pump(ctx);
        crate::observe::set_compaction_paused(
            !self.running.is_empty() || self.job.is_some() || self.auto_fix.is_some(),
        );
        self.window.observe(ctx);
        #[cfg(any(debug_assertions, test))]
        screenshots::before_draw(self, ctx);
        let activity = crate::activity::session();
        if let Some(log) = activity.as_ref() {
            self.activity.poll(log, ctx);
        }
        self.draw(ctx);
        self.update.cleanup_after_first_frame();
        #[cfg(any(debug_assertions, test))]
        screenshots::after_draw(self, ctx);
        self.frame_times.record(frame_start.elapsed());
    }

    /// eframe has just stored the window; a minimized one is replaced.
    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        self.window.save(storage);
    }

    #[allow(
        clippy::disallowed_methods,
        reason = "Shutdown drains copy work after the last frame"
    )]
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.update.cancel_on_exit();
        if let Some(cancel) = &self.cancel {
            cancel();
        }
        for job in self.game_jobs.values() {
            job.ctl.cancel_trigger()();
        }
        if let Some(ctl) = &self.library_ctl {
            ctl.cancel_trigger()();
        }
        self.stop_launches();
        self.drain_auto_fix_on_exit();
        // Closing a monitor takes its plugin out of the working copy.
        for (path, work) in self.copy_work.drain() {
            if work.join().is_err() {
                eprintln!("Work on {} stopped unexpectedly.", path.display());
            }
        }
        if let Err(error) = self.translator.session.stop() {
            eprintln!("Could not stop managed translator: {error:#}");
        }
    }
}

impl App {
    pub(super) fn draw(&mut self, ctx: &egui::Context) {
        if self.model_list_pending {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
        if self.editor.is_some() && ctx.input(|input| input.viewport().close_requested()) {
            self.tab = Tab::Library;
        }
        let mut next_tab = self.top_bar(ctx);
        self.status_bar(ctx);
        let body = ctx.available_rect();

        let editing = self.tab == Tab::Library && self.editor.is_some();
        if self.tab == Tab::Library && !editing {
            let entries = self.entries.clone();
            let selected = self.selected;
            let panel = egui::SidePanel::left("library")
                .default_width(330.0)
                .width_range(320.0..=460.0)
                .frame(bar_frame(8))
                .show(ctx, |ui| self.library_panel(ui, &entries, selected));
            // Folder shortcut in the library panel uses the same navigation.
            if self.tab != Tab::Library {
                next_tab = self.tab;
                self.tab = Tab::Library;
            }
            let (pick, refresh) = panel.inner;
            if let Some(index) = pick {
                self.select_game(index);
            }
            if refresh {
                self.refresh_library();
            }
        }

        let drawn_tab = self.tab;
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(theme::BACKGROUND)
                    .inner_margin(if editing { 0 } else { 22 }),
            )
            .show(ctx, |ui| {
                if editing {
                    if let Some(mut editor) = self.editor.take() {
                        if editor.draw(ui, self) {
                            let (pair, undo) = editor.close();
                            self.editor_undo.insert(pair, undo);
                            self.library_dirty = true;
                            ctx.request_repaint();
                        } else {
                            self.editor = Some(editor);
                        }
                    }
                    return;
                }
                egui::ScrollArea::vertical()
                    .auto_shrink([false; 2])
                    .id_salt(("tab", self.tab as u8))
                    .show(ui, |ui| match self.tab {
                        Tab::Library => self.game_tab(ui),
                        Tab::Translator => self.translator_tab(ui),
                        Tab::Settings => self.settings_tab(ui),
                    });
            });
        self.draw_activity(ctx, body);
        self.draw_update_notice(ctx, body);
        self.setup_overlay(ctx);
        self.system_overlays(ctx);
        self.licence_overlay(ctx);
        if self.tab != drawn_tab {
            next_tab = self.tab;
            ctx.request_repaint();
        }
        if next_tab != self.tab && !self.busy() && next_tab == Tab::Settings {
            self.read_data_size(ctx);
        }
        if next_tab != self.tab {
            self.tab = next_tab;
            if next_tab == Tab::Translator {
                self.refresh_models();
            }
            ctx.request_repaint();
        }
    }

    fn draw_update_notice(&mut self, ctx: &egui::Context, body: egui::Rect) {
        let busy = self.restart_busy();
        let tx = self.tx.clone();
        let mut logs = Vec::new();
        self.update.draw(
            ctx,
            body,
            busy,
            &mut |url| {
                let target = url.to_owned();
                let tx = tx.clone();
                std::thread::spawn(move || {
                    if let Err(error) = reveal_path(Path::new(&target)) {
                        let _ = tx.send(Msg::SettingsProblem(i18n::tr_args(
                            "system-check-open-error",
                            &[
                                ("target", target.into()),
                                ("error", error.to_string().into()),
                            ],
                        )));
                    }
                });
            },
            &mut |line| logs.push(line.to_owned()),
        );
        for line in logs {
            self.push_log(&line);
        }
    }

    pub(super) fn set_ui_language(&mut self, tag: Option<&str>) -> bool {
        match tag {
            Some(tag) => {
                if self.set_setting("ui_language", tag.into()) {
                    i18n::set_locale(Some(tag));
                    true
                } else {
                    false
                }
            }
            None => match config::remove_config_key("ui_language") {
                Ok(()) => {
                    self.cfg.remove("ui_language");
                    self.settings_error = None;
                    i18n::set_locale(None);
                    true
                }
                Err(error) => {
                    self.settings_error = Some(i18n::tr_args(
                        "shell-language-clear-error",
                        &[("error", format!("{error:#}").into())],
                    ));
                    false
                }
            },
        }
    }

    fn language_picker(&mut self, ui: &mut egui::Ui) {
        let current = i18n::current_locale();
        let label = format!("{} ▾", i18n::native_name(current));
        let font = egui::FontId::proportional(14.0);
        let galley = ui.painter().layout_no_wrap(label, font, theme::INK);
        let icon_size = 14.0;
        let gap = 6.0;
        let pad_x = 10.0;
        let width = pad_x * 2.0 + icon_size + gap + galley.size().x;
        let (rect, response) =
            ui.allocate_exact_size(egui::vec2(width, TOUCH), egui::Sense::click());
        let id = response.id.with("ui_language_popup");
        let open = ui.memory(|m| m.is_popup_open(id));
        let active = response.hovered() || open;
        let bg = if active {
            theme::SELECTED
        } else {
            theme::SURFACE
        };
        let fg = if active { ACCENT } else { theme::INK };
        let stroke = egui::Stroke::new(1.0_f32, if active { ACCENT } else { theme::BORDER });
        ui.painter()
            .rect(rect, 6, bg, stroke, egui::StrokeKind::Inside);

        let icon_center = egui::pos2(rect.left() + pad_x + icon_size * 0.5, rect.center().y);
        paint_globe(ui.painter(), icon_center, icon_size * 0.5 - 0.5, fg);

        let text_pos = egui::pos2(
            rect.left() + pad_x + icon_size + gap,
            rect.center().y - galley.size().y * 0.5,
        );
        ui.painter().galley(text_pos, galley, fg);

        if response.clicked() {
            ui.memory_mut(|memory| memory.toggle_popup(id));
        }
        #[cfg(any(debug_assertions, test))]
        if self.screenshot_scene("settings-language-menu") {
            ui.memory_mut(|memory| memory.open_popup(id));
        }

        let menu_width = 220.0;
        let mut anchor = response;
        let screen = ui.ctx().screen_rect();
        anchor.rect.min.x = anchor.rect.left().min(screen.right() - menu_width - 12.0);
        anchor.rect.max.x = anchor.rect.min.x + menu_width;

        let system_tag = i18n::system_locale();
        let system_selected = self.cfg.interface.ui_language.is_none() && current == system_tag;
        let system_label = i18n::tr_args(
            "nav-language-system",
            &[("language", i18n::native_name(system_tag).into())],
        );
        let mut picked: Option<Option<&'static str>> = None;

        egui::popup::popup_below_widget(
            ui,
            id,
            &anchor,
            egui::PopupCloseBehavior::CloseOnClickOutside,
            |ui| {
                ui.set_min_width(menu_width);
                ui.with_layout(egui::Layout::top_down_justified(egui::Align::Min), |ui| {
                    if ui.selectable_label(system_selected, system_label).clicked() {
                        picked = Some(None);
                    }
                    ui.separator();
                    for entry in i18n::LOCALES {
                        let selected = !system_selected && current == entry.tag;
                        if ui.selectable_label(selected, entry.native_name).clicked() {
                            picked = Some(Some(entry.tag));
                        }
                    }
                    #[cfg(any(debug_assertions, test))]
                    {
                        let selected = !system_selected && current == i18n::PSEUDO_TAG;
                        if ui
                            .selectable_label(selected, i18n::PSEUDO_NATIVE_NAME)
                            .clicked()
                        {
                            picked = Some(Some(i18n::PSEUDO_TAG));
                        }
                    }
                });
            },
        );

        if let Some(choice) = picked {
            self.set_ui_language(choice);
            ui.ctx()
                .send_viewport_cmd(egui::ViewportCommand::Title(i18n::tr("shell-window-title")));
            ui.memory_mut(|memory| memory.close_popup());
            ui.ctx().request_repaint();
        }
    }

    pub(super) fn select_game(&mut self, index: usize) {
        if self.selected == Some(index) || self.job.is_some() || self.editor_working() {
            return;
        }
        let Some(entry) = self.entries.get(index) else {
            return;
        };
        self.selected = Some(index);
        self.confirm_clear = false;
        self.confirm_rebuild = false;
        self.confirm_switch = None;
        self.error = self.game_errors.get(&entry.path).cloned();
        self.error_details = false;
        self.scan = None;
        let (source, target) = self.resolved_pair(entry);
        (self.source, self.target) = (source, target);
        let path = entry.path.clone();
        self.invalidate_pair_disk();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let summaries = library::scan_summary::directory();
            if let Err(error) = library::scan_summary::note_used(&summaries, &path) {
                let _ = tx.send(Msg::Line(format!(
                    "could not record recent use for {}: {error:#}",
                    path.display()
                )));
            }
        });
    }

    pub(super) fn translator_name(&self) -> String {
        if let Ok(config::Translator::Managed(id)) = config::translator(&self.cfg) {
            return crate::runtime::catalogue_model(id)
                .map_or_else(|_| id.to_owned(), |model| model.display_name.clone());
        }
        let endpoint = self.cfg.connection.api_url.as_deref().unwrap_or("");
        if endpoint.is_empty() {
            i18n::tr("shell-translator-not-configured")
        } else {
            let model = self.cfg.connection.model.as_deref().unwrap_or("");
            if model.is_empty() {
                endpoint.to_owned()
            } else {
                model.to_owned()
            }
        }
    }

    pub(super) fn status_color(&self) -> egui::Color32 {
        if self.error.is_some() || self.settings_error.is_some() {
            ERROR
        } else if self.busy()
            || self.translator_location().1.is_empty()
            || !matches!(self.model_pending(), Ok(None))
            || self.managed_fit_issue().is_some()
        {
            theme::WARN
        } else {
            ACCENT
        }
    }

    fn top_bar(&mut self, ctx: &egui::Context) -> Tab {
        let mut next_tab = self.tab;
        egui::TopBottomPanel::top("top_bar")
            .frame(bar_frame(6))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new("RPGT")
                            .size(18.0)
                            .color(ACCENT)
                            .strong(),
                    );
                    ui.add_space(12.0);
                    for (tab, label) in [
                        (Tab::Library, i18n::tr("nav-tab-library")),
                        (Tab::Translator, i18n::tr("nav-tab-translator")),
                        (Tab::Settings, i18n::tr("nav-tab-settings")),
                    ] {
                        let text = egui::RichText::new(label);
                        let text = if tab == self.tab {
                            text.color(ACCENT).strong()
                        } else {
                            text
                        };
                        if ui
                            .add(
                                egui::Button::new(text)
                                    .frame(tab == self.tab)
                                    .min_size(egui::vec2(64.0, TOUCH)),
                            )
                            .clicked()
                        {
                            next_tab = tab;
                        }
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        self.activity.top_button(ui);
                        self.language_picker(ui);
                    });
                });
            });
        next_tab
    }

    fn status_bar(&self, ctx: &egui::Context) {
        egui::TopBottomPanel::bottom("status_bar")
            .frame(bar_frame(6))
            .show(ctx, |ui| {
                ui.spacing_mut().interact_size.y = 18.0;
                ui.horizontal(|ui| {
                    dot(ui, self.status_color());
                    ui.label(dim(&i18n::tr_args(
                        "shell-status-translator",
                        &[("translator", self.translator_summary().into())],
                    )));
                    if let Some(job) = self.visible_job() {
                        ui.separator();
                        ui.label(dim(self.visible_phase().label()));
                        if job.stoppable() && self.tab != Tab::Library {
                            ui.label(dim(&i18n::tr("shell-status-return-to-library")));
                        }
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(mono(&format!("v{}", rpgt_core::VERSION)));
                    });
                });
            });
    }
}

fn paint_globe(painter: &egui::Painter, center: egui::Pos2, r: f32, color: egui::Color32) {
    let stroke = egui::Stroke::new(1.2_f32, color);
    painter.circle_stroke(center, r, stroke);
    // Equator
    painter.line_segment(
        [
            egui::pos2(center.x - r, center.y),
            egui::pos2(center.x + r, center.y),
        ],
        stroke,
    );
    // Prime meridian (ellipse approximated with two symmetric arcs)
    let meridian_x = r * 0.48;
    let steps = 8;
    let mut left_arc = Vec::with_capacity(steps + 1);
    let mut right_arc = Vec::with_capacity(steps + 1);
    for i in 0..=steps {
        let t = (i as f32 / steps as f32) * std::f32::consts::PI - std::f32::consts::FRAC_PI_2;
        let dy = t.sin() * r;
        let dx = t.cos() * meridian_x;
        left_arc.push(egui::pos2(center.x - dx, center.y + dy));
        right_arc.push(egui::pos2(center.x + dx, center.y + dy));
    }
    painter.add(egui::Shape::line(left_arc, stroke));
    painter.add(egui::Shape::line(right_arc, stroke));
    // Upper and lower parallels
    let lat_y = r * 0.5;
    let lat_x = (r * r - lat_y * lat_y).sqrt();
    painter.line_segment(
        [
            egui::pos2(center.x - lat_x, center.y - lat_y),
            egui::pos2(center.x + lat_x, center.y - lat_y),
        ],
        stroke,
    );
    painter.line_segment(
        [
            egui::pos2(center.x - lat_x, center.y + lat_y),
            egui::pos2(center.x + lat_x, center.y + lat_y),
        ],
        stroke,
    );
}

fn bar_frame(vertical: i8) -> egui::Frame {
    egui::Frame::new()
        .fill(theme::PANEL)
        .inner_margin(egui::Margin::symmetric(12, vertical))
        .stroke(egui::Stroke::new(1.0_f32, theme::BORDER))
}

#[cfg(test)]
mod icon_tests {
    #[test]
    fn window_icon_decodes() {
        let icon = super::window_icon();
        assert_eq!((icon.width, icon.height), (256, 256));
        assert_eq!(icon.rgba.len(), 256 * 256 * 4);
    }
}
