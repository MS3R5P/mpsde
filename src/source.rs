// The open source file. Reloaded when it changes on disk (edited in Zed, a git checkout, ...).

use crate::syntax::{self, Span};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

pub struct SourceView {
    pub path: Option<PathBuf>,
    pub lines: Vec<String>,
    // syntax colors per line, made when the file is read
    pub spans: Vec<Vec<Span>>,
    // the variable a context menu was opened on: line, columns, expression
    pub menu_var: Option<(u32, usize, usize, String)>,
    pub cursor: Option<u32>,
    pub scroll_to: Option<u32>,
    pub error: Option<String>,
    pub modified: Option<SystemTime>,
    // lines in #if branches the compiler leaves out (greyed), worked out in the background
    pub inactive: Vec<bool>,
    pub cond_wanted: bool,
    pub cond_error: Option<String>,
    // modified time and size when read: a change in either reloads the file
    stamp: Option<(SystemTime, u64)>,
    checked: Instant,
}

impl Default for SourceView {
    fn default() -> Self {
        SourceView { path: None, lines: Vec::new(), spans: Vec::new(), menu_var: None, cursor: None, scroll_to: None, error: None, modified: None, inactive: Vec::new(), cond_wanted: false, cond_error: None, stamp: None, checked: Instant::now() }
    }
}

impl SourceView {
    pub fn open(&mut self, path: &Path) {
        self.path = Some(path.to_path_buf());
        self.cursor = None;
        self.load();
    }

    pub fn load(&mut self) {
        let Some(p) = &self.path else { return };
        match std::fs::read_to_string(p) {
            Ok(text) => {
                self.lines = text.lines().map(|l| l.replace('\t', "    ")).collect();
                self.spans = syntax::highlight(&self.lines);
                self.error = None;
            }
            Err(e) => {
                self.lines.clear();
                self.spans.clear();
                self.error = Some(format!("{}: {e}", p.display()));
            }
        }
        self.stamp = stamp(p);
        self.cond_wanted = true;
        self.modified = self.stamp.map(|s| s.0);
    }

    pub fn show_line(&mut self, path: &Path, line: u32) {
        if self.path.as_deref() != Some(path) {
            self.open(path);
        }
        self.scroll_to = Some(line);
    }

    pub fn check_reload(&mut self) {
        if self.checked.elapsed() < Duration::from_millis(500) {
            return;
        }
        self.checked = Instant::now();
        let Some(p) = &self.path else { return };
        if stamp(p) != self.stamp {
            self.load();
        }
    }
}

pub fn stamp(p: &Path) -> Option<(SystemTime, u64)> {
    std::fs::metadata(p).ok().and_then(|m| Some((m.modified().ok()?, m.len())))
}
