use egui::{Color32, FontData, FontDefinitions, FontFamily, FontId, Stroke, TextStyle};

pub(super) const ACCENT: Color32 = Color32::from_rgb(45, 212, 191);
pub(super) const INK: Color32 = Color32::from_rgb(230, 232, 235);
pub(super) const MUTED: Color32 = Color32::from_rgb(154, 162, 173);
pub(super) const BACKGROUND: Color32 = Color32::from_rgb(16, 18, 21);
pub(super) const PANEL: Color32 = Color32::from_rgb(22, 25, 29);
pub(super) const SURFACE: Color32 = Color32::from_rgb(26, 30, 35);
pub(super) const POPUP_FILL: Color32 = Color32::from_rgb(32, 37, 43);
pub(super) const BORDER: Color32 = Color32::from_rgb(42, 47, 54);
pub(super) const SELECTED: Color32 = Color32::from_rgb(24, 63, 61);
pub(super) const OK: Color32 = Color32::from_rgb(74, 222, 128);
pub(super) const WARN: Color32 = Color32::from_rgb(245, 192, 92);
pub(super) const ERROR: Color32 = Color32::from_rgb(255, 154, 154);
pub(super) const TOUCH: f32 = 36.0;

pub(super) static FONT_BYTES: &[(&str, &[u8])] = &[
    ("latin", &rpgt_core::fonts::LATIN),
    ("cjk", &rpgt_core::fonts::CJK),
    ("symbols", &rpgt_core::fonts::SYMBOLS),
    ("thai", &rpgt_core::fonts::THAI),
];

pub(super) fn install(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    for &(name, bytes) in FONT_BYTES {
        fonts
            .font_data
            .insert(name.into(), FontData::from_static(bytes).into());
        for family in [FontFamily::Proportional, FontFamily::Monospace] {
            let names = fonts.families.entry(family.clone()).or_default();
            if name == "latin" && family == FontFamily::Proportional {
                names.insert(0, name.into());
            } else {
                names.push(name.into());
            }
        }
    }
    ctx.set_fonts(fonts);
    let mut style = (*ctx.style()).clone();
    let mut visuals = egui::Visuals::dark();
    visuals.panel_fill = BACKGROUND;
    visuals.window_fill = POPUP_FILL;
    visuals.window_stroke = Stroke::new(1.0_f32, Color32::from_rgb(57, 65, 75));
    visuals.popup_shadow = egui::epaint::Shadow {
        offset: [0, 8],
        blur: 20,
        spread: 1,
        color: Color32::from_black_alpha(154),
    };
    visuals.extreme_bg_color = BACKGROUND;
    visuals.faint_bg_color = SURFACE;
    visuals.override_text_color = None;
    visuals.widgets.noninteractive.fg_stroke.color = INK;
    visuals.widgets.noninteractive.bg_stroke.color = BORDER;
    visuals.widgets.inactive.bg_fill = SURFACE;
    visuals.widgets.inactive.weak_bg_fill = SURFACE;
    visuals.widgets.inactive.fg_stroke.color = INK;
    visuals.widgets.inactive.corner_radius = 6.into();
    visuals.widgets.hovered.corner_radius = 6.into();
    visuals.widgets.active.corner_radius = 6.into();
    visuals.widgets.hovered.bg_fill = SELECTED;
    visuals.widgets.hovered.weak_bg_fill = SELECTED;
    visuals.widgets.hovered.fg_stroke.color = ACCENT;
    visuals.widgets.active.bg_fill = SELECTED;
    visuals.widgets.active.fg_stroke.color = ACCENT;
    visuals.selection.bg_fill = SELECTED;
    visuals.selection.stroke = Stroke::new(1.0_f32, ACCENT);
    visuals.warn_fg_color = WARN;
    visuals.error_fg_color = ERROR;
    // egui 0.31 fades the entire popup area, including its background.
    // This also covers built-in combo boxes and tooltips.
    style.animation_time = 0.0;
    style.visuals = visuals;
    style.spacing.interact_size = egui::vec2(TOUCH, TOUCH);
    style.spacing.item_spacing = egui::vec2(8.0, 6.0);
    style.spacing.button_padding = egui::vec2(10.0, 5.0);
    style
        .text_styles
        .insert(TextStyle::Heading, FontId::proportional(25.0));
    style
        .text_styles
        .insert(TextStyle::Body, FontId::proportional(14.0));
    // The design is dark only. egui follows the system theme and `set_style`
    // only sets the current theme's style, so with a light Windows theme the
    // window switched to egui's light defaults on the first frame: dark text
    // on the dark cards and white popups.
    ctx.set_theme(egui::Theme::Dark);
    ctx.set_style_of(egui::Theme::Light, style.clone());
    ctx.set_style_of(egui::Theme::Dark, style);
}

pub(super) fn card() -> egui::Frame {
    egui::Frame::new()
        .fill(SURFACE)
        .stroke(Stroke::new(1.0_f32, BORDER))
        .corner_radius(8)
        .inner_margin(12)
}
