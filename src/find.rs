// Find and replace in the open file: the bar above the source, and what it finds. Positions are
// characters, as in the editor's own cursor.

use crate::app::App;
use crate::egui::{self, Frame, Id, Key, Margin, Modifiers, Ui, vec2};
use crate::icons::Icon;
use crate::panes::{put_text, source_id};
use crate::theme;
use crate::widgets::{self, Btn};
use std::path::PathBuf;

#[derive(Default)]
pub struct Find {
    pub open: bool,
    // with the second row, for what comes instead
    pub replace: bool,
    pub query: String,
    pub with: String,
    // capitals count; only whole words
    case: bool,
    word: bool,
    // only between these two: what was selected when it was opened
    pub scope: Option<(usize, usize)>,
    pub hits: Vec<(usize, usize)>,
    pub at: usize,
    // bring the current one into view
    pub reveal: bool,
    // the first character of every line
    pub lines: Vec<usize>,
    text: Vec<char>,
    // what the hits were made from
    made: Option<Made>,
}

// the file, its text's version, the query, capitals, whole words, the part
type Made = (PathBuf, u64, String, bool, bool, Option<(usize, usize)>);

fn same(c: char) -> char {
    let mut l = c.to_lowercase();
    match (l.next(), l.next()) {
        (Some(x), None) => x,
        _ => c,
    }
}

// Every place `query` is at, from left to right, none over another.
fn find_all(text: &[char], query: &str, case: bool, word: bool, scope: Option<(usize, usize)>) -> Vec<(usize, usize)> {
    let fold = |c: char| if case { c } else { same(c) };
    let q: Vec<char> = query.chars().map(fold).collect();
    let (from, to) = scope.map_or((0, text.len()), |(a, b)| (a.min(text.len()), b.min(text.len())));
    let mut out = Vec::new();
    if q.is_empty() {
        return out;
    }
    let part = |c: Option<&char>| c.is_some_and(|c| c.is_alphanumeric() || *c == '_');
    let mut i = from;
    while i + q.len() <= to {
        let end = i + q.len();
        let hit = text[i..end].iter().zip(&q).all(|(a, b)| fold(*a) == *b);
        // a query that starts with a sign has no word's edge there
        let edge = |inside: usize, outside: Option<usize>| !(part(text.get(inside)) && part(outside.and_then(|o| text.get(o))));
        if hit && (!word || edge(i, i.checked_sub(1)) && edge(end - 1, Some(end))) {
            out.push((i, end));
            i = end;
        } else {
            i += 1;
        }
    }
    out
}

fn replaced(text: &[char], hits: &[(usize, usize)], with: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    for (a, b) in hits {
        out.extend(&text[at..*a]);
        out.push_str(with);
        at = *b;
    }
    out.extend(&text[at..]);
    out
}

// The text was changed by hand: where the part that was selected is now.
fn moved_scope(old: &[char], new: &[char], (a, b): (usize, usize)) -> (usize, usize) {
    let start = old.iter().zip(new).take_while(|(x, y)| x == y).count();
    let most = old.len().min(new.len()) - start;
    let tail = old.iter().rev().zip(new.iter().rev()).take(most).take_while(|(x, y)| x == y).count();
    let gone = old.len() - tail - start;
    let shift = |x: usize| (x + new.len()).saturating_sub(old.len());
    if start + gone <= a {
        (shift(a), shift(b))
    } else if start >= b {
        (a, b)
    } else {
        (a.min(start), shift(b).max(a.min(start)))
    }
}

pub fn query_id() -> Id {
    Id::unique("mpsde-find")
}

fn with_id() -> Id {
    Id::unique("mpsde-replace")
}

impl App {
    // The selection in the source, or its cursor twice.
    fn source_selection(&self, ctx: &egui::Context) -> Option<(usize, usize)> {
        let id = source_id(self.source.path.as_deref()?);
        let [a, b] = egui::TextEdit::load_state(ctx, id)?.cursor.char_range()?.sorted_cursors().map(|c| c.index.0);
        Some((a, b))
    }

    // Cmd+F and Cmd+H. One selected word is what to look for; any other selection is where to look.
    pub fn open_find(&mut self, ctx: &egui::Context, replace: bool) {
        if self.source.path.is_none() || self.source.error.is_some() {
            return;
        }
        let typing = ctx.memory(|m| m.focused()).is_some_and(|f| f == query_id() || f == with_id());
        let was_open = std::mem::replace(&mut self.find.open, true);
        self.find.replace = replace;
        let (a, b) = self.source_selection(ctx).unwrap_or((0, 0));
        if !typing || !was_open {
            self.find.scope = None;
            if a < b {
                let text: String = self.source.buf.text.chars().skip(a).take(b - a).collect();
                if text.contains(char::is_whitespace) {
                    self.find.scope = Some((a, b));
                } else {
                    self.find.query = text;
                }
            }
            self.look();
            // the first one from the cursor on
            self.find.at = self.find.hits.iter().position(|h| h.0 >= a).unwrap_or(0);
            self.find.reveal = !self.find.hits.is_empty();
        }
        let id = query_id();
        ctx.memory_mut(|m| m.request_focus(id));
        // typing replaces the old query
        let mut state = egui::TextEdit::load_state(ctx, id).unwrap_or_default();
        let end = egui::text::CCursor::new(self.find.query.chars().count());
        state.cursor.set_char_range(Some(egui::text::CCursorRange::two(egui::text::CCursor::new(0), end)));
        state.store(ctx, id);
    }

    // Find again when the text or what is looked for changed.
    fn look(&mut self) {
        let Some(path) = self.source.path.clone() else { return };
        let f = &mut self.find;
        let version = self.source.version;
        let same_file = f.made.as_ref().is_some_and(|m| m.0 == path);
        if !same_file || f.made.as_ref().is_some_and(|m| m.1 != version) {
            let text: Vec<char> = self.source.buf.text.chars().collect();
            if f.made.is_some() {
                f.scope = f.scope.filter(|_| same_file).map(|s| moved_scope(&f.text, &text, s));
            }
            f.lines = std::iter::once(0).chain(text.iter().enumerate().filter(|(_, c)| **c == '\n').map(|(i, _)| i + 1)).collect();
            f.text = text;
        }
        let made = (path, version, f.query.clone(), f.case, f.word, f.scope);
        if f.made.as_ref() == Some(&made) {
            return;
        }
        // typing another query goes on from where the last one was
        let from = f.hits.get(f.at).map_or(0, |h| h.0);
        let typed = f.made.as_ref().is_some_and(|m| m.2 != made.2);
        f.hits = find_all(&f.text, &f.query, f.case, f.word, f.scope);
        f.at = f.hits.iter().position(|h| h.0 >= from).unwrap_or(0);
        f.reveal |= typed && !f.hits.is_empty();
        f.made = Some(made);
    }

    fn step_find(&mut self, ctx: &egui::Context, back: bool) {
        let n = self.find.hits.len();
        if n == 0 {
            return;
        }
        self.find.at = (self.find.at + if back { n - 1 } else { 1 }) % n;
        self.find.reveal = true;
        self.select_hit(ctx);
    }

    // The editor's cursor goes along, so that Esc leaves it at what was found.
    fn select_hit(&mut self, ctx: &egui::Context) {
        let (Some(p), Some((a, b))) = (&self.source.path, self.find.hits.get(self.find.at)) else { return };
        let id = source_id(p);
        let mut state = egui::TextEdit::load_state(ctx, id).unwrap_or_default();
        state.cursor.set_char_range(Some(egui::text::CCursorRange::two(egui::text::CCursor::new(*a), egui::text::CCursor::new(*b))));
        state.store(ctx, id);
        self.source.cursor = Some(self.find.lines.partition_point(|l| l <= a) as u32);
    }

    // The current one, or all of them. The part that was selected stays the part.
    fn replace_hits(&mut self, ctx: &egui::Context, all: bool) {
        if !self.may_edit_source() {
            return;
        }
        self.look();
        let f = &mut self.find;
        let (Some(path), Some(&now)) = (&self.source.path, f.hits.get(f.at)) else { return };
        let hits = if all { std::mem::take(&mut f.hits) } else { vec![now] };
        let text = replaced(&f.text, &hits, &f.with);
        let new = f.with.chars().count();
        let gone: usize = hits.iter().map(|h| h.1 - h.0).sum();
        let after = now.0 + new;
        let scope = f.scope.map(|(a, b)| (a, b + new * hits.len() - gone));
        let id = source_id(path);
        let state = egui::TextEdit::load_state(ctx, id).unwrap_or_default();
        put_text(ctx, id, state, &mut self.source, text, (now.0, after));
        // set here and not worked out from the text, which cannot tell where a change was
        let f = &mut self.find;
        f.text = self.source.buf.text.chars().collect();
        f.scope = scope;
        f.made = None;
        self.look();
        self.find.at = self.find.hits.iter().position(|h| h.0 >= after).unwrap_or(0);
        let place = if scope.is_some() { " in the selected part" } else { "" };
        if all {
            self.status = format!("replaced {}{place}", if hits.len() == 1 { "1 place".into() } else { format!("{} places", hits.len()) });
        } else {
            self.find.reveal = true;
            self.select_hit(ctx);
        }
    }

    pub fn find_bar(&mut self, ui: &mut Ui) {
        if !self.find.open {
            return;
        }
        let c = theme::c();
        let ctx = ui.ctx().clone();
        let focused = ctx.memory(|m| m.focused());
        let source = self.source.path.as_deref().map(source_id);
        let (in_query, in_with) = (focused == Some(query_id()), focused == Some(with_id()));
        let (mut next, mut back, mut one, mut all, mut close) = (false, false, false, false, false);
        if in_query || in_with {
            ui.input_mut(|i| {
                all |= self.find.replace && i.consume_key(Modifiers::COMMAND, Key::Enter);
                back |= i.consume_key(Modifiers::SHIFT, Key::Enter);
                if i.consume_key(Modifiers::NONE, Key::Enter) {
                    if in_with { one = true } else { next = true }
                }
            });
        }
        if in_query || in_with || focused.is_some() && focused == source || focused.is_none() {
            close |= ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape));
        }
        self.look();
        let f = &mut self.find;
        let n = f.hits.len();
        Frame::new().fill(c.panel).inner_margin(Margin { left: 16, right: 12, top: 6, bottom: 6 }).show(ui, |ui| {
            ui.spacing_mut().item_spacing = vec2(4.0, 6.0);
            let width = (ui.available_width() - 330.0).clamp(140.0, 360.0);
            ui.horizontal(|ui| {
                ui.add(widgets::mono_field(&mut f.query, "Find", width).id(query_id()));
                let count = match n {
                    _ if f.query.is_empty() => String::new(),
                    0 => "none".into(),
                    _ => format!("{} of {n}", f.at + 1),
                };
                let (r, _) = ui.allocate_exact_size(vec2(76.0, 24.0), egui::Sense::hover());
                ui.painter().text(r.left_center() + vec2(6.0, 0.0), egui::Align2::LEFT_CENTER, count, theme::ui(12.0), if n == 0 { c.warn } else { c.tx2 });
                back |= Btn::icon_only(Icon::ArrowUp, "Previous").small().quiet().enabled(n > 0).show(ui).on_hover_text("The one before (Shift+Enter)").clicked();
                next |= Btn::icon_only(Icon::ArrowDown, "Next").small().quiet().enabled(n > 0).show(ui).on_hover_text("The next one (Enter)").clicked();
                let flip = |ui: &mut Ui, on: &mut bool, label: &str, tip: &str| {
                    let b = Btn::new(label).small();
                    let r = if *on { b.line() } else { b.quiet() }.show(ui).on_hover_text(tip);
                    if r.clicked() {
                        *on = !*on;
                    }
                };
                flip(ui, &mut f.case, "Aa", "Capitals and small letters are different");
                flip(ui, &mut f.word, "Word", "Only whole words");
                if f.scope.is_some() && Btn::new("In selection").small().line().after("×").show(ui).on_hover_text("Only in the part that was selected. Click to look in the whole file").clicked() {
                    f.scope = None;
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    close |= Btn::icon_only(Icon::Close, "Close").small().quiet().show(ui).on_hover_text("Close (Esc)").clicked();
                });
            });
            if f.replace {
                ui.horizontal(|ui| {
                    ui.add(widgets::mono_field(&mut f.with, "Replace with", width).id(with_id()));
                    ui.add_space(2.0);
                    one |= Btn::new("Replace next").small().line().enabled(n > 0).show(ui).on_hover_text("Replace the marked one and go to the next (Enter in this field)").clicked();
                    let label = if f.scope.is_some() { "Replace all in selection" } else { "Replace all" };
                    let keys = crate::settings::parse("Cmd+Enter").map(|s| crate::settings::symbols(&s)).unwrap_or_default();
                    all |= Btn::new(label).small().line().enabled(n > 0).show(ui).on_hover_text(format!("All at once ({keys}). One undo takes it back")).clicked();
                });
            }
        });
        widgets::hline(ui);
        self.look();
        if next || back {
            self.step_find(&ctx, back);
        }
        if all || one {
            self.replace_hits(&ctx, all);
        }
        if close {
            self.find.open = false;
            self.find.scope = None;
            if n > 0 {
                self.select_hit(&ctx);
            }
            if let Some(id) = source {
                ctx.memory_mut(|m| m.request_focus(id));
            }
        } else if ctx.memory(|m| m.focused()).is_none() && (in_query || in_with) {
            // Enter in a field gives the keyboard away
            ctx.memory_mut(|m| m.request_focus(if in_with { with_id() } else { query_id() }));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chars(t: &str) -> Vec<char> {
        t.chars().collect()
    }

    #[test]
    fn finds_words_and_letters() {
        let t = chars("speed Speed speed_max č Č aaa");
        let n = |q: &str, case, word, scope| find_all(&t, q, case, word, scope).len();
        assert_eq!((n("speed", false, false, None), n("speed", true, false, None), n("speed", false, true, None)), (3, 2, 2));
        assert_eq!((n("č", false, false, None), n("aa", false, false, None), n("", false, false, None), n("z", false, false, None)), (2, 1, 0, 0));
        // only what lies in the part as a whole
        assert_eq!(find_all(&t, "speed", false, false, Some((1, 17))), [(6, 11), (12, 17)]);
        assert_eq!(n("speed", false, false, Some((7, 16))), 0);
        let s = chars("a->b; (a->b)");
        assert_eq!((find_all(&s, "->b", true, true, None).len(), find_all(&s, "a", true, true, None).len()), (2, 2));
        assert_eq!(replaced(&t, &find_all(&t, "speed", true, false, None), "rpm"), "rpm Speed rpm_max č Č aaa");
    }

    #[test]
    fn the_selected_part_follows_changes_around_it() {
        let old = chars("one two three");
        let s = |new: &str| moved_scope(&old, &chars(new), (4, 7));
        // before it, in it, after it, over its start
        assert_eq!((s("1 two three"), s("one twwwo three"), s("one two 3")), ((2, 5), (4, 9), (4, 7)));
        assert_eq!(s("one two three"), (4, 7));
        assert_eq!(s("on three"), (2, 2));
        assert_eq!(moved_scope(&old, &[], (4, 7)), (0, 0));
    }
}
