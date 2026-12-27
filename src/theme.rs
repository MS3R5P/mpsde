// The look: colors, sizes and fonts from the MPSDE design, in a dark and a light theme.
// Color reports the target; everything else is grey (see `Palette`).
// 1 point here = 1 CSS px in the design canvas.

use crate::egui::{self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Margin, Shadow, Stroke, TextStyle, Theme, ThemePreference, Vec2};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

const fn hex(v: u32) -> Color32 {
    Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8)
}

// One name per role; DARK and LIGHT give each a value.
pub struct Palette {
    // surfaces: the source is the brightest one in both themes
    // toolbar, status bar
    pub win: Color32,
    // side and tool panels
    pub panel: Color32,
    // the source
    pub code: Color32,
    // menus, outlined buttons
    pub raised: Color32,
    // under the mouse
    pub hover: Color32,
    pub press: Color32,
    // text fields
    pub field: Color32,
    // the line the cursor is on
    pub cursor: Color32,
    // lines: between panels, around controls
    pub line: Color32,
    pub line2: Color32,
    // text
    pub tx: Color32,
    pub tx2: Color32,
    // addresses, line numbers
    pub tx3: Color32,
    // controls that are off
    pub off: Color32,
    // the one filled button, and bits that are set
    pub ink: Color32,
    pub ink2: Color32,
    pub ink_tx: Color32,
    // selection, focus and links: where you are
    pub sel: Color32,
    pub blue: Color32,
    // amber: this stop. The current line, the PC and the values that changed
    pub stop: Color32,
    pub stop_shape: Color32,
    pub stop_bg: Color32,
    pub stop_line: Color32,
    // green: running and live
    pub run: Color32,
    pub run_bg: Color32,
    // the switch's knob when it is on
    pub knob: Color32,
    // red: breakpoints and errors, and the probe powering the board
    pub bp: Color32,
    pub err: Color32,
    // orange, always with a triangle: warnings
    pub warn: Color32,
    // C source
    pub syn_keyword: Color32,
    pub syn_type: Color32,
    pub syn_preproc: Color32,
    pub syn_comment: Color32,
    pub syn_inactive: Color32,
    pub syn_string: Color32,
    pub syn_number: Color32,
    pub syn_macro: Color32,
    pub syn_func: Color32,
    pub syn_ident: Color32,
    pub syn_punct: Color32,
    // Files tree: one icon color per kind of file
    pub folder: Color32,
    pub file_c: Color32,
    pub file_h: Color32,
    pub file_asm: Color32,
    pub file_doc: Color32,
    pub file_cfg: Color32,
    pub file_other: Color32,
    // the pill under a variable the mouse is on
    pub pill: Color32,
    pub pill_edge: Color32,
    // the others in a text on a server: cursors and names, with `ink_tx` on them
    pub people: [Color32; 6],
}

pub static DARK: Palette = Palette {
    win: hex(0x121316),
    panel: hex(0x18191D),
    code: hex(0x1D1F24),
    raised: hex(0x282A31),
    hover: hex(0x272A31),
    press: hex(0x353841),
    field: hex(0x111215),
    cursor: hex(0x24272D),
    line: hex(0x2A2C33),
    line2: hex(0x444853),
    tx: hex(0xE6E7EA),
    tx2: hex(0xA6AAB4),
    tx3: hex(0x8B909B),
    off: hex(0x5D616B),
    ink: hex(0xE6E7EA),
    ink2: hex(0xFFFFFF),
    ink_tx: hex(0x121316),
    sel: hex(0x2C3646),
    blue: hex(0x7FB0FF),
    stop: hex(0xF2B34C),
    stop_shape: hex(0xF2B34C),
    stop_bg: hex(0x3B3018),
    stop_line: hex(0x352D1B),
    run: hex(0x52CC94),
    run_bg: hex(0x17372A),
    knob: hex(0x10261C),
    bp: hex(0xF0564F),
    err: hex(0xF58580),
    warn: hex(0xF29A63),
    syn_keyword: hex(0x7EA6FF),
    syn_type: hex(0x5CC3E4),
    syn_preproc: hex(0x74C476),
    syn_comment: hex(0x979CA7),
    syn_inactive: hex(0x666A75),
    syn_string: hex(0xE5A664),
    syn_number: hex(0xE6C481),
    syn_macro: hex(0xC7A2F6),
    syn_func: hex(0xF2F3F5),
    syn_ident: hex(0xD4D6DB),
    syn_punct: hex(0xA8ACB5),
    folder: hex(0xA6AAB4),
    file_c: hex(0x7FB0FF),
    file_h: hex(0xC39BF5),
    file_asm: hex(0xE88F5C),
    file_doc: hex(0x8FC98A),
    file_cfg: hex(0x5FC4C0),
    file_other: hex(0xA6AAB4),
    pill: hex(0x30333A),
    pill_edge: hex(0x565B67),
    people: [hex(0xF08BC0), hex(0x5CC8D8), hex(0xB79CFF), hex(0x9BD067), hex(0xF0A978), hex(0x86B4FF)],
};

pub static LIGHT: Palette = Palette {
    win: hex(0xE9EAED),
    panel: hex(0xF4F5F7),
    code: hex(0xFFFFFF),
    raised: hex(0xFFFFFF),
    hover: hex(0xE3E5EA),
    press: hex(0xD5D8DF),
    field: hex(0xFFFFFF),
    cursor: hex(0xF1F3F6),
    line: hex(0xD9DBE0),
    line2: hex(0xB9BDC6),
    tx: hex(0x1A1C21),
    tx2: hex(0x4C515C),
    tx3: hex(0x5F646F),
    off: hex(0xA0A5AF),
    ink: hex(0x1A1C21),
    ink2: hex(0x33363E),
    ink_tx: hex(0xFFFFFF),
    sel: hex(0xD9E4F6),
    blue: hex(0x1F5FCC),
    stop: hex(0x7D4A00),
    stop_shape: hex(0xD98A00),
    stop_bg: hex(0xFFE9B5),
    stop_line: hex(0xFFF1CF),
    run: hex(0x0C6640),
    run_bg: hex(0xCFEEDF),
    knob: hex(0xFFFFFF),
    bp: hex(0xD93A33),
    err: hex(0xB02722),
    warn: hex(0xA3470F),
    syn_keyword: hex(0x1D4FC4),
    syn_type: hex(0x0B6885),
    syn_preproc: hex(0x26722A),
    syn_comment: hex(0x636873),
    syn_inactive: hex(0x959AA5),
    syn_string: hex(0xA34A00),
    syn_number: hex(0x855600),
    syn_macro: hex(0x7539BD),
    syn_func: hex(0x1A1C21),
    syn_ident: hex(0x2C2F36),
    syn_punct: hex(0x5B606B),
    folder: hex(0x5F646F),
    file_c: hex(0x1F5FCC),
    file_h: hex(0x7539BD),
    file_asm: hex(0xB4531A),
    file_doc: hex(0x2E7D32),
    file_cfg: hex(0x0B7773),
    file_other: hex(0x5F646F),
    pill: hex(0xE9ECF2),
    pill_edge: hex(0xB9BDC6),
    people: [hex(0xB4246E), hex(0x0B7285), hex(0x6B3FC9), hex(0x3F7310), hex(0xA84A0C), hex(0x2458C6)],
};

static IS_LIGHT: AtomicBool = AtomicBool::new(false);

// The palette of the theme on screen.
pub fn c() -> &'static Palette {
    if IS_LIGHT.load(Ordering::Relaxed) { &LIGHT } else { &DARK }
}

// What the user picked in Settings > General.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Default, Debug)]
#[serde(rename_all = "lowercase")]
pub enum Appearance {
    #[default]
    System,
    Light,
    Dark,
}

pub fn apply(ctx: &egui::Context, a: Appearance) {
    ctx.set_theme(match a {
        Appearance::System => ThemePreference::System,
        Appearance::Light => ThemePreference::Light,
        Appearance::Dark => ThemePreference::Dark,
    });
}

// Follow the theme egui shows (the system's may change at any time). Call it before drawing;
// true when it changed.
pub fn sync(ctx: &egui::Context) -> bool {
    let light = ctx.theme() == Theme::Light;
    IS_LIGHT.swap(light, Ordering::Relaxed) != light
}

pub fn file_color(path: &std::path::Path) -> Color32 {
    let c = c();
    match path.extension().and_then(|x| x.to_str()).map(str::to_ascii_lowercase).as_deref() {
        Some("c") => c.file_c,
        Some("h") => c.file_h,
        Some("s" | "inc" | "asm") => c.file_asm,
        Some("md" | "txt" | "pdf") => c.file_doc,
        Some("mpsde" | "toml" | "json" | "yml" | "yaml" | "sh" | "gld" | "ld" | "mk") => c.file_cfg,
        _ if path.file_name().is_some_and(|n| n == "Makefile") => c.file_cfg,
        _ => c.file_other,
    }
}

// fixed sizes
pub const TOOLBAR_H: f32 = 40.0;
pub const STATUS_H: f32 = 26.0;
pub const LEFT_W: f32 = 248.0;
pub const RIGHT_W: f32 = 372.0;
pub const BOTTOM_H: f32 = 284.0;
pub const BREAKPOINTS_H: f32 = 186.0;
// The lines of the commit graph. Only there colors tell things apart and mean nothing else.
pub fn lanes() -> &'static [Color32; 8] {
    const DARK_LANES: [Color32; 8] = [
        Color32::from_rgb(0x6C, 0xA8, 0xFF), Color32::from_rgb(0xF2, 0x9E, 0x5C), Color32::from_rgb(0x55, 0xC9, 0xA6), Color32::from_rgb(0xC3, 0x8D, 0xF5),
        Color32::from_rgb(0xF0, 0x7F, 0xB0), Color32::from_rgb(0xA6, 0xC9, 0x5B), Color32::from_rgb(0x5A, 0xC4, 0xE6), Color32::from_rgb(0xDB, 0xC1, 0x58),
    ];
    const LIGHT_LANES: [Color32; 8] = [
        Color32::from_rgb(0x1F, 0x6F, 0xEB), Color32::from_rgb(0xC2, 0x5E, 0x08), Color32::from_rgb(0x0C, 0x8A, 0x68), Color32::from_rgb(0x85, 0x3D, 0xCE),
        Color32::from_rgb(0xC0, 0x2F, 0x78), Color32::from_rgb(0x55, 0x86, 0x0E), Color32::from_rgb(0x0A, 0x7C, 0xA6), Color32::from_rgb(0x93, 0x76, 0x06),
    ];
    if IS_LIGHT.load(Ordering::Relaxed) { &LIGHT_LANES } else { &DARK_LANES }
}

pub const HEAD_H: f32 = 34.0;
pub const TAB_H: f32 = 36.0;
pub const ROW_H: f32 = 24.0;
pub const LINE_H: f32 = 20.0;
// room for the macOS window buttons, drawn by the system inside the toolbar
pub const TRAFFIC_LIGHTS_W: f32 = if cfg!(target_os = "macos") { 78.0 } else { 6.0 };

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
        corner_radius: CornerRadius::same(6),
        fg_stroke: Stroke::new(1.0, fg),
        expansion: 0.0,
    }
}

// Menus and hover texts float above the panels: the only things with a shadow.
fn shadow(light: bool) -> Shadow {
    Shadow { offset: [0, 6], blur: 20, spread: 0, color: Color32::from_black_alpha(if light { 40 } else { 110 }) }
}

fn visuals(c: &Palette, light: bool) -> egui::Visuals {
    let mut v = if light { egui::Visuals::light() } else { egui::Visuals::dark() };
    v.panel_fill = c.panel;
    v.window_fill = if light { c.raised } else { c.panel };
    v.extreme_bg_color = c.field;
    v.text_edit_bg_color = Some(c.field);
    v.faint_bg_color = c.hover;
    v.code_bg_color = c.field;
    v.hyperlink_color = c.blue;
    v.warn_fg_color = c.warn;
    v.error_fg_color = c.err;
    v.weak_text_color = Some(c.tx2);
    v.window_stroke = Stroke::new(1.0, c.line2);
    v.window_corner_radius = CornerRadius::same(10);
    v.menu_corner_radius = CornerRadius::same(8);
    v.window_shadow = shadow(light);
    v.popup_shadow = shadow(light);
    v.selection.bg_fill = c.sel;
    v.selection.stroke = Stroke::new(1.0, c.blue);
    v.text_cursor.stroke = Stroke::new(1.5, c.blue);
    v.collapsing_header_frame = false;
    v.striped = false;
    v.widgets.noninteractive = widget(c.panel, c.line, c.tx);
    v.widgets.inactive = widget(c.raised, c.line2, c.tx);
    v.widgets.hovered = widget(c.hover, c.line2, c.tx);
    v.widgets.active = widget(c.press, c.line2, c.tx);
    v.widgets.open = widget(c.hover, c.line2, c.tx);
    v
}

pub fn install(ctx: &egui::Context) {
    ctx.set_fonts(fonts());
    ctx.set_visuals_of(Theme::Dark, visuals(&DARK, false));
    ctx.set_visuals_of(Theme::Light, visuals(&LIGHT, true));
    for theme in [Theme::Dark, Theme::Light] {
        ctx.style_mut_of(theme, |s| {
            s.text_styles = [
                (TextStyle::Small, ui(11.0)),
                (TextStyle::Body, ui(13.0)),
                (TextStyle::Button, medium(13.0)),
                (TextStyle::Heading, semibold(15.0)),
                (TextStyle::Monospace, mono(12.0)),
            ]
            .into();
            let sp = &mut s.spacing;
            sp.item_spacing = Vec2::new(8.0, 4.0);
            sp.button_padding = Vec2::new(10.0, 4.0);
            sp.interact_size = Vec2::new(24.0, 26.0);
            sp.menu_margin = Margin::same(5);
            sp.window_margin = Margin::same(12);
            sp.indent = 14.0;
            sp.icon_width = 15.0;
            sp.icon_width_inner = 9.0;
            sp.icon_spacing = 8.0;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // WCAG relative luminance and contrast
    fn luminance(c: Color32) -> f64 {
        let f = |v: u8| {
            let v = v as f64 / 255.0;
            if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
        };
        0.2126 * f(c.r()) + 0.7152 * f(c.g()) + 0.0722 * f(c.b())
    }
    fn contrast(a: Color32, b: Color32) -> f64 {
        let (a, b) = (luminance(a), luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    #[test]
    fn text_is_readable_in_both_themes() {
        for (name, p) in [("dark", &DARK), ("light", &LIGHT)] {
            let text = [("tx", p.tx), ("tx2", p.tx2), ("tx3", p.tx3), ("run", p.run), ("stop", p.stop), ("err", p.err), ("warn", p.warn), ("blue", p.blue)];
            for (role, fg) in text {
                for (surface, bg) in [("win", p.win), ("panel", p.panel), ("code", p.code)] {
                    assert!(contrast(fg, bg) >= 4.5, "{name}: {role} on {surface} is {:.2}", contrast(fg, bg));
                }
            }
            let source = [p.syn_keyword, p.syn_type, p.syn_preproc, p.syn_comment, p.syn_string, p.syn_number, p.syn_macro, p.syn_func, p.syn_ident, p.syn_punct];
            for fg in source {
                assert!(contrast(fg, p.code) >= 4.5 && contrast(fg, p.stop_line) >= 4.5, "{name}: source color {fg:?}");
            }
            for (fg, bg) in [(p.stop, p.stop_bg), (p.run, p.run_bg), (p.ink_tx, p.ink), (p.tx, p.sel)] {
                assert!(contrast(fg, bg) >= 4.5, "{name}: {fg:?} on {bg:?} is {:.2}", contrast(fg, bg));
            }
        }
    }
}
