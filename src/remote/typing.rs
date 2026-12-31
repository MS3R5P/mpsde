// The editor and live typing: what is typed goes from the editor into the document of `live.rs`, and
// what others type comes back, without moving the cursor, the selection or what is on the screen.
// The document always wins: the editor shows it, and only adds what was typed since the last frame.

use crate::app::{self, App, Message, Where};
use crate::egui::{self, text::CCursor, text::CCursorRange};
use crate::panes::source_id;
use crate::remote::api::Uuid;
use crate::remote::branches::PullState;
use crate::remote::doc::{self, Place, Typed};
use crate::remote::line::Line;
use crate::remote::live::{Event, Live, Offer, Out};
use crate::remote::offers::{Kept, Look, Trying};
use crate::remote::store::Remote;
use crate::theme;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

// So many texts stay open after another one is looked at. A server takes 64.
const RECENT: usize = 8;
// Everything that reads a file sees what is typed after this long at the latest.
const STORE: Duration = Duration::from_millis(500);
// Text in the making (an accent, a Chinese word) is not touched for so long.
const COMPOSING: Duration = Duration::from_secs(5);
// What the server does not have after this long is written to the settings folder, and as often.
const KEEP: Duration = Duration::from_millis(600);
// A build or a version waits so long for the server to have what was typed.
const PATIENCE: Duration = Duration::from_secs(10);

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
    // the texts everything else has: their versions, and whether the file has \r\n
    kept: HashMap<Uuid, (u64, bool)>,
    // what did not get to the server, until the person decides
    pub offers: Vec<Offer>,
    // the window with them is open
    pub asked: bool,
    pub trying: Option<Trying>,
    pub look: Option<Look>,
    // the file for that and for what is not sent yet
    pub keep: Option<Kept>,
    // and the folder it is in
    pub kept_in: Option<PathBuf>,
    // since when something is not sent, and what the file has: the marks, and the offers' count
    unsent: Option<Instant>,
    written: ((u64, u64), u64),
    wrote: Instant,
    rev: u64,
}

// Something for when the server has all that was typed up to this mark.
pub struct Later {
    what: What,
    mark: u64,
    since: Instant,
}

enum What {
    Version,
    Delete(PathBuf),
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
    // which one of the theme's
    pub color: usize,
    // characters, as egui counts
    pub head: usize,
    pub anchor: usize,
}

// Everybody has a color of their own, as long as there are enough, and mostly always the same one.
fn colors<'a>(people: impl Iterator<Item = &'a str>) -> HashMap<&'a str, usize> {
    let n = theme::c().people.len();
    let mut out = HashMap::new();
    let mut used = vec![0; n];
    for p in people.collect::<std::collections::BTreeSet<_>>() {
        let first = p.bytes().fold(7usize, |h, b| h.wrapping_mul(31).wrapping_add(b as usize)) % n;
        let least = used.iter().min().copied().unwrap_or(0);
        let i = (0..n).map(|i| (first + i) % n).find(|i| used[*i] == least).unwrap_or(first);
        used[i] += 1;
        out.insert(p, i);
    }
    out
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
        Typing { live: Live::new(store.place().project, store.place().branch, Instant::now()), line, wanted: Vec::new(), shown: None, told: None, composing: None, stored: Instant::now(), kept: HashMap::new(), offers: Vec::new(), asked: false, trying: None, look: None, keep: None, kept_in: None, unsent: None, written: Default::default(), wrote: Instant::now(), rev: 0 }
    }

    fn is_composing(&self) -> bool {
        self.composing.is_some_and(|c| c.elapsed() < COMPOSING)
    }

    pub fn offers_changed(&mut self) {
        self.rev += 1;
    }

    // Does the server lack anything of what was typed here?
    pub fn has_unsent(&self) -> bool {
        let (last, stored) = self.live.marks();
        stored < last
    }

    // Why it does not have it yet, after waiting since then.
    pub fn late(&self, since: Instant) -> Option<String> {
        let gone = self.live.over().is_some() || self.live.away.is_some() && since.elapsed() > Duration::from_secs(3);
        if gone {
            return Some(format!("what you typed is not on the server yet, there is no connection: {}", self.live.why()));
        }
        (since.elapsed() > PATIENCE).then(|| "what you typed is not on the server yet: it does not answer".into())
    }

    // In the settings folder is what would be lost now. `all`: also what was typed just now.
    fn keep(&mut self, ctx: &egui::Context, now: Instant, all: bool) -> Result<(), String> {
        let Some(k) = &self.keep else { return Ok(()) };
        if !self.has_unsent() {
            self.unsent = None;
        } else if now.duration_since(*self.unsent.get_or_insert(now)) < KEEP && !all {
            ctx.request_repaint_after(KEEP);
            return Ok(());
        }
        let state = (if self.unsent.is_some() { self.live.marks() } else { (0, 0) }, self.rev);
        if state == self.written || now.duration_since(self.wrote) < KEEP && !all && self.unsent.is_some() {
            return Ok(());
        }
        let mut left = self.offers.clone();
        left.extend(self.live.kept("MPSDE was closed before the server had it"));
        k.write(&left)?;
        (self.written, self.wrote) = (state, now);
        Ok(())
    }

    pub fn keep_now(&mut self) -> Result<(), String> {
        self.keep(&egui::Context::default(), Instant::now(), true)
    }

    // How the connection is, for the status bar: in short, and more about it. `true`: not well.
    pub fn state(&self) -> (bool, String, String) {
        let (texts, letters) = self.live.unsent();
        let files = format!("{texts} file{}", if texts == 1 { "" } else { "s" });
        let left = match (self.has_unsent(), letters) {
            (false, _) => String::new(),
            (true, 0) => format!(", changes in {files} not sent"),
            (true, n) => format!(", {n} letter{} in {files} not sent", if n == 1 { "" } else { "s" }),
        };
        let kept = if self.has_unsent() { " What is not sent is kept on this PC and goes to the server when there is a connection." } else { "" };
        if let Some(why) = self.live.over() {
            return (true, format!("Server: not connected{left}"), format!("{why}. Click to try again.{kept}"));
        }
        if let Some(t) = self.live.away.filter(|t| t.elapsed().is_ok_and(|e| e > Duration::from_secs(2))) {
            let since = t.duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
            let ago = crate::git::ago(since);
            let ago = if ago == "now" { String::new() } else { format!(" for {ago}") };
            return (true, format!("Server: no connection{ago}{left}"), format!("{}. You can go on typing in the texts that are open. Click to try now.{kept}", self.live.why()));
        }
        let mut names: Vec<&str> = self.live.peers.iter().filter(|p| p.peer != self.live.me).map(|p| p.name.as_str()).collect();
        names.sort();
        names.dedup();
        let here = if names.is_empty() { "Nobody else is in the project now".into() } else { format!("In the project now: {}", names.join(", ")) };
        let slow = self.unsent.is_some_and(|u| u.elapsed() > Duration::from_secs(2));
        match self.live.is_in() {
            true if slow => (false, format!("Server: connected{left}"), here),
            true => (false, if names.is_empty() { "Server: connected".into() } else { format!("Server: connected, {} other{} here", names.len(), if names.len() == 1 { "" } else { "s" }) }, here),
            false => (false, "Server: connecting".into(), self.live.why().into()),
        }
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
        let t = &mut r.typing;
        let mut long = false;
        for (p, text) in std::mem::take(&mut self.source.left) {
            if let Some(id) = r.store.text(&p) {
                long |= t.live.typed(&id, &text, None, false) == Typed::TooLong;
            }
        }
        if !t.is_composing()
            && let Some(step) = self.source.typed.take()
            && let Some((id, p)) = t.shown.as_ref().map(|s| s.0.clone()).zip(self.source.path.as_deref())
        {
            let text = &self.source.buf.text;
            // a command may have changed many places: the cursor says nothing about them
            let cursor = egui::TextEdit::load_state(&self.ctx, source_id(p)).filter(|_| !step).and_then(|s| s.cursor.char_range()).map(|c| byte_of(text, c.primary.index.0));
            match t.live.typed(&id, text, cursor, step) {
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
        self.poll_offer();
        self.poll_later();
        self.keep_typing(false);
        if let Some(due) = self.remote.as_ref().and_then(|r| r.store.follow()) {
            ctx.request_repaint_after(due.saturating_duration_since(now));
        }
    }

    // `all`: MPSDE or the project is being closed.
    pub fn keep_typing(&mut self, all: bool) {
        let Some(r) = &mut self.remote else { return };
        if let Err(e) = r.typing.keep(&self.ctx, Instant::now(), all) {
            // said once, not with each letter
            r.typing.keep = None;
            self.cannot("What you type is not kept safe", format!("MPSDE keeps what the server does not have yet for the next start, but it cannot be written: {e}"));
        }
    }

    // Is there something typed that the server does not have?
    pub fn has_unsent(&mut self) -> bool {
        self.push_typing();
        self.remote.as_ref().is_some_and(|r| r.typing.has_unsent())
    }

    // What was put off until the server has everything that was typed before it.
    fn poll_later(&mut self) {
        let Some(r) = &mut self.remote else { return };
        let ready = |l: &Later, t: &Typing| if t.live.marks().1 >= l.mark { Some(Ok(())) } else { t.late(l.since).map(Err) };
        let mut now = Vec::new();
        for l in std::mem::take(&mut r.later) {
            match ready(&l, &r.typing) {
                None => r.later.push(l),
                Some(done) => now.push((l.what, done)),
            }
        }
        let said = r.version.as_ref().and_then(crate::remote::session::arrived);
        if said.is_some() {
            r.version = None;
        }
        for (what, done) in now {
            match (what, done) {
                (What::Version, Ok(())) => r.version = Some(r.store.make_version()),
                (What::Version, Err(why)) => self.status = format!("no version made: {why}"),
                (What::Delete(p), Ok(())) => return self.delete_path(&p),
                (What::Delete(p), Err(why)) => return self.cannot("Not deleted", format!("{}: {why}", p.display())),
            }
        }
        match said {
            None => {}
            Some(Ok(Ok((n, true)))) => self.status = format!("version {n} made"),
            Some(Ok(Ok((n, false)))) => self.status = format!("nothing has changed since version {n}"),
            Some(Ok(Err(e))) => self.status = format!("no version made: {e}"),
            Some(Err(e)) => self.status = format!("no version made: {e}"),
        }
    }

    fn put_off(&mut self, what: What) {
        self.push_typing();
        if let Some(r) = &mut self.remote {
            r.later.push(Later { what, mark: r.typing.live.marks().0, since: Instant::now() });
        }
        self.poll_later();
    }

    // Texts on a server are saved as they are typed. What Save does there is a version: a state that
    // one can come back to.
    pub fn make_version(&mut self) {
        let busy = self.remote.as_ref().is_none_or(|r| r.version.is_some() || r.later.iter().any(|l| matches!(l.what, What::Version)));
        if !busy {
            self.status = "making a version".into();
            self.put_off(What::Version);
        }
    }

    // What was typed in it goes first: it is in the versions then.
    pub fn delete_later(&mut self, p: &Path) {
        self.put_off(What::Delete(p.to_path_buf()));
    }

    fn live_event(&mut self, e: Event) {
        let Some(r) = &mut self.remote else { return };
        match e {
            Event::Files(seq, f) => r.store.heard_all(seq, f),
            Event::Changed(seq, c) => r.store.heard(seq, c),
            Event::Role(role) => {
                if r.store.set_role(role) {
                    self.status = format!("your role in this project is now {}", role.name().to_lowercase());
                }
            }
            Event::Name(n) => r.store.set_name(n),
            // a merge or a restore changed the texts, not somebody's typing
            Event::Version(n, why) if matches!(why.as_str(), "merge" | "restore") => self.status = format!("a {why} changed the project: version {n}"),
            Event::Version(..) => {}
            Event::Branches(b) => {
                if let Some(b) = b.iter().find(|b| b.id == r.store.goal.branch.id) {
                    r.store.set_branch(b);
                }
                r.branches = b;
                self.offers_of_deleted_branches();
            }
            Event::Pulls(p) => r.pulls = p,
            Event::Branch(b, deleted) => {
                r.store.set_branch(&b);
                let at = r.branches.iter().position(|x| x.id == b.id);
                match (at, deleted) {
                    (Some(i), true) => drop(r.branches.remove(i)),
                    (Some(i), false) => r.branches[i] = b,
                    // behind main, the newest first
                    (None, false) => r.branches.insert(r.branches.len().min(1), b),
                    (None, true) => {}
                }
            }
            Event::Pull(p) => {
                r.pulls.retain(|x| x.number != p.number);
                if p.state == PullState::Open {
                    r.pulls.insert(0, p);
                }
            }
            Event::Out(Out::Branch, why) if !r.store.goal.branch.main => {
                let text = format!("{why}. What is open here stays until you open something else. What you typed and the server does not have is kept, and offered to you in main.");
                self.message = Some(Message { title: "This branch is gone".into(), text, offer: Some(app::Offer::OpenMain) });
            }
            Event::Out(_, why) => self.message = Some(Message { title: "No longer connected to this project".into(), text: format!("{why}. What is open here stays until you close the project."), offer: None }),
            Event::Offer(o) => {
                r.typing.offers.push(o);
                r.typing.asked = true;
                r.typing.offers_changed();
            }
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
        if let Some(at) = r.typing.live.undo(&id, redo) {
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
            let colors = colors(t.live.peers.iter().filter(|p| p.peer != t.live.me).map(|p| p.username.as_str()));
            let one = |(peer, (head, anchor)): (&u32, &(Place, Place))| {
                let p = t.live.peers.iter().find(|p| p.peer == *peer)?;
                let (head, anchor) = (d.find(head)?, d.find(anchor)?);
                Some(Other { username: p.username.clone(), name: p.name.clone(), color: colors.get(p.username.as_str()).copied().unwrap_or(0), head: char_of(text, head), anchor: char_of(text, anchor) })
            };
            Some(x.cursors.iter().filter_map(one).collect())
        };
        all().unwrap_or_default()
    }

    // Files have another path now.
    pub(crate) fn files_moved(&mut self, moved: Vec<(PathBuf, PathBuf)>) {
        let moved: HashMap<PathBuf, PathBuf> = moved.into_iter().collect();
        let to = |p: &Path| moved.get(p).cloned().unwrap_or_else(|| p.to_path_buf());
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
        let all: HashMap<_, _> = t.live.texts.iter().filter_map(|(f, x)| x.doc.as_ref().map(|d| (f.clone(), (d.version, d.crlf)))).collect();
        if all != t.kept {
            self.store.set_live(t.live.texts.iter().filter_map(|(f, x)| x.doc.as_ref().map(|d| (f, d.text(), d.crlf))));
            t.kept = all;
        }
    }

    // Is the text in the editor another one than the one that was built? None: nothing was.
    pub fn is_newer(&self, text: &str) -> Option<bool> {
        self.store.is_built(&self.typing.shown.as_ref()?.0, text).map(|b| !b)
    }
}

#[cfg(test)]
pub mod tests {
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
        pub fn events(&mut self, events: Vec<Ev>) -> Vec<(String, egui::Rect)> {
            self.app().poll();
            draw(&mut self.g, events)
        }

        pub fn types(&mut self, text: &str) {
            self.events(vec![Ev::Text(text.into())]);
        }

        pub fn key(&mut self, key: Key, modifiers: Modifiers) {
            self.events(vec![Ev::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }]);
        }

        pub fn text(&mut self) -> String {
            self.app().source.buf.text.clone()
        }

        // The cursor and the other end of the selection: what is before each.
        pub fn at(&mut self, head: &str, anchor: &str) {
            let id = source_id(self.app().source.path.as_ref().unwrap());
            self.g.ctx.memory_mut(|m| m.request_focus(id));
            let text = self.text();
            let i = |s: &str| CCursor::new(char_of(&text, text.find(s).unwrap() + s.len()));
            let range = CCursorRange { primary: i(head), secondary: i(anchor), h_pos: None };
            let mut s = egui::TextEdit::load_state(&self.g.ctx, id).unwrap_or_default();
            s.cursor.set_char_range(Some(range));
            s.store(&self.g.ctx, id);
            self.turn();
        }

        pub fn selected(&mut self) -> String {
            let id = source_id(self.app().source.path.as_ref().unwrap());
            let r = egui::TextEdit::load_state(&self.g.ctx, id).unwrap().cursor.char_range().unwrap();
            let [a, b] = r.sorted_cursors().map(|c| c.index.0);
            self.text().chars().skip(a).take(b - a).collect()
        }

        pub fn unsent(&mut self) -> bool {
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
        // and never in the color of somebody else
        let all = colors(["ana", "ben", "cora", "dora", "emil", "filip"].into_iter());
        assert_eq!(all.values().collect::<std::collections::HashSet<_>>().len(), 6);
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

    // Here it has \n while it is open, and everything else sees the file as the server has it.
    #[test]
    fn a_file_with_long_line_ends_is_the_same_file_while_it_is_open() {
        let t = team("int a;\r\nint b;\r\n");
        let mut a = window("typing-crlf", &t, "ana", "main.c");
        assert_eq!(a.text(), "int a;\nint b;\n");
        a.at("int a;", "int a;");
        a.types(" // x");
        same(&t, &mut [&mut a], MAIN);
        assert_eq!(t.state().text("main.c").unwrap(), "int a; // x\r\nint b;\r\n");
        let p = a.app().cfg.dir.join("main.c");
        a.until("stored", |g| g.app.as_ref().unwrap().files.read(&p).unwrap() == b"int a; // x\r\nint b;\r\n");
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

    fn status(w: &mut Window) -> String {
        w.app().status.clone()
    }

    fn command_s(w: &mut Window) {
        w.g.dispatch(crate::settings::Action::Save);
        w.until("made", |g| !g.app.as_ref().unwrap().status.starts_with("making"));
    }

    #[test]
    fn a_build_and_a_version_have_what_was_typed_a_moment_before() {
        let t = team("one\n");
        let mut w = window("typing-build", &t, "ana", "main.c");
        w.build_with_a_yes();
        w.at("", "");
        w.turn();
        w.types("x");
        w.app().start_build();
        assert!(w.built(), "{}", status(&mut w));
        assert_eq!(w.on_disk("build/app.elf").unwrap(), "xone\ntwo\n");
        // it was built like this, until something is typed
        assert!(!w.turn().iter().any(|s| s.contains("Changed since the last build")));
        w.types("y");
        assert!(w.turn().iter().any(|s| s.contains("Changed since the last build")));
        w.key(Key::Backspace, Modifiers::NONE);
        assert!(!w.turn().iter().any(|s| s.contains("Changed since the last build")));
        w.types("z");
        command_s(&mut w);
        assert_eq!((status(&mut w).as_str(), t.state().text("main.c").unwrap().as_str()), ("version 1 made", "xzone\n"));
        command_s(&mut w);
        assert_eq!((status(&mut w).as_str(), t.state().versions.len()), ("nothing has changed since version 1", 1));
        // deleted for everyone, with what was typed
        let p = w.app().source.path.clone().unwrap();
        w.types("last");
        w.app().accept(crate::app::Offer::Delete(p));
        w.until("deleted", |g| g.app.as_ref().unwrap().source.path.is_none());
        w.until("there too", |_| t.state().paths() == ["motor.mpsde", "src/a.c"]);
        assert!(w.app().remote.as_ref().unwrap().typing.offers.is_empty());
    }

    #[test]
    fn without_a_connection_typing_goes_on_and_is_kept_for_the_next_start() {
        let t = team("one\ntwo\n");
        let mut w = window("typing-away", &t, "ana", "main.c");
        t.state().down = true;
        w.at("one", "one");
        w.types(" more");
        w.until("away", |g| g.app.as_ref().unwrap().remote.as_ref().unwrap().typing.live.away.is_some());
        assert!(!w.turn().iter().any(|s| s == "Unsaved" || s == "Save"));
        w.wait_for("Server: no connection, 5 letters in 1 file not sent");
        // a crash now would lose nothing
        let start = Instant::now();
        while std::fs::read_dir(w.dir.join("unsaved")).unwrap().flatten().all(|f| std::fs::read_to_string(f.path()).is_ok_and(|t| !t.contains("one more"))) {
            assert!(start.elapsed() < Duration::from_secs(5));
            w.turn();
        }
        // nothing is built or made a version of without it
        w.app().start_build();
        assert!(!w.built() && status(&mut w).contains("what you typed is not on the server yet"), "{}", status(&mut w));
        command_s(&mut w);
        assert!(status(&mut w).starts_with("no version made: what you typed"));
        // closing asks
        w.app().request = Some(crate::app::Request::Close);
        w.wait_for("Not everything you typed is on the server");
        assert!(w.turn().iter().any(|s| s.starts_with("5 letters in 1 file did not get there yet. What is missing is kept on this PC")));
        w.click_last("Stay");
        assert!(w.g.app.is_some() && !w.turn().iter().any(|s| s.starts_with("Not everything")));
        w.app().request = Some(crate::app::Request::Close);
        w.wait_for("Not everything you typed is on the server");
        w.click_last("Close all the same");
        w.turn();
        assert!(w.g.app.is_none());
        // somebody else goes on there meanwhile
        t.state().down = false;
        t.state().put("main.c", b"zero\none\ntwo!\n");
        w.open();
        w.wait_for("What you typed is not on the server");
        let all = w.turn();
        assert!(all.iter().any(|s| s == "+ one more") && all.iter().any(|s| s == "- one") && !all.iter().any(|s| s.contains("two!")), "{all:?}");
        w.click_last("Put it in");
        w.until("put in", |g| g.app.as_ref().unwrap().remote.as_ref().unwrap().typing.offers.is_empty());
        w.until("there", |_| t.state().text("main.c").unwrap() == "zero\none more\ntwo!\n");
        assert_eq!(same(&t, &mut [&mut w], MAIN), "zero\none more\ntwo!\n");
        // and nothing of it is left in the folder
        let kept = |w: &Window| std::fs::read_dir(w.dir.join("unsaved")).unwrap().flatten().filter(|f| f.path().extension().is_some_and(|e| e == "json")).count();
        let start = Instant::now();
        while kept(&w) > 0 {
            assert!(start.elapsed() < Duration::from_secs(5));
            w.turn();
        }
        // with a connection it closes without a word
        w.at("one", "one");
        w.types("q");
        w.app().request = Some(crate::app::Request::Close);
        w.until("closed", |g| g.app.is_none());
        assert_eq!(t.state().text("main.c").unwrap().matches('q').count(), 1);
    }

    #[test]
    fn text_of_a_deleted_file_is_offered_and_can_be_a_file_again() {
        let t = team("one\n");
        let mut w = window("typing-gone", &t, "ana", "main.c");
        t.state().down = true;
        w.at("one", "one");
        w.types(" more");
        w.until("away", |g| g.app.as_ref().unwrap().remote.as_ref().unwrap().typing.live.away.is_some());
        t.state().files.retain(|f| f.path != "main.c");
        t.state().down = false;
        w.wait_for("What you typed is not on the server");
        w.wait_for("The file is not in the project any more");
        w.click_last("Later");
        w.wait_for("1 text of yours not on the server");
        assert!(!w.turn().iter().any(|s| s == "Make the file again"));
        w.click_last("1 text of yours not on the server");
        w.wait_for("Make the file again");
        w.click_last("Make the file again");
        w.until("made", |g| g.app.as_ref().unwrap().remote.as_ref().unwrap().typing.offers.is_empty());
        assert_eq!(t.state().text("main.c").unwrap(), "one more\n");
        w.until("open", |g| g.app.as_ref().unwrap().source.buf.live);
        assert_eq!(w.text(), "one more\n");
    }

    #[test]
    fn a_contributor_sees_the_others_type_and_is_told_why_they_cannot() {
        let t = team("one\n");
        t.state().roles.insert("cora".into(), "contributor".into());
        let (mut a, mut c) = (window("typing-m", &t, "ana", "main.c"), window("typing-c", &t, "cora", "main.c"));
        a.at("one", "one");
        a.types("!");
        a.until("sent", |g| g.app.as_ref().unwrap().remote.as_ref().unwrap().typing.live.unsent() == (0, 0));
        c.until("seen", |g| g.app.as_ref().unwrap().source.buf.text == "one!\n");
        c.wait_for("ana K.");
        assert!(c.turn().iter().any(|s| s == "Read only"));
        c.types("x");
        assert!(c.app().message.take().is_some_and(|m| m.text.contains("contributor")));
        assert_eq!(same(&t, &mut [&mut a, &mut c], MAIN), "one!\n");
        // a version is for everyone
        command_s(&mut c);
        assert_eq!(status(&mut c), "version 1 made");
    }

    #[test]
    fn during_a_session_the_view_stays_and_others_go_on() {
        let t = team("one\n");
        let (mut a, mut b) = (window("typing-d1", &t, "ana", "main.c"), window("typing-d2", &t, "ben", "main.c"));
        a.build_with_a_yes();
        a.app().chain = Some(crate::app::Chain::Program);
        a.turn();
        b.at("one", "one");
        b.types("!");
        same(&t, &mut [&mut b], MAIN);
        for _ in 0..50 {
            a.turn();
            std::thread::sleep(Duration::from_millis(2));
        }
        a.types("x");
        assert!(a.text() == "one\n" && a.app().others_here().is_empty());
        a.app().chain = None;
        a.app().message = None;
        assert_eq!(same(&t, &mut [&mut a, &mut b], MAIN), "one!\n");
    }

    #[test]
    fn files_of_others_come_and_move_on_their_own() {
        let t = team("one\n");
        let mut w = window("typing-tree", &t, "ana", "src/a.c");
        let (old, new) = (w.app().cfg.dir.join("src/a.c"), w.app().cfg.dir.join("lib/a.c"));
        w.app().toggle_line_breakpoint(&old, 1);
        t.state().put("new.c", b"new\n");
        w.wait_for("new.c");
        t.state().files.iter_mut().find(|f| f.path == "src/a.c").unwrap().path = "lib/a.c".into();
        w.until("moved", |g| g.app.as_ref().unwrap().source.path.as_ref() == Some(&new));
        assert!(matches!(&w.app().breakpoints[0].at, Where::Line(f, 1) if *f == new));
        // it is the same text, and still open for typing
        w.g.ctx.memory_mut(|m| m.request_focus(source_id(&new)));
        w.turn();
        w.at("two", "two");
        w.types("!");
        w.until("typed", |_| t.state().text("lib/a.c").unwrap() == "two!\n");
        // what is typed is found at once, by everything that reads files
        w.until("read", |g| g.app.as_ref().unwrap().files.read(&new).unwrap() == b"two!\n");
    }

    // cargo test --release how_long_a_key_takes -- --ignored --nocapture
    #[test]
    #[ignore = "a measurement"]
    fn how_long_a_key_takes() {
        let lines: String = (0..5000).map(|i| format!("    if (value{i} > {i}) {{ PORTA |= 1 << (value{i} & 7); }} // line {i}\n")).collect();
        let t = team(&lines);
        let (mut a, mut b) = (window("typing-s1", &t, "ana", "main.c"), window("typing-s2", &t, "ben", "main.c"));
        let own = a.dir.join("own.c");
        std::fs::write(&own, &lines).unwrap();
        let middle = "value2500 > 2500";
        a.at(middle, middle);
        b.at("value10 > 10", "value10 > 10");
        let say = |what: &str, mut all: Vec<f64>| {
            all.sort_by(f64::total_cmp);
            println!("{what}: {:.1} ms, the slowest of 20 {:.1} ms", all[all.len() / 2], all[all.len() * 19 / 20]);
        };
        let took = |f: &mut dyn FnMut()| {
            let s = Instant::now();
            f();
            s.elapsed().as_secs_f64() * 1e3
        };
        say("nothing happens", (0..100).map(|_| took(&mut || drop(a.turn()))).collect());
        say("a key of one's own", (0..100).map(|_| took(&mut || a.types("x"))).collect());
        let (mut there, mut shown) = (Vec::new(), Vec::new());
        for _ in 0..100 {
            let n = a.text().len();
            let start = Instant::now();
            b.types("y");
            // the window is woken by the message, and draws
            while a.app().remote.as_ref().unwrap().typing.line.is_empty() {
                assert!(start.elapsed() < Duration::from_secs(5));
                std::thread::yield_now();
            }
            there.push(start.elapsed().as_secs_f64() * 1e3);
            while a.text().len() == n {
                shown.push(took(&mut || drop(a.turn())));
            }
            std::thread::sleep(Duration::from_millis(40));
            b.turn();
        }
        say("a key of somebody else, until it is here", there);
        say("a key of somebody else, to show it", shown);
        a.app().poll();
        say("only taking the changes in", (0..100).map(|_| {
            b.types("z");
            std::thread::sleep(Duration::from_millis(60));
            b.turn();
            std::thread::sleep(Duration::from_millis(5));
            let r = took(&mut || a.app().poll_live());
            a.turn();
            r
        }).collect());
        // the same in a file on this PC
        t.state().down = true;
        a.app().remote = None;
        a.app().files = Default::default();
        a.app().source = Default::default();
        a.app().source.open(&own);
        a.turn();
        a.at(middle, middle);
        say("a key in a local file", (0..100).map(|_| took(&mut || a.types("x"))).collect());
        assert!(a.app().source.buf.text.contains("xxxx"));
    }
}
