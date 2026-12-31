// App settings (not per project): the theme, keyboard shortcuts and recent projects.
// Stored in settings.toml in config_dir().

use crate::egui::{Key, Modifiers};
use crate::theme::Appearance;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Action {
    Build,
    Debug,
    OpenProject,
    Settings,
    Save,
    Program,
    Run,
    Halt,
    Step,
    StepOver,
    Reset,
    RunToCursor,
    DuplicateUp,
    DuplicateDown,
    QuickMenu,
    FindFile,
    NewFile,
    Find,
    Replace,
}

impl Action {
    pub const ALL: [Action; 19] = [
        Action::Build,
        Action::Program,
        Action::Debug,
        Action::OpenProject,
        Action::Settings,
        Action::Save,
        Action::Run,
        Action::Halt,
        Action::Step,
        Action::StepOver,
        Action::Reset,
        Action::RunToCursor,
        Action::DuplicateUp,
        Action::DuplicateDown,
        Action::QuickMenu,
        Action::FindFile,
        Action::NewFile,
        Action::Find,
        Action::Replace,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Action::Build => "build",
            Action::Debug => "debug",
            Action::OpenProject => "open_project",
            Action::Settings => "settings",
            Action::Save => "save",
            Action::Program => "program",
            Action::Run => "run",
            Action::Halt => "halt",
            Action::Step => "step",
            Action::StepOver => "step_over",
            Action::Reset => "reset",
            Action::RunToCursor => "run_to_cursor",
            Action::DuplicateUp => "duplicate_up",
            Action::DuplicateDown => "duplicate_down",
            Action::QuickMenu => "quick_menu",
            Action::FindFile => "find_file",
            Action::NewFile => "new_file",
            Action::Find => "find",
            Action::Replace => "replace",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Action::Build => "Build",
            Action::Debug => "Debug (build, program, run)",
            Action::OpenProject => "Open project",
            Action::Settings => "Settings",
            Action::Save => "Save file",
            Action::Program => "Program",
            Action::Run => "Run",
            Action::Halt => "Halt",
            Action::Step => "Step into",
            Action::StepOver => "Step over",
            Action::Reset => "Reset",
            Action::RunToCursor => "Run to cursor",
            Action::DuplicateUp => "Duplicate line up",
            Action::DuplicateDown => "Duplicate line down",
            Action::QuickMenu => "Quick menu",
            Action::FindFile => "Find file",
            Action::NewFile => "New file",
            Action::Find => "Find",
            Action::Replace => "Find and replace",
        }
    }

    pub fn default_keys(self) -> &'static str {
        match self {
            Action::Build => "Cmd+B",
            Action::Debug => "Cmd+D",
            Action::OpenProject => "Cmd+K O",
            Action::Settings => "Cmd+,",
            Action::Save => "Cmd+S",
            Action::Run => "F5",
            Action::Halt => "Shift+F5",
            Action::Step => "F11",
            Action::StepOver => "F10",
            Action::DuplicateUp => "Ctrl+Shift+Up",
            Action::DuplicateDown => "Ctrl+Shift+Down",
            Action::QuickMenu => "Cmd+Shift+P",
            Action::FindFile => "Cmd+P",
            Action::NewFile => "Cmd+N",
            Action::Find => "Cmd+F",
            Action::Replace => "Cmd+H",
            Action::Program | Action::Reset | Action::RunToCursor => "",
        }
    }
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Settings {
    // "system", "light" or "dark"
    pub appearance: Appearance,
    pub recent: Vec<PathBuf>,
    // action id -> keys, e.g. "Cmd+K O"; missing ids use the default
    pub shortcuts: BTreeMap<String, String>,
    // None in tests: they never touch the user's file
    #[serde(skip)]
    pub file: Option<PathBuf>,
}

// MPSDE's own folder: ~/Library/Application Support/mpsde on macOS,
// $XDG_CONFIG_HOME/mpsde (default ~/.config/mpsde) elsewhere. None in tests: they must not touch
// what the user has there.
pub fn config_dir() -> Option<PathBuf> {
    if cfg!(test) {
        return None;
    }
    let home = std::env::var_os("HOME").filter(|h| !h.is_empty()).map(PathBuf::from);
    if cfg!(target_os = "macos") {
        return Some(home?.join("Library/Application Support/mpsde"));
    }
    let base = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).filter(|p| p.is_absolute()).or_else(|| Some(home?.join(".config")))?;
    Some(base.join("mpsde"))
}

// Write a file whole or not at all: a crash halfway leaves the one before, and another window never
// reads half of it. `mode` is there from the start, so a private file is never open to others.
// `flush` waits until the disk has it, for when the power fails: too slow for something written
// between two key presses.
pub fn write_whole(file: &Path, bytes: &[u8], mode: u32, flush: bool) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    if let Some(d) = file.parent() {
        std::fs::create_dir_all(d)?;
    }
    // a link stays one
    let file = &file.canonicalize().unwrap_or(file.to_path_buf());
    let part = file.with_extension(format!("{}.part", std::process::id()));
    // left over from a crash
    let _ = std::fs::remove_file(&part);
    let write = || {
        let mut f = std::fs::File::options().write(true).create_new(true).mode(mode).open(&part)?;
        f.write_all(bytes)?;
        if flush {
            f.sync_all()?;
        }
        std::fs::rename(&part, file)
    };
    write().inspect_err(|_| {
        let _ = std::fs::remove_file(&part);
    })
}

impl Settings {
    pub fn load() -> Settings {
        Settings::at(config_dir().map(|d| d.join("settings.toml")))
    }

    fn at(file: Option<PathBuf>) -> Settings {
        let s = file.as_deref().and_then(Settings::read).unwrap_or_default();
        Settings { file, ..s }
    }

    fn read(file: &Path) -> Option<Settings> {
        let mut s: Settings = toml::from_str(&std::fs::read_to_string(file).ok()?).ok()?;
        s.recent.retain(|p| p.is_absolute());
        Some(s)
    }

    // Change something and save it. The file is read again first: what another MPSDE window changed
    // in it meanwhile stays, and counts here too from now on.
    pub fn change(&mut self, f: impl FnOnce(&mut Settings)) -> Result<(), String> {
        if let Some(now) = self.file.as_deref().and_then(Settings::read) {
            *self = Settings { file: self.file.take(), ..now };
        }
        f(self);
        let file = self.file.as_deref().ok_or("not saved: HOME is not set")?;
        let text = toml::to_string_pretty(self).map_err(|e| e.to_string())?;
        write_whole(file, text.as_bytes(), 0o644, true).map_err(|e| e.to_string())
    }

    pub fn keys_text(&self, a: Action) -> String {
        self.shortcuts.get(a.id()).cloned().unwrap_or_else(|| a.default_keys().to_string())
    }

    pub fn set_keys(&mut self, a: Action, text: &str) {
        if text == a.default_keys() {
            self.shortcuts.remove(a.id());
        } else {
            self.shortcuts.insert(a.id().into(), text.trim().into());
        }
    }

    // Every valid, non-empty shortcut.
    pub fn table(&self) -> Vec<(Action, Vec<Stroke>)> {
        Action::ALL.iter().filter_map(|&a| parse(&self.keys_text(a)).ok().filter(|s| !s.is_empty()).map(|s| (a, s))).collect()
    }

    pub fn add_recent(&mut self, p: &Path) {
        self.recent.retain(|r| r != p);
        self.recent.insert(0, p.to_path_buf());
        self.recent.truncate(10);
    }
}

// One key press with its modifiers. Cmd is the macOS Command (super) key.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Stroke {
    pub cmd: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub key: Key,
}

impl Stroke {
    pub fn from_event(key: Key, m: Modifiers) -> Stroke {
        Stroke { cmd: m.command || m.mac_cmd, ctrl: m.ctrl, alt: m.alt, shift: m.shift, key }.here(cfg!(target_os = "macos"))
    }

    // Without a Command key Ctrl does its job: Cmd+B is pressed as Ctrl+B there.
    fn here(self, mac: bool) -> Stroke {
        if mac { self } else { Stroke { cmd: self.cmd || self.ctrl, ctrl: false, ..self } }
    }

    fn no_mods(&self) -> bool {
        !(self.cmd || self.ctrl || self.alt || self.shift)
    }

    // A key that types text when a text field has focus (letters, digits, Enter, ...).
    pub fn types_text(&self) -> bool {
        let n = self.key.name();
        let function_key = n.len() > 1 && n.starts_with('F') && n[1..].chars().all(|c| c.is_ascii_digit());
        !(self.cmd || self.ctrl || function_key)
    }
}

pub fn parse(text: &str) -> Result<Vec<Stroke>, String> {
    let mut out = Vec::new();
    for word in text.split_whitespace() {
        let mut s = Stroke { cmd: false, ctrl: false, alt: false, shift: false, key: Key::A };
        let parts: Vec<&str> = word.split('+').collect();
        let (key, mods) = parts.split_last().unwrap();
        for m in mods {
            match m.to_lowercase().as_str() {
                "cmd" | "command" | "super" | "meta" | "⌘" => s.cmd = true,
                "ctrl" | "control" | "⌃" => s.ctrl = true,
                "alt" | "option" | "opt" | "⌥" => s.alt = true,
                "shift" | "⇧" => s.shift = true,
                other => return Err(format!("unknown modifier `{other}`")),
            }
        }
        let upper = key.to_uppercase();
        s.key = Key::from_name(key).or_else(|| Key::from_name(&upper)).ok_or_else(|| format!("unknown key `{key}`"))?;
        out.push(s);
    }
    Ok(out)
}

pub fn format(strokes: &[Stroke]) -> String {
    strokes
        .iter()
        .map(|s| {
            let mut t = String::new();
            for (on, name) in [(s.ctrl, "Ctrl+"), (s.alt, "Alt+"), (s.shift, "Shift+"), (s.cmd, "Cmd+")] {
                if on {
                    t.push_str(name);
                }
            }
            t.push_str(s.key.symbol_or_name());
            t
        })
        .collect::<Vec<_>>()
        .join(" ")
}

// macOS style, for menus and hover text: ⌘K O
pub fn symbols(strokes: &[Stroke]) -> String {
    strokes
        .iter()
        .map(|s| {
            let mut t = String::new();
            for (on, sym) in [(s.ctrl, "⌃"), (s.alt, "⌥"), (s.shift, "⇧"), (s.cmd, "⌘")] {
                if on {
                    t.push_str(sym);
                }
            }
            t.push_str(s.key.symbol_or_name());
            t
        })
        .collect::<Vec<_>>()
        .join(" ")
}

// Follows key presses through chords such as Cmd+K O.
#[derive(Default)]
pub struct Matcher {
    pending: Vec<Stroke>,
    since: Option<Instant>,
}

const CHORD_TIMEOUT: Duration = Duration::from_millis(1500);

impl Matcher {
    pub fn pending(&self) -> Option<&[Stroke]> {
        (!self.pending.is_empty()).then_some(&self.pending[..])
    }

    pub fn feed(&mut self, s: Stroke, table: &[(Action, Vec<Stroke>)]) -> Option<Action> {
        if self.since.is_some_and(|t| t.elapsed() > CHORD_TIMEOUT) {
            self.pending.clear();
        }
        let mut seq = std::mem::take(&mut self.pending);
        seq.push(s);
        let mut prefix = false;
        for (a, keys) in table {
            if keys.len() >= seq.len() && seq.iter().zip(keys).enumerate().all(|(i, (got, want))| stroke_matches(i, got, want)) {
                if keys.len() == seq.len() {
                    return Some(*a);
                }
                prefix = true;
            }
        }
        if prefix {
            self.pending = seq;
            self.since = Some(Instant::now());
            None
        } else if seq.len() > 1 {
            // not part of a chord: try the key on its own
            self.feed(s, table)
        } else {
            None
        }
    }
}

// Does a key press start one of the shortcuts?
pub fn starts_shortcut(s: Stroke, table: &[(Action, Vec<Stroke>)]) -> bool {
    table.iter().any(|(_, keys)| keys.first().is_some_and(|k| stroke_matches(0, &s, k)))
}

// The second key of a chord may be pressed with Cmd still held: Cmd+K O also takes Cmd+K Cmd+O.
fn stroke_matches(i: usize, got: &Stroke, want: &Stroke) -> bool {
    let want = &want.here(cfg!(target_os = "macos"));
    got == want || i > 0 && want.no_mods() && got.key == want.key && got.cmd && !got.ctrl && !got.alt && !got.shift
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ctrl_is_cmd_where_there_is_no_command_key() {
        let one = |t: &str| parse(t).unwrap()[0];
        assert_eq!(one("Ctrl+B").here(false), one("Cmd+B"));
        assert_ne!(one("Ctrl+B").here(true), one("Cmd+B"));
        // every default parses, and no two start with the same key
        let table = Settings::default().table();
        assert_eq!(table.len(), Action::ALL.iter().filter(|a| !a.default_keys().is_empty()).count());
        for (a, k) in &table {
            assert!(table.iter().all(|(b, l)| a == b || k[0].here(false) != l[0].here(false)), "{a:?}");
        }
    }

    #[test]
    fn two_windows_keep_each_others_settings() {
        let d = std::env::temp_dir().canonicalize().unwrap().join(format!("mpsde-settings-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let file = d.join("new/settings.toml");
        let open = || Settings::at(Some(file.clone()));
        let (mut one, mut two) = (open(), open());
        let (a, b) = (Path::new("/p/a.mpsde"), Path::new("/p/b.mpsde"));
        one.change(|s| s.add_recent(a)).unwrap();
        one.change(|s| s.set_keys(Action::Run, "F6")).unwrap();
        two.change(|s| s.add_recent(b)).unwrap();
        two.change(|s| s.appearance = Appearance::Light).unwrap();
        one.change(|s| s.set_keys(Action::Halt, "F7")).unwrap();
        for s in [&one, &open()] {
            assert_eq!((s.recent.as_slice(), s.appearance), (&[b.to_path_buf(), a.to_path_buf()][..], Appearance::Light));
            assert_eq!((s.keys_text(Action::Run).as_str(), s.keys_text(Action::Halt).as_str()), ("F6", "F7"));
        }
        // back to the default in one window, and another change in the other one
        one.change(|s| s.set_keys(Action::Run, Action::Run.default_keys())).unwrap();
        two.change(|s| s.add_recent(a)).unwrap();
        assert!(!open().shortcuts.contains_key("run") && open().recent == [a, b]);
        assert_eq!(std::fs::read_dir(file.parent().unwrap()).unwrap().count(), 1, "no other file is left");

        // deleted, or not readable any more: this window's settings are written, not empty ones
        for broken in [None, Some("recent = [")] {
            match broken {
                None => std::fs::remove_file(&file).unwrap(),
                Some(t) => std::fs::write(&file, t).unwrap(),
            }
            two.change(|_| {}).unwrap();
            assert_eq!((open().recent, open().appearance), (vec![a.to_path_buf(), b.to_path_buf()], Appearance::Light));
        }
        // a link to a file kept elsewhere stays a link
        let real = d.join("real.toml");
        std::fs::rename(&file, &real).unwrap();
        std::os::unix::fs::symlink(&real, &file).unwrap();
        two.change(|s| s.appearance = Appearance::Dark).unwrap();
        assert!(file.is_symlink() && std::fs::read_to_string(&real).unwrap().contains("dark"));
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn appearance_is_saved_and_older_files_still_load() {
        let mut s: Settings = toml::from_str("recent = [\"/a/b.mpsde\"]\n[shortcuts]\nrun = \"F6\"\n").unwrap();
        assert_eq!(s.appearance, Appearance::System);
        s.appearance = Appearance::Light;
        let text = toml::to_string_pretty(&s).unwrap();
        let back: Settings = toml::from_str(&text).unwrap();
        assert_eq!(back.appearance, Appearance::Light);
        assert_eq!(back.keys_text(Action::Run), "F6");
        assert_eq!(back.recent, s.recent);
    }
}
