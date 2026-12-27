// The editor and live typing: what is typed goes from the editor into the document of `live.rs`, and
// what others type comes back, without moving the cursor, the selection or what is on the screen.
// The document always wins: the editor shows it, and only adds what was typed since the last frame.

use crate::app::{App, Message, Where};
use crate::egui::{self, text::CCursor, text::CCursorRange};
use crate::panes::source_id;
use crate::remote::api::Uuid;
use crate::remote::doc::{self, Place, Typed};
use crate::remote::line::Line;
use crate::remote::live::{Event, Live, Offer};
use crate::remote::store::Remote;
use crate::theme;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

// So many texts stay open after another one is looked at. A server takes 64.
const RECENT: usize = 8;
// Everything that reads a file sees what is typed after this long at the latest.
const STORE: Duration = Duration::from_millis(500);
// Text in the making (an accent, a Chinese word) is not touched for so long.
const COMPOSING: Duration = Duration::from_secs(5);

pub struct Typing {
    pub live: Live,
    line: Line,
    wanted: Vec<(Uuid, String)>,
    // what the editor shows: the text, the epoch and the state of its document
    shown: Option<(Uuid, Option<u32>, u64)>,
    // the cursor as the document knows it
    told: Option<(Uuid, u64, CCursorRange)>,
    pub composing: Option<Instant>,
    stored: Instant,
    kept: HashMap<Uuid, u64>,
    // what did not get to the server, until the person decides
    pub offers: Vec<Offer>,
}

// Places in the text that stay where they are while others type.
struct Spots {
    // the cursor, the other end of the selection, the first line on the screen, the cursor's line and
    // the line of the menu: each as a byte, and as the letter there
    all: [(usize, Option<Place>); 5],
    // the cursor is on the screen: its line stays there. Else the first line does
    by_cursor: bool,
}

// Somebody else in the open text.
pub struct Other {
    pub username: String,
    pub name: String,
    // characters, as egui counts
    pub head: usize,
    pub anchor: usize,
}

fn byte_of(text: &str, at: usize) -> usize {
    if text.is_ascii() { at.min(text.len()) } else { text.char_indices().nth(at).map_or(text.len(), |c| c.0) }
}

fn char_of(text: &str, at: usize) -> usize {
    text[..text.floor_char_boundary(at)].chars().count()
}

fn line_of(text: &str, at: usize) -> usize {
    text.as_bytes()[..at.min(text.len())].iter().filter(|b| **b == b'\n').count()
}

fn line_start(text: &str, line: usize) -> usize {
    if line == 0 { 0 } else { text.bytes().enumerate().filter(|(_, b)| *b == b'\n').nth(line - 1).map_or(text.len(), |(i, _)| i + 1) }
}

impl Typing {
    pub fn new(store: &Remote, ctx: &egui::Context) -> Typing {
        let c = ctx.clone();
        let line = Line::new(store.client(), Arc::new(move || c.request_repaint()));
        Typing { live: Live::new(store.project.id.clone(), store.project.main.clone(), Instant::now()), line, wanted: Vec::new(), shown: None, told: None, composing: None, stored: Instant::now(), kept: HashMap::new(), offers: Vec::new() }
    }

    fn is_composing(&self) -> bool {
        self.composing.is_some_and(|c| c.elapsed() < COMPOSING)
    }

    // What the connection has to do.
    fn send(&mut self, ctx: &egui::Context, now: Instant) {
        let due = self.live.poll(now);
        self.live.take_out().into_iter().for_each(|g| self.line.give(g));
        if let Some(d) = due {
            ctx.request_repaint_after(d.saturating_duration_since(now));
        }
    }
}

impl App {
    // Why nothing can be typed into the open file now.
    pub fn no_typing(&self) -> Option<String> {
        let r = self.remote.as_ref()?;
        if let Some(why) = r.store.no_typing() {
            return Some(why.into());
        }
        let p = self.source.path.as_deref()?;
        let Some(id) = r.store.text(p) else {
            return Some(if r.store.is_project_file(p) { "The project file is changed in Settings, Project" } else { "Only the texts of the project can be changed here" }.into());
        };
        match r.typing.live.no_typing(&id) {
            None if !self.source.buf.live => Some("This text is still on its way from the server".into()),
            why => why,
        }
    }

    // What was typed goes into the document, from where it is sent.
    pub fn push_typing(&mut self) {
        let Some(r) = &mut self.remote else { return };
        let now = Instant::now();
        let t = &mut r.typing;
        let mut long = false;
        for (p, text) in std::mem::take(&mut self.source.left) {
            if let Some(id) = r.store.text(&p) {
                long |= t.live.typed(&id, &text, None, false, now) == Typed::TooLong;
            }
        }
        if !t.is_composing()
            && let Some(step) = self.source.typed.take()
            && let Some((id, p)) = t.shown.as_ref().map(|s| s.0.clone()).zip(self.source.path.as_deref())
        {
            let text = &self.source.buf.text;
            // a command may have changed many places: the cursor says nothing about them
            let cursor = egui::TextEdit::load_state(&self.ctx, source_id(p)).filter(|_| !step).and_then(|s| s.cursor.char_range()).map(|c| byte_of(text, c.primary.index.0));
            match t.live.typed(&id, text, cursor, step, now) {
                Typed::TooLong => (long, t.shown) = (true, None),
                _ => {
                    let d = t.live.texts.get(&id).and_then(|t| Some((t.epoch, t.doc.as_ref()?)));
                    // a server has no \r and no NUL in texts
                    t.shown = d.filter(|d| d.1.text() == text).map(|d| (id, d.0, d.1.version));
                }
            }
        }
        if long {
            self.cannot("Too long", "A text on a server has at most 1 MB. What came last was not put in.".into());
        }
    }

    pub(crate) fn poll_live(&mut self) {
        self.push_typing();
        let ctx = self.ctx.clone();
        let now = Instant::now();
        let Some(r) = &mut self.remote else { return };
        let mut wanted: Vec<(Uuid, String)> = Vec::new();
        for p in self.source.path.iter().chain(&self.source.opened) {
            if let Some(id) = r.store.text(p).filter(|id| !wanted.iter().any(|w| w.0 == *id)) {
                wanted.push((id, p.strip_prefix(&self.cfg.dir).unwrap_or(p).to_string_lossy().into_owned()));
            }
            if wanted.len() == RECENT {
                break;
            }
        }
        if wanted != r.typing.wanted {
            r.typing.live.want(&wanted, now);
            r.typing.wanted = wanted;
        }
        if !r.typing.is_composing() {
            let first = r.typing.line.take();
            let spots = first.is_some().then(|| self.spots()).flatten();
            if let Some(r) = &mut self.remote {
                let mut next = first;
                while let Some(m) = next {
                    r.typing.live.got(m, now);
                    next = r.typing.line.take();
                }
            }
            self.show_text(spots, None);
        }
        self.tell_cursor();
        let Some(r) = &mut self.remote else { return };
        r.typing.send(&ctx, now);
        r.keep_texts(now);
        for e in r.typing.live.events() {
            self.live_event(e);
        }
        if let Some(due) = self.remote.as_ref().and_then(|r| r.store.follow()) {
            ctx.request_repaint_after(due.saturating_duration_since(now));
        }
    }

    fn live_event(&mut self, e: Event) {
        let Some(r) = &mut self.remote else { return };
        match e {
            Event::Files(f) => r.store.heard_all(f),
            Event::Changed(c) => r.store.heard(c),
            Event::Role(role) => {
                if r.store.set_role(role) {
                    self.status = format!("your role in this project is now {}", role.name().to_lowercase());
                }
            }
            Event::Name(n) => r.store.set_name(n),
            Event::Version(..) => {}
            Event::Out(why) => self.message = Some(Message { title: "No longer connected to this project".into(), text: format!("{why}. What is open here stays until you close the project."), offer: None }),
            Event::Offer(o) => r.typing.offers.push(o),
        }
    }

    // After a frame was drawn: what was typed in it goes out at once, and where the cursor is now.
    pub fn send_typing(&mut self) {
        self.push_typing();
        self.tell_cursor();
        if let Some(r) = &mut self.remote {
            r.typing.send(&self.ctx, Instant::now());
        }
    }

    // ---- what the editor shows

    fn spots(&self) -> Option<Spots> {
        let t = &self.remote.as_ref()?.typing;
        let (id, ..) = t.shown.as_ref().filter(|_| self.source.buf.live)?;
        let d = t.live.texts.get(id)?.doc.as_ref()?;
        let text = &self.source.buf.text;
        let field = source_id(self.source.path.as_deref()?);
        let range = egui::TextEdit::load_state(&self.ctx, field).and_then(|s| s.cursor.char_range());
        let at = |c: CCursor| byte_of(text, c.index.0);
        let (top, bottom) = self.source.scrolled.map_or((0.0, 0.0), |s| ((s.0 + self.source.shift) / theme::LINE_H, (s.0 + self.source.shift + s.1) / theme::LINE_H));
        let head = range.map_or(0, |r| at(r.primary));
        let line = line_of(text, head) as f32;
        let by_cursor = range.is_some() && self.ctx.memory(|m| m.has_focus(field)) && line >= top.floor() && line < bottom;
        let start = |l: Option<u32>| line_start(text, l.unwrap_or(1).saturating_sub(1) as usize);
        let all = [head, range.map_or(0, |r| at(r.secondary)), line_start(text, top as usize), start(self.source.cursor), start(Some(self.source.menu_line))];
        Some(Spots { all: all.map(|b| (b, d.place(b, true))), by_cursor })
    }

    // The editor shows the document as it is now. `cursor`: a byte it goes to.
    fn show_text(&mut self, spots: Option<Spots>, cursor: Option<usize>) {
        let Some(r) = &mut self.remote else { return };
        let Some(p) = self.source.path.clone() else { return r.typing.shown = None };
        // while debugging it is the text that was built, which stays as it is
        let id = r.store.text(&p).filter(|_| !r.store.is_held());
        let t = &mut r.typing;
        let Some((id, epoch, d)) = id.and_then(|id| t.live.texts.get(&id).and_then(|x| Some((id.clone(), x.epoch, x.doc.as_ref()?)))) else {
            t.shown = None;
            return self.source.end_live();
        };
        let now = (id, epoch, d.version);
        let live = self.source.buf.live;
        if live && t.shown.as_ref() == Some(&now) {
            return;
        }
        let same = live && t.shown.as_ref().is_some_and(|s| (&s.0, s.1) == (&now.0, now.1));
        t.shown = Some(now);
        if self.source.buf.text == d.text() && self.source.error.is_none() {
            // its first moment, or only one's own typing
            self.source.buf.live = true;
            if cursor.is_none() {
                return;
            }
        }
        let (old, new) = (std::mem::take(&mut self.source.buf.text), d.text().to_string());
        let hunks = std::cell::OnceCell::new();
        let moved = |(at, place): &(usize, Option<Place>)| {
            let found = place.as_ref().filter(|_| same).and_then(|p| d.find(p));
            found.unwrap_or_else(|| doc::moved(hunks.get_or_init(|| doc::hunks(&old, &new, None)), *at)).min(new.len())
        };
        let field = source_id(&p);
        if let Some(mut s) = egui::TextEdit::load_state(&self.ctx, field) {
            if let Some(c) = s.cursor.char_range() {
                let at = |i: usize, c: CCursor| spots.as_ref().map_or_else(|| moved(&(byte_of(&old, c.index.0), None)), |s| moved(&s.all[i]));
                let to = |b: usize| CCursor::new(char_of(&new, b));
                let (head, anchor) = cursor.map_or_else(|| (at(0, c.primary), at(1, c.secondary)), |c| (c.min(new.len()), c.min(new.len())));
                s.cursor.set_char_range(Some(CCursorRange { primary: to(head), secondary: to(anchor), h_pos: None }));
            }
            // egui's own undo knows only whole texts: it would take back the others' typing too
            s.clear_undoer();
            s.store(&self.ctx, field);
        }
        if let Some(s) = &spots {
            let by = |i: usize| line_of(&new, moved(&s.all[i])) as f32 - line_of(&old, s.all[i].0) as f32;
            self.source.shift += by(if s.by_cursor { 0 } else { 2 }) * theme::LINE_H;
            self.source.cursor = self.source.cursor.map(|l| (l as f32 + by(3)).max(1.0) as u32);
            self.source.menu_line = (self.source.menu_line as f32 + by(4)).max(0.0) as u32;
        }
        self.source.show_live(new);
        self.ctx.request_repaint();
    }

    // Take back one's own last change in the open text, or make it again.
    pub fn undo_live(&mut self, redo: bool) {
        self.push_typing();
        let Some(r) = &mut self.remote else { return };
        let Some(id) = r.typing.shown.as_ref().map(|s| s.0.clone()) else { return };
        if let Some(at) = r.typing.live.undo(&id, redo, Instant::now()) {
            self.show_text(None, Some(at));
            self.source.follow = true;
        }
    }

    // The others see where one is.
    fn tell_cursor(&mut self) {
        let Some(r) = &mut self.remote else { return };
        let t = &mut r.typing;
        let open = t.shown.as_ref().map(|s| (s.0.clone(), s.2));
        let elsewhere: Vec<Uuid> = t.live.texts.keys().filter(|f| open.as_ref().is_none_or(|o| o.0 != **f) && t.live.has_cursor(f)).cloned().collect();
        elsewhere.iter().for_each(|f| t.live.cursor(f, None));
        let (Some((id, version)), Some(p)) = (open, self.source.path.as_deref()) else { return };
        let range = egui::TextEdit::load_state(&self.ctx, source_id(p)).and_then(|s| s.cursor.char_range()).unwrap_or(CCursorRange::one(CCursor::new(0)));
        let now = (id, version, range);
        if t.told.as_ref() == Some(&now) && t.live.has_cursor(&now.0) || self.source.typed.is_some() {
            return;
        }
        let text = &self.source.buf.text;
        t.live.cursor(&now.0, Some((byte_of(text, range.primary.index.0), byte_of(text, range.secondary.index.0))));
        t.told = Some(now);
    }

    // The others who are in the open text, and where.
    pub fn others_here(&self) -> Vec<Other> {
        let all = || {
            let t = &self.remote.as_ref()?.typing;
            let x = t.live.texts.get(&t.shown.as_ref().filter(|_| self.source.buf.live)?.0)?;
            let d = x.doc.as_ref().filter(|d| d.text().len() == self.source.buf.text.len())?;
            let text = &self.source.buf.text;
            let one = |(peer, (head, anchor)): (&u32, &(Place, Place))| {
                let p = t.live.peers.iter().find(|p| p.peer == *peer)?;
                let (head, anchor) = (d.find(head)?, d.find(anchor)?);
                Some(Other { username: p.username.clone(), name: p.name.clone(), head: char_of(text, head), anchor: char_of(text, anchor) })
            };
            Some(x.cursors.iter().filter_map(one).collect())
        };
        all().unwrap_or_default()
    }

    // Files have another path now.
    pub(crate) fn files_moved(&mut self, moved: Vec<(PathBuf, PathBuf)>) {
        let moved: HashMap<PathBuf, PathBuf> = moved.into_iter().collect();
        let to = |p: &std::path::Path| moved.get(p).cloned().unwrap_or_else(|| p.to_path_buf());
        self.source.relocate(to);
        self.tree_file = self.tree_file.take().map(|p| to(&p));
        for b in &mut self.breakpoints {
            if let Where::Line(f, _) = &mut b.at {
                *f = to(f);
            }
        }
    }
}

impl crate::remote::session::Session {
    // Find, the #if branches and the preview read files from the store: they get the open texts too.
    fn keep_texts(&mut self, now: Instant) {
        let t = &mut self.typing;
        if now.duration_since(t.stored) < STORE {
            return;
        }
        t.stored = now;
        let all: HashMap<Uuid, u64> = t.live.texts.iter().filter_map(|(f, x)| Some((f.clone(), x.doc.as_ref()?.version))).collect();
        if all != t.kept {
            self.store.set_live(t.live.texts.iter().filter_map(|(f, x)| Some((f, x.doc.as_ref()?.text()))));
            t.kept = all;
        }
    }

    // Is the text in the editor another one than the one that was built? None: nothing was.
    pub fn is_newer(&self, text: &str) -> Option<bool> {
        self.store.is_built(&self.typing.shown.as_ref()?.0, text).map(|b| !b)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::egui::{Event as Ev, Key, Modifiers};
    use crate::gui::tests::draw;
    use crate::remote::team::Team;
    use crate::remote_page::tests::{PROJECT, Window};
    use rand::{RngExt, SeedableRng, rngs::StdRng};

    const MAIN: u32 = 2;

    fn team(text: &str) -> Team {
        Team::new("maintainer", &[("motor.mpsde", PROJECT), ("main.c", text), ("src/a.c", "two\n")])
    }

    // The window of somebody who has this file open.
    fn window(name: &str, t: &Team, who: &str, file: &str) -> Window {
        let mut w = Window::of(name, t.server_of(who));
        w.open();
        let p = w.app().cfg.dir.join(file);
        w.app().source.open(&p);
        w.until("live", |g| g.app.as_ref().unwrap().source.buf.live);
        // a click into the text
        w.g.ctx.memory_mut(|m| m.request_focus(source_id(&p)));
        w.turn();
        w
    }

    impl Window {
        fn events(&mut self, events: Vec<Ev>) -> Vec<(String, egui::Rect)> {
            self.app().poll();
            draw(&mut self.g, events)
        }

        fn types(&mut self, text: &str) {
            self.events(vec![Ev::Text(text.into())]);
        }

        fn key(&mut self, key: Key, modifiers: Modifiers) {
            self.events(vec![Ev::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }]);
        }

        fn text(&mut self) -> String {
            self.app().source.buf.text.clone()
        }

        // The cursor and the other end of the selection: what is before each.
        fn at(&mut self, head: &str, anchor: &str) {
            let id = source_id(self.app().source.path.as_ref().unwrap());
            let text = self.text();
            let i = |s: &str| CCursor::new(char_of(&text, text.find(s).unwrap() + s.len()));
            let range = CCursorRange { primary: i(head), secondary: i(anchor), h_pos: None };
            let mut s = egui::TextEdit::load_state(&self.g.ctx, id).unwrap_or_default();
            s.cursor.set_char_range(Some(range));
            s.store(&self.g.ctx, id);
            self.turn();
        }

        fn selected(&mut self) -> String {
            let id = source_id(self.app().source.path.as_ref().unwrap());
            let r = egui::TextEdit::load_state(&self.g.ctx, id).unwrap().cursor.char_range().unwrap();
            let [a, b] = r.sorted_cursors().map(|c| c.index.0);
            self.text().chars().skip(a).take(b - a).collect()
        }

        fn unsent(&mut self) -> bool {
            self.app().remote.as_ref().unwrap().typing.live.unsent().1 > 0 || self.app().source.typed.is_some()
        }
    }

    // Until all windows and the server have the same text, and nothing is on its way.
    fn same(t: &Team, all: &mut [&mut Window], id: u32) -> String {
        let start = Instant::now();
        loop {
            all.iter_mut().for_each(|w| drop(w.turn()));
            let there = t.state().host.text(id).to_string();
            if all.iter_mut().all(|w| !w.unsent() && w.text() == there) {
                return there;
            }
            assert!(start.elapsed() < Duration::from_secs(20), "server {there:?}, windows {:?}", all.iter_mut().map(|w| (w.text(), w.unsent())).collect::<Vec<_>>());
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn two_people_type_in_one_text_and_see_each_other() {
        let lines: String = (1..=300).map(|i| format!("int line{i};\n")).collect();
        let t = team(&lines);
        let (mut a, mut b) = (window("typing-a", &t, "ana", "main.c"), window("typing-b", &t, "ben", "main.c"));
        a.at("int line150", "int ");
        a.at("int line150", "line149;\nint ");
        a.app().source.follow = true;
        // it gets there smoothly
        (0..60).for_each(|_| drop(a.turn()));
        assert_eq!(a.selected(), "line150");
        let seen = |w: &mut Window| w.events(vec![]).into_iter().find(|t| t.0 == "149").map(|t| t.1.min.y);
        let before = seen(&mut a).unwrap();
        // above, and Enter is a line more there
        b.at("int line2;", "int line2;");
        b.types(" // čšž");
        b.key(Key::Enter, Modifiers::NONE);
        b.types("x");
        let text = same(&t, &mut [&mut a, &mut b], MAIN);
        assert!(text.contains("int line2; // čšž\nx\nint line3;"), "{}", &text[..80]);
        a.turn();
        assert_eq!(a.selected(), "line150");
        // the same line is in the same place, one number further
        let now = a.events(vec![]).into_iter().find(|t| t.0 == "150").unwrap().1.min.y;
        assert!((now - before).abs() < 1.0, "{before} {now}");
        // both see who is there, and where
        b.app().source.scroll_to = Some(150);
        a.wait_for("ben K.");
        b.wait_for("ana K.");
        let o = b.app().others_here();
        assert_eq!((o.len(), text.chars().skip(o[0].anchor).take(o[0].head - o[0].anchor).collect::<String>()), (1, "line150".into()));
        // the selection is typed over, and taken back: only one's own
        a.types("mine");
        b.types("y");
        same(&t, &mut [&mut a, &mut b], MAIN);
        a.key(Key::Z, Modifiers::COMMAND);
        let text = same(&t, &mut [&mut a, &mut b], MAIN);
        assert!(text.contains("int line150;") && text.contains("\nxy\n"));
        a.key(Key::Z, Modifiers::COMMAND | Modifiers::SHIFT);
        assert!(same(&t, &mut [&mut a, &mut b], MAIN).contains("int mine;"));
        // nothing to save, and nothing that asks
        assert!(a.app().source.dirty_files().is_empty() && !a.events(vec![]).iter().any(|t| t.0 == "Save"));
        // one goes to another file: the cursor goes too, what was typed there stays
        b.types("z");
        let other = b.app().cfg.dir.join("src/a.c");
        b.app().source.open(&other);
        b.until("the other one", |g| g.app.as_ref().unwrap().source.buf.text == "two\n" && g.app.as_ref().unwrap().source.buf.live);
        a.until("gone", |g| g.app.as_ref().unwrap().others_here().is_empty());
        b.until("sent", |g| g.app.as_ref().unwrap().remote.as_ref().unwrap().typing.live.unsent().1 == 0);
        let text = same(&t, &mut [&mut a], MAIN);
        assert!(text.contains("\nxyz\n"), "{}", &text[..80]);
    }

    // Every way the text changes, in three windows at once, with connections that break.
    #[test]
    fn all_windows_end_with_the_same_text_whatever_is_done_in_them() {
        let t = team("void f(void) {\n    int a = 1;\n    if (a) {\n        a++; // ž\n    }\n}\n");
        let mut all = [window("typing-1", &t, "ana", "main.c"), window("typing-2", &t, "ben", "main.c"), window("typing-3", &t, "cora", "main.c")];
        let mut r = StdRng::seed_from_u64(11);
        for i in 0..600 {
            let w = &mut all[r.random_range(0..3)];
            let id = source_id(w.app().source.path.as_ref().unwrap());
            let n = w.text().chars().count();
            let k = |key, modifiers| vec![Ev::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }];
            match r.random_range(0..16) {
                0..4 => w.types(["a", "{", "ž", "int ", "}", "\"", ";"][r.random_range(0..7)]),
                4 => w.key(Key::Enter, Modifiers::NONE),
                5 => w.key(Key::Backspace, Modifiers::NONE),
                6 => drop(w.events(vec![Ev::Paste("one\n\ttwo 🙂\r\nthree".into())])),
                7 => drop(w.events(vec![Ev::Cut])),
                8 => w.key(Key::Z, Modifiers::COMMAND),
                9 => w.key(Key::Z, Modifiers::COMMAND | Modifiers::SHIFT),
                10 => w.key(Key::Tab, if r.random() { Modifiers::NONE } else { Modifiers::SHIFT }),
                11 => {
                    let ctx = w.g.ctx.clone();
                    w.app().duplicate_lines(&ctx, r.random());
                }
                12 => drop(w.events(k(Key::Slash, Modifiers::COMMAND))),
                13..15 => {
                    // somewhere else, often with a selection
                    let mut s = egui::TextEdit::load_state(&w.g.ctx, id).unwrap_or_default();
                    let at = CCursor::new(r.random_range(0..=n));
                    let end = CCursor::new((at.index.0 + if r.random() { r.random_range(0..12) } else { 0 }).min(n));
                    s.cursor.set_char_range(Some(CCursorRange::two(at, end)));
                    s.store(&w.g.ctx, id);
                }
                _ => {}
            }
            if i % 90 == 40 {
                t.state().cuts += 1;
            }
            std::thread::sleep(Duration::from_millis(r.random_range(0..12)));
            if r.random_range(0..3) == 0 {
                all.iter_mut().for_each(|w| drop(w.turn()));
            }
        }
        let [a, b, c] = &mut all;
        let text = same(&t, &mut [a, b, c], MAIN);
        assert!(!text.contains('\r'));
        for w in &mut all {
            assert!(w.app().remote.as_ref().unwrap().typing.offers.is_empty() && w.app().message.is_none());
        }
        let edits = t.state().host.edits;
        assert!(edits > 30, "{edits}, {text}");
    }
}
