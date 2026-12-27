// Live editing (API.md 9): which texts are open in this window, what was typed in them that the
// server does not have yet, who else is there, and what to do when the connection breaks. Nothing
// here waits or has a clock: line.rs carries the messages, and the window calls `poll` with the time.
//
// What was typed stays "unsent" until the server says that it has stored it. As long as there is
// something unsent, `clean` and `log` keep what the text is without it: whatever goes wrong, the
// person can get their own text back as an `Offer`, and it can be put in again without doubling it.

use crate::remote::api::{FileKind, Role, Sha, Uuid};
use crate::remote::branches::{Branch, Pull, clean_branches};
use crate::remote::client::{Trouble, plain};
use crate::remote::doc::{self, Doc, Place, Typed};
use data_encoding::BASE64;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, VecDeque};
use std::time::{Duration, Instant, SystemTime};

// edits of one text are this far apart: the first key goes at once, what follows is collected
const COLLECT: Duration = Duration::from_millis(50);
const CURSOR: Duration = Duration::from_millis(60);
// for an answer to hello, join and text.open
const PATIENCE: Duration = Duration::from_secs(30);
// the server is busy: so much later once more, and so often at most when it says that it failed
const AGAIN: Duration = Duration::from_secs(1);
const TRIES: u32 = 5;
const EDIT_SIZE: usize = 2 * 1024 * 1024;
const VECTOR_SIZE: usize = 64 * 1024;

// What the connection says.
#[derive(PartialEq, Debug)]
pub enum Got {
    Up,
    Text(String),
    Binary(Vec<u8>),
    // it could not be made
    Failed(Trouble),
    // it was closed, 1006 when it just broke
    Closed(u16, String),
}

// What the connection is to do.
#[derive(Debug, PartialEq)]
pub enum Give {
    Connect,
    Text(String),
    Binary(Vec<u8>),
    Close,
}

// ---- what the window hears of

#[derive(Debug)]
pub enum Event {
    // all files, after something was missed, and what changed in them: with the list's number
    Files(u64, Vec<LiveFile>),
    Changed(u64, Vec<Change>),
    Role(Role),
    Name(String),
    // another state of the branch became a version: its number, and why
    Version(u64, String),
    // all branches of the project, and its open pull requests
    Branches(Vec<Branch>),
    Pulls(Vec<Pull>),
    // one of them is new or another one than before; true: it was deleted
    Branch(Branch, bool),
    Pull(Pull),
    // no longer in the project, or not let in any more
    Out(Out, String),
    Offer(Offer),
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Out {
    // only the branch is gone
    Branch,
    Project,
}

// A file as the live list has it. Only what is not a text has its SHA-256 here.
#[derive(Deserialize, Clone, PartialEq, Debug)]
pub struct LiveFile {
    pub id: Uuid,
    pub path: String,
    pub kind: FileKind,
    pub rev: u64,
    pub sha256: Option<Sha>,
    #[serde(default)]
    pub line_ends: Option<String>,
}

#[derive(Deserialize, Clone, PartialEq, Debug)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Change {
    Add { file: LiveFile },
    Move { id: Uuid, path: String },
    Remove { id: Uuid },
    #[serde(rename = "change")]
    New { file: LiveFile },
    FolderAdd { path: String },
    FolderRemove { path: String },
    #[serde(other)]
    Other,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Peer {
    pub peer: u32,
    pub username: String,
    pub name: String,
}

// Somebody's own text that did not get to the server. It is offered until they decide.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct Offer {
    pub file: String,
    pub path: String,
    // why it is offered: a sentence
    pub why: String,
    pub when: SystemTime,
    pub mine: String,
    // the text without what was typed here. Several, when the connection broke before the server
    // said how much of it had arrived.
    pub bases: Vec<String>,
}

impl Offer {
    // The file's text of now with what was typed here put in. The document it was typed in is of no
    // use for that: what the server refused has the same numbers there as what was typed since then.
    pub fn onto(&self, now: &str) -> String {
        let Some(first) = self.bases.first().filter(|_| now != self.mine) else { return now.into() };
        // what may have arrived counts as arrived only when all of it is there: rather twice than lost
        let far = doc::distance(first, now);
        let base = self.bases.iter().rfind(|b| doc::distance(first, b) + doc::distance(b, now) <= far).unwrap_or(first);
        doc::merged(base, &self.mine, now)
    }
}

// ---- one text

#[derive(Clone, Copy, PartialEq, Debug)]
enum Channel {
    Closed,
    Asked(u32, Instant),
    On(u32),
}

// `text.opened`, until the STATE that follows it is here.
struct Opened {
    epoch: u32,
    write: bool,
    crlf: bool,
    vector: Vec<u8>,
    old: Old,
}

enum Old {
    Same,
    // what the server had of the history it dropped
    Had(Vec<u8>),
    Gone,
}

// One's own updates that are not acknowledged. The number tells which was typed first in the window.
type Typing = (u64, Vec<u8>);

#[derive(Default)]
struct Unsent {
    clean: Vec<u8>,
    log: Vec<Vec<u8>>,
    // on their way: an EDIT's `n`, and what is in it
    flying: VecDeque<(u32, Vec<Typing>)>,
    waiting: Vec<Typing>,
    // how many of those may have arrived all the same: one of these numbers
    perhaps: Vec<usize>,
    letters: usize,
}

impl Unsent {
    fn any(&self) -> bool {
        !self.flying.is_empty() || !self.waiting.is_empty()
    }

    fn first(&self) -> Option<u64> {
        self.flying.iter().flat_map(|f| &f.1).chain(&self.waiting).next().map(|w| w.0)
    }

    // What the server acknowledged is part of the text without the rest.
    fn stored(&mut self, n: u32) {
        while let Some(f) = self.flying.pop_front_if(|f| f.0 <= n) {
            self.log.extend(f.1.into_iter().map(|w| w.1));
        }
        if !self.any() {
            *self = Unsent::default();
        }
    }

    // Nobody knows whether what was on its way has arrived.
    fn landed(&mut self) {
        let mut n = 0;
        for f in &self.flying {
            n += f.1.len();
            self.perhaps.push(n);
        }
        let waiting = std::mem::take(&mut self.waiting);
        self.waiting = self.flying.drain(..).flat_map(|f| f.1).chain(waiting).collect();
    }

    // The text without it, and with as much of it as may have arrived.
    fn bases(&self) -> Vec<String> {
        let Ok(mut d) = Doc::new(1, &self.clean) else { return vec![String::new()] };
        self.log.iter().for_each(|u| drop(d.apply(u)));
        let mut out = vec![d.text().to_string()];
        for (i, w) in self.flying.iter().flat_map(|f| &f.1).chain(&self.waiting).enumerate().take(self.perhaps.iter().max().copied().unwrap_or(0)) {
            let _ = d.apply(&w.1);
            if self.perhaps.contains(&(i + 1)) {
                out.push(d.text().into());
            }
        }
        out
    }
}

// Edits of a history the server has dropped. It puts them in, once, whoever asks again.
struct Carry {
    id: Uuid,
    mark: u64,
    epoch: u32,
    update: Vec<u8>,
    offer: Offer,
}

pub struct Text {
    // where it is in the project, to name it
    pub path: String,
    // None: it was not here yet
    pub doc: Option<Doc>,
    pub epoch: Option<u32>,
    channel: Channel,
    opened: Option<Opened>,
    // the number of the last EDIT in this channel, and when any was sent
    n: u32,
    sent: Option<Instant>,
    unsent: Unsent,
    carries: Vec<Carry>,
    write: bool,
    // the others' cursors by peer: where they are, and the other end of what they selected
    pub cursors: BTreeMap<u32, (Place, Place)>,
    // one's own, and whether the server has it
    mine: Option<(Place, Place)>,
    told: bool,
    told_at: Option<Instant>,
    // the window shows it, or did a moment ago
    wanted: bool,
    // the server does not open it: why
    pub wrong: Option<String>,
    // how often it had to be started again in this connection
    again: u32,
    // how often the server failed to open it, and when it is asked again
    failed: u32,
    due: Option<Instant>,
}

impl Text {
    fn new(path: &str) -> Text {
        Text { path: path.into(), doc: None, epoch: None, channel: Channel::Closed, opened: None, n: 0, sent: None, unsent: Unsent::default(), carries: Vec::new(), write: false, cursors: BTreeMap::new(), mine: None, told: true, told_at: None, wanted: true, wrong: None, again: 0, failed: 0, due: None }
    }

    pub fn has_unsent(&self) -> bool {
        self.unsent.any() || !self.carries.is_empty()
    }

    fn offer(&self, file: &Uuid, why: &str) -> Option<Offer> {
        let d = self.doc.as_ref().filter(|_| self.unsent.any())?;
        Some(Offer { file: file.to_string(), path: self.path.clone(), why: why.into(), when: SystemTime::now(), mine: d.text().into(), bases: self.unsent.bases() })
    }

    // All that did not get to the server.
    fn all_offers(&mut self, file: &Uuid, why: &str) -> Vec<Event> {
        let last = self.offer(file, why);
        self.carries.drain(..).map(|c| c.offer).chain(last).map(Event::Offer).collect()
    }

    // Without a channel, until it is opened again.
    fn off(&mut self) {
        self.channel = Channel::Closed;
        self.opened = None;
        self.cursors.clear();
        self.told = self.mine.is_none();
        self.unsent.landed();
    }

    fn forget(&mut self) {
        self.off();
        (self.doc, self.epoch, self.mine, self.told) = (None, None, None, true);
        self.unsent = Unsent::default();
    }
}

// ---- the window's part

#[derive(PartialEq, Debug)]
enum Stage {
    // no connection: when the next try is
    Away(Instant),
    Connecting,
    Hello(Instant),
    Join(Instant),
    // the server was busy: when it is asked again
    Later(Instant),
    In,
    // it is not tried again
    Over,
}

pub struct Live {
    pub project: Uuid,
    pub branch: Uuid,
    window: Uuid,
    // what the server calls this window
    client: Option<u64>,
    stage: Stage,
    // since when there is no connection, and why
    pub away: Option<SystemTime>,
    why: String,
    tries: u32,
    // how often it could not let this window in, in this connection
    failed: u32,
    // closed for a message the server did not understand
    broke: u32,
    next: u32,
    seq: Option<u64>,
    write: bool,
    pub peers: Vec<Peer>,
    pub me: u32,
    pub texts: BTreeMap<Uuid, Text>,
    // numbers for what is typed, over all texts
    mark: u64,
    // so that not all windows come back at the same moment
    chance: u64,
    out: Vec<Give>,
    events: Vec<Event>,
}

const REFUSED: &str = "The server did not take what you typed";

impl Live {
    pub fn new(project: Uuid, branch: Uuid, now: Instant) -> Live {
        Live { project, branch, window: Uuid::random(), client: None, stage: Stage::Away(now), away: None, why: "it is just being connected".into(), tries: 0, failed: 0, broke: 0, next: 0, seq: None, write: false, peers: Vec::new(), me: 0, texts: BTreeMap::new(), mark: 0, chance: rand::random(), out: Vec::new(), events: Vec::new() }
    }

    pub fn is_in(&self) -> bool {
        self.stage == Stage::In
    }

    // It is not tried again on its own: why.
    pub fn over(&self) -> Option<&str> {
        (self.stage == Stage::Over).then_some(self.why.as_str())
    }

    pub fn why(&self) -> &str {
        &self.why
    }

    pub fn events(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.events)
    }

    pub fn take_out(&mut self) -> Vec<Give> {
        std::mem::take(&mut self.out)
    }

    // How many texts have something the server lacks, and how many letters that is.
    pub fn unsent(&self) -> (usize, usize) {
        let all = self.texts.values().filter(|t| t.has_unsent());
        all.fold((0, 0), |(n, l), t| (n + 1, l + t.unsent.letters))
    }

    // The number of the last thing typed, and up to which one the server has everything.
    pub fn marks(&self) -> (u64, u64) {
        let open = self.texts.values().flat_map(|t| t.carries.iter().map(|c| c.mark).chain(t.unsent.first())).min();
        (self.mark, open.map_or(self.mark, |m| m - 1))
    }

    // Why nothing can be typed into this text.
    pub fn no_typing(&self, file: &Uuid) -> Option<String> {
        if self.stage == Stage::Over {
            return Some(self.why.clone());
        }
        match self.texts.get(file) {
            Some(Text { wrong: Some(e), .. }) => Some(e.clone()),
            Some(t) if t.doc.is_some() => (!t.write).then(|| "You can only read this text".into()),
            _ if self.away.is_some() || !self.is_in() => Some(format!("There is no connection to the server: {}. This text was not open before, so it cannot be changed now", self.why)),
            _ => Some("This text is still on its way from the server".into()),
        }
    }

    // What the unsent texts would be offered as, to keep them for the next start.
    pub fn kept(&self, why: &str) -> Vec<Offer> {
        self.texts.iter().flat_map(|(f, t)| t.carries.iter().map(|c| c.offer.clone()).chain(t.offer(f, why))).collect()
    }

    // ---- typing

    // The texts the window needs, the one it shows first.
    pub fn want(&mut self, files: &[(Uuid, String)], now: Instant) {
        for t in self.texts.values_mut() {
            t.wanted = false;
        }
        for (f, path) in files {
            let t = self.texts.entry(f.clone()).or_insert_with(|| Text::new(path));
            t.wanted = true;
            if t.path != *path {
                t.path = path.clone();
            }
        }
        // what is not looked at any more goes when the server has all of it
        let done: Vec<Uuid> = self.texts.iter().filter(|(_, t)| !t.wanted && !t.has_unsent()).map(|(f, _)| f.clone()).collect();
        for f in done {
            self.close(&f);
            self.texts.remove(&f);
        }
        self.open_all(now);
    }

    // The editor has this text now. `step`: a command did it, which is undone on its own.
    pub fn typed(&mut self, file: &Uuid, new: &str, cursor: Option<usize>, step: bool) -> Typed {
        self.change(file, |d| {
            if step {
                d.step();
            }
            let r = d.typed(new, cursor);
            if step {
                d.step();
            }
            r
        })
        .unwrap_or(Typed::Nothing)
    }

    // Put in what did not get to the server. False: the text is not here, or too long then.
    pub fn put_in(&mut self, file: &Uuid, o: &Offer) -> bool {
        let Some(t) = self.texts.get(file) else { return false };
        let Some(new) = t.doc.as_ref().map(|d| o.onto(d.text())) else { return false };
        let done = self.change(file, |d| {
            d.step();
            let r = d.take_in(&new);
            d.step();
            r
        });
        done == Some(Typed::Taken)
    }

    // Where that was.
    pub fn undo(&mut self, file: &Uuid, redo: bool) -> Option<usize> {
        self.change(file, |d| d.undo(redo)).flatten()
    }

    fn change<R>(&mut self, file: &Uuid, f: impl FnOnce(&mut Doc) -> R) -> Option<R> {
        let t = self.texts.get_mut(file)?;
        let d = t.doc.as_mut()?;
        let first = !t.unsent.any();
        if first {
            t.unsent.clean = d.state();
        }
        let before = d.letters;
        let r = f(d);
        t.unsent.letters += d.letters - before;
        for u in d.take_out() {
            self.mark += 1;
            t.unsent.waiting.push((self.mark, u));
        }
        if !t.unsent.any() {
            t.unsent = Unsent::default();
        }
        Some(r)
    }

    // One's cursor in the text and the other end of the selection, as bytes. None: it is not there.
    pub fn cursor(&mut self, file: &Uuid, at: Option<(usize, usize)>) {
        let Some(t) = self.texts.get_mut(file) else { return };
        let new = at.and_then(|(head, anchor)| {
            let d = t.doc.as_ref()?;
            Some((d.place(head, true)?, d.place(anchor, true)?))
        });
        if new != t.mine {
            t.mine = new;
            t.told = false;
        }
    }

    pub fn has_cursor(&self, file: &Uuid) -> bool {
        self.texts.get(file).is_some_and(|t| t.mine.is_some())
    }

    // Try it now, also after it was given up.
    pub fn try_again(&mut self, now: Instant) {
        if matches!(self.stage, Stage::Away(_) | Stage::Over) {
            self.stage = Stage::Away(now);
            (self.tries, self.broke) = (0, 0);
        }
    }

    // ---- the connection

    fn say(&mut self, v: Value) {
        self.out.push(Give::Text(v.to_string()));
    }

    fn binary(&mut self, kind: u8, ch: u32, parts: &[&[u8]]) {
        let mut m = vec![kind];
        m.extend(ch.to_be_bytes());
        parts.iter().for_each(|p| m.extend_from_slice(p));
        self.out.push(Give::Binary(m));
    }

    // Do what is due. When it has to be called again at the latest.
    pub fn poll(&mut self, now: Instant) -> Option<Instant> {
        match self.stage {
            Stage::Away(at) if now >= at => {
                self.stage = Stage::Connecting;
                self.out.push(Give::Connect);
            }
            Stage::Later(at) if now >= at => self.join(now),
            Stage::Away(at) | Stage::Later(at) => return Some(at),
            Stage::Hello(until) | Stage::Join(until) if now >= until => self.lost("the server does not answer".into(), now),
            Stage::In => {
                if self.texts.values().any(|t| matches!(t.channel, Channel::Asked(_, until) if now >= until)) {
                    self.lost("the server does not answer".into(), now);
                    return None;
                }
                self.open_all(now);
                let files: Vec<Uuid> = self.texts.keys().cloned().collect();
                return files.iter().filter_map(|f| self.send(f, now)).min();
            }
            _ => {}
        }
        None
    }

    // The edits and the cursor of one text, when it is time.
    fn send(&mut self, file: &Uuid, now: Instant) -> Option<Instant> {
        let t = self.texts.get_mut(file)?;
        let Channel::On(ch) = t.channel else { return t.due };
        if !t.write && t.unsent.any() {
            self.start_again(file, &format!("{REFUSED}: you may only read this text now"), now);
            return None;
        }
        if !t.unsent.waiting.is_empty() {
            if let Some(due) = t.sent.map(|s| s + COLLECT).filter(|d| now < *d) {
                return Some(due);
            }
            let all: Vec<&[u8]> = t.unsent.waiting.iter().map(|w| w.1.as_slice()).collect();
            match doc::joined(&all) {
                Ok(u) if u.len() <= EDIT_SIZE => {
                    t.sent = Some(now);
                    t.n += 1;
                    let n = t.n;
                    t.unsent.flying.push_back((n, std::mem::take(&mut t.unsent.waiting)));
                    self.binary(1, ch, &[&n.to_be_bytes(), &u]);
                }
                Ok(_) => {
                    self.start_again(file, &format!("{REFUSED}: it is too much at once"), now);
                    return None;
                }
                Err(e) => {
                    self.start_again(file, &format!("{REFUSED}: {e}"), now);
                    return None;
                }
            }
        }
        let t = self.texts.get_mut(file)?;
        if t.told {
            return None;
        }
        if let Some(due) = t.told_at.map(|a| a + CURSOR).filter(|d| now < *d) {
            return Some(due);
        }
        (t.told, t.told_at) = (true, Some(now));
        let (head, anchor) = t.mine.as_ref().map_or((Value::Null, Value::Null), |(h, a)| (h.json(), a.json()));
        self.say(json!({ "type": "cursor", "ch": ch, "head": head, "anchor": anchor }));
        None
    }

    fn open_all(&mut self, now: Instant) {
        if !self.is_in() {
            return;
        }
        let closed: Vec<Uuid> = self.texts.iter().filter(|(_, t)| t.channel == Channel::Closed && t.wrong.is_none() && t.due.is_none_or(|d| now >= d)).map(|(f, _)| f.clone()).collect();
        for f in closed {
            self.open(&f, now);
        }
    }

    fn open(&mut self, file: &Uuid, now: Instant) {
        let Some(t) = self.texts.get_mut(file) else { return };
        let mut vector = t.doc.as_ref().map(Doc::vector);
        if vector.as_ref().is_some_and(|v| v.len() > VECTOR_SIZE) {
            if let Some(o) = t.offer(file, "Too many people have typed in this text while you were away") {
                self.events.push(Event::Offer(o));
            }
            t.forget();
            vector = None;
        }
        self.next += 1;
        t.channel = Channel::Asked(self.next, now + PATIENCE);
        (t.n, t.opened, t.due) = (0, None, None);
        let m = json!({ "type": "text.open", "ch": self.next, "file": file.to_string(), "epoch": t.epoch, "sv": vector.map(|v| BASE64.encode(&v)) });
        self.say(m);
    }

    fn close(&mut self, file: &Uuid) {
        let Some(t) = self.texts.get_mut(file) else { return };
        if let Channel::Asked(ch, _) | Channel::On(ch) = t.channel {
            t.off();
            if self.is_in() {
                self.say(json!({ "type": "text.close", "ch": ch }));
            }
        }
    }

    // The document cannot be used any more. What was typed in it is offered, and the server's text
    // comes anew.
    fn start_again(&mut self, file: &Uuid, why: &str, now: Instant) {
        self.close(file);
        let Some(t) = self.texts.get_mut(file) else { return };
        if let Some(o) = t.offer(file, why) {
            self.events.push(Event::Offer(o));
        }
        t.forget();
        if self.is_in() {
            self.open(file, now);
        }
    }

    // The same because of what the server sent: not for ever.
    fn damaged(&mut self, file: &Uuid, why: &str, now: Instant) {
        self.start_again(file, why, now);
        let Some(t) = self.texts.get_mut(file) else { return };
        t.again += 1;
        if t.again > 3 {
            t.wrong = Some("What the server sends of this text cannot be used. Close the project and open it again".into());
            self.close(file);
        }
    }

    fn off(&mut self, why: String) {
        self.texts.values_mut().for_each(Text::off);
        self.peers.clear();
        self.away.get_or_insert_with(SystemTime::now);
        self.why = why;
    }

    // There is no connection, for now.
    fn lost(&mut self, why: String, now: Instant) {
        self.out.push(Give::Close);
        self.off(why);
        self.failed = 0;
        let wait = [1, 2, 4, 8].get(self.tries as usize).copied().unwrap_or(15);
        self.tries += 1;
        self.stage = Stage::Away(now + Duration::from_secs(wait) + Duration::from_millis(self.chance % 1000));
    }

    // It is not tried again on its own.
    fn end(&mut self, why: String) {
        self.out.push(Give::Close);
        self.off(why);
        self.stage = Stage::Over;
    }

    // Not let in any more. What did not get there is offered.
    fn out_of(&mut self, out: Out, why: String) {
        self.end(why.clone());
        for (f, t) in &mut self.texts {
            self.events.extend(t.all_offers(f, &why));
            t.unsent = Unsent::default();
        }
        self.events.push(Event::Out(out, why));
    }

    pub fn got(&mut self, m: Got, now: Instant) {
        match m {
            Got::Up => {
                self.stage = Stage::Hello(now + PATIENCE);
                let client = format!("mpsde {} {}", env!("CARGO_PKG_VERSION"), std::env::consts::OS);
                self.say(json!({ "type": "hello", "window": self.window.to_string(), "client": client }));
            }
            // what comes late from a connection that was given up
            _ if matches!(self.stage, Stage::Away(_) | Stage::Over) => {}
            Got::Failed(t) => match t {
                Trouble::Pat | Trouble::Version(_) => self.end(t.to_string()),
                Trouble::Refused(ref r) if matches!(r.status, 400 | 403) => self.end(t.to_string()),
                t => self.lost(t.to_string(), now),
            },
            Got::Closed(code, reason) => {
                let reason = plain(&reason, 200);
                match code {
                    4400 if self.broke > 0 => self.end(format!("The server does not understand this MPSDE: {reason}")),
                    4400 => {
                        self.broke += 1;
                        self.lost(format!("the server did not understand a message: {reason}"), now);
                    }
                    4401 => self.end(Trouble::Pat.to_string()),
                    4409 => self.end("This window is connected a second time".into()),
                    1000 => self.end("The server has ended the connection".into()),
                    1001 => self.lost("the server is being restarted".into(), now),
                    1006 if !reason.is_empty() => self.lost(reason, now),
                    1006 => self.lost("the connection broke".into(), now),
                    _ => self.lost(format!("the server closed it ({code})"), now),
                }
            }
            Got::Text(t) => {
                if let Ok(v) = serde_json::from_str::<Value>(&t) {
                    self.message(&v, now);
                }
            }
            Got::Binary(b) => self.update(&b, now),
        }
    }

    // ---- messages

    fn message(&mut self, v: &Value, now: Instant) {
        let text = |k: &str| v[k].as_str().unwrap_or("");
        match text("type") {
            "welcome" => self.welcome(v, now),
            "joined" => self.joined(v, now),
            "left" => {
                let out = if text("reason") == "branch_deleted" { Out::Branch } else { Out::Project };
                let why = match text("reason") {
                    "asked" => return,
                    "reload" => {
                        self.texts.values_mut().for_each(Text::off);
                        return self.join(now);
                    }
                    "archived" => "The project was archived: nobody works in it any more",
                    "branch_deleted" => "The branch was deleted",
                    _ => "You are no longer in this project",
                };
                self.out_of(out, why.into());
            }
            "tree" => {
                let Some(seq) = v["seq"].as_u64() else { return };
                match self.seq {
                    // it was in the list already
                    Some(had) if seq <= had => {}
                    Some(had) if seq == had + 1 => {
                        self.seq = Some(seq);
                        let changes: Vec<Change> = v["changes"].as_array().into_iter().flatten().map(|c| Change::deserialize(c).unwrap_or(Change::Other)).collect();
                        self.line_ends(changes.iter().filter_map(|c| if let Change::New { file } = c { Some(file) } else { None }));
                        self.events.push(Event::Changed(seq, changes));
                    }
                    // something was missed: all of it again
                    _ => {
                        self.seq = None;
                        self.texts.values_mut().for_each(Text::off);
                        self.join(now);
                    }
                }
            }
            "version" => self.events.push(Event::Version(v["version"]["number"].as_u64().unwrap_or(0), plain(v["version"]["reason"].as_str().unwrap_or(""), 30))),
            "branch" => {
                if let Ok(b) = Branch::deserialize(&v["branch"]) {
                    self.events.extend(clean_branches(vec![b]).pop().map(|b| Event::Branch(b, v["deleted"] == true)));
                }
            }
            "pull" => {
                if let Ok(p) = Pull::deserialize(&v["pull"]) {
                    self.events.push(Event::Pull(p.clean()));
                }
            }
            "peers" => self.set_peers(&v["peers"]),
            "role" => {
                self.set_role(v);
                let write = self.write;
                self.texts.values_mut().for_each(|t| t.write = write);
            }
            "project" => self.events.push(Event::Name(plain(v["project"]["name"].as_str().unwrap_or(""), 80))),
            "error" => self.error(v, now),
            "text.opened" => self.opened(v, now),
            "text.closed" => self.closed(v, now),
            "text.carried" => self.carried(v),
            "cursor" => {
                let (Some(f), Some(peer)) = (self.of(v), v["peer"].as_u64()) else { return };
                let Some(t) = self.texts.get_mut(&f).filter(|_| peer != self.me as u64 && peer <= u32::MAX as u64) else { return };
                match Place::read(&v["head"]).zip(Place::read(&v["anchor"])) {
                    // nobody has thousands of others in one text
                    Some(at) if t.cursors.len() < 1000 => drop(t.cursors.insert(peer as u32, at)),
                    _ => drop(t.cursors.remove(&(peer as u32))),
                }
            }
            _ => {}
        }
    }

    // They can become others while a text is open.
    fn line_ends<'a>(&mut self, files: impl Iterator<Item = &'a LiveFile>) {
        for f in files {
            if let Some((d, ends)) = self.texts.get_mut(&f.id).and_then(|t| t.doc.as_mut()).zip(f.line_ends.as_ref()) {
                d.crlf = ends == "crlf";
            }
        }
    }

    // The text of an open channel.
    fn of(&self, v: &Value) -> Option<Uuid> {
        self.channel(v["ch"].as_u64()?.try_into().ok()?)
    }

    fn channel(&self, ch: u32) -> Option<Uuid> {
        self.texts.iter().find(|(_, t)| matches!(t.channel, Channel::Asked(c, _) | Channel::On(c) if c == ch)).map(|(f, _)| f.clone())
    }

    fn welcome(&mut self, v: &Value, now: Instant) {
        if !matches!(self.stage, Stage::Hello(_)) {
            return;
        }
        let Some(client) = v["client_id"].as_u64().filter(|c| (1..1 << 53).contains(c)) else {
            return self.lost("the server's greeting cannot be used".into(), now);
        };
        self.me = v["peer"].as_u64().unwrap_or(0) as u32;
        if self.client.is_some_and(|c| c != client) {
            // the documents are somebody else's now
            for (f, t) in &mut self.texts {
                let why = "The server does not know this window any more";
                self.events.extend(t.all_offers(f, why));
                t.forget();
            }
        }
        self.client = Some(client);
        // text.open counts up in a connection, and a new one starts anew
        self.next = 0;
        self.join(now);
    }

    fn join(&mut self, now: Instant) {
        self.stage = Stage::Join(now + PATIENCE);
        self.say(json!({ "type": "join", "project": self.project.to_string(), "branch": self.branch.to_string(), "seen": self.seq }));
    }

    fn joined(&mut self, v: &Value, now: Instant) {
        if !matches!(self.stage, Stage::Join(_)) {
            return;
        }
        let files = match &v["files"] {
            Value::Null => None,
            f => match Vec::<LiveFile>::deserialize(f) {
                Ok(f) => Some(f),
                Err(e) => return self.lost(format!("the server's list of files cannot be used: {}", plain(&e.to_string(), 200)), now),
            },
        };
        let Some(seq) = v["seq"].as_u64() else { return self.lost("the server's answer cannot be used".into(), now) };
        self.stage = Stage::In;
        (self.seq, self.tries, self.failed, self.away) = (Some(seq), 0, 0, None);
        self.why.clear();
        self.set_role(v);
        self.set_peers(&v["peers"]);
        if let Some(n) = v["project"]["name"].as_str() {
            self.events.push(Event::Name(plain(n, 80)));
        }
        if let Some(f) = files {
            self.line_ends(f.iter());
            self.events.push(Event::Files(seq, f));
        }
        if let Ok(b) = Vec::<Branch>::deserialize(&v["branches"]) {
            self.events.push(Event::Branches(clean_branches(b)));
        }
        if let Ok(p) = Vec::<Pull>::deserialize(&v["pulls"]) {
            self.events.push(Event::Pulls(p.into_iter().map(Pull::clean).collect()));
        }
        for t in self.texts.values_mut() {
            (t.wrong, t.again, t.failed, t.due) = (None, 0, 0, None);
        }
        self.open_all(now);
    }

    fn set_role(&mut self, v: &Value) {
        self.write = v["write"].as_bool().unwrap_or(false);
        if let Ok(r) = Role::deserialize(&v["role"]) {
            self.events.push(Event::Role(r));
        }
    }

    fn set_peers(&mut self, v: &Value) {
        let peer = |p: &Value| Some(Peer { peer: p["peer"].as_u64()?.try_into().ok()?, username: plain(p["username"].as_str()?, 32), name: plain(p["display_name"].as_str()?, 64) });
        self.peers = v.as_array().into_iter().flatten().take(1000).filter_map(peer).collect();
        let peers = &self.peers;
        for t in self.texts.values_mut() {
            t.cursors.retain(|p, _| peers.iter().any(|x| x.peer == *p));
        }
    }

    fn error(&mut self, v: &Value, now: Instant) {
        let (code, message) = (v["code"].as_str().unwrap_or(""), plain(v["message"].as_str().unwrap_or(""), 300));
        let Some(f) = self.of(v) else {
            if !v["ch"].is_null() || !matches!(self.stage, Stage::Join(_)) {
                return;
            }
            return match code {
                "not_found" | "forbidden" => {
                    self.out_of(Out::Branch, "You are no longer in this project, or its branch is gone".into());
                }
                // the connection is good: a second later once more
                "busy" | "internal" if self.failed < TRIES => {
                    self.failed += 1;
                    self.stage = Stage::Later(now + AGAIN);
                }
                _ => self.lost(message, now),
            };
        };
        // out of the branch: the server says so itself, or does not answer any more
        if code == "bad_request" {
            return;
        }
        let t = self.texts.get_mut(&f).unwrap();
        t.off();
        match code {
            "busy" => t.due = Some(now + AGAIN),
            "internal" if t.failed < TRIES => (t.failed, t.due) = (t.failed + 1, Some(now + AGAIN)),
            "not_found" => self.gone(&f, "The file was deleted"),
            "is_binary" | "is_mpsde" => self.gone(&f, "The file is not a text in the project any more"),
            // another one goes, and this one is tried again
            "too_many_open" if self.texts.iter().any(|(g, t)| *g != f && !t.wanted && !t.has_unsent()) => {
                let other = self.texts.iter().find(|(g, t)| **g != f && !t.wanted && !t.has_unsent()).map(|(g, _)| g.clone()).unwrap();
                self.close(&other);
                self.texts.remove(&other);
            }
            _ => self.texts.get_mut(&f).unwrap().wrong = Some(if message.is_empty() { format!("The server does not open this text ({code})") } else { message }),
        }
    }

    fn gone(&mut self, file: &Uuid, why: &str) {
        if let Some(mut t) = self.texts.remove(file) {
            self.events.extend(t.all_offers(file, why));
        }
    }

    fn opened(&mut self, v: &Value, now: Instant) {
        let Some(f) = self.of(v) else { return };
        let vector = |v: &Value| BASE64.decode(v["sv"].as_str()?.as_bytes()).ok();
        let old = match &v["old"] {
            Value::Null => Some(Old::Same),
            o if o["gone"] == true => Some(Old::Gone),
            o => vector(o).map(Old::Had),
        };
        let opened = v["epoch"].as_u64().and_then(|e| u32::try_from(e).ok()).zip(vector(v)).zip(old).map(|((epoch, vector), old)| Opened { epoch, write: v["write"].as_bool().unwrap_or(false), crlf: v["line_ends"] == "crlf", vector, old });
        match opened {
            Some(o) => self.texts.get_mut(&f).unwrap().opened = Some(o),
            None => self.damaged(&f, "The server's answer for this text cannot be used", now),
        }
    }

    fn closed(&mut self, v: &Value, now: Instant) {
        let Some(f) = self.of(v) else { return };
        let t = self.texts.get_mut(&f).unwrap();
        match v["reason"].as_str().unwrap_or("") {
            "refused" => {
                // what was before that one is stored, and it is certain that the rest is not
                if let Some(n) = v["n"].as_u64().filter(|n| *n > 0 && *n <= t.n as u64) {
                    t.unsent.stored(n as u32 - 1);
                    t.off();
                    t.unsent.perhaps.clear();
                }
                t.off();
                let why = match v["code"].as_str().unwrap_or("") {
                    "read_only" => format!("{REFUSED}: you may only read this text now"),
                    "too_big" => format!("{REFUSED}: a text on a server has at most 1 MB"),
                    "ahead" => "The server was set back to an older state, which does not have all you typed".into(),
                    _ => REFUSED.into(),
                };
                self.start_again(&f, &why, now);
            }
            "deleted" => {
                t.off();
                self.gone(&f, "The file was deleted while you typed in it");
            }
            // repacked, reload: the same document again
            _ => {
                t.off();
                self.open(&f, now);
            }
        }
    }

    fn carried(&mut self, v: &Value) {
        let id = v["carry"].as_str().unwrap_or("").to_string();
        for t in self.texts.values_mut() {
            let Some(i) = t.carries.iter().position(|c| c.id.to_string() == id) else { continue };
            let c = t.carries.remove(i);
            if v["ok"] != true {
                self.events.push(Event::Offer(c.offer));
            }
        }
    }

    fn update(&mut self, m: &[u8], now: Instant) {
        let number = |at: usize| m.get(at..at + 4).map(|b| u32::from_be_bytes(b.try_into().unwrap()));
        let (Some(kind), Some(ch)) = (m.first(), number(1)) else { return };
        let Some(f) = self.channel(ch) else { return };
        let t = self.texts.get_mut(&f).unwrap();
        match (kind, t.channel) {
            (0x81, Channel::Asked(..)) if m.len() >= 13 => self.state(&f, ch, &m[13..], now),
            (0x82, Channel::On(_)) if m.len() >= 17 => {
                let Some(d) = &mut t.doc else { return };
                let u = &m[17..];
                match d.apply(u) {
                    Ok(()) if t.unsent.any() => t.unsent.log.push(u.to_vec()),
                    Ok(()) => {}
                    Err(e) => self.damaged(&f, &format!("A change from the server cannot be used: {e}"), now),
                }
            }
            (0x83, Channel::On(_)) if m.len() == 17 => t.unsent.stored(number(5).unwrap()),
            _ => {}
        }
    }

    // The text itself, or what was missed of it (9.7).
    fn state(&mut self, f: &Uuid, ch: u32, state: &[u8], now: Instant) {
        let client = self.client.unwrap_or(0);
        let t = self.texts.get_mut(f).unwrap();
        let Some(o) = t.opened.take() else { return self.damaged(f, "The server's answer for this text cannot be used", now) };
        t.channel = Channel::On(ch);
        t.write = o.write;
        if let Some(d) = t.doc.as_mut().filter(|_| t.epoch == Some(o.epoch)) {
            // what the server lacks, in place of all that was on its way
            let mut again = None;
            if t.unsent.any() && o.write {
                match d.since(&o.vector) {
                    Ok(u) if u.len() <= EDIT_SIZE => again = Some(u),
                    Ok(_) => return self.start_again(f, &format!("{REFUSED}: it is too much at once"), now),
                    Err(e) => return self.start_again(f, &format!("{REFUSED}: {e}"), now),
                }
            }
            if let Err(e) = d.apply(state) {
                return self.damaged(f, &format!("The server's text cannot be used: {e}"), now);
            }
            if let Some(u) = again {
                // some of it had arrived: only the answer was lost
                let mut stored = std::mem::take(&mut t.unsent.waiting);
                let open = stored.split_off(stored.iter().rposition(|w| doc::is_in(&w.1, &o.vector, client)).map_or(0, |i| i + 1));
                t.unsent.log.extend(stored.into_iter().map(|w| w.1));
                t.unsent.log.push(state.to_vec());
                t.unsent.perhaps.clear();
                t.unsent.flying.push_back((1, open));
                t.n = 1;
                self.binary(1, ch, &[&1u32.to_be_bytes(), &u]);
            }
        } else {
            let new = match Doc::new(client, state) {
                Ok(d) => d,
                Err(e) => return self.damaged(f, &format!("The server's text cannot be used: {e}"), now),
            };
            // the history it was typed into is gone at the server
            let why = match &o.old {
                Old::Gone if !t.unsent.perhaps.is_empty() => "The server has another history of this text by now. What you typed just before the connection broke may be in it already",
                _ => "The server has another history of this text by now, and your changes could not be put into it",
            };
            if let Some(offer) = t.offer(f, why) {
                let update = match &o.old {
                    Old::Had(v) if o.write => t.doc.as_ref().and_then(|d| d.since(v).ok()).filter(|u| u.len() <= EDIT_SIZE),
                    _ => None,
                };
                match update.zip(t.epoch) {
                    Some((update, epoch)) => t.carries.push(Carry { id: Uuid::random(), mark: t.unsent.first().unwrap_or(0), epoch, update, offer }),
                    None => self.events.push(Event::Offer(offer)),
                }
            }
            t.unsent = Unsent::default();
            (t.doc, t.epoch, t.mine, t.told) = (Some(new), Some(o.epoch), None, true);
        }
        let t = self.texts.get_mut(f).unwrap();
        t.failed = 0;
        if let Some(d) = &mut t.doc {
            d.crlf = o.crlf;
        }
        if !t.write {
            self.events.extend(t.carries.drain(..).map(|c| Event::Offer(c.offer)));
        }
        let carries: Vec<_> = t.carries.iter().map(|c| (c.epoch, c.id.bytes(), c.update.clone())).collect();
        for (epoch, id, u) in carries {
            self.binary(2, ch, &[&epoch.to_be_bytes(), &id, &u]);
        }
        self.send(f, now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::doc::tests::edit;
    use crate::remote::host::{Host, Said};
    use crate::remote::team::uuid;
    use rand::{prelude::*, rngs::StdRng};

    fn id(n: u32) -> Uuid {
        Uuid::try_from(uuid(n)).unwrap()
    }

    // A window and its connection, whose messages take a while in both directions.
    struct Window {
        live: Live,
        name: String,
        conn: Option<u32>,
        up: VecDeque<(Instant, Give)>,
        down: VecDeque<(Instant, Got)>,
        offers: Vec<Offer>,
        // the network is gone
        cut: bool,
    }

    struct World {
        host: Host,
        all: Vec<Window>,
        now: Instant,
        r: StdRng,
        conns: u32,
        // the longest a message takes, in ms
        slow: u64,
    }

    impl World {
        fn new(n: usize, seed: u64, files: &[(u32, &str, &str)]) -> World {
            let now = Instant::now();
            let all = (0..n).map(|i| Window { live: Live::new(id(900), id(901), now), name: format!("p{i}"), conn: None, up: VecDeque::new(), down: VecDeque::new(), offers: Vec::new(), cut: false }).collect();
            let mut w = World { host: Host::new(files), all, now, r: StdRng::seed_from_u64(seed), conns: 0, slow: 80 };
            let files: Vec<_> = files.iter().map(|(n, p, _)| (id(*n), p.to_string())).collect();
            w.all.iter_mut().for_each(|x| x.live.want(&files, now));
            w.all.iter_mut().enumerate().for_each(|(i, x)| x.live.chance = seed * 131 + 313 * i as u64);
            w.run(1000);
            w
        }

        fn later(&mut self, last: Option<Instant>) -> Instant {
            let t = self.now + Duration::from_millis(self.r.random_range(0..=self.slow));
            last.map_or(t, |l| l.max(t))
        }

        fn drop_line(&mut self, i: usize) {
            if let Some(c) = self.all[i].conn.take() {
                self.host.gone(c);
            }
            self.all[i].up.clear();
            self.all[i].down.clear();
        }

        // The cable is pulled: what is on its way is lost, in both directions.
        fn cut(&mut self, i: usize) {
            self.drop_line(i);
            self.all[i].cut = true;
            let now = self.now;
            self.all[i].live.got(Got::Closed(1006, String::new()), now);
        }

        fn step(&mut self) {
            self.now += Duration::from_millis(10);
            for i in 0..self.all.len() {
                let now = self.now;
                self.all[i].live.poll(now);
                for g in self.all[i].live.take_out() {
                    match g {
                        Give::Connect => {
                            self.drop_line(i);
                            if self.all[i].cut {
                                self.all[i].live.got(Got::Failed(Trouble::Connection { text: "no way".into(), sent: false }), now);
                            } else {
                                self.conns += 1;
                                let (c, name) = (self.conns, self.all[i].name.clone());
                                self.host.connect(c, &name);
                                self.all[i].conn = Some(c);
                                self.all[i].live.got(Got::Up, now);
                            }
                        }
                        Give::Close => self.drop_line(i),
                        g => {
                            let at = self.later(self.all[i].up.back().map(|u| u.0));
                            self.all[i].up.push_back((at, g));
                        }
                    }
                }
                while let Some((_, g)) = self.all[i].up.pop_front_if(|u| u.0 <= now) {
                    if let Some(c) = self.all[i].conn {
                        self.host.on(c, g);
                    }
                }
            }
            for i in 0..self.all.len() {
                let now = self.now;
                for s in self.all[i].conn.map(|c| self.host.take(c)).unwrap_or_default() {
                    let at = self.later(self.all[i].down.back().map(|u| u.0));
                    let g = match s {
                        Said::Text(t) => Got::Text(t),
                        Said::Binary(b) => Got::Binary(b),
                        Said::Close(c) => Got::Closed(c, String::new()),
                    };
                    self.all[i].down.push_back((at, g));
                }
                while let Some((_, g)) = self.all[i].down.pop_front_if(|u| u.0 <= now) {
                    self.all[i].live.got(g, now);
                }
                let events = self.all[i].live.events();
                self.all[i].offers.extend(events.into_iter().filter_map(|e| if let Event::Offer(o) = e { Some(o) } else { None }));
            }
        }

        fn run(&mut self, ms: u64) {
            (0..ms / 10).for_each(|_| self.step());
        }

        // Until everybody is there and nothing is on its way.
        fn settle(&mut self) {
            self.all.iter_mut().for_each(|w| w.cut = false);
            for _ in 0..6000 {
                self.step();
                if self.all.iter().all(|w| w.live.is_in() && w.up.is_empty() && w.down.is_empty() && w.live.unsent().0 == 0) {
                    self.run(300);
                    return;
                }
            }
            panic!("it does not settle: {:?}", self.all.iter().map(|w| (&w.live.stage, w.live.unsent(), &w.live.why)).collect::<Vec<_>>());
        }

        fn text(&self, i: usize, file: u32) -> &str {
            self.all[i].live.texts[&id(file)].doc.as_ref().unwrap().text()
        }

        fn types(&mut self, i: usize, file: u32, at: usize, what: &str) {
            let t = self.text(i, file);
            let new = format!("{}{what}{}", &t[..at], &t[at..]);
            assert_eq!(self.all[i].live.typed(&id(file), &new, Some(at + what.len()), false), Typed::Taken);
        }

        fn same(&self, file: u32, what: &str) {
            for i in 0..self.all.len() {
                assert_eq!(self.text(i, file), self.host.text(file), "window {i}, {what}");
            }
        }
    }

    const MAIN: &str = "int main(void) {\n    aaa();\n}\n";

    #[test]
    fn everybody_ends_with_the_same_text_whatever_the_connection_does() {
        let (mut edits, mut cuts, mut carries, mut offers) = (0, 0, 0, 0);
        for seed in 0..120 {
            let n = 2 + seed as usize % 4;
            let mut w = World::new(n, seed, &[(1, "main.c", MAIN), (2, "b.c", "")]);
            for _ in 0..250 {
                let i = w.r.random_range(0..n);
                let f = if w.r.random_bool(0.8) { 1 } else { 2 };
                match w.r.random_range(0..100) {
                    0..60 => {
                        let old = w.text(i, f).to_string();
                        let (new, c) = edit(&old, &mut w.r);
                        w.all[i].live.typed(&id(f), &new, Some(c), false);
                    }
                    60..66 => drop(w.all[i].live.undo(&id(f), w.r.random_bool(0.4))),
                    66..70 if !w.all[i].cut => {
                        w.cut(i);
                        cuts += 1;
                    }
                    70..76 => w.all[i].cut = false,
                    76 => {
                        // the server stops, or finds somebody too slow
                        let (all, code) = (w.host.conns(), [1001, 1011, 4408, 4413][w.r.random_range(0..4)]);
                        all.iter().for_each(|c| w.host.close(*c, code));
                    }
                    77 => w.host.repack(f, true),
                    78 => {
                        let t = w.host.text(f).replacen('a', "A", 1);
                        w.host.change(f, &t);
                    }
                    79 => w.host.tree("text", json!([])),
                    // a sequence with a hole
                    80 => w.host.seq += w.r.random_range(0..2),
                    _ => {
                        let ms = w.r.random_range(10..600);
                        w.run(ms);
                    }
                }
            }
            w.settle();
            for f in [1, 2] {
                w.same(f, &format!("seed {seed}"));
            }
            edits += w.host.edits;
            carries += w.host.carries;
            offers += w.all.iter().map(|x| x.offers.len()).sum::<usize>();
        }
        println!("{edits} edits, {cuts} cuts, {carries} carried into another history, {offers} offers");
        assert!(edits > 1000 && cuts > 100 && carries > 20);
        assert_eq!(offers, 0, "nothing was refused, so nobody has to be asked");
    }

    // Everything typed has a name of its own, and nothing is deleted: each has to be there once.
    #[test]
    fn nothing_typed_is_lost_or_doubled() {
        let mut names_seen = 0;
        for seed in 1000..1080 {
            let n = 3;
            let mut w = World::new(n, seed, &[(1, "main.c", MAIN)]);
            let mut names = Vec::new();
            for k in 0..200 {
                let i = w.r.random_range(0..n);
                // refused a moment ago: until the text is here again nothing can be typed
                if w.all[i].live.no_typing(&id(1)).is_some() {
                    w.run(50);
                    w.all[i].cut = false;
                    continue;
                }
                match w.r.random_range(0..100) {
                    0..45 => {
                        let name = format!("p{i}k{k}_ ");
                        // not into another word, which would be hard to find then
                        let t = w.text(i, 1);
                        let spots: Vec<usize> = std::iter::once(0).chain(t.char_indices().filter(|c| c.1 == ' ' || c.1 == '\n').map(|c| c.0 + 1)).collect();
                        let at = spots[w.r.random_range(0..spots.len())];
                        w.types(i, 1, at, &name);
                        names.push(name);
                    }
                    45..52 => w.cut(i),
                    52..60 => w.all[i].cut = false,
                    60 => w.host.repack(1, true),
                    61 => w.host.repack(1, false),
                    62 => w.host.refuse = Some(["bad_edit", "too_big"][w.r.random_range(0..2)]),
                    63 => w.host.conns().iter().for_each(|c| w.host.close(*c, 1001)),
                    _ => {
                        let ms = w.r.random_range(10..900);
                        w.run(ms);
                    }
                }
            }
            w.host.refuse = None;
            w.settle();
            // what was refused is put in again by the person
            for i in 0..n {
                for o in std::mem::take(&mut w.all[i].offers) {
                    assert!(w.all[i].live.put_in(&id(1), &o));
                    w.settle();
                }
            }
            w.same(1, &format!("seed {seed}"));
            for name in &names {
                assert_eq!(w.host.text(1).matches(name.trim()).count(), 1, "seed {seed}: {name} in {}", w.host.text(1));
            }
            names_seen += names.len();
        }
        println!("{names_seen} pieces of typing, each there once");
    }

    fn world(n: usize) -> World {
        World::new(n, 7, &[(1, "main.c", MAIN), (2, "b.c", "")])
    }

    #[test]
    fn keys_and_cursors_are_at_the_others_at_once() {
        let mut w = world(2);
        w.slow = 0;
        w.types(0, 1, 3, "x");
        w.all[0].live.cursor(&id(1), Some((4, 0)));
        w.run(150);
        assert!(w.text(1, 1).starts_with("intx main"));
        let me = w.all[0].live.me;
        let there = |w: &World| {
            let t = &w.all[1].live.texts[&id(1)];
            t.cursors.get(&me).map(|(h, a)| (t.doc.as_ref().unwrap().find(h), t.doc.as_ref().unwrap().find(a)))
        };
        assert_eq!(there(&w), Some((Some(4), Some(0))));
        assert_eq!(w.all[1].live.peers.iter().find(|p| p.peer == me).unwrap().name, "p0 K.");
        // it moves with the text when somebody types before it
        w.types(1, 1, 0, "// ");
        w.run(150);
        assert_eq!(there(&w), Some((Some(7), Some(0))));
        w.all[0].live.cursor(&id(1), None);
        w.run(150);
        assert_eq!(there(&w), None);
        // whoever comes back sees it again, though nobody moved
        w.all[0].live.cursor(&id(1), Some((4, 0)));
        w.run(150);
        w.cut(1);
        w.all[1].cut = false;
        w.settle();
        assert!(there(&w).is_some());
        // and whoever is gone has none
        w.all[0].live.cursor(&id(1), Some((4, 0)));
        w.run(150);
        w.cut(0);
        w.run(100);
        assert_eq!((there(&w), w.all[1].live.peers.len()), (None, 1));
    }

    #[test]
    fn typing_goes_on_without_a_connection() {
        let mut w = world(2);
        w.cut(0);
        w.types(0, 1, 0, "// mine\n");
        w.types(1, 1, 0, "// theirs\n");
        w.run(5000);
        let l = &w.all[0].live;
        assert!(!l.is_in() && l.away.is_some() && l.unsent() == (1, 8) && l.no_typing(&id(1)).is_none());
        assert_ne!(l.marks().0, l.marks().1);
        assert_eq!(l.kept("why")[0].mine, format!("// mine\n{MAIN}"));
        w.settle();
        w.same(1, "back");
        let l = &w.all[0].live;
        assert!(l.away.is_none() && l.unsent() == (0, 0) && l.marks().0 == l.marks().1 && w.all[0].offers.is_empty());
        assert_eq!(w.host.text(1).len(), MAIN.len() + 8 + 10);
    }

    #[test]
    fn what_the_server_refuses_is_offered() {
        for code in ["bad_edit", "too_big", "read_only"] {
            let mut w = world(2);
            w.types(0, 1, 0, "// kept\n");
            w.run(300);
            w.host.refuse = Some(code);
            w.types(0, 1, 0, "// refused\n");
            w.settle();
            w.same(1, code);
            assert_eq!(w.host.text(1), format!("// kept\n{MAIN}"));
            let o = w.all[0].offers.pop().unwrap();
            assert_eq!((o.path.as_str(), o.mine.as_str(), w.all[0].offers.len()), ("main.c", format!("// refused\n// kept\n{MAIN}").as_str(), 0));
            assert_eq!(o.bases, [format!("// kept\n{MAIN}")]);
            // it comes back from the settings folder, too
            let o: Offer = serde_json::from_str(&serde_json::to_string(&o).unwrap()).unwrap();
            w.types(1, 1, w.text(1, 1).len(), "// more\n");
            w.settle();
            assert!(w.all[0].live.put_in(&id(1), &o));
            w.settle();
            assert_eq!(w.host.text(1), format!("// refused\n// kept\n{MAIN}// more\n"));
        }
    }

    #[test]
    fn a_deleted_file_and_a_left_project_leave_the_text_with_the_person() {
        let mut w = world(2);
        w.types(0, 1, 0, "// kept\n");
        w.host.delete(1);
        w.run(1000);
        assert!(!w.all[0].live.texts.contains_key(&id(1)) && !w.all[1].live.texts.contains_key(&id(1)));
        assert_eq!((w.all[0].offers.len(), w.all[1].offers.len()), (1, 0));
        assert!(w.all[0].offers[0].mine.starts_with("// kept") && w.all[0].offers[0].why.contains("deleted"));
        // the same when it was deleted while the connection was away
        w.cut(1);
        w.types(1, 2, 0, "alone");
        w.host.delete(2);
        w.all[1].cut = false;
        w.run(6000);
        assert_eq!(w.all[1].offers[0].mine, "alone");

        let mut w = world(2);
        w.types(0, 1, 0, "// kept\n");
        w.host.say(json!({ "type": "left", "reason": "removed" }));
        w.run(1000);
        assert!(w.all[0].live.over().is_some_and(|e| e.contains("no longer in this project")) && w.all[0].offers.len() == 1);
        let tries = w.conns;
        w.run(60_000);
        assert_eq!(w.conns, tries, "it is not tried again");
    }

    #[test]
    fn who_only_reads_sees_the_others() {
        let mut w = world(2);
        w.host.readers.insert("p1".into());
        w.cut(1);
        w.types(1, 1, 0, "// not allowed\n");
        w.settle();
        assert_eq!(w.all[1].offers.len(), 1);
        assert!(w.all[1].live.no_typing(&id(1)).unwrap().contains("only read"));
        w.types(0, 1, 0, "// seen\n");
        // and the others see them
        w.all[1].live.cursor(&id(1), Some((3, 3)));
        w.settle();
        assert_eq!(w.all[0].live.texts[&id(1)].cursors.keys().collect::<Vec<_>>(), [&w.all[1].live.me]);
        w.same(1, "reading");
        assert!(w.text(1, 1).starts_with("// seen\nint"));
        // the role changes while they are there
        w.host.say(json!({ "type": "role", "role": "maintainer", "write": true }));
        w.host.readers.clear();
        w.run(300);
        assert_eq!(w.all[1].live.no_typing(&id(1)), None);
    }

    #[test]
    fn a_busy_server_is_asked_again() {
        for code in ["busy", "internal"] {
            let mut w = world(1);
            w.types(0, 1, 0, "// typed\n");
            let c = w.host.conns()[0];
            w.host.close(c, 1001);
            // two for the branch, and one for each text
            w.host.fail = (4, code);
            let conns = w.conns;
            w.settle();
            assert_eq!((w.conns, w.host.fail.0, w.host.text(1).starts_with("// typed\n")), (conns + 1, 0, true), "{code}");
            // the texts alone, for longer
            w.host.fail = (8, code);
            for f in [1, 2] {
                w.host.repack(f, true);
            }
            w.types(0, 1, 0, "// more\n");
            w.settle();
            w.same(1, code);
            assert!(w.all[0].offers.is_empty() && w.all[0].live.no_typing(&id(1)).is_none());
        }
        // it never opens the text: that is said, and what was typed is still here
        let mut w = world(1);
        w.host.fail = (1000, "internal");
        w.host.repack(1, true);
        w.types(0, 1, 0, "// mine\n");
        w.run(20_000);
        assert!(w.all[0].live.is_in() && w.host.fail.0 == 1000 - 1 - TRIES);
        assert_eq!((w.all[0].live.no_typing(&id(1)).as_deref(), w.all[0].live.kept("").len()), (Some("Not now."), 1));
        // nor lets anybody in: a new connection, after a while
        let conns = w.conns;
        let c = w.host.conns()[0];
        w.host.close(c, 1001);
        w.run(30_000);
        assert!((conns + 2..conns + 6).contains(&w.conns), "{}", w.conns - conns);
        w.host.fail.0 = 0;
        w.settle();
        w.same(1, "in the end");
        assert!(w.host.text(1).starts_with("// mine\n"));
    }

    #[test]
    fn a_file_with_long_line_ends_counts_as_it_is_on_disk() {
        let lines = "x\r\n".repeat(340_000);
        let mut w = World::new(1, 7, &[(1, "main.c", &lines)]);
        // 680,000 letters here, and 1,020,000 there
        let more = "\n".repeat(20_000);
        let text = w.text(0, 1).to_string();
        assert_eq!(w.all[0].live.typed(&id(1), &format!("{text}{more}"), None, false), Typed::TooLong);
        assert_eq!(w.all[0].live.typed(&id(1), &format!("{text}{}", &more[..10_000]), None, false), Typed::Taken);
        w.settle();
        w.same(1, "as much as there is room for");
        // somebody gives the file the short ones
        w.host.texts.get_mut(&uuid(1)).unwrap().crlf = false;
        w.host.tree("upload", json!([{ "op": "change", "file": { "id": uuid(1), "path": "main.c", "kind": "text", "sha256": null, "line_ends": "lf", "rev": 9 } }]));
        w.run(500);
        assert_eq!(w.all[0].live.typed(&id(1), &format!("{text}{more}"), None, false), Typed::Taken);
        w.settle();
        w.same(1, "short ones");
        assert!(w.all[0].offers.is_empty());
    }

    #[test]
    fn a_dropped_history_takes_the_edits_from_before() {
        let mut w = world(2);
        w.cut(0);
        w.types(0, 1, 0, "// away\n");
        w.host.repack(1, true);
        w.types(1, 1, 0, "// here\n");
        w.settle();
        w.same(1, "carried");
        assert!(w.host.text(1).contains("// away\n") && w.host.text(1).contains("// here\n") && w.host.carries > 0);
        // it is not there any more: the person decides
        w.cut(0);
        w.types(0, 1, 0, "// again\n");
        w.host.repack(1, false);
        w.settle();
        assert!(!w.host.text(1).contains("again") && w.all[0].offers[0].mine.contains("// again\n// "));
        assert!(!w.all[0].offers[0].why.contains("in it already"), "it was never sent");
        // it was sent, and nobody can say whether it arrived
        w.types(0, 1, 0, "// sent\n");
        w.step();
        w.cut(0);
        w.host.repack(1, false);
        w.settle();
        assert!(w.all[0].offers[1].why.contains("in it already"));
    }

    #[test]
    fn undo_takes_back_only_ones_own() {
        let mut w = world(2);
        w.types(0, 1, 0, "// mine\n");
        w.run(1000);
        w.types(1, 1, 0, "// theirs\n");
        w.settle();
        assert_eq!(w.all[0].live.undo(&id(1), false), Some(10));
        w.settle();
        w.same(1, "undone");
        assert_eq!(w.host.text(1), format!("// theirs\n{MAIN}"));
        w.all[0].live.undo(&id(1), true);
        w.settle();
        assert!(w.host.text(1).contains("// mine\n"));
        // the others' typing cannot be taken back
        let mut w = world(2);
        w.types(1, 1, 0, "// theirs\n");
        w.settle();
        w.all[0].live.undo(&id(1), false);
        w.settle();
        assert!(w.host.text(1).starts_with("// theirs"));
    }

    #[test]
    fn some_ends_are_for_good() {
        for (code, again) in [(4401, false), (4409, false), (1000, false), (1001, true), (1011, true), (4408, true), (4429, true)] {
            let mut w = world(1);
            let c = w.host.conns()[0];
            w.host.close(c, code);
            w.run(20_000);
            assert_eq!((w.all[0].live.is_in(), w.all[0].live.over().is_some()), (again, !again), "{code}");
            // the person can always try
            let now = w.now;
            w.all[0].live.try_again(now);
            w.run(3000);
            assert!(w.all[0].live.is_in());
        }
        // not understood twice in a row: it would go on for ever
        let mut w = world(1);
        for _ in 0..2 {
            let c = w.host.conns()[0];
            w.host.close(c, 4400);
            w.run(3000);
        }
        assert!(w.all[0].live.over().is_some_and(|e| e.contains("does not understand")));
    }

    #[test]
    fn a_hole_in_the_sequence_brings_the_list_again() {
        let mut w = world(1);
        w.all[0].live.events();
        w.host.tree("moved", json!([{ "op": "nonsense" }]));
        w.step();
        w.run(200);
        w.host.seq += 3;
        w.host.tree("moved", json!([]));
        w.run(500);
        assert!(w.all[0].live.is_in() && w.all[0].live.seq == Some(w.host.seq));
    }

    // Whatever a server says, MPSDE goes on, and what was typed is still there.
    #[test]
    fn a_server_that_talks_nonsense_does_no_harm() {
        let mut r = StdRng::seed_from_u64(3);
        for _ in 0..150 {
            let mut w = world(1);
            w.cut(0);
            w.types(0, 1, 0, "// mine\n");
            w.all[0].cut = false;
            let mut offers = 0;
            for _ in 0..400 {
                w.now += Duration::from_millis(10);
                let now = w.now;
                let l = &mut w.all[0].live;
                l.poll(now);
                let ch = l.next;
                for g in l.take_out() {
                    if matches!(g, Give::Connect) {
                        l.got(Got::Up, now);
                    }
                }
                let names = ["welcome", "joined", "tree", "peers", "role", "project", "error", "text.opened", "text.closed", "text.carried", "cursor", "version", "?"];
                let odd = |r: &mut StdRng| [Value::Null, json!(1), json!(-1), json!("x"), json!(1u64 << 60), json!([1, null]), json!({ "a": 1 }), json!(""), json!("AAAA"), json!(true)][r.random_range(0..10)].clone();
                let m = match r.random_range(0..4) {
                    0 => Got::Text(json!({ "type": "welcome", "client_id": 100, "peer": 1 }).to_string()),
                    1 => Got::Text(json!({ "type": "joined", "project": { "name": "a" }, "role": "maintainer", "write": true, "seq": 1, "files": null, "peers": [] }).to_string()),
                    2 => {
                        let mut v = json!({ "type": names[r.random_range(0..names.len())], "ch": ch });
                        for k in ["client_id", "seq", "files", "peers", "epoch", "sv", "old", "write", "n", "head", "anchor", "peer", "code", "changes"] {
                            v[k] = odd(&mut r);
                        }
                        Got::Text(v.to_string())
                    }
                    _ => {
                        let mut b = vec![[0x81, 0x82, 0x83][r.random_range(0..3)]];
                        b.extend(ch.to_be_bytes());
                        b.extend((0..r.random_range(0..40)).map(|_| r.random::<u8>() & [255, 3][r.random_range(0..2)]));
                        Got::Binary(b)
                    }
                };
                l.got(m, now);
                offers += l.events().iter().filter(|e| matches!(e, Event::Offer(o) if o.mine.contains("// mine"))).count();
            }
            let l = &w.all[0].live;
            assert!(offers > 0 || l.kept("").iter().any(|o| o.mine.contains("// mine")) || l.texts.get(&id(1)).is_some_and(|t| t.doc.as_ref().is_some_and(|d| d.text().contains("// mine"))), "what was typed is gone");
        }
    }
}
