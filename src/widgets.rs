// The controls of the design, painted directly so they look exactly as drawn.

use crate::device::Sfr;
use crate::egui::{self, Align, Align2, Color32, CornerRadius, FontId, Id, Layout, Margin, Painter, Pos2, Rect, Response, RichText, Sense, Shape, Stroke, StrokeKind, TextEdit, Ui, pos2, vec2};
use crate::icons::{self, Icon};
use crate::theme::{self, Palette};
use std::f32::consts::PI;

const RADIUS: u8 = 6;

pub fn text_w(ui: &Ui, text: &str, font: &FontId) -> f32 {
    ui.painter().layout_no_wrap(text.to_string(), font.clone(), Color32::WHITE).size().x
}

fn focus_ring(ui: &Ui, rect: Rect, resp: &Response, radius: u8) {
    if resp.has_focus() {
        ui.painter().rect_stroke(rect.expand(1.0), CornerRadius::same(radius + 1), Stroke::new(2.0, theme::c().blue), StrokeKind::Outside);
    }
}

fn icon_rect(center: Pos2, size: f32) -> Rect {
    Rect::from_center_size(center, vec2(size, size))
}

// A 270° arc that turns once per 0.8 s, on a faint track.
pub fn spinner(ui: &Ui, p: &Painter, center: Pos2, r: f32, color: Color32) {
    let t = ui.input(|i| i.time) as f32;
    let a0 = t * 2.0 * PI / 0.8;
    p.circle_stroke(center, r, Stroke::new(1.5, theme::c().line2));
    let pts = (0..=24).map(|i| {
        let a = a0 + 1.5 * PI * i as f32 / 24.0;
        center + vec2(a.cos(), a.sin()) * r
    }).collect();
    p.add(Shape::line(pts, Stroke::new(1.5, color)));
    ui.ctx().request_repaint();
}

#[derive(Clone, Copy, PartialEq)]
enum Look {
    Ghost,
    Line,
    Ink,
}

// Every button outside menus: icon, label or both. Plain by default, `line()` with an outline,
// `ink()` filled (one per screen: the main action).
pub struct Btn<'a> {
    icon: Option<Icon>,
    label: &'a str,
    name: &'a str,
    // lighter text after the label, such as a shortcut
    after: &'a str,
    look: Look,
    color: Option<Color32>,
    height: f32,
    width: Option<f32>,
    max_width: f32,
    enabled: bool,
    busy: bool,
    chevron: bool,
    bold: bool,
    quiet: bool,
    corners: CornerRadius,
    small_icon: bool,
}

impl<'a> Btn<'a> {
    pub fn new(label: &'a str) -> Self {
        Btn { icon: None, label, name: label, after: "", look: Look::Ghost, color: None, height: 28.0, width: None, max_width: f32::INFINITY, enabled: true, busy: false, chevron: false, bold: false, quiet: false, corners: CornerRadius::same(RADIUS), small_icon: false }
    }
    // icon only; `name` is what screen readers say
    pub fn icon_only(icon: Icon, name: &'a str) -> Self {
        Btn { icon: Some(icon), name, ..Btn::new("") }
    }
    pub fn icon(mut self, icon: Icon) -> Self {
        self.icon = Some(icon);
        self
    }
    pub fn after(mut self, text: &'a str) -> Self {
        self.after = text;
        self
    }
    pub fn line(mut self) -> Self {
        self.look = Look::Line;
        self
    }
    pub fn ink(mut self) -> Self {
        self.look = Look::Ink;
        self.bold = true;
        self
    }
    pub fn small(mut self) -> Self {
        self.height = 24.0;
        self
    }
    pub fn height(mut self, h: f32) -> Self {
        self.height = h;
        self
    }
    pub fn width(mut self, w: f32) -> Self {
        self.width = Some(w);
        self
    }
    // a longer label is cut
    pub fn max_width(mut self, w: f32) -> Self {
        self.max_width = w;
        self
    }
    pub fn color(mut self, c: Color32) -> Self {
        self.color = Some(c);
        self
    }
    pub fn enabled(mut self, on: bool) -> Self {
        self.enabled = on;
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
    pub fn bold(mut self) -> Self {
        self.bold = true;
        self
    }
    // The button and next to it a small one with an arrow, for a menu of its other ways. Gives both.
    pub fn split(mut self, ui: &mut Ui, on: bool, name: &str) -> (Response, Response) {
        let mut arrow = Btn { icon: Some(Icon::ChevronDown), name, look: self.look, height: self.height, width: Some(17.0), enabled: on, small_icon: true, ..Btn::new("") };
        self.corners = CornerRadius { ne: 0, se: 0, ..self.corners };
        arrow.corners = CornerRadius { nw: 0, sw: 0, ..arrow.corners };
        let gap = std::mem::replace(&mut ui.spacing_mut().item_spacing.x, 1.0);
        let r = self.show(ui);
        ui.spacing_mut().item_spacing.x = gap;
        (r, arrow.show(ui))
    }
    pub fn quiet(mut self) -> Self {
        self.quiet = true;
        self
    }

    pub fn show(self, ui: &mut Ui) -> Response {
        let c = theme::c();
        let size = if self.height <= 24.0 { 12.0 } else { 13.0 };
        let font = if self.bold { theme::semibold(size) } else { theme::medium(size) };
        let light = theme::ui(size);
        let pad = if self.height > 30.0 { 14.0 } else if self.height <= 24.0 { 8.0 } else { 10.0 };
        let has_icon = self.icon.is_some() || self.busy;
        let icon_only = self.label.is_empty();
        let tw = if icon_only { 0.0 } else { text_w(ui, self.label, &font) };
        let aw = if self.after.is_empty() { 0.0 } else { 6.0 + text_w(ui, self.after, &light) };
        let content = if icon_only { 16.0 } else { tw + aw + if has_icon { 22.0 } else { 0.0 } + if self.chevron { 18.0 } else { 0.0 } };
        let w = self.width.unwrap_or(if icon_only { self.height } else { pad * 2.0 + content }).min(self.max_width);
        let sense = if self.enabled { Sense::click() } else { Sense::hover() };
        let (rect, resp) = ui.allocate_exact_size(vec2(w, self.height), sense);
        let (enabled, name) = (self.enabled, self.name.to_string());
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, &name));
        let down = self.enabled && resp.is_pointer_button_down_on();
        let over = self.enabled && resp.hovered();
        let p = ui.painter();
        let fill = match self.look {
            Look::Ink if !self.enabled => Some(c.hover),
            Look::Ink => Some(if down { c.tx2 } else if over { c.ink2 } else { c.ink }),
            _ if down => Some(c.press),
            _ if over => Some(c.hover),
            Look::Line => Some(c.raised),
            Look::Ghost => None,
        };
        if let Some(f) = fill {
            p.rect_filled(rect, self.corners, f);
        }
        if self.look == Look::Line {
            p.rect_stroke(rect, self.corners, Stroke::new(1.0, c.line2), StrokeKind::Inside);
        }
        focus_ring(ui, rect, &resp, RADIUS);
        let color = if !self.enabled {
            c.off
        } else if self.look == Look::Ink {
            c.ink_tx
        } else {
            self.color.unwrap_or(if self.quiet && !over { c.tx2 } else { c.tx })
        };
        let p = p.with_clip_rect(rect.intersect(ui.clip_rect()));
        let y = rect.center().y;
        let mut x = if content + pad * 2.0 > w && !icon_only { rect.left() + pad } else { rect.center().x - content / 2.0 };
        if has_icon {
            let r = icon_rect(pos2(x + 8.0, y), if self.small_icon { 11.0 } else { 16.0 });
            if self.busy {
                spinner(ui, &p, r.center(), 5.5, color);
            } else if let Some(i) = self.icon {
                icons::paint_filled(&p, r, i, color);
            }
            x += 22.0;
        }
        if !icon_only {
            let label_end = rect.right() - pad - aw - if self.chevron { 18.0 } else { 0.0 };
            let clip = Rect::from_min_max(pos2(x, rect.top()), pos2(label_end.max(x).min(x + tw + 1.0), rect.bottom()));
            p.with_clip_rect(clip.intersect(p.clip_rect())).text(pos2(x, y), Align2::LEFT_CENTER, self.label, font, color);
            x = clip.right() - 1.0;
            if !self.after.is_empty() {
                p.text(pos2(x + 6.0, y), Align2::LEFT_CENTER, self.after, light, color);
                x += aw;
            }
            if self.chevron {
                icons::paint(&p, icon_rect(pos2(x + 12.0, y), 12.0), Icon::ChevronDown, color);
            }
        }
        resp
    }
}

// A button that shows what is chosen and opens a menu of the others. Its text ends in … when it is
// longer than the button.
pub fn dropdown(ui: &mut Ui, icon: Icon, label: &str, width: f32, busy: bool) -> Response {
    let c = theme::c();
    let (rect, resp) = ui.allocate_exact_size(vec2(width, 26.0), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, label));
    let fill = if resp.is_pointer_button_down_on() { c.press } else if resp.hovered() { c.hover } else { c.raised };
    let p = ui.painter();
    p.rect(rect, CornerRadius::same(RADIUS), fill, Stroke::new(1.0, c.line2), StrokeKind::Inside);
    focus_ring(ui, rect, &resp, RADIUS);
    let y = rect.center().y;
    let at = icon_rect(pos2(rect.left() + 14.0, y), 14.0);
    if busy {
        spinner(ui, p, at.center(), 5.0, c.tx2);
    } else {
        icons::paint(p, at, icon, c.tx2);
    }
    icons::paint(p, icon_rect(pos2(rect.right() - 12.0, y), 11.0), Icon::ChevronDown, c.tx2);
    let text = elided(ui, label, &theme::medium(11.0), rect.width() - 46.0);
    ui.painter().text(pos2(rect.left() + 25.0, y), Align2::LEFT_CENTER, text, theme::medium(11.0), c.tx);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

// The first row of a menu: + and what it makes.
pub fn new_row(ui: &mut Ui, label: &str, enabled: bool) -> bool {
    let c = theme::c();
    let (row, r) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), if enabled { Sense::click() } else { Sense::hover() });
    r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, label));
    if r.hovered() && enabled {
        ui.painter().rect_filled(row, 5.0, c.hover);
    }
    let color = if enabled { c.tx } else { c.tx3 };
    icons::paint(ui.painter(), icon_rect(pos2(row.left() + 17.0, row.center().y), 13.0), Icon::Plus, color);
    ui.painter().text(pos2(row.left() + 32.0, row.center().y), Align2::LEFT_CENTER, label, theme::medium(12.0), color);
    if r.clicked() {
        ui.close();
    }
    r.clicked()
}

// The width at which a dropdown shows all of its text.
pub fn dropdown_w(ui: &Ui, label: &str) -> f32 {
    text_w(ui, label, &theme::medium(11.0)) + 47.0
}

// `text`, or as much of it as fits and …
pub fn elided(ui: &Ui, text: &str, font: &FontId, width: f32) -> String {
    if text_w(ui, text, font) <= width {
        return text.to_string();
    }
    let mut t: String = text.to_string();
    while !t.is_empty() && text_w(ui, &format!("{t}…"), font) > width {
        t.pop();
    }
    format!("{}…", t.trim_end())
}

// 1 pt separator between toolbar groups.
pub fn vsep(ui: &mut Ui, height: f32) {
    let (rect, _) = ui.allocate_exact_size(vec2(9.0, height), Sense::hover());
    let c = theme::c();
    ui.painter().vline(rect.center().x, rect.y_range(), Stroke::new(1.0, if height < 20.0 { c.line2 } else { c.line }));
}

// Full-width 1 pt line.
pub fn hline(ui: &mut Ui) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
    ui.painter().hline(rect.x_range(), rect.center().y, Stroke::new(1.0, theme::c().line));
}

// A row of fixed height with side margins: `left` from the left edge, `right` from the right one.
// The right part is laid out first and always fits; the left part gets what remains.
pub fn bar<R>(ui: &mut Ui, height: f32, margin: (f32, f32), left: impl FnOnce(&mut Ui) -> R, right: impl FnOnce(&mut Ui)) -> R {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
    let inner = Rect::from_min_max(pos2(rect.left() + margin.0, rect.top()), pos2(rect.right() - margin.1, rect.bottom()));
    let mut ui = ui.new_child(egui::UiBuilder::new().max_rect(inner).layout(Layout::right_to_left(Align::Center)));
    ui.spacing_mut().item_spacing.x = 8.0;
    right(&mut ui);
    ui.with_layout(Layout::left_to_right(Align::Center), left).inner
}

// The title row of a side panel's section.
pub fn head(ui: &mut Ui, title: &str, right: impl FnOnce(&mut Ui)) {
    bar(ui, theme::HEAD_H, (12.0, 8.0), |ui| ui.label(RichText::new(title).font(theme::semibold(13.0)).color(theme::c().tx)), right);
}

pub fn small(text: impl Into<String>) -> RichText {
    RichText::new(text).font(theme::ui(12.0)).color(theme::c().tx2)
}

pub fn faint(text: impl Into<String>) -> RichText {
    RichText::new(text).font(theme::ui(12.0)).color(theme::c().tx3)
}

// A one-line text field, 28 high. `width` is the whole field.
pub fn field<'t>(text: &'t mut String, hint: &str, width: f32) -> TextEdit<'t> {
    field_in(text, hint, width, theme::ui(12.0))
}

pub fn mono_field<'t>(text: &'t mut String, hint: &str, width: f32) -> TextEdit<'t> {
    field_in(text, hint, width, theme::mono(12.0))
}

fn field_in<'t>(text: &'t mut String, hint: &str, width: f32, font: FontId) -> TextEdit<'t> {
    TextEdit::singleline(text)
        .hint_text(RichText::new(hint).font(font.clone()).color(theme::c().tx3))
        .font(font)
        .margin(Margin::symmetric(8, 5))
        .align(Align2::LEFT_CENTER)
        .min_size(vec2(0.0, 28.0))
        .desired_width(width)
}

// A warning: the triangle and what is wrong.
pub fn warning(ui: &mut Ui, text: &str) -> Response {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        let (r, _) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
        icons::paint(ui.painter(), r, Icon::Warning, theme::c().warn);
        ui.add(egui::Label::new(small(text)).wrap())
    })
    .inner
}

#[derive(Clone, Copy, PartialEq)]
pub enum State {
    Busy,
    Halted,
    Running,
}

// The target's state: a word, a shape and a color, never color alone. It opens a menu.
pub fn state(ui: &mut Ui, kind: State, label: &str, extra: Option<&str>) -> Response {
    let c = theme::c();
    let (bg, fg) = match kind {
        State::Busy => (c.hover, c.tx),
        State::Halted => (c.stop_bg, c.stop),
        State::Running => (c.run_bg, c.run),
    };
    let font = theme::semibold(13.0);
    let xfont = theme::mono(12.0);
    let tw = text_w(ui, label, &font);
    let xw = extra.map_or(0.0, |e| 8.0 + text_w(ui, e, &xfont));
    let (rect, resp) = ui.allocate_exact_size(vec2(10.0 + 16.0 + 8.0 + tw + xw + 8.0 + 12.0 + 10.0, 28.0), Sense::click());
    let name = match extra {
        Some(e) => format!("Target: {label}, {e}"),
        None => format!("Target: {label}"),
    };
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &name));
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(RADIUS), bg);
    if resp.hovered() {
        p.rect_stroke(rect, CornerRadius::same(RADIUS), Stroke::new(1.0, fg.gamma_multiply(0.5)), StrokeKind::Inside);
    }
    focus_ring(ui, rect, &resp, RADIUS);
    let y = rect.center().y;
    let ic = icon_rect(pos2(rect.left() + 18.0, y), 16.0);
    match kind {
        State::Busy => spinner(ui, p, ic.center(), 5.5, fg),
        State::Halted => {
            for dx in [-2.5, 2.5] {
                p.vline(ic.center().x + dx, (y - 4.0)..=(y + 4.0), Stroke::new(2.2, fg));
            }
        }
        State::Running => icons::paint_filled(p, ic, Icon::Run, fg),
    }
    let x = rect.left() + 34.0;
    p.text(pos2(x, y), Align2::LEFT_CENTER, label, font, fg);
    if let Some(e) = extra {
        p.text(pos2(x + tw + 8.0, y), Align2::LEFT_CENTER, e, xfont, fg);
    }
    icons::paint(p, icon_rect(pos2(rect.right() - 16.0, y), 12.0), Icon::ChevronDown, fg);
    resp
}

pub struct Tab<'a, T> {
    pub value: T,
    pub label: &'a str,
    // an icon after the label, its color and what it means
    pub badge: Option<(Icon, Color32, String)>,
    // a line before this tab: a new group starts here
    pub split: bool,
}

impl<'a, T> Tab<'a, T> {
    pub fn new(value: T, label: &'a str) -> Self {
        Tab { value, label, badge: None, split: false }
    }
}

// Tabs with a line under the open one. Returns true when the tab changed.
pub fn tabs<T: PartialEq + Copy>(ui: &mut Ui, salt: &str, selected: &mut T, items: &[Tab<T>], height: f32) -> bool {
    let c = theme::c();
    let mut changed = false;
    ui.spacing_mut().item_spacing.x = 0.0;
    for (i, t) in items.iter().enumerate() {
        if t.split {
            ui.add_space(4.0);
            vsep(ui, 16.0);
            ui.add_space(4.0);
        }
        let on = *selected == t.value;
        let font = if on { theme::semibold(13.0) } else { theme::medium(13.0) };
        // the width of the bold label, so that tabs do not move when another one opens
        let tw = text_w(ui, t.label, &theme::semibold(13.0));
        let (rect, _) = ui.allocate_exact_size(vec2(20.0 + tw + if t.badge.is_some() { 20.0 } else { 0.0 }, height), Sense::hover());
        let mut resp = ui.interact(rect, Id::unique((salt, i)), Sense::click());
        let label = t.label.to_string();
        resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Tab, true, on, &label));
        let p = ui.painter();
        let color = if on || resp.hovered() { c.tx } else { c.tx2 };
        p.text(pos2(rect.left() + 10.0, rect.center().y), Align2::LEFT_CENTER, t.label, font, color);
        if let Some((icon, color, tip)) = &t.badge {
            icons::paint(p, icon_rect(pos2(rect.right() - 16.0, rect.center().y), 13.0), *icon, *color);
            resp = resp.on_hover_text(tip);
        }
        if on {
            p.rect_filled(Rect::from_min_max(pos2(rect.left(), rect.bottom() - 2.0), rect.max), 0.0, c.tx);
        }
        focus_ring(ui, rect.shrink(3.0), &resp, 4);
        if resp.clicked() && !on {
            *selected = t.value;
            changed = true;
        }
    }
    changed
}

// On/off switch, 28 × 16.
pub fn toggle(ui: &mut Ui, on: &mut bool, name: &str) -> Response {
    let c = theme::c();
    let (rect, mut resp) = ui.allocate_exact_size(vec2(28.0, 16.0), Sense::click());
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    let (state, name) = (*on, name.to_string());
    resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Switch, true, state, &name));
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(8), if *on { c.run } else { c.line2 });
    let (x, knob) = if *on { (rect.right() - 8.0, c.knob) } else { (rect.left() + 8.0, Color32::WHITE) };
    p.circle_filled(pos2(x, rect.center().y), 6.0, knob);
    focus_ring(ui, rect, &resp, 8);
    resp
}

// The dot of a top-level watch: filled when it is read live, a ring when not.
pub fn live_dot(ui: &Ui, rect: Rect, id: Id, on: bool) -> Response {
    let c = theme::c();
    let resp = ui.interact(rect, id, Sense::click());
    resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::CheckBox, true, on, "Live while running"));
    let p = ui.painter();
    if resp.hovered() {
        p.circle_filled(rect.center(), 9.0, c.press);
    }
    if on {
        p.circle_filled(rect.center(), 4.75, c.run);
    } else {
        p.circle_stroke(rect.center(), 4.0, Stroke::new(1.5, if resp.hovered() { c.tx2 } else { c.line2 }));
    }
    focus_ring(ui, rect, &resp, RADIUS);
    resp
}

// The number format of a value: quiet text that turns into a dropdown under the mouse.
pub fn format_chip(ui: &Ui, rect: Rect, id: Id, label: &str, open: bool) -> Response {
    let c = theme::c();
    let resp = ui.interact(rect, id, Sense::click());
    let p = ui.painter();
    let lit = resp.hovered() || open || resp.has_focus();
    if lit {
        p.rect_filled(rect, CornerRadius::same(4), c.press);
    }
    p.text(pos2(rect.right() - 4.0, rect.center().y), Align2::RIGHT_CENTER, label, theme::mono(11.0), if lit { c.tx } else { c.tx3 });
    focus_ring(ui, rect, &resp, 4);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

// One slot per hardware breakpoint, the used ones filled.
pub fn meter(ui: &mut Ui, used: usize, total: usize) {
    let c = theme::c();
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 6.0), Sense::hover());
    let gap = 3.0;
    let w = (rect.width() - gap * (total as f32 - 1.0)) / total as f32;
    for i in 0..total {
        let r = Rect::from_min_size(pos2(rect.left() + i as f32 * (w + gap), rect.top()), vec2(w, rect.height()));
        ui.painter().rect_filled(r, 1.0, if i < used { c.bp } else { c.line2 });
    }
}

// A register as the datasheet draws it: eight bits per row, the highest first, one box per field.
// Boxes that are not zero are filled. A register whose fields the header does not name shows its bits.
pub fn register(ui: &mut Ui, r: &Sfr, value: Option<u32>) {
    let c = theme::c();
    let rows = r.bytes.clamp(1, 4);
    let h = if rows > 2 { 56.0 } else { 70.0 };
    let width = ui.available_width();
    let cell = width / 8.0;
    let mono = theme::mono(11.0);
    for byte in (0..rows).rev() {
        let (rect, _) = ui.allocate_exact_size(vec2(width, h), Sense::hover());
        let p = ui.painter();
        // x of the left edge of a bit's box
        let left = |bit: u32| rect.left() + (7 - (bit - byte * 8)) as f32 * cell;
        p.rect_filled(rect, CornerRadius::same(4), c.panel);
        let mut bit = byte * 8;
        while bit < byte * 8 + 8 {
            let field = r.fields.iter().find(|f| (f.bit..f.bit + f.width).contains(&bit));
            // the part of the field in this row
            let end = field.map_or(bit + 1, |f| (f.bit + f.width).min(byte * 8 + 8));
            let b = Rect::from_min_max(pos2(left(end - 1), rect.top()), pos2(left(bit) + cell, rect.bottom()));
            let plain = r.fields.is_empty();
            let v = match (field, value) {
                (Some(f), Some(v)) => Some((v as u64 >> f.bit) & ((1u64 << f.width) - 1)),
                (None, Some(v)) if plain => Some((v >> bit & 1) as u64),
                _ => None,
            };
            let set = v.is_some_and(|v| v != 0);
            let radius = CornerRadius {
                nw: if end == byte * 8 + 8 { 4 } else { 0 },
                sw: if end == byte * 8 + 8 { 4 } else { 0 },
                ne: if bit == byte * 8 { 4 } else { 0 },
                se: if bit == byte * 8 { 4 } else { 0 },
            };
            if field.is_some() || plain {
                p.rect_filled(b, radius, if set { c.ink } else { c.code });
            }
            if end < byte * 8 + 8 {
                p.vline(b.left(), b.y_range(), Stroke::new(1.0, c.line2));
            }
            let (strong, weak) = if set { (c.ink_tx, c.ink_tx) } else { (c.tx, if field.is_some() || plain { c.tx2 } else { c.tx3 }) };
            let bits = if end - bit > 1 { format!("{}–{bit}", end - 1) } else { bit.to_string() };
            p.text(pos2(b.center().x, b.top() + 12.0), Align2::CENTER_CENTER, bits, mono.clone(), weak);
            if let Some(v) = v.filter(|_| plain) {
                p.text(b.center() + vec2(0.0, 4.0), Align2::CENTER_CENTER, v, theme::mono_semibold(15.0), strong);
            }
            if let Some(f) = field {
                // a long name gets smaller letters before it is cut
                let size = [11.0, 10.0, 9.0].into_iter().find(|s| text_w(ui, &f.name, &theme::mono(*s)) <= b.width() - 4.0).unwrap_or(9.0);
                p.with_clip_rect(b.shrink2(vec2(2.0, 0.0)).intersect(p.clip_rect())).text(pos2(b.center().x, b.bottom() - 12.0), Align2::CENTER_CENTER, &f.name, theme::mono(size), weak);
                let shown = v.map_or("·".to_string(), |v| if f.width > 3 { format!("0x{v:X}") } else { v.to_string() });
                p.text(b.center(), Align2::CENTER_CENTER, shown, theme::mono_semibold(15.0), strong);
                let tip = match v {
                    Some(v) => format!("{} = {v} (0x{v:X})", f.name),
                    None => format!("{}: not read", f.name),
                };
                ui.interact(b, ui.scope_id().with(("bit", &r.name, bit)), Sense::hover()).on_hover_text(tip);
            }
            bit = end;
        }
        p.rect_stroke(rect, CornerRadius::same(4), Stroke::new(1.0, c.line2), StrokeKind::Inside);
        ui.add_space(6.0);
    }
}

// A small picture of the window in a theme; `right` differs from `left` for "Same as system".
pub fn theme_card(ui: &mut Ui, name: &str, left: &Palette, right: &Palette, on: bool) -> Response {
    let c = theme::c();
    let (rect, resp) = ui.allocate_exact_size(vec2(150.0, 84.0 + 26.0), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::RadioButton, true, on, name));
    let pic = Rect::from_min_size(rect.min, vec2(150.0, 84.0));
    let p = ui.painter();
    let at = |x0: f32, y0: f32, x1: f32, y1: f32| Rect::from_min_max(pic.min + vec2(x0, y0), pic.min + vec2(x1, y1));
    let r = 6;
    let left_side = CornerRadius { nw: r, sw: r, ne: 0, se: 0 };
    let right_side = CornerRadius { nw: 0, sw: 0, ne: r, se: r };
    p.rect_filled(at(0.0, 0.0, 75.0, 84.0), left_side, left.win);
    p.rect_filled(at(75.0, 0.0, 150.0, 84.0), right_side, right.win);
    p.rect_filled(at(0.0, 12.0, 30.0, 84.0), CornerRadius { nw: 0, ..left_side }, left.panel);
    p.rect_filled(at(30.0, 12.0, 75.0, 84.0), 0.0, left.code);
    p.rect_filled(at(75.0, 12.0, 112.0, 84.0), 0.0, right.code);
    p.rect_filled(at(112.0, 12.0, 150.0, 84.0), CornerRadius { ne: 0, ..right_side }, right.panel);
    p.rect_filled(at(30.0, 38.0, 75.0, 47.0), 0.0, left.stop_shape.gamma_multiply(0.6));
    p.rect_filled(at(75.0, 38.0, 112.0, 47.0), 0.0, right.stop_shape.gamma_multiply(0.6));
    let ring = if on { Stroke::new(2.0, c.blue) } else { Stroke::new(1.0, if resp.hovered() { c.tx3 } else { c.line2 }) };
    p.rect_stroke(pic, CornerRadius::same(r), ring, StrokeKind::Inside);
    focus_ring(ui, pic, &resp, r);
    let font = if on { theme::semibold(13.0) } else { theme::ui(13.0) };
    p.text(pos2(rect.left(), pic.bottom() + 17.0), Align2::LEFT_CENTER, name, font, c.tx);
    resp
}

// The app's mark: the chip from assets/icon.svg.
pub fn logo(ui: &mut Ui, size: f32) {
    let (rect, _) = ui.allocate_exact_size(vec2(size, size), Sense::hover());
    let p = ui.painter();
    let s = size / 524.0;
    let r = |x: f32, y: f32, w: f32, h: f32| Rect::from_min_size(rect.min + vec2(x, y) * s, vec2(w, h) * s);
    let pin = theme::c().tx3;
    for a in [102.0, 188.0, 308.0, 394.0] {
        for b in [0.0, 454.0] {
            p.rect_filled(r(a, b, 28.0, 70.0), 0.0, pin);
            p.rect_filled(r(b, a, 70.0, 28.0), 0.0, pin);
        }
    }
    let amber = Color32::from_rgb(0xE8, 0xA3, 0x3A);
    p.rect(r(60.0, 60.0, 404.0, 404.0), 36.0 * s, Color32::from_rgb(0x2A, 0x2C, 0x32), Stroke::new(14.0 * s, amber), StrokeKind::Middle);
    p.circle_filled(rect.min + vec2(112.0, 112.0) * s, 14.0 * s, amber);
    p.text(rect.center(), Align2::CENTER_CENTER, "MP", theme::mono_semibold(150.0 * s), Color32::from_rgb(0xF2, 0xF3, 0xF5));
}
