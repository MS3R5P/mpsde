// The text of one file while it is edited live: a yrs document, so that what two people type at the
// same moment ends as the same text everywhere. Offsets are bytes of UTF-8. The editor works on plain
// text; what it changed is found again by comparing, and becomes a few small insertions and deletions.
//
// yrs trusts what it reads: a damaged update can make it panic or ask for any amount of memory. So
// `check` looks at everything that comes from outside first, and a panic only costs this document.

use crate::remote::api::TEXT_SIZE;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::mem::ManuallyDrop;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use yrs::undo::{self, UndoManager};
use yrs::updates::{decoder::Decode, encoder::Encode};
use yrs::{Assoc, ClientID, GetString, ID, IndexedSequence, OffsetKind, Options, ReadTxn, StateVector, StickyIndex, Text, TextRef, Transact, Update};

// yrs calls it an origin: it tells one's own changes from what came from the server
const ME: &str = "me";
const CLIENT: u64 = (1 << 53) - 1;
const CLOCK: u64 = 1 << 31;
// no honest text is longer than this, also with what somebody is just typing
const LONGEST: usize = 4 * TEXT_SIZE as usize;

// ---- what comes from outside

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn byte(&mut self) -> Result<u8, &'static str> {
        let (a, rest) = self.0.split_first().ok_or("it is cut off")?;
        self.0 = rest;
        Ok(*a)
    }

    fn number(&mut self, most: u64) -> Result<u64, &'static str> {
        let (mut v, mut shift) = (0u64, 0);
        loop {
            let b = self.byte()?;
            if shift > 56 {
                return Err("a number is too long");
            }
            v |= ((b & 127) as u64) << shift;
            if b < 128 {
                break;
            }
            shift += 7;
        }
        if v > most { Err("a number is too big") } else { Ok(v) }
    }

    // Each counted thing takes at least one of the bytes that are left.
    fn count(&mut self, most: u64) -> Result<u64, &'static str> {
        self.number(most.min(self.0.len() as u64))
    }

    fn text(&mut self) -> Result<&'a str, &'static str> {
        let n = self.count(u64::MAX)? as usize;
        let (a, rest) = self.0.split_at_checked(n).ok_or("it is cut off")?;
        self.0 = rest;
        std::str::from_utf8(a).map_err(|_| "a text is not UTF-8")
    }

    fn id(&mut self) -> Result<(), &'static str> {
        self.number(CLIENT)?;
        self.number(CLOCK)?;
        Ok(())
    }
}

// Is this an update of one plain text called "t", and not more than a file can have?
pub fn check(update: &[u8]) -> Result<(), &'static str> {
    let r = &mut Reader(update);
    let mut seen = HashSet::new();
    let mut all = 0;
    for _ in 0..r.count(100_000)? {
        let blocks = r.count(1_000_000)?;
        all += blocks;
        if all > 1_000_000 {
            return Err("it has too many parts");
        }
        if !seen.insert(r.number(CLIENT)?) {
            return Err("somebody is in it twice");
        }
        let mut clock = r.number(CLOCK)?;
        for _ in 0..blocks {
            let info = r.byte()?;
            let len = match info {
                // what was deleted long ago
                0 => r.number(CLOCK)?,
                // deleted, or typed
                _ if matches!(info & 31, 1 | 4) && info & 32 == 0 => {
                    if info & 128 != 0 {
                        r.id()?;
                    }
                    if info & 64 != 0 {
                        r.id()?;
                    }
                    if info & 192 == 0 && (r.number(1)? != 1 || r.text()? != "t") {
                        return Err("it is not for this text");
                    }
                    if info & 31 == 1 { r.number(CLOCK)? } else { r.text()?.encode_utf16().count() as u64 }
                }
                _ => return Err("something in it is no text"),
            };
            clock += len;
            if len == 0 || clock > CLOCK {
                return Err("a part of it has a wrong length");
            }
        }
    }
    seen.clear();
    for _ in 0..r.count(100_000)? {
        if !seen.insert(r.number(CLIENT)?) {
            return Err("somebody is in it twice");
        }
        for _ in 0..r.count(1_000_000)? {
            let (from, len) = (r.number(CLOCK)?, r.number(CLOCK)?);
            if len == 0 || from + len > CLOCK {
                return Err("a deletion in it has a wrong length");
            }
        }
    }
    if r.0.is_empty() { Ok(()) } else { Err("it goes on after its end") }
}

// ---- what is different between two texts

// These bytes of the old text become `with`.
#[derive(Clone, PartialEq, Debug)]
pub struct Hunk<'a> {
    pub at: usize,
    pub gone: usize,
    pub with: &'a str,
}

// The one stretch that is different. `cursor`: where it is after the edit, in the new text. What
// follows it was not touched: that tells which one of several equal letters was typed.
fn stretch<'a>(old: &str, new: &'a str, cursor: Option<usize>) -> Option<Hunk<'a>> {
    if old == new {
        return None;
    }
    let (o, n) = (old.as_bytes(), new.as_bytes());
    let most = o.len().min(n.len());
    let ends = |from: usize, limit: usize| o[..o.len() - from].iter().rev().zip(n[..n.len() - from].iter().rev()).take(limit - from).take_while(|(a, b)| a == b).count() + from;
    let whole = |mut end: usize| {
        while !new.is_char_boundary(n.len() - end) || !old.is_char_boundary(o.len() - end) {
            end -= 1;
        }
        end
    };
    let mut end = whole(ends(0, cursor.map_or(most, |c| (n.len() - c.min(n.len())).min(most))));
    let mut start = o.iter().zip(n).take(most - end).take_while(|(a, b)| a == b).count();
    while !new.is_char_boundary(start) || !old.is_char_boundary(start) {
        start -= 1;
    }
    // the rest of what is equal at the end, when the cursor did not say it
    end = whole(ends(end, most - start));
    Some(Hunk { at: start, gone: o.len() - start - end, with: &new[start..n.len() - end] })
}

// Where the lists differ, as ranges of both (Myers). None: in more than `most` places.
pub fn differences<T: PartialEq>(a: &[T], b: &[T], most: usize) -> Option<Vec<[usize; 4]>> {
    let (n, m) = (a.len() as isize, b.len() as isize);
    let size = most as isize + 1;
    let mut v = vec![0isize; 2 * size as usize + 1];
    let mut steps: Vec<Vec<isize>> = Vec::new();
    let mut found = None;
    'all: for d in 0..=most as isize {
        steps.push(v[(size - d) as usize..=(size + d) as usize].to_vec());
        for k in (-d..=d).step_by(2) {
            let at = |k: isize| v[(size + k) as usize];
            let mut x = if k == -d || k != d && at(k - 1) < at(k + 1) { at(k + 1) } else { at(k - 1) + 1 };
            while x < n && x - k < m && x - k >= 0 && a[x as usize] == b[(x - k) as usize] {
                x += 1;
            }
            v[(size + k) as usize] = x;
            if x >= n && x - k >= m {
                found = Some(d);
                break 'all;
            }
        }
    }
    let (mut x, mut y) = (n, m);
    let mut out: Vec<[usize; 4]> = Vec::new();
    for d in (1..=found?).rev() {
        // the furthest points before this step
        let before = &steps[d as usize];
        let at = |k: isize| if k.abs() > d { -1 } else { before[(k + d) as usize] };
        let k = x - y;
        let down = k == -d || k != d && at(k - 1) < at(k + 1);
        let from = if down { k + 1 } else { k - 1 };
        let (px, py) = (at(from), at(from) - from);
        let (ex, ey) = if down { (px, py + 1) } else { (px + 1, py) };
        match out.last_mut() {
            // it goes on right after this one
            Some(l) if l[0] as isize == ex && l[2] as isize == ey => (l[0], l[2]) = (px as usize, py as usize),
            _ => out.push([px as usize, ex as usize, py as usize, ey as usize]),
        }
        (x, y) = (px, py);
    }
    out.reverse();
    Some(out)
}

// Words, spaces and single signs.
fn pieces(text: &str) -> Vec<&str> {
    let kind = |c: char| if c.is_alphanumeric() || c == '_' { 1 } else if c == ' ' { 2 } else { 0 };
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        let k = kind(c);
        let end = if k == 0 { c.len_utf8() } else { rest.find(|c| kind(c) != k).unwrap_or(rest.len()) };
        let (a, b) = rest.split_at(end);
        out.push(a);
        rest = b;
    }
    out
}

// All that is different, from the start to the end. One key gives one; a command that changed many
// lines, such as Replace all, gives one for each place, so that what others type in between stays.
pub fn hunks<'a>(old: &str, new: &'a str, cursor: Option<usize>) -> Vec<Hunk<'a>> {
    pieces_of(old, new, cursor, false)
}

// Where each of them starts, and where the last one ends.
fn starts(all: &[&str]) -> Vec<usize> {
    let ends = all.iter().scan(0, |n, t| {
        *n += t.len();
        Some(*n)
    });
    std::iter::once(0).chain(ends).collect()
}

// The differences of two lists of words as places in the text, which starts at `at`.
fn cut<'a>(at: usize, a: &[&str], b: &[&str], with: &'a str, all: &[[usize; 4]]) -> Vec<Hunk<'a>> {
    let (sa, sb) = (starts(a), starts(b));
    all.iter().map(|[a0, a1, b0, b1]| Hunk { at: at + sa[*a0], gone: sa[*a1] - sa[*a0], with: &with[sb[*b0]..sb[*b1]] }).collect()
}

// "b_ a" put into "a_ c" after the a is the same as "a_ b_ " before it, or "b_ " after the space: the
// one that starts with a word is what somebody did, and what others type then does not cut the word.
fn whole_words<'a>(old: &str, new: &'a str, h: &mut Hunk<'a>) {
    let word = |c: char| c.is_alphanumeric() || c == '_';
    let what = if h.gone == 0 { h.with } else { &old[h.at..h.at + h.gone] };
    if h.gone > 0 && !h.with.is_empty() || !what.contains(|c| !word(c)) {
        return;
    }
    let (n, mut at) = (what.len(), h.at);
    let all = if h.gone == 0 { new } else { old };
    // as far to the right as it goes, and then back: each step to the left takes a letter from the
    // end to the start
    while let Some(c) = all[at + n..].chars().next().filter(|c| all[at..].starts_with(*c)) {
        at += c.len_utf8();
    }
    let right = at;
    while let Some(before) = all[..at].chars().next_back() {
        if before == '\n' || !word(before) && all[at..].starts_with(word) {
            break;
        }
        if !all[..at + n].ends_with(before) {
            at = right;
            break;
        }
        at -= before.len_utf8();
    }
    if h.gone == 0 {
        h.with = &new[at..at + n];
    }
    h.at = at;
}

// `fine`: rather many small ones than something that is gone at one place and new at another.
fn pieces_of<'a>(old: &str, new: &'a str, cursor: Option<usize>, fine: bool) -> Vec<Hunk<'a>> {
    let Some(mut one) = stretch(old, new, cursor) else { return Vec::new() };
    if cursor.is_none() {
        whole_words(old, new, &mut one);
    }
    if one.gone.min(one.with.len()) < if fine { 1 } else { 8 } {
        return vec![one];
    }
    // word by word, unless it is mostly another text. A word that only starts or ends alike is
    // another one.
    let word = |c: &char| c.is_alphanumeric() || *c == '_';
    let start = one.at - old[..one.at].chars().rev().take_while(word).map(char::len_utf8).sum::<usize>();
    let tail = &old[one.at + one.gone..];
    let end = tail.len() - tail.chars().take_while(word).map(char::len_utf8).sum::<usize>();
    let one = Hunk { at: start, gone: old.len() - end - start, with: &new[start..new.len() - end] };
    let (wa, wb) = (pieces(&old[one.at..one.at + one.gone]), pieces(one.with));
    if let Some(all) = differences(&wa, &wb, if fine { 1500 } else { 1000.min((wa.len() + wb.len()) / 4) }) {
        return cut(one.at, &wa, &wb, one.with, &all);
    }
    // whole lines from here on
    let start = old[..one.at].rfind('\n').map_or(0, |i| i + 1);
    let tail = &old[one.at + one.gone..];
    let end = tail.find('\n').map_or(0, |i| tail.len() - i - 1);
    let (was, with) = (&old[start..old.len() - end], &new[start..new.len() - end]);
    let (a, b): (Vec<&str>, Vec<&str>) = (was.split_inclusive('\n').collect(), with.split_inclusive('\n').collect());
    let (sa, sb) = (starts(&a), starts(&b));
    let mut lines = Vec::new();
    for [a0, a1, b0, b1] in differences(&a, &b, 1500).unwrap_or(vec![[0, a.len(), 0, b.len()]]) {
        if a1 - a0 == b1 - b0 {
            lines.extend((0..a1 - a0).filter(|i| a[a0 + i] != b[b0 + i]).map(|i| [a0 + i, a0 + i + 1, b0 + i, b0 + i + 1]));
        } else {
            lines.push([a0, a1, b0, b1]);
        }
    }
    let mut out = Vec::new();
    for [a0, a1, b0, b1] in lines {
        let (was, with) = (&was[sa[a0]..sa[a1]], &with[sb[b0]..sb[b1]]);
        let Some(h) = stretch(was, with, None) else { continue };
        let at = start + sa[a0] + h.at;
        let (wa, wb) = (pieces(&was[h.at..h.at + h.gone]), pieces(h.with));
        let small = a1 - a0 == b1 - b0 && !wa.is_empty() && !wb.is_empty();
        match small.then(|| differences(&wa, &wb, 200)).flatten() {
            Some(words) => out.extend(cut(at, &wa, &wb, h.with, &words)),
            None => out.push(Hunk { at, ..h }),
        }
    }
    out
}

// Where a place in the old text is in the new one.
pub fn moved(hunks: &[Hunk], at: usize) -> usize {
    let mut by = 0isize;
    for h in hunks {
        if h.at + h.gone <= at && (h.gone > 0 || h.at < at) {
            by += h.with.len() as isize - h.gone as isize;
        } else if h.at < at {
            // it was in what is gone
            return (h.at as isize + by) as usize + h.with.len();
        } else {
            break;
        }
    }
    (at as isize + by) as usize
}

// In how many words and signs they are different.
pub fn distance(a: &str, b: &str) -> usize {
    // the words as they are, and each space: something put into the middle of a word or of some spaces
    // would count twice otherwise
    let split = |t| pieces(t).into_iter().flat_map(|p: &str| p.split_inclusive(' ')).collect::<Vec<_>>();
    let (a, b) = (split(a), split(b));
    let start = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let (a, b) = (&a[start..], &b[start..]);
    let end = a.iter().rev().zip(b.iter().rev()).take_while(|(x, y)| x == y).count();
    let (a, b) = (&a[..a.len() - end], &b[..b.len() - end]);
    differences(a, b, 1500).map_or(a.len() + b.len(), |all| all.iter().map(|[a0, a1, b0, b1]| a1 - a0 + b1 - b0).sum())
}

// What two people made of `base`, letter by letter.
pub fn merged(base: &str, mine: &str, theirs: &str) -> String {
    let make = |client: u64, state: &[u8], text: &str| -> Option<Doc> {
        let mut d = Doc::new(client, state).ok()?;
        (d.take_in(text) == Typed::Taken).then_some(d)
    };
    let all = || {
        let first = make(1, EMPTY, base)?.state();
        let mut a = make(2, &first, theirs)?;
        a.apply(&make(3, &first, mine)?.state()).ok()?;
        Some(a.text().to_string())
    };
    all().unwrap_or_else(|| mine.into())
}

// ---- a place in the text

// It stays at its letter while others type. JSON: 9.2 of API.md.
#[derive(Clone, PartialEq, Debug)]
pub struct Place {
    // the letter: who typed it, and which one of theirs it is. None: an end of the text.
    letter: Option<(u64, u32)>,
    // right after the letter, or at the text's start; else right before it, or at the end
    after: bool,
}

impl Place {
    pub fn json(&self) -> Value {
        let assoc = if self.after { -1 } else { 0 };
        match self.letter {
            Some((client, clock)) => json!({ "item": { "client": client, "clock": clock }, "assoc": assoc }),
            None => json!({ "tname": "t", "assoc": assoc }),
        }
    }

    pub fn read(v: &Value) -> Option<Place> {
        let after = match v["assoc"].as_i64()? {
            0 => false,
            -1 => true,
            _ => return None,
        };
        let letter = match &v["item"] {
            Value::Null => (v["tname"].as_str()? == "t").then_some(None)?,
            i => Some((i["client"].as_u64().filter(|c| (1..=CLIENT).contains(c))?, i["clock"].as_u64().filter(|c| *c < CLOCK)? as u32)),
        };
        Some(Place { letter, after })
    }
}

// ---- the document

// An update of a text in which nothing was ever typed.
pub const EMPTY: &[u8] = &[0, 0];

struct Inner {
    doc: yrs::Doc,
    text: TextRef,
    undo: UndoManager<()>,
    // one's own changes, as updates
    out: Arc<Mutex<Vec<Vec<u8>>>>,
}

pub struct Doc {
    // yrs panicked in it: it is not even safe to let go of
    broken: bool,
    inner: ManuallyDrop<Inner>,
    shown: String,
    // goes up with every change of the text
    pub version: u64,
    // how many letters were typed or deleted here
    pub letters: usize,
    // the file has \r\n where the text has \n
    pub crlf: bool,
}

impl Drop for Doc {
    fn drop(&mut self) {
        if !self.broken {
            // SAFETY: only here, and nobody uses it afterwards
            unsafe { ManuallyDrop::drop(&mut self.inner) }
        }
    }
}

// What became of what the editor has.
#[derive(PartialEq, Debug)]
pub enum Typed {
    Nothing,
    Taken,
    // a server takes only 1 MB
    TooLong,
}

impl Doc {
    // `client`: what the server calls this window in every document.
    pub fn new(client: u64, state: &[u8]) -> Result<Doc, String> {
        let doc = yrs::Doc::with_options(Options { client_id: ClientID::new(client & CLIENT), offset_kind: OffsetKind::Bytes, ..Default::default() });
        let text = doc.get_or_insert_text("t");
        let out: Arc<Mutex<Vec<Vec<u8>>>> = Arc::default();
        let mine = out.clone();
        doc.observe_update_v1("send", move |t, e| {
            if t.origin().is_some() {
                mine.lock().unwrap().push(e.update.clone());
            }
        })
        .map_err(|e| e.to_string())?;
        // not the time of day: yrs panics when that is set back
        let start = Instant::now();
        let mut undo = UndoManager::with_options(undo::Options::<()> { timestamp: Arc::new(move || start.elapsed().as_millis() as u64 + 1), ..Default::default() });
        undo.include_origin(ME);
        undo.expand_scope(&doc, &text);
        let mut d = Doc { broken: false, inner: ManuallyDrop::new(Inner { doc, text, undo, out }), shown: String::new(), version: 0, letters: 0, crlf: false };
        d.apply(state)?;
        Ok(d)
    }

    pub fn text(&self) -> &str {
        &self.shown
    }

    // How long the file is with this text.
    fn size(&self, text: &str) -> u64 {
        (text.len() + if self.crlf { text.bytes().filter(|b| *b == b'\n').count() } else { 0 }) as u64
    }

    // An update from outside. After an error the document is not to be used any more.
    pub fn apply(&mut self, update: &[u8]) -> Result<(), String> {
        check(update)?;
        let i = &self.inner;
        let done = catch_unwind(AssertUnwindSafe(|| {
            let u = Update::decode_v1(update).map_err(|e| e.to_string())?;
            i.doc.transact_mut().apply_update(u).map_err(|e| e.to_string())?;
            let t = i.doc.transact();
            if t.has_missing_updates() {
                return Err("something before it is missing".to_string());
            }
            Ok(i.text.get_string(&t))
        }));
        let text = done.unwrap_or_else(|_| {
            self.broken = true;
            Err("it is damaged".into())
        })?;
        if text.len() > LONGEST {
            return Err("the text is longer than a file can be".into());
        }
        self.show(text);
        Ok(())
    }

    fn show(&mut self, text: String) {
        if text != self.shown {
            self.shown = text;
            self.version += 1;
        }
    }

    // The editor has this text now, with the cursor at this byte.
    pub fn typed(&mut self, new: &str, cursor: Option<usize>) -> Typed {
        if new == self.shown {
            return Typed::Nothing;
        }
        if self.size(new) > TEXT_SIZE && self.size(new) > self.size(&self.shown) {
            return Typed::TooLong;
        }
        self.change(new, cursor);
        Typed::Taken
    }

    // Make this of the text, which came from putting two texts together: as few letters as possible
    // go and come again.
    pub fn take_in(&mut self, new: &str) -> Typed {
        if self.size(new) > TEXT_SIZE {
            return Typed::TooLong;
        }
        let old = std::mem::take(&mut self.shown);
        self.replace(&old, new, &pieces_of(&old, new, None, true));
        Typed::Taken
    }

    fn change(&mut self, new: &str, cursor: Option<usize>) {
        // a server has only \n, and no NUL
        let clean;
        let (new, cursor) = if new.contains(['\r', '\0']) {
            clean = new.replace("\r\n", "\n").replace('\r', "\n").replace('\0', "");
            (clean.as_str(), None)
        } else {
            (new, cursor)
        };
        let old = std::mem::take(&mut self.shown);
        self.replace(&old, new, &hunks(&old, new, cursor));
    }

    // `all` makes `new` of `old`, which is the text until now.
    fn replace(&mut self, old: &str, new: &str, all: &[Hunk]) {
        self.shown = new.into();
        if all.is_empty() {
            return;
        }
        self.version += 1;
        self.letters += all.iter().map(|h| h.with.chars().count() + old[h.at..h.at + h.gone].chars().count()).sum::<usize>();
        let i = &self.inner;
        let mut t = i.doc.transact_mut_with(ME);
        // from the end, so that the places before stay right
        for h in all.iter().rev() {
            if h.gone > 0 {
                i.text.remove_range(&mut t, h.at as u32, h.gone as u32);
            }
            if !h.with.is_empty() {
                i.text.insert(&mut t, h.at as u32, h.with);
            }
        }
    }

    // Take back one's own last change, or make it again. Where that was in the text.
    pub fn undo(&mut self, redo: bool) -> Option<usize> {
        let u = &mut self.inner.undo;
        if !(if redo { u.redo_blocking() } else { u.undo_blocking() }) {
            return None;
        }
        let new = self.inner.text.get_string(&self.inner.doc.transact());
        let mut h = stretch(&self.shown, &new, None);
        h.iter_mut().for_each(|h| whole_words(&self.shown, &new, h));
        self.letters += h.as_ref().map_or(0, |h| h.with.chars().count() + self.shown[h.at..h.at + h.gone].chars().count());
        let at = h.map(|h| h.at + h.with.len());
        self.show(new);
        at
    }

    // What comes next is a step of its own to undo.
    pub fn step(&mut self) {
        self.inner.undo.reset();
    }

    // The updates of what was changed here since the last time.
    pub fn take_out(&mut self) -> Vec<Vec<u8>> {
        std::mem::take(&mut self.inner.out.lock().unwrap())
    }

    // All of it, as an update.
    pub fn state(&self) -> Vec<u8> {
        self.inner.doc.transact().encode_state_as_update_v1(&StateVector::default())
    }

    // What it knows of everybody's typing.
    pub fn vector(&self) -> Vec<u8> {
        self.inner.doc.transact().state_vector().encode_v1()
    }

    // What somebody with this vector lacks.
    pub fn since(&self, vector: &[u8]) -> Result<Vec<u8>, String> {
        // two numbers for each client
        let r = &mut Reader(vector);
        let n = r.count(100_000)?;
        for _ in 0..n {
            r.id()?;
        }
        let v = StateVector::decode_v1(vector).map_err(|e| e.to_string())?;
        Ok(self.inner.doc.transact().encode_state_as_update_v1(&v))
    }

    // `after`: it stays with the letter before it, else with the one behind.
    pub fn place(&self, at: usize, after: bool) -> Option<Place> {
        let mut at = at.min(self.shown.len());
        while !self.shown.is_char_boundary(at) {
            at -= 1;
        }
        let t = self.inner.doc.transact();
        let s = self.inner.text.sticky_index(&t, at as u32, if after { Assoc::Before } else { Assoc::After })?;
        Some(Place { letter: s.id().map(|i| (i.client.get(), i.clock)), after })
    }

    // None: its letter is not here yet, or this is another document.
    pub fn find(&self, p: &Place) -> Option<usize> {
        let assoc = if p.after { Assoc::Before } else { Assoc::After };
        let at = match p.letter {
            None => return Some(if p.after { 0 } else { self.shown.len() }),
            Some((client, clock)) => {
                let s = StickyIndex::from_id(ID::new(ClientID::new(client), clock), assoc);
                catch_unwind(AssertUnwindSafe(|| s.get_offset(&self.inner.doc.transact()).map(|o| o.index as usize))).ok()??
            }
        };
        let mut at = at.min(self.shown.len());
        while !self.shown.is_char_boundary(at) {
            at -= 1;
        }
        Some(at)
    }
}

// Several updates that follow each other, as one.
pub fn joined(updates: &[&[u8]]) -> Result<Vec<u8>, String> {
    match updates {
        [one] => Ok(one.to_vec()),
        all => yrs::merge_updates_v1(all).map_err(|e| e.to_string()),
    }
}

// Does somebody with this vector have what `client` typed in this update? Then they have all of it,
// and all from before. Of one that only deletes nobody can tell: no.
pub fn is_in(update: &[u8], vector: &[u8], client: u64) -> bool {
    let (Ok(u), Ok(v)) = (Update::decode_v1(update), StateVector::decode_v1(vector)) else { return false };
    let client = ClientID::new(client);
    // not `state_vector`: that knows only updates which start with the client's first letter
    let end = u.insertions(true).get(&client).and_then(|r| r.clock_end());
    end.is_some_and(|e| e <= v.get(&client))
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use rand::{prelude::*, rngs::StdRng};
    use std::time::Instant;

    pub fn first(text: &str) -> Vec<u8> {
        let mut d = Doc::new(1, EMPTY).unwrap();
        d.change(text, None);
        d.state()
    }

    const BITS: [&str; 10] = ["a", "\n", "    ", "č", "🙂", "int x = 5;\n", "}", "aa", "ž\n", "x\r\ny"];

    // Something a person could do.
    pub fn edit(text: &str, r: &mut StdRng) -> (String, usize) {
        let c: Vec<char> = text.chars().collect();
        let a = r.random_range(0..=c.len());
        let b = if r.random_bool(0.35) { (a + r.random_range(0..12)).min(c.len()) } else { a };
        let ins = if a == b || r.random_bool(0.3) { BITS[r.random_range(0..BITS.len())] } else { "" };
        let start: String = c[..a].iter().collect::<String>() + ins;
        if r.random_bool(0.03) {
            return (text.replace('a', "bab"), 0);
        }
        let rest: String = c[b..].iter().collect();
        (format!("{start}{rest}"), start.len())
    }

    fn applied(old: &str, all: &[Hunk]) -> String {
        let mut t = old.to_string();
        for h in all.iter().rev() {
            t.replace_range(h.at..h.at + h.gone, h.with);
        }
        t
    }

    #[test]
    fn a_change_is_found_as_small_pieces() {
        // the cursor tells which of the equal letters was typed
        assert_eq!(hunks("aaa", "aaaa", Some(1)), [Hunk { at: 0, gone: 0, with: "a" }]);
        assert_eq!(hunks("aaa", "aaaa", Some(3)), [Hunk { at: 2, gone: 0, with: "a" }]);
        assert_eq!(hunks("žč", "žš", None), [Hunk { at: 2, gone: 2, with: "š" }]);
        // Replace all: only the places
        let old = "speed = speed + 1;\nint x;\nreturn speed;\n";
        let new = old.replace("speed", "velocity");
        let all = hunks(old, &new, None);
        assert_eq!(all.iter().map(|h| (h.at, h.gone, h.with)).collect::<Vec<_>>(), [(0, 5, "velocity"), (8, 5, "velocity"), (33, 5, "velocity")]);
        // lines moved in: a stretch at the start of each
        let all = hunks("one();\ntwo();\nthree();\n", "    one();\n    two();\n    three();\n", None);
        assert_eq!(all.iter().map(|h| (h.at, h.gone, h.with)).collect::<Vec<_>>(), [(0, 0, "    "), (7, 0, "    "), (14, 0, "    ")]);
        // lines gone and lines new, far from each other
        let old: String = (0..50).map(|i| format!("line {i}\n")).collect();
        let new = old.replace("line 5\n", "").replace("line 40\n", "line 40\nnew one\n");
        let all = hunks(&old, &new, None);
        assert_eq!(all.iter().map(|h| (h.gone, h.with.len())).collect::<Vec<_>>(), [(7, 0), (0, 8)]);
        // whatever it is, it gives the new text
        let mut r = StdRng::seed_from_u64(1);
        for _ in 0..3000 {
            let old: String = (0..r.random_range(0..30)).map(|_| BITS[r.random_range(0..BITS.len())]).collect();
            let mut new = old.clone();
            for _ in 0..r.random_range(0..5) {
                new = edit(&new, &mut r).0;
            }
            let all = hunks(&old, &new, r.random_bool(0.5).then(|| r.random_range(0..=new.len())));
            assert_eq!(applied(&old, &all), new, "{old:?}");
            assert!(all.windows(2).all(|w| w[0].at + w[0].gone <= w[1].at), "{all:?}");
            let at = r.random_range(0..=old.len());
            assert!(moved(&all, at) <= new.len(), "{at} {all:?}");
        }
    }

    #[test]
    fn a_place_moves_with_what_is_before_it() {
        let (old, new) = ("one two three", "ONE! two 3 three");
        let all = hunks(old, new, None);
        assert_eq!(moved(&all, old.find("three").unwrap()), new.find("three").unwrap());
        assert_eq!(moved(&[], 5), 5);
        assert_eq!(moved(&hunks("abc", "xabc", None), 0), 0);
    }

    #[test]
    fn three_texts_become_one() {
        assert_eq!(merged("a\nb\nc\n", "a\nb1\nc\n", "0\na\nb\nc\n"), "0\na\nb1\nc\n");
        // the same place: both stay
        let both = merged("x = ;\n", "x = 1;\n", "x = 2;\n");
        assert!(both == "x = 12;\n" || both == "x = 21;\n", "{both}");
    }

    #[test]
    fn undo_takes_back_only_ones_own_typing_and_places_stay() {
        let s = first("one\ntwo\nthree\n");
        let (mut a, mut b) = (Doc::new(10, &s).unwrap(), Doc::new(11, &s).unwrap());
        a.typed("one A\ntwo\nthree\n", Some(5));
        a.take_out().iter().for_each(|m| b.apply(m).unwrap());
        let (cursor, two) = (a.place(5, true).unwrap(), a.place(6, false).unwrap());
        b.typed("B one A\ntwo\nthree\n", Some(2));
        b.take_out().iter().for_each(|m| a.apply(m).unwrap());
        assert_eq!((a.text(), a.find(&cursor), a.find(&two)), ("B one A\ntwo\nthree\n", Some(7), Some(8)));
        assert_eq!(a.undo(false), Some(5));
        assert_eq!((a.text(), a.find(&cursor)), ("B one\ntwo\nthree\n", Some(5)));
        a.undo(true);
        assert_eq!(a.text(), "B one A\ntwo\nthree\n");
        a.take_out().iter().for_each(|m| b.apply(m).unwrap());
        b.undo(false);
        assert_eq!(b.text(), "one A\ntwo\nthree\n");
        assert_eq!(b.undo(false), None);
        // as JSON, and back
        for p in [&cursor, &two, &a.place(0, true).unwrap(), &a.place(99, false).unwrap()] {
            assert_eq!(Place::read(&p.json()).as_ref(), Some(p));
        }
        for wrong in [json!(null), json!({ "assoc": 0 }), json!({ "tname": "x", "assoc": 0 }), json!({ "tname": "t", "assoc": 1 }), json!({ "item": { "client": 0, "clock": 1 }, "assoc": 0 }), json!({ "item": { "client": 5, "clock": -1 }, "assoc": 0 })] {
            assert_eq!(Place::read(&wrong), None, "{wrong}");
        }
        // a letter nobody has typed here
        assert_eq!(a.find(&Place { letter: Some((77, 3)), after: true }), None);
    }

    #[test]
    fn what_a_server_does_not_take_is_never_typed() {
        let mut d = Doc::new(10, EMPTY).unwrap();
        assert_eq!(d.typed("a\r\nb\rc\0d", Some(3)), Typed::Taken);
        assert_eq!(d.text(), "a\nb\ncd");
        let long = "x".repeat(TEXT_SIZE as usize + 1);
        assert_eq!((d.typed(&long, None), d.text()), (Typed::TooLong, "a\nb\ncd"));
        assert_eq!(d.typed(&long[1..], None), Typed::Taken);
        assert_eq!(d.typed("", None), Typed::Taken);
    }

    #[test]
    fn damaged_updates_cost_the_document_at_most() {
        std::panic::set_hook(Box::new(|i| {
            // the ones that are meant to happen are in yrs
            if !i.location().is_some_and(|l| l.file().contains("yrs")) {
                eprintln!("{i}");
            }
        }));
        let mut r = StdRng::seed_from_u64(7);
        let s = first("int main(void) {}\n");
        let (mut refused, mut taken, mut late) = (0, 0, 0);
        let mut slowest = 0.0f64;
        for _ in 0..600 {
            let mut a = Doc::new(10, &s).unwrap();
            for _ in 0..r.random_range(1..12) {
                match r.random_range(0..8) {
                    0 => drop(a.undo(false)),
                    1 => drop(a.undo(true)),
                    _ => {
                        let (t, c) = edit(a.text(), &mut r);
                        a.typed(&t, Some(c));
                    }
                }
            }
            let mut all = a.take_out();
            all.push(a.state());
            all.push(a.since(&Doc::new(3, &s).unwrap().vector()).unwrap());
            for m in &all {
                check(m).unwrap_or_else(|e| panic!("a good one is refused: {e}"));
            }
            for _ in 0..30 {
                let mut m = all[r.random_range(0..all.len())].clone();
                for _ in 0..r.random_range(1..4) {
                    let i = r.random_range(0..m.len());
                    m[i] = r.random();
                }
                if r.random_bool(0.2) {
                    m.truncate(r.random_range(0..=m.len()));
                }
                let mut b = Doc::new(11, &s).unwrap();
                let t = Instant::now();
                match b.apply(&m) {
                    Ok(()) => taken += 1,
                    Err(_) if check(&m).is_ok() => late += 1,
                    Err(_) => refused += 1,
                }
                slowest = slowest.max(t.elapsed().as_secs_f64());
            }
        }
        let _ = std::panic::take_hook();
        println!("{refused} refused, {late} given up later, {taken} taken, the slowest took {:.1} ms", slowest * 1e3);
        assert!(refused > 5000 && slowest < 1.0);
        // much from little
        assert!(check(&[255, 255, 255, 15, 1]).is_err());
        assert!(Doc::new(1, &s).unwrap().since(&[255, 255, 255, 15, 1]).is_err());
    }

    #[test]
    fn what_arrived_is_told_from_the_rest() {
        let mut d = Doc::new(7, &first("abc")).unwrap();
        d.typed("abc one", None);
        let one = d.take_out();
        let after_one = d.vector();
        d.typed("abc two", None);
        let two = d.take_out();
        d.typed("abc", None);
        let less = d.take_out();
        assert!(one.iter().all(|u| is_in(u, &after_one, 7)) && !two.iter().any(|u| is_in(u, &after_one, 7)));
        // also when it does not start with the first letter, and when it deletes something too
        assert!(two.iter().all(|u| is_in(u, &d.vector(), 7)) && !less.iter().any(|u| is_in(u, &d.vector(), 7)));
    }
}
