// The open source file and its editor state. A file without unsaved changes is read again when it
// changes on disk (edited in Zed, a git checkout, ...); unsaved changes are never replaced on their
// own. Files with unsaved changes stay in memory when another file is opened, and a copy is kept in
// MPSDE's settings folder, so that quitting or a crash does not lose them.

use crate::syntax::{self, Span};
use crate::unsaved::{self, Slot};
use crate::workspace::{Stamp, Workspace};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

// Quiet time after the last key press before the copy is written and #if branches are worked out.
const SETTLE: Duration = Duration::from_millis(600);

// A longer file is previewed only up to here.
const PEEK: u64 = 512 * 1024;

// A file's text as edited, and what is needed to write it back the way it was.
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Buffer {
    pub text: String,
    // the text on disk when it was read or saved
    saved: String,
    // every line ends with \r\n on disk (the text here has \n)
    crlf: bool,
    // not UTF-8: every byte is one character
    latin1: bool,
    // the file's when it was read: with another one the file on disk is another one
    #[serde(skip)]
    stamp: Option<Stamp>,
    // changed on disk while there were unsaved changes here
    #[serde(skip)]
    pub conflict: bool,
    // a text on a server that is open for typing (remote/typing.rs): what is typed goes there at
    // once, and what others type comes in, so there is nothing to save and nothing to read again
    #[serde(skip)]
    pub live: bool,
}

impl Buffer {
    fn read(files: &Workspace, p: &Path) -> Result<Buffer, String> {
        // the stamp first: a change in between is then seen as one
        let stamp = files.stamp(p);
        Buffer::decode(files.read(p)?, stamp)
    }

    fn decode(bytes: Vec<u8>, stamp: Option<Stamp>) -> Result<Buffer, String> {
        if bytes.contains(&0) {
            return Err("a binary file, not shown".into());
        }
        let (text, latin1) = match String::from_utf8(bytes) {
            Ok(t) => (t, false),
            Err(e) => (e.into_bytes().iter().map(|&b| b as char).collect(), true),
        };
        let ends = text.matches("\r\n").count();
        // mixed line ends stay in the text as they are
        let crlf = ends > 0 && ends == text.matches('\n').count();
        let text = if crlf { text.replace("\r\n", "\n") } else { text };
        Ok(Buffer { saved: text.clone(), text, crlf, latin1, stamp, conflict: false, live: false })
    }

    pub fn dirty(&self) -> bool {
        !self.live && self.text != self.saved
    }

    fn bytes(&self) -> Result<Vec<u8>, String> {
        let text = if self.crlf { self.text.replace("\r\n", "\n").replace('\n', "\r\n") } else { self.text.clone() };
        if !self.latin1 {
            return Ok(text.into_bytes());
        }
        text.chars().map(|c| u8::try_from(c as u32).map_err(|_| format!("`{c}` does not exist in this file's encoding (Latin-1)"))).collect()
    }

    // Is the file on disk another one than the text this started from?
    fn disk_differs(&mut self, files: &Workspace, p: &Path) -> bool {
        let now = files.stamp(p);
        if now == self.stamp {
            return self.conflict;
        }
        // touched, but the same text
        if let Ok(d) = Buffer::read(files, p)
            && d.saved == self.saved
        {
            self.stamp = d.stamp;
            self.conflict = false;
            return false;
        }
        self.conflict = true;
        true
    }

    fn save(&mut self, files: &Workspace, p: &Path, overwrite: bool) -> Result<(), String> {
        if !overwrite && self.disk_differs(files, p) {
            return Err("changed on disk too: use Reload or Overwrite above the source".into());
        }
        files.write(p, &self.bytes()?)?;
        self.saved = self.text.clone();
        self.stamp = files.stamp(p);
        self.conflict = false;
        Ok(())
    }
}

pub struct SourceView {
    pub files: Workspace,
    pub path: Option<PathBuf>,
    pub buf: Buffer,
    // the text's lines, and their syntax colors
    pub lines: Vec<String>,
    // goes up with every change of the text
    pub version: u64,
    pub spans: Vec<Vec<Span>>,
    // the laid out text, kept until the text, the greyed lines or the theme change
    pub job: Option<(u64, crate::egui::text::LayoutJob)>,
    // where the context menu was opened: the line, and the variable there (columns, expression)
    pub menu_line: u32,
    pub menu_var: Option<(usize, usize, String)>,
    pub cursor: Option<u32>,
    pub scroll_to: Option<u32>,
    // bring the cursor's line into view: it was moved by a command, not by typing
    pub follow: bool,
    pub error: Option<String>,
    pub modified: Option<SystemTime>,
    // lines in #if branches the compiler leaves out (greyed), worked out in the background
    pub inactive: Vec<bool>,
    pub cond_wanted: bool,
    pub cond_error: Option<String>,
    // files opened before, the last one first
    pub opened: Vec<PathBuf>,
    // other files with unsaved changes
    others: BTreeMap<PathBuf, Buffer>,
    // where the copy of unsaved changes goes, and the lock that says it is this window's
    backup: Option<PathBuf>,
    slot: Option<Slot>,
    edited: Option<Instant>,
    checked: Instant,
    // a live text was changed here and that is not handed on yet. `true`: by a command
    pub typed: Option<bool>,
    // live texts that were left with something typed in them
    pub left: Vec<(PathBuf, String)>,
    // how far down the text was drawn last, and how much of it is seen
    pub scrolled: Option<(f32, f32)>,
    // others typed above: so much further down it is drawn next
    pub shift: f32,
}

impl Default for SourceView {
    fn default() -> Self {
        SourceView {
            files: Workspace::default(),
            path: None,
            buf: Buffer::default(),
            lines: Vec::new(),
            version: 0,
            spans: Vec::new(),
            job: None,
            menu_line: 0,
            menu_var: None,
            cursor: None,
            scroll_to: None,
            follow: false,
            error: None,
            modified: None,
            inactive: Vec::new(),
            cond_wanted: false,
            cond_error: None,
            opened: Vec::new(),
            others: BTreeMap::new(),
            backup: None,
            slot: None,
            edited: None,
            checked: Instant::now(),
            typed: None,
            left: Vec::new(),
            scrolled: None,
            shift: 0.0,
        }
    }
}

impl SourceView {
    pub fn open(&mut self, path: &Path) {
        if self.path.as_deref() == Some(path) {
            self.refresh();
            return;
        }
        self.set_aside();
        self.opened.retain(|p| p != path);
        self.opened.insert(0, path.to_path_buf());
        self.opened.truncate(50);
        self.path = Some(path.to_path_buf());
        self.cursor = None;
        self.menu_var = None;
        match self.others.remove(path) {
            Some(b) => {
                self.buf = b;
                self.error = None;
                self.modified = self.files.stamp(path).map(|s| s.modified);
                self.text_changed();
                self.cond_wanted = true;
            }
            None => self.load(),
        }
    }

    // A file's text without opening it, as it would open: with its unsaved changes. True when it is
    // only the beginning of a very long one.
    pub fn peek(&self, p: &Path) -> Result<(String, bool), String> {
        if self.path.as_deref() == Some(p) && self.error.is_none() {
            return Ok((self.buf.text.clone(), false));
        }
        if let Some(b) = self.others.get(p) {
            return Ok((b.text.clone(), false));
        }
        // one more byte tells whether that is all
        let mut start = self.files.read_start(p, PEEK + 1)?;
        if start.len() as u64 <= PEEK {
            return Buffer::decode(start, None).map(|b| (b.text, false));
        }
        start.truncate(PEEK as usize);
        if start.contains(&0) {
            return Err("a binary file, not shown".into());
        }
        Ok((String::from_utf8_lossy(&start).replace("\r\n", "\n"), true))
    }

    // Keep the open file's unsaved changes while another file is shown.
    fn set_aside(&mut self) {
        let typed = self.typed.take().is_some();
        (self.scrolled, self.shift) = (None, 0.0);
        if let Some(p) = self.path.take() {
            if self.buf.dirty() {
                self.others.insert(p, std::mem::take(&mut self.buf));
            } else if self.buf.live && typed {
                self.left.push((p, std::mem::take(&mut self.buf.text)));
            }
        }
    }

    // Read the open file from disk; unsaved changes are dropped.
    fn load(&mut self) {
        let Some(p) = &self.path else { return };
        match Buffer::read(&self.files, p) {
            Ok(b) => {
                self.buf = b;
                self.error = None;
            }
            Err(e) => {
                self.buf = Buffer { stamp: self.files.stamp(p), ..Default::default() };
                self.error = Some(format!("{}: {e}", p.display()));
            }
        }
        self.modified = self.buf.stamp.map(|s| s.modified);
        self.text_changed();
        self.cond_wanted = true;
    }

    // Read the open file again, unless that would drop unsaved changes.
    pub fn refresh(&mut self) {
        if self.buf.live {
            return;
        }
        if self.buf.dirty() {
            if let Some(p) = &self.path {
                self.buf.disk_differs(&self.files, p);
            }
        } else {
            self.load();
        }
    }

    fn text_changed(&mut self) {
        self.version += 1;
        self.lines = self.buf.text.split('\n').map(|l| l.trim_end_matches('\r').to_string()).collect();
        self.spans = syntax::highlight(&self.lines);
    }

    // The text in the editor was changed by the user.
    pub fn on_edit(&mut self) {
        self.text_changed();
        self.edited = Some(Instant::now());
        if self.buf.live {
            self.typed.get_or_insert(false);
        }
    }

    // The live text as it is now, after others typed in it or when it is shown first.
    pub fn show_live(&mut self, text: String) {
        self.buf = Buffer { text, live: true, ..Default::default() };
        self.error = None;
        self.typed = None;
        self.text_changed();
        self.edited = Some(Instant::now());
    }

    // It is not open for typing any more: show the file as it is in the project.
    pub fn end_live(&mut self) {
        self.typed = None;
        if self.buf.live {
            self.load();
        }
    }

    pub fn show_line(&mut self, path: &Path, line: u32) {
        if self.path.as_deref() != Some(path) {
            self.open(path);
        }
        self.scroll_to = Some(line);
    }

    pub fn poll(&mut self) {
        if self.edited.is_some_and(|t| t.elapsed() >= SETTLE) {
            self.edited = None;
            self.cond_wanted = true;
            self.write_backup();
        }
        if self.checked.elapsed() < Duration::from_millis(500) {
            return;
        }
        self.checked = Instant::now();
        let Some(p) = &self.path else { return };
        if !self.buf.live && self.files.stamp(p) != self.buf.stamp {
            self.refresh();
        }
    }

    // ---- unsaved changes

    pub fn is_dirty(&self, p: &Path) -> bool {
        self.others.contains_key(p) || self.path.as_deref() == Some(p) && self.buf.dirty()
    }

    pub fn dirty_files(&self) -> Vec<PathBuf> {
        let open = self.path.iter().filter(|_| self.buf.dirty());
        self.others.keys().chain(open).cloned().collect()
    }

    pub fn save(&mut self, p: &Path, overwrite: bool) -> Result<(), String> {
        let named = |e: String| format!("{} not saved: {e}", p.file_name().unwrap_or_default().to_string_lossy());
        if self.path.as_deref() == Some(p) {
            self.buf.save(&self.files, p, overwrite).map_err(named)?;
            self.modified = self.buf.stamp.map(|s| s.modified);
            self.cond_wanted = true;
        } else if let Some(b) = self.others.get_mut(p) {
            b.save(&self.files, p, overwrite).map_err(named)?;
            self.others.remove(p);
        }
        self.write_backup();
        Ok(())
    }

    // Take the file from disk again and drop its unsaved changes.
    pub fn reload(&mut self, p: &Path) {
        self.others.remove(p);
        if self.path.as_deref() == Some(p) {
            self.edited = None;
            self.load();
        }
        self.write_backup();
    }

    // `gone` was deleted: close it, or the files in it, and drop their unsaved changes.
    pub fn forget(&mut self, gone: &Path) {
        self.others.retain(|p, _| !p.starts_with(gone));
        self.opened.retain(|p| !p.starts_with(gone));
        if self.path.as_ref().is_some_and(|p| p.starts_with(gone)) {
            self.path = None;
            self.buf = Buffer::default();
            self.error = None;
            self.edited = None;
            self.modified = None;
            self.cursor = None;
            self.menu_var = None;
            self.inactive.clear();
            self.text_changed();
        }
        self.write_backup();
    }

    // Files were renamed or moved: `to` gives a path's new place.
    pub fn relocate(&mut self, to: impl Fn(&Path) -> PathBuf) {
        if let Some(p) = &mut self.path {
            *p = to(p);
            self.cond_wanted = true;
        }
        self.opened.iter_mut().for_each(|p| *p = to(p));
        self.others = std::mem::take(&mut self.others).into_iter().map(|(p, b)| (to(&p), b)).collect();
        self.write_backup();
    }

    // ---- the copy of unsaved changes

    // Take back what windows that are gone left of this project in `dir`, and keep a copy of our own
    // there from now on. The copies of windows that are still open are left alone.
    pub fn restore_left(&mut self, dir: &Path, project: &str) -> Result<Restored, String> {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let mut left = Vec::new();
        for s in unsaved::left_over(dir, project)? {
            match read_copy(&s.file) {
                Ok(c) => left.push((s, c)),
                // it stays: it may be from a newer MPSDE
                Err(e) => eprintln!("copy of unsaved changes: {}: {e}", s.file.display()),
            }
        }
        // the last written one goes on as ours, so that its texts are the ones in the editor
        let own = if left.first().is_some_and(|(s, _)| s.can_stay()) { left.remove(0).0 } else { unsaved::free(dir, project)? };
        let mut out = Restored { back: self.restore(own.file.clone()), other: Vec::new() };
        self.slot = Some(own);
        let mut rest = Vec::new();
        for (s, c) in left {
            let all = c.len();
            let (n, other) = self.take_back(c);
            out.back += n;
            out.other.extend(other.keys().cloned());
            rest.push((s, all, other));
        }
        out.other.sort();
        out.other.dedup();
        // first into our copy, and only then out of the others: a crash in between loses nothing
        self.write_copy().map_err(|e| e.to_string())?;
        for (s, all, other) in rest {
            let written = s.written();
            let r = match other.len() {
                0 => std::fs::remove_file(&s.file),
                n if n == all => Ok(()),
                // it keeps its age, which says whose texts are the newer ones
                _ => write_json(&s.file, &other).and_then(|_| std::fs::File::options().write(true).open(&s.file)?.set_modified(written)),
            };
            r.map_err(|e| format!("{}: {e}", s.file.display()))?;
        }
        Ok(out)
    }

    // Use `file` for the copy, and take back what an earlier session left in it.
    pub fn restore(&mut self, file: PathBuf) -> usize {
        let kept = read_copy(&file).unwrap_or_default();
        self.backup = Some(file);
        self.take_back(kept).0
    }

    // How many files have unsaved changes again, and those that have other ones here already.
    fn take_back(&mut self, kept: Copies) -> (usize, Copies) {
        let mut n = 0;
        let mut other = Copies::new();
        for (p, mut b) in kept {
            let here = if self.path.as_ref() == Some(&p) { Some(&self.buf).filter(|b| b.dirty()) } else { self.others.get(&p) };
            if let Some(h) = here {
                if h.text != b.text {
                    other.insert(p, b);
                }
                continue;
            }
            match Buffer::read(&self.files, &p) {
                // someone saved the same text
                Ok(d) if d.saved == b.text => continue,
                Ok(d) => {
                    b.conflict = d.saved != b.saved;
                    b.stamp = d.stamp;
                }
                Err(_) => b.conflict = true,
            }
            n += 1;
            if self.path.as_ref() == Some(&p) {
                self.buf = b;
                self.error = None;
                self.text_changed();
                self.cond_wanted = true;
            } else {
                self.others.insert(p, b);
            }
        }
        (n, other)
    }

    pub fn write_backup(&self) {
        if let Err(e) = self.write_copy() {
            eprintln!("copy of unsaved changes: {e}");
        }
    }

    fn write_copy(&self) -> std::io::Result<()> {
        let Some(file) = &self.backup else { return Ok(()) };
        let mut all: BTreeMap<&Path, &Buffer> = self.others.iter().map(|(p, b)| (p.as_path(), b)).collect();
        if let Some(p) = &self.path
            && self.buf.dirty()
        {
            all.insert(p, &self.buf);
        }
        if all.is_empty() {
            return match std::fs::remove_file(file) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            };
        }
        write_json(file, &all)
    }
}

type Copies = BTreeMap<PathBuf, Buffer>;

// What came back when a project was opened.
pub struct Restored {
    // files with unsaved changes again
    pub back: usize,
    // files of which another window left other changes: those stay in its copy
    pub other: Vec<PathBuf>,
}

fn read_copy(file: &Path) -> Result<Copies, String> {
    serde_json::from_slice(&std::fs::read(file).map_err(|e| e.to_string())?).map_err(|e| e.to_string())
}

// whole or not at all: a half written copy would lose the one before it
fn write_json(file: &Path, all: &impl Serialize) -> std::io::Result<()> {
    crate::settings::write_whole(file, &serde_json::to_vec(all)?, 0o600, false)
}

// ---- typing help (positions count characters, as egui's cursors do)

// One step of indentation as the file does it: a tab if its first indented line starts with one.
pub fn indent_unit(text: &str) -> &'static str {
    match text.lines().find(|l| l.starts_with(['\t', ' ']) && !l.trim().is_empty() && !l.starts_with(" *")) {
        Some(l) if l.starts_with('\t') => "\t",
        _ => "    ",
    }
}

// What Enter types: a new line as far in as this one, one step more after an opening brace.
pub fn new_line(text: &str, at: usize) -> String {
    let before: String = text.chars().take(at).collect();
    let line = before.rsplit('\n').next().unwrap_or("");
    let lead: String = line.chars().take_while(|c| matches!(c, ' ' | '\t')).collect();
    let more = if line.trim_end().ends_with('{') { indent_unit(text) } else { "" };
    format!("\n{lead}{more}")
}

// Move the lines of a selection one step in or out. Returns the text and the selection's new ends.
pub fn shift_lines(text: &str, from: usize, to: usize, out: bool) -> (String, usize, usize) {
    let unit = indent_unit(text);
    let (mut a, mut b) = (from, to);
    let mut at = 0;
    let mut lines = Vec::new();
    for l in text.split('\n') {
        let len = l.chars().count();
        // a selection that ends at the start of a line does not take that line
        let inside = at + len >= from && (at < to || at == from);
        let mut new = l.to_string();
        if inside && !out && !l.trim().is_empty() {
            new = format!("{unit}{l}");
            let n = unit.chars().count();
            a += if at < from { n } else { 0 };
            b += n;
        } else if inside && out {
            let n = if l.starts_with('\t') { 1 } else { l.chars().take(4).take_while(|c| *c == ' ').count() };
            new = l.chars().skip(n).collect();
            a -= if at < from { n.min(from - at) } else { 0 };
            b -= n.min(to.saturating_sub(at));
        }
        lines.push(new);
        at += len + 1;
    }
    (lines.join("\n"), a, b.max(a))
}

// Copy the lines of the selection (character positions) above or below themselves. The selection
// comes back on the copy the arrow points to, so that pressing again goes on the same way.
pub fn duplicate_lines(text: &str, from: usize, to: usize, up: bool) -> (String, usize, usize) {
    let chars: Vec<char> = text.chars().collect();
    // a selection that ends at the start of a line does not take that line
    let last = if to > from && chars[to - 1] == '\n' { to - 1 } else { to };
    let start = chars[..from].iter().rposition(|c| *c == '\n').map_or(0, |i| i + 1);
    let end = chars[last..].iter().position(|c| *c == '\n').map_or(chars.len(), |i| last + i);
    let copy = &chars[start..end];
    let out = chars[..end].iter().chain(&['\n']).chain(copy).chain(&chars[end..]).collect();
    let moved = if up { 0 } else { copy.len() + 1 };
    (out, from + moved, to + moved)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("mpsde-source-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn edit(s: &mut SourceView, text: &str) {
        s.buf.text = text.into();
        s.on_edit();
    }

    #[test]
    fn saving_keeps_tabs_line_ends_and_encoding() {
        let d = dir("bytes");
        for (i, bytes) in [&b"a\tb\r\n\tc\r\n"[..], b"a\n\tb", b"a\r\nb\nc\r\n", b"// 25 \xB0C\nx\n", "// 25 \u{b0}C\n".as_bytes(), b""].iter().enumerate() {
            let p = d.join(format!("{i}.c"));
            std::fs::write(&p, bytes).unwrap();
            let mut s = SourceView::default();
            s.open(&p);
            assert_eq!(s.error, None);
            s.save(&p, false).unwrap();
            assert_eq!(&std::fs::read(&p).unwrap(), bytes, "file {i}");
        }
        // a new line in a \r\n file ends like the others
        let p = d.join("0.c");
        let mut s = SourceView::default();
        s.open(&p);
        edit(&mut s, "a\tb\nnew\n\tc\n");
        s.save(&p, false).unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), b"a\tb\r\nnew\r\n\tc\r\n");
        // a character Latin-1 does not have: nothing is written
        let p = d.join("3.c");
        s.open(&p);
        edit(&mut s, "\u{20ac}\n");
        assert!(s.save(&p, false).is_err());
        assert_eq!(std::fs::read(&p).unwrap(), b"// 25 \xB0C\nx\n");
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn unsaved_changes_survive_other_files_disk_changes_and_a_restart() {
        let d = dir("unsaved");
        let (a, b, copy) = (d.join("a.c"), d.join("b.c"), d.join("copy/x.json"));
        std::fs::write(&a, "a\n").unwrap();
        std::fs::write(&b, "b\n").unwrap();
        let mut s = SourceView::default();
        assert_eq!(s.restore(copy.clone()), 0);
        s.open(&a);
        edit(&mut s, "a edited\n");
        s.open(&b);
        assert_eq!(s.buf.text, "b\n");
        assert_eq!(s.dirty_files(), [a.clone()]);
        s.open(&a);
        assert_eq!(s.buf.text, "a edited\n");
        s.open(&a);
        s.refresh();
        assert_eq!(s.buf.text, "a edited\n");
        s.write_backup();

        // the next session has them again; meanwhile the file changed on disk
        std::fs::write(&a, "a from git\n").unwrap();
        let mut s = SourceView::default();
        assert_eq!(s.restore(copy.clone()), 1);
        s.open(&a);
        assert_eq!(s.buf.text, "a edited\n");
        assert!(s.buf.conflict && s.save(&a, false).is_err());
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "a from git\n");
        s.save(&a, true).unwrap();
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "a edited\n");
        assert!(!copy.exists() && s.dirty_files().is_empty());

        // reload drops the changes, of a file in the background too
        edit(&mut s, "a again\n");
        s.open(&b);
        s.reload(&a);
        assert!(s.dirty_files().is_empty());
        s.open(&a);
        assert_eq!(s.buf.text, "a edited\n");
        std::fs::remove_dir_all(d).unwrap();
    }

    // A window that opens the project whose copies are in `d`/unsaved.
    fn window(d: &Path) -> (SourceView, Restored) {
        let mut s = SourceView::default();
        let r = s.restore_left(&d.join("unsaved"), "p").unwrap();
        (s, r)
    }

    fn copies(d: &Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(d.join("unsaved")).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).filter(|n| !n.ends_with(".lock")).collect();
        v.sort();
        v
    }

    fn type_in(s: &mut SourceView, p: &Path, text: &str) {
        s.open(p);
        edit(s, text);
        s.write_backup();
    }

    #[test]
    fn two_windows_keep_their_own_copies() {
        let d = dir("two");
        let (a, b) = (d.join("a.c"), d.join("b.c"));
        std::fs::write(&a, "a\n").unwrap();
        std::fs::write(&b, "b\n").unwrap();
        // copies of another project, and one nobody can read, are not touched
        std::fs::create_dir_all(d.join("unsaved")).unwrap();
        for other in ["p2.json", "p2-1.json", "p-x.json", "p-7.json"] {
            std::fs::write(d.join("unsaved").join(other), "?").unwrap();
        }
        let others = copies(&d);
        let mine = || copies(&d).into_iter().filter(|n| !others.contains(n)).collect::<Vec<_>>();
        let (mut one, _) = window(&d);
        type_in(&mut one, &a, "one\n");
        // the second one takes nothing over, and going without changes deletes nothing
        let (mut two, r) = window(&d);
        assert!(r.back == 0 && two.dirty_files().is_empty());
        two.write_backup();
        assert_eq!(mine(), ["p-1.json"]);
        type_in(&mut two, &a, "two\n");
        type_in(&mut two, &b, "b two\n");
        assert_eq!(mine(), ["p-1.json", "p-2.json"]);
        // the first is closed with its changes: a third one gets them, and only them
        drop(one);
        let (three, r) = window(&d);
        assert_eq!((r.back, r.other.len(), three.peek(&a).unwrap().0.as_str(), three.dirty_files()), (1, 0, "one\n", vec![a.clone()]));
        // both are closed: the changes of both come back into one copy
        two.reload(&a);
        drop((two, three));
        let (last, r) = window(&d);
        assert_eq!((r.back, r.other.len(), last.dirty_files()), (2, 0, vec![a, b]));
        assert_eq!(mine().len(), 1);
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn two_versions_of_a_file_are_both_kept() {
        let d = dir("versions");
        let (a, b) = (d.join("a.c"), d.join("b.c"));
        std::fs::write(&a, "a\n").unwrap();
        std::fs::write(&b, "b\n").unwrap();
        let (mut one, _) = window(&d);
        let (mut two, _) = window(&d);
        type_in(&mut two, &a, "newer\n");
        type_in(&mut two, &b, "same\n");
        type_in(&mut one, &a, "older\n");
        type_in(&mut one, &b, "same\n");
        let age = |n: &str, secs: u64| {
            let f = std::fs::File::options().write(true).open(d.join("unsaved").join(n)).unwrap();
            f.set_modified(SystemTime::now() - Duration::from_secs(secs)).unwrap();
        };
        age("p-1.json", 200);
        age("p-2.json", 100);
        drop((one, two));
        // however often it is opened, the newer one is in the editor
        for _ in 0..3 {
            let (s, r) = window(&d);
            assert_eq!((r.back, r.other, s.peek(&a).unwrap().0.as_str(), s.peek(&b).unwrap().0.as_str()), (2, vec![a.clone()], "newer\n", "same\n"));
            assert_eq!(copies(&d), ["p-1.json", "p-2.json"]);
        }
        // saved: then the older one comes, as a change to what is on disk now
        let (mut s, _) = window(&d);
        s.save(&a, false).unwrap();
        s.save(&b, false).unwrap();
        drop(s);
        let (mut s, r) = window(&d);
        s.open(&a);
        assert_eq!((r.back, r.other.len(), s.buf.text.as_str(), s.buf.conflict), (1, 0, "older\n", true));
        s.reload(&a);
        assert!(copies(&d).is_empty() && std::fs::read_to_string(&a).unwrap() == "newer\n");
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn the_copy_of_an_older_mpsde_comes_back() {
        let d = dir("older");
        let (a, b) = (d.join("a.c"), d.join("b.c"));
        std::fs::write(&a, "a\n").unwrap();
        std::fs::write(&b, "b\n").unwrap();
        // as 0.4.1 wrote it
        std::fs::create_dir_all(d.join("unsaved")).unwrap();
        let old = serde_json::json!({ a.to_str().unwrap(): { "text": "a old\n", "saved": "a\n", "crlf": false, "latin1": false } });
        std::fs::write(d.join("unsaved/p.json"), old.to_string()).unwrap();
        let (s, r) = window(&d);
        assert_eq!((r.back, s.peek(&a).unwrap().0.as_str(), copies(&d)), (1, "a old\n", vec!["p-1.json".to_string()]));
        assert!(!s.others[&a].conflict);
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn a_crashed_window_leaves_its_copy_to_the_next() {
        // this test again, as the window that will be killed
        if let Some(d) = std::env::var_os("MPSDE_TEST_CRASH").map(PathBuf::from) {
            let (mut s, _) = window(&d);
            type_in(&mut s, &d.join("a.c"), "not saved\n");
            std::fs::write(d.join("ready"), "").unwrap();
            std::thread::sleep(Duration::from_secs(30));
            return;
        }
        let d = dir("crash");
        let a = d.join("a.c");
        std::fs::write(&a, "a\n").unwrap();
        let name = "source::tests::a_crashed_window_leaves_its_copy_to_the_next";
        let mut c = std::process::Command::new(std::env::current_exe().unwrap());
        let mut other = c.args(["--exact", name]).env("MPSDE_TEST_CRASH", &d).stdout(std::process::Stdio::null()).spawn().unwrap();
        let t = Instant::now();
        while !d.join("ready").exists() {
            assert!(t.elapsed().as_secs() < 20 && other.try_wait().unwrap().is_none());
            std::thread::sleep(Duration::from_millis(10));
        }
        // while it lives its copy is its own
        assert_eq!(window(&d).1.back, 0);
        other.kill().unwrap();
        other.wait().unwrap();
        let (s, r) = window(&d);
        assert_eq!((r.back, s.peek(&a).unwrap().0.as_str()), (1, "not saved\n"));
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn a_file_changed_on_disk_is_not_overwritten() {
        let d = dir("conflict");
        let a = d.join("a.c");
        std::fs::write(&a, "one\n").unwrap();
        let mut s = SourceView::default();
        s.open(&a);
        edit(&mut s, "mine\n");
        std::fs::write(&a, "theirs, longer\n").unwrap();
        assert!(s.save(&a, false).is_err());
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "theirs, longer\n");
        s.reload(&a);
        assert_eq!(s.buf.text, "theirs, longer\n");
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn a_peek_shows_unsaved_changes_and_opens_nothing() {
        let d = dir("peek");
        let at = |n: &str, t: &[u8]| {
            std::fs::write(d.join(n), t).unwrap();
            d.join(n)
        };
        let (a, b) = (at("a.c", b"a\r\nb\r\n"), at("b.c", b"b\n"));
        let (bin, long) = (at("x.elf", b"\x7fELF\0"), at("long.c", "line č\n".repeat(100_000).as_bytes()));
        let mut s = SourceView::default();
        assert_eq!(s.peek(&a).unwrap(), ("a\nb\n".into(), false));
        assert!(s.path.is_none());
        s.open(&a);
        edit(&mut s, "changed\n");
        assert_eq!(s.peek(&a).unwrap().0, "changed\n");
        s.open(&b);
        assert_eq!(s.peek(&a).unwrap().0, "changed\n");
        assert_eq!(s.opened, [b, a]);
        assert!(s.peek(&bin).unwrap_err().contains("binary"));
        let (text, cut) = s.peek(&long).unwrap();
        assert!(cut && text.starts_with("line č\n") && text.len() <= PEEK as usize + 4);
        assert!(s.peek(&d.join("gone.c")).is_err());
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn enter_and_tab_follow_the_indentation() {
        assert_eq!(new_line("    a;", 6), "\n    ");
        assert_eq!(new_line("if (x) {", 8), "\n    ");
        assert_eq!(new_line("\tif (x) {", 9), "\n\t\t");
        assert_eq!(new_line("a;", 2), "\n");
        let t = "a\nb\n\nc\n";
        assert_eq!(shift_lines(t, 0, 4, false), ("    a\n    b\n\nc\n".into(), 0, 12));
        assert_eq!(shift_lines("    a\n    b\n\nc\n", 0, 12, true), (t.into(), 0, 4));
        assert_eq!(shift_lines("\ta\n  b", 1, 6, true), ("a\nb".into(), 0, 3));
        assert_eq!(shift_lines("ab\ncd", 1, 4, false), ("    ab\n    cd".into(), 5, 12));
    }

    #[test]
    fn lines_are_duplicated_up_and_down() {
        let t = "ab\ncdé\n\nx";
        assert_eq!(duplicate_lines(t, 4, 4, false), ("ab\ncdé\ncdé\n\nx".into(), 8, 8));
        assert_eq!(duplicate_lines(t, 4, 4, true), ("ab\ncdé\ncdé\n\nx".into(), 4, 4));
        // the last line, an empty one, and nothing at all
        assert_eq!(duplicate_lines(t, 9, 9, false), ("ab\ncdé\n\nx\nx".into(), 11, 11));
        assert_eq!(duplicate_lines(t, 7, 7, false), ("ab\ncdé\n\n\nx".into(), 8, 8));
        assert_eq!(duplicate_lines("", 0, 0, false), ("\n".into(), 1, 1));
        // two lines; the same when the selection ends at the start of the next one
        assert_eq!(duplicate_lines(t, 1, 5, false), ("ab\ncdé\nab\ncdé\n\nx".into(), 8, 12));
        assert_eq!(duplicate_lines(t, 0, 7, false), ("ab\ncdé\nab\ncdé\n\nx".into(), 7, 14));
    }
}
