// The look: colors, sizes and fonts from the MPSDE design (dark only).
// The whole token set is kept, also the colors no pane uses yet.
#![allow(dead_code)]
// 1 point here = 1 CSS px in the design canvas.

use crate::egui::{self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Margin, Shadow, Stroke, TextStyle, Theme, Vec2};
use std::sync::Arc;

const fn rgb(r: u8, g: u8, b: u8) -> Color32 {
    Color32::from_rgb(r, g, b)
}

// surfaces
pub const WIN: Color32 = rgb(0x17, 0x18, 0x1B);
pub const PANEL: Color32 = rgb(0x1D, 0x1E, 0x22);
pub const SUNKEN: Color32 = rgb(0x13, 0x14, 0x17);
pub const RAISED: Color32 = rgb(0x26, 0x28, 0x2D);
pub const HOVER: Color32 = rgb(0x2A, 0x2C, 0x32);
pub const PRESS: Color32 = rgb(0x33, 0x36, 0x3D);
pub const STRIPE: Color32 = rgb(0x1A, 0x1B, 0x1F);
// lines
pub const LINE: Color32 = rgb(0x2B, 0x2D, 0x33);
pub const LINE2: Color32 = rgb(0x3B, 0x3E, 0x46);
// text
pub const TX: Color32 = rgb(0xE4, 0xE5, 0xE8);
pub const TX2: Color32 = rgb(0xA0, 0xA4, 0xAD);
pub const TX3: Color32 = rgb(0x5F, 0x63, 0x6C);
pub const DIM: Color32 = rgb(0x80, 0x84, 0x8E);
pub const LN: Color32 = rgb(0x6F, 0x73, 0x7D);
// accent
pub const ACC: Color32 = rgb(0x2F, 0x6B, 0xD8);
pub const ACC_HOVER: Color32 = rgb(0x3A, 0x78, 0xE6);
pub const ACC_TX: Color32 = rgb(0x7F, 0xB0, 0xFF);
pub const SEL: Color32 = rgb(0x23, 0x36, 0x54);
pub const FOCUS: Color32 = rgb(0x7F, 0xB0, 0xFF);
// target state and feedback
pub const RUN: Color32 = rgb(0x3D, 0xBE, 0x85);
pub const RUN_BG: Color32 = rgb(0x16, 0x38, 0x28);
pub const HALT: Color32 = rgb(0xF0, 0xAE, 0x45);
pub const HALT_BG: Color32 = rgb(0x3A, 0x2E, 0x16);
pub const CONN: Color32 = rgb(0x7F, 0xB0, 0xFF);
pub const CONN_BG: Color32 = rgb(0x1C, 0x2B, 0x45);
pub const ERR: Color32 = rgb(0xF2, 0x6B, 0x66);
pub const ERR_BG: Color32 = rgb(0x3A, 0x1D, 0x1E);
pub const WARN: Color32 = rgb(0xF0, 0xAE, 0x45);
pub const WARN_BG: Color32 = rgb(0x38, 0x2C, 0x16);
pub const PWR: Color32 = rgb(0xC9, 0x30, 0x2C);
pub const DANGER: Color32 = rgb(0xC2, 0x36, 0x2F);
// debugger
pub const BP: Color32 = rgb(0xF0, 0x56, 0x4F);
pub const BP_FAIL: Color32 = rgb(0xF0, 0xAE, 0x45);
pub const CUR_BG: Color32 = rgb(0x3A, 0x30, 0x18);
pub const CUR: Color32 = rgb(0xF0, 0xAE, 0x45);
pub const CURSOR_BG: Color32 = rgb(0x20, 0x22, 0x27);
pub const CHANGED: Color32 = rgb(0xF0, 0xAE, 0x45);

// Files tree: one color per kind of file
pub const FOLDER: Color32 = rgb(0xD6, 0xB3, 0x6A);
pub const FILE_C: Color32 = rgb(0x7F, 0xB0, 0xFF);
pub const FILE_H: Color32 = rgb(0xC3, 0x9B, 0xF5);
pub const FILE_ASM: Color32 = rgb(0xE8, 0x8F, 0x5C);
pub const FILE_DOC: Color32 = rgb(0x8F, 0xC9, 0x8A);
pub const FILE_CFG: Color32 = rgb(0x5F, 0xC4, 0xC0);
pub const FILE_OTHER: Color32 = rgb(0xA0, 0xA4, 0xAD);
pub const TREE_ROW_H: f32 = 20.0;

// C source colors, after MPLAB X: bold blue keywords, green preprocessor, grey comments, orange strings
pub const SYN_KEYWORD: Color32 = rgb(0x6E, 0x9C, 0xFF);
pub const SYN_TYPE: Color32 = rgb(0x4F, 0xC1, 0xE9);
pub const SYN_PREPROC: Color32 = rgb(0x6C, 0xC4, 0x6C);
pub const SYN_COMMENT: Color32 = rgb(0x7D, 0x82, 0x8C);
// code in an #if branch the compiler leaves out
pub const SYN_INACTIVE: Color32 = rgb(0x55, 0x59, 0x61);
pub const SYN_STRING: Color32 = rgb(0xE3, 0xA1, 0x5A);
pub const SYN_NUMBER: Color32 = rgb(0xE6, 0xC0, 0x7B);
pub const SYN_MACRO: Color32 = rgb(0xC3, 0x9B, 0xF5);
pub const SYN_FUNC: Color32 = rgb(0xF2, 0xF3, 0xF5);
pub const SYN_IDENT: Color32 = rgb(0xD4, 0xD6, 0xDB);
pub const SYN_PUNCT: Color32 = rgb(0xA8, 0xAC, 0xB5);
// the pill under a variable the mouse is on
pub const PILL: Color32 = rgb(0x30, 0x33, 0x3A);
pub const PILL_EDGE: Color32 = rgb(0x4A, 0x4E, 0x58);

pub fn file_color(path: &std::path::Path) -> Color32 {
    match path.extension().and_then(|x| x.to_str()).map(str::to_ascii_lowercase).as_deref() {
        Some("c") => FILE_C,
        Some("h") => FILE_H,
        Some("s" | "inc" | "asm") => FILE_ASM,
        Some("md" | "txt" | "pdf") => FILE_DOC,
        Some("mpsde" | "toml" | "json" | "yml" | "yaml" | "sh" | "gld" | "ld" | "mk") => FILE_CFG,
        _ if path.file_name().is_some_and(|n| n == "Makefile") => FILE_CFG,
        _ => FILE_OTHER,
    }
}

// fixed sizes
pub const TOOLBAR_H: f32 = 40.0;
pub const STATUS_H: f32 = 22.0;
pub const SIDEBAR_W: f32 = 320.0;
pub const BOTTOM_H: f32 = 290.0;
pub const WATCH_ROW_H: f32 = 24.0;
// room for the macOS window buttons, drawn by the system inside the toolbar
pub const TRAFFIC_LIGHTS_W: f32 = 78.0;

const MEDIUM: &str = "inter-medium";
const SEMIBOLD: &str = "inter-semibold";
const BOLD: &str = "inter-bold";
const MONO_SEMIBOLD: &str = "mono-semibold";

pub fn ui(size: f32) -> FontId {
    FontId::proportional(size)
}
pub fn medium(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(MEDIUM.into()))
}
pub fn semibold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(SEMIBOLD.into()))
}
pub fn bold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(BOLD.into()))
}
pub fn mono(size: f32) -> FontId {
    FontId::monospace(size)
}
pub fn mono_semibold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(MONO_SEMIBOLD.into()))
}

fn fonts() -> FontDefinitions {
    let mut f = FontDefinitions::default();
    let data = |bytes: &'static [u8]| Arc::new(FontData::from_static(bytes));
    f.font_data.insert("inter".into(), data(include_bytes!("../assets/fonts/Inter-Regular.ttf")));
    f.font_data.insert(MEDIUM.into(), data(include_bytes!("../assets/fonts/Inter-Medium.ttf")));
    f.font_data.insert(SEMIBOLD.into(), data(include_bytes!("../assets/fonts/Inter-SemiBold.ttf")));
    f.font_data.insert(BOLD.into(), data(include_bytes!("../assets/fonts/Inter-Bold.ttf")));
    f.font_data.insert("mono".into(), data(include_bytes!("../assets/fonts/JetBrainsMono-Regular.ttf")));
    f.font_data.insert(MONO_SEMIBOLD.into(), data(include_bytes!("../assets/fonts/JetBrainsMono-SemiBold.ttf")));
    // egui's own fonts stay behind ours for glyphs Inter lacks (⏎, symbols, emoji)
    let fallback = f.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    let with_fallback = |first: &str| std::iter::once(first.to_string()).chain(fallback.iter().cloned()).collect::<Vec<_>>();
    f.families.insert(FontFamily::Proportional, with_fallback("inter"));
    f.families.insert(FontFamily::Monospace, with_fallback("mono"));
    for name in [MEDIUM, SEMIBOLD, BOLD, MONO_SEMIBOLD] {
        f.families.insert(FontFamily::Name(name.into()), with_fallback(name));
    }
    f
}

fn widget(fill: Color32, stroke: Color32, fg: Color32) -> egui::style::WidgetVisuals {
    egui::style::WidgetVisuals {
        bg_fill: fill,
        weak_bg_fill: fill,
        bg_stroke: Stroke::new(1.0, stroke),
        corner_radius: CornerRadius::same(5),
        fg_stroke: Stroke::new(1.0, fg),
        expansion: 0.0,
    }
}

fn visuals() -> egui::Visuals {
    let mut v = egui::Visuals::dark();
    v.panel_fill = PANEL;
    v.window_fill = RAISED;
    v.extreme_bg_color = SUNKEN;
    v.text_edit_bg_color = Some(SUNKEN);
    v.faint_bg_color = STRIPE;
    v.code_bg_color = SUNKEN;
    v.hyperlink_color = ACC_TX;
    v.warn_fg_color = WARN;
    v.error_fg_color = ERR;
    v.weak_text_color = Some(TX2);
    v.window_stroke = Stroke::new(1.0, LINE2);
    v.window_corner_radius = CornerRadius::same(10);
    v.menu_corner_radius = CornerRadius::same(7);
    v.window_shadow = Shadow::NONE;
    v.popup_shadow = Shadow { offset: [0, 1], blur: 0, spread: 0, color: Color32::from_black_alpha(90) };
    v.selection.bg_fill = SEL;
    v.selection.stroke = Stroke::new(1.0, ACC_TX);
    v.text_cursor.stroke = Stroke::new(1.5, ACC_TX);
    v.collapsing_header_frame = false;
    v.indent_has_left_vline = true;
    v.striped = false;
    v.widgets.noninteractive = widget(PANEL, LINE, TX);
    v.widgets.inactive = widget(RAISED, LINE2, TX);
    v.widgets.hovered = widget(HOVER, LINE2, TX);
    v.widgets.active = widget(PRESS, FOCUS, TX);
    v.widgets.open = widget(RAISED, LINE2, TX);
    v
}

pub fn install(ctx: &egui::Context) {
    ctx.set_fonts(fonts());
    ctx.set_theme(Theme::Dark);
    ctx.set_visuals_of(Theme::Dark, visuals());
    ctx.style_mut_of(Theme::Dark, |s| {
        s.text_styles = [
            (TextStyle::Small, ui(11.0)),
            (TextStyle::Body, ui(12.0)),
            (TextStyle::Button, medium(12.0)),
            (TextStyle::Heading, semibold(15.0)),
            (TextStyle::Monospace, mono(12.0)),
        ]
        .into();
        let sp = &mut s.spacing;
        sp.item_spacing = Vec2::new(6.0, 4.0);
        sp.button_padding = Vec2::new(10.0, 4.0);
        sp.interact_size = Vec2::new(24.0, 22.0);
        sp.menu_margin = Margin::same(4);
        sp.window_margin = Margin::same(12);
        sp.indent = 14.0;
        sp.icon_width = 14.0;
        sp.icon_width_inner = 8.0;
        sp.icon_spacing = 6.0;
    });
}
