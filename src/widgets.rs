// Small widgets from the design's component sheet, painted directly so they look exactly as drawn.

use crate::egui::{self, Align2, Color32, CornerRadius, FontId, Id, Painter, Pos2, Rect, Response, Sense, Shape, Stroke, StrokeKind, Ui, pos2, vec2};
use crate::icons::{self, Icon};
use crate::theme;
use std::f32::consts::PI;

fn text_w(ui: &Ui, text: &str, font: &FontId) -> f32 {
    ui.painter().layout_no_wrap(text.to_string(), font.clone(), theme::TX).size().x
}

fn focus_ring(ui: &Ui, rect: Rect, resp: &Response, radius: u8) {
    if resp.has_focus() {
        ui.painter().rect_stroke(rect.expand(1.0), CornerRadius::same(radius + 1), Stroke::new(2.0, theme::FOCUS), StrokeKind::Outside);
    }
}

// A 270° arc that turns once per 0.8 s, on a faint track.
pub fn spinner(ui: &Ui, p: &Painter, center: Pos2, r: f32, color: Color32) {
    let t = ui.input(|i| i.time) as f32;
    let a0 = t * 2.0 * PI / 0.8;
    p.circle_stroke(center, r, Stroke::new(1.5, theme::LINE2));
    let pts = (0..=24).map(|i| {
        let a = a0 + 1.5 * PI * i as f32 / 24.0;
        center + vec2(a.cos(), a.sin()) * r
    }).collect();
    p.add(Shape::line(pts, Stroke::new(1.5, color)));
    ui.ctx().request_repaint();
}

// Toolbar button: icon, label or both; 24 high, icon-only 28 wide.
pub struct ToolBtn<'a> {
    icon: Option<Icon>,
    label: &'a str,
    name: &'a str,
    enabled: bool,
    active: bool,
    busy: bool,
    chevron: bool,
    strong: bool,
    quiet: bool,
}

impl<'a> ToolBtn<'a> {
    pub fn new(label: &'a str) -> Self {
        ToolBtn { icon: None, label, name: label, enabled: true, active: false, busy: false, chevron: false, strong: false, quiet: false }
    }
    // icon only; `name` is what screen readers say
    pub fn icon_only(icon: Icon, name: &'a str) -> Self {
        ToolBtn { icon: Some(icon), label: "", name, ..ToolBtn::new("") }
    }
    pub fn icon(mut self, icon: Icon) -> Self {
        self.icon = Some(icon);
        self
    }
    pub fn enabled(mut self, on: bool) -> Self {
        self.enabled = on;
        self
    }
    pub fn active(mut self, on: bool) -> Self {
        self.active = on;
        self
    }
    // a spinner in place of the icon
    pub fn busy(mut self, on: bool) -> Self {
        self.busy = on;
        self
    }
    pub fn chevron(mut self) -> Self {
        self.chevron = true;
        self
    }
    pub fn strong(mut self) -> Self {
        self.strong = true;
        self
    }
    pub fn quiet(mut self) -> Self {
        self.quiet = true;
        self
    }

    pub fn show(self, ui: &mut Ui) -> Response {
        let font = if self.strong { theme::semibold(12.0) } else if self.quiet { theme::ui(11.0) } else { theme::medium(12.0) };
        let has_icon = self.icon.is_some() || self.busy;
        let tw = if self.label.is_empty() { 0.0 } else { text_w(ui, self.label, &font) };
        let h = if self.quiet { 20.0 } else { 24.0 };
        let w = if self.label.is_empty() {
            28.0
        } else {
            let pad = if self.quiet { 6.0 } else { 8.0 };
            pad + if has_icon { 22.0 } else { 0.0 } + tw + if self.chevron { 16.0 } else { 0.0 } + pad
        };
        let sense = if self.enabled { Sense::click() } else { Sense::hover() };
        let (rect, resp) = ui.allocate_exact_size(vec2(w, h), sense);
        let (enabled, name) = (self.enabled, self.name.to_string());
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, &name));
        let p = ui.painter();
        let bg = if self.active {
            Some(theme::SEL)
        } else if !self.enabled {
            None
        } else if resp.is_pointer_button_down_on() {
            Some(theme::PRESS)
        } else if resp.hovered() {
            Some(theme::HOVER)
        } else {
            None
        };
        if let Some(c) = bg {
            p.rect_filled(rect, CornerRadius::same(5), c);
        }
        focus_ring(ui, rect, &resp, 5);
        let color = if self.active { theme::ACC_TX } else if !self.enabled { theme::TX3 } else if self.quiet { theme::TX2 } else { theme::TX };
        let mut x = rect.left() + if self.label.is_empty() || self.quiet { 6.0 } else { 8.0 };
        if has_icon {
            let r = Rect::from_center_size(pos2(x + 8.0, rect.center().y), vec2(16.0, 16.0));
            if self.busy {
                spinner(ui, p, r.center(), 5.5, color);
            } else if let Some(i) = self.icon {
                icons::paint(p, r, i, color);
            }
            x += 22.0;
        }
        if !self.label.is_empty() {
            p.text(pos2(x, rect.center().y), Align2::LEFT_CENTER, self.label, font, color);
            if self.chevron {
                let r = Rect::from_center_size(pos2(x + tw + 10.0, rect.center().y), vec2(12.0, 12.0));
                icons::paint(p, r, Icon::ChevronDown, theme::TX2);
            }
        }
        resp
    }
}

// 1 × 20 separator between toolbar groups.
pub fn vsep(ui: &mut Ui) {
    let (rect, _) = ui.allocate_exact_size(vec2(9.0, 20.0), Sense::hover());
    ui.painter().vline(rect.center().x, rect.y_range(), Stroke::new(1.0, theme::LINE));
}

// Full-width 1 pt line.
pub fn hline(ui: &mut Ui) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
    ui.painter().hline(rect.x_range(), rect.center().y, Stroke::new(1.0, theme::LINE));
}

#[derive(Clone, Copy, PartialEq)]
pub enum Pill {
    Off,
    Busy,
    Halted,
    Running,
}

// Target state: a word, a shape and a color, never color alone.
pub fn pill(ui: &mut Ui, kind: Pill, label: &str, extra: Option<&str>) -> Response {
    let (bg, fg) = match kind {
        Pill::Off => (theme::HOVER, theme::TX2),
        Pill::Busy => (theme::CONN_BG, theme::CONN),
        Pill::Halted => (theme::HALT_BG, theme::HALT),
        Pill::Running => (theme::RUN_BG, theme::RUN),
    };
    let font = theme::semibold(11.0);
    let xfont = theme::mono_semibold(11.0);
    let tw = text_w(ui, label, &font);
    let xw = extra.map_or(0.0, |e| 6.0 + text_w(ui, e, &xfont));
    let (rect, resp) = ui.allocate_exact_size(vec2(7.0 + 12.0 + 6.0 + tw + xw + 9.0, 22.0), Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(11), bg);
    let ic = Rect::from_center_size(pos2(rect.left() + 13.0, rect.center().y), vec2(12.0, 12.0));
    match kind {
        Pill::Off => icons::paint(p, ic, Icon::Ring, fg),
        Pill::Busy => spinner(ui, p, ic.center(), 4.5, fg),
        Pill::Halted => {
            let s = Stroke::new(2.0, fg);
            p.vline(ic.center().x - 2.5, (ic.top() + 2.0)..=(ic.bottom() - 2.0), s);
            p.vline(ic.center().x + 2.5, (ic.top() + 2.0)..=(ic.bottom() - 2.0), s);
        }
        Pill::Running => icons::paint_filled(p, ic, Icon::Run, fg),
    }
    let x = rect.left() + 25.0;
    p.text(pos2(x, rect.center().y), Align2::LEFT_CENTER, label, font, fg);
    if let Some(e) = extra {
        p.text(pos2(x + tw + 6.0, rect.center().y), Align2::LEFT_CENTER, e, xfont, theme::TX);
    }
    resp
}

// The red label shown while the probe powers the board. Never shortened.
pub fn power_label(ui: &mut Ui, text: &str) -> Response {
    let font = theme::bold(12.0);
    let tw = text_w(ui, text, &font);
    let (rect, resp) = ui.allocate_exact_size(vec2(8.0 + 16.0 + 6.0 + tw + 10.0, 24.0), Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(5), theme::PWR);
    icons::paint(p, Rect::from_center_size(pos2(rect.left() + 16.0, rect.center().y), vec2(16.0, 16.0)), Icon::Bolt, Color32::WHITE);
    p.text(pos2(rect.left() + 30.0, rect.center().y), Align2::LEFT_CENTER, text, font, Color32::WHITE);
    resp
}

// Small caps label such as INTRUSIVE.
pub fn tag(ui: &mut Ui, text: &str, fg: Color32, bg: Color32) -> Response {
    let font = theme::bold(10.0);
    let (rect, resp) = ui.allocate_exact_size(vec2(text_w(ui, text, &font) + 10.0, 16.0), Sense::hover());
    ui.painter().rect_filled(rect, CornerRadius::same(3), bg);
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, text, font, fg);
    resp
}

// A tab: its value, its label and an optional count badge (text, shown as an error).
pub type Tab<'a, T> = (T, &'a str, Option<(String, bool)>);

// Segmented tab bar. `fill`: tabs share the full width (sidebar). Returns true when the tab changed.
pub fn segmented<T: PartialEq + Copy>(ui: &mut Ui, salt: &str, selected: &mut T, items: &[Tab<T>], fill: bool) -> bool {
    let font = theme::medium(12.0);
    let cfont = theme::semibold(10.0);
    let pad = if fill { 7.0 } else { 10.0 };
    let gap = 2.0;
    let n = items.len() as f32;
    let label_w = |label: &str| pad * 2.0 + text_w(ui, label, &font);
    let count_w = |c: &str| 5.0 + text_w(ui, c, &cfont) + 10.0;
    let span = |ws: &[f32]| ws.iter().sum::<f32>() + gap * (n - 1.0) + 4.0;
    let with_counts: Vec<f32> = items.iter().map(|(_, l, c)| label_w(l) + c.as_ref().map_or(0.0, |(c, _)| count_w(c))).collect();
    // a narrow sidebar drops the count badges (they move to the tooltip) before tabs overlap
    let avail = ui.available_width();
    let show_counts = !fill || span(&with_counts) <= avail;
    let widths: Vec<f32> = if show_counts { with_counts } else { items.iter().map(|(_, l, _)| label_w(l)).collect() };
    let natural = span(&widths);
    let total = if fill { avail.max(natural) } else { natural };
    // extra room is shared out equally on top of each tab's own width, so no tab is narrower than its text
    let extra = if fill { (total - natural) / n } else { 0.0 };
    let (rect, _) = ui.allocate_exact_size(vec2(total, 28.0), Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(6), theme::SUNKEN);
    p.rect_stroke(rect, CornerRadius::same(6), Stroke::new(1.0, theme::LINE), StrokeKind::Inside);
    let mut x = rect.left() + 2.0;
    let mut changed = false;
    for (i, ((value, label, count), own_w)) in items.iter().zip(&widths).enumerate() {
        let w = own_w + extra;
        let r = Rect::from_min_size(pos2(x, rect.top() + 3.0), vec2(w, 22.0));
        let mut resp = ui.interact(r, Id::unique((salt, i)), Sense::click());
        let on = *selected == *value;
        let label_s = label.to_string();
        resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Tab, true, on, &label_s));
        if on {
            p.rect_filled(r, CornerRadius::same(4), theme::RAISED);
            p.rect_stroke(r, CornerRadius::same(4), Stroke::new(1.0, theme::LINE2), StrokeKind::Inside);
        } else if resp.hovered() {
            p.rect_filled(r, CornerRadius::same(4), theme::HOVER);
        }
        focus_ring(ui, r, &resp, 4);
        let color = if on || resp.hovered() { theme::TX } else { theme::TX2 };
        let clip = p.with_clip_rect(r.shrink(1.0));
        let content = own_w - pad * 2.0;
        let mut tx = if fill { r.center().x - content / 2.0 } else { r.left() + pad };
        clip.text(pos2(tx, r.center().y), Align2::LEFT_CENTER, *label, font.clone(), color);
        tx += text_w(ui, label, &font) + 5.0;
        if let Some((c, err)) = count {
            if show_counts {
                let cw = text_w(ui, c, &cfont) + 10.0;
                let cr = Rect::from_min_size(pos2(tx, r.center().y - 7.0), vec2(cw, 14.0));
                let (cbg, cfg) = if *err { (theme::ERR_BG, theme::ERR) } else { (theme::HOVER, theme::TX2) };
                clip.rect_filled(cr, CornerRadius::same(7), cbg);
                clip.text(cr.center(), Align2::CENTER_CENTER, c, cfont.clone(), cfg);
            } else {
                resp = resp.on_hover_text(format!("{label}: {c}"));
            }
        }
        if resp.clicked() && !on {
            *selected = *value;
            changed = true;
        }
        x += w + gap;
    }
    changed
}

// On/off switch, 26 × 14.
pub fn toggle(ui: &mut Ui, on: &mut bool, name: &str) -> Response {
    let (rect, mut resp) = ui.allocate_exact_size(vec2(26.0, 14.0), Sense::click());
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    let (state, name) = (*on, name.to_string());
    resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Switch, true, state, &name));
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(7), if *on { theme::ACC } else { theme::LINE2 });
    let knob = if *on { rect.right() - 7.0 } else { rect.left() + 7.0 };
    p.circle_filled(pos2(knob, rect.center().y), 5.0, Color32::WHITE);
    focus_ring(ui, rect, &resp, 7);
    resp
}

// The LIVE button of a top-level watch: filled when live, outlined when not.
pub fn live_chip(ui: &Ui, rect: Rect, id: Id, on: bool) -> Response {
    let resp = ui.interact(rect, id, Sense::click());
    resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::CheckBox, true, on, "Live while running"));
    let p = ui.painter();
    let font = theme::bold(10.0);
    if on {
        p.rect_filled(rect, CornerRadius::same(3), if resp.hovered() { theme::ACC_HOVER } else { theme::ACC });
        p.text(rect.center(), Align2::CENTER_CENTER, "LIVE", font, Color32::WHITE);
    } else {
        if resp.hovered() {
            p.rect_filled(rect, CornerRadius::same(3), theme::HOVER);
        }
        p.rect_stroke(rect, CornerRadius::same(3), Stroke::new(1.0, theme::LINE2), StrokeKind::Inside);
        p.text(rect.center(), Align2::CENTER_CENTER, "LIVE", font, theme::TX2);
    }
    focus_ring(ui, rect, &resp, 3);
    resp
}

// The small dropdown that picks dec, hex, char or bool.
pub fn fmt_chip(ui: &Ui, rect: Rect, id: Id, label: &str, open: bool) -> Response {
    let resp = ui.interact(rect, id, Sense::click());
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(5), if resp.hovered() || open { theme::HOVER } else { theme::RAISED });
    let stroke = if open { Stroke::new(1.0, theme::FOCUS) } else { Stroke::new(1.0, theme::LINE2) };
    p.rect_stroke(rect, CornerRadius::same(5), stroke, StrokeKind::Inside);
    p.text(pos2(rect.left() + 6.0, rect.center().y), Align2::LEFT_CENTER, label, theme::mono(11.0), theme::TX);
    icons::paint(p, Rect::from_center_size(pos2(rect.right() - 9.0, rect.center().y), vec2(10.0, 10.0)), Icon::ChevronDown, theme::TX2);
    focus_ring(ui, rect, &resp, 5);
    resp
}
