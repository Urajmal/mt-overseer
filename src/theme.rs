//! Look and feel: a calm, muted light theme and Windows' Segoe UI fonts
//! (read from C:\Windows\Fonts at start-up, so nothing is bundled; full
//! Latin Extended, e.g. š č ž). Falls back to egui's own fonts if missing.

use eframe::egui::{self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Shadow, Stroke, TextStyle};
use std::sync::Arc;

// Muted status colors.
pub const GREEN: Color32 = Color32::from_rgb(98, 150, 118);
pub const AMBER: Color32 = Color32::from_rgb(196, 148, 84);
pub const RED: Color32 = Color32::from_rgb(190, 104, 98);
pub const BLUE: Color32 = Color32::from_rgb(104, 136, 178);

/// Background behind tables (Overview, WiFi, Updates, Log).
pub const TINT: Color32 = Color32::from_rgb(226, 231, 238);

const BG: Color32 = Color32::from_rgb(243, 244, 246);
const SURFACE: Color32 = Color32::from_rgb(251, 251, 252);
const STRIPE: Color32 = Color32::from_rgb(238, 240, 244);
const TEXT: Color32 = Color32::from_rgb(52, 58, 68);
const LINE: Color32 = Color32::from_rgb(218, 222, 229);
const ACCENT: Color32 = Color32::from_rgb(112, 136, 168);

pub fn apply(ctx: &egui::Context) {
    load_fonts(ctx);
    ctx.set_theme(egui::ThemePreference::Light);

    let mut v = egui::Visuals::light();
    let r = CornerRadius::same(6);
    v.panel_fill = BG;
    v.window_fill = SURFACE;
    v.faint_bg_color = STRIPE;
    v.extreme_bg_color = Color32::WHITE;
    v.override_text_color = None;
    v.hyperlink_color = ACCENT;
    v.warn_fg_color = AMBER;
    v.error_fg_color = RED;
    v.window_corner_radius = CornerRadius::same(10);
    v.menu_corner_radius = CornerRadius::same(8);
    v.window_stroke = Stroke::new(1.0, LINE);
    v.window_shadow = Shadow { offset: [0, 6], blur: 18, spread: 0, color: Color32::from_black_alpha(28) };
    v.popup_shadow = Shadow { offset: [0, 3], blur: 10, spread: 0, color: Color32::from_black_alpha(22) };
    v.selection.bg_fill = Color32::from_rgb(208, 219, 233);
    v.selection.stroke = Stroke::new(1.0, Color32::from_rgb(58, 78, 106));

    let w = &mut v.widgets;
    w.noninteractive.bg_fill = SURFACE;
    w.noninteractive.weak_bg_fill = SURFACE;
    w.noninteractive.bg_stroke = Stroke::new(1.0, LINE);
    w.noninteractive.fg_stroke = Stroke::new(1.0, TEXT);
    w.noninteractive.corner_radius = r;
    for (wv, fill) in [
        (&mut w.inactive, Color32::from_rgb(229, 233, 238)),
        (&mut w.hovered, Color32::from_rgb(218, 225, 233)),
        (&mut w.active, Color32::from_rgb(204, 214, 227)),
        (&mut w.open, Color32::from_rgb(218, 225, 233)),
    ] {
        wv.bg_fill = fill;
        wv.weak_bg_fill = fill;
        wv.bg_stroke = Stroke::NONE;
        wv.corner_radius = r;
        wv.expansion = 0.0;
    }
    w.inactive.fg_stroke = Stroke::new(1.0, TEXT);
    w.hovered.fg_stroke = Stroke::new(1.5, Color32::from_rgb(36, 42, 52));
    w.hovered.bg_stroke = Stroke::new(1.0, Color32::from_rgb(190, 200, 214));
    w.active.fg_stroke = Stroke::new(1.5, Color32::from_rgb(28, 34, 44));
    w.open.fg_stroke = Stroke::new(1.0, TEXT);
    // Text boxes: white with a thin outline.
    w.inactive.bg_stroke = Stroke::new(1.0, Color32::from_rgb(214, 219, 227));

    ctx.set_visuals_of(egui::Theme::Light, v);

    ctx.all_styles_mut(|s| {
        s.spacing.item_spacing = egui::vec2(8.0, 6.0);
        s.spacing.button_padding = egui::vec2(10.0, 4.0);
        s.spacing.interact_size.y = 24.0;
        s.spacing.window_margin = egui::Margin::same(14);
        s.text_styles = [
            (TextStyle::Small, FontId::proportional(11.5)),
            (TextStyle::Body, FontId::proportional(14.0)),
            (TextStyle::Button, FontId::proportional(14.0)),
            (TextStyle::Heading, FontId::new(19.0, FontFamily::Name("semibold".into()))),
            (TextStyle::Monospace, FontId::monospace(13.0)),
        ]
        .into();
    });
}

fn load_fonts(ctx: &egui::Context) {
    let dir = std::path::Path::new(r"C:\Windows\Fonts");
    let read = |f: &str| std::fs::read(dir.join(f)).ok();
    let mut fonts = FontDefinitions::default();
    let mut add = |name: &str, file: &str| -> bool {
        match read(file) {
            Some(bytes) => {
                fonts.font_data.insert(name.into(), Arc::new(FontData::from_owned(bytes)));
                true
            }
            None => false,
        }
    };
    let body = add("segoe", "segoeui.ttf");
    let semi = add("segoe-semibold", "seguisb.ttf");
    let mono = add("cascadia", "CascadiaMono.ttf") || add("cascadia", "consola.ttf");
    let sym = add("segoe-symbol", "seguisym.ttf");

    let prop = fonts.families.entry(FontFamily::Proportional).or_default();
    if body {
        prop.insert(0, "segoe".into());
    }
    if sym {
        prop.push("segoe-symbol".into());
    }
    let fallback = prop.clone();
    if mono {
        fonts.families.entry(FontFamily::Monospace).or_default().insert(0, "cascadia".into());
    }
    let mut heading = fallback;
    if semi {
        heading.insert(0, "segoe-semibold".into());
    }
    fonts.families.insert(FontFamily::Name("semibold".into()), heading);
    ctx.set_fonts(fonts);
}
