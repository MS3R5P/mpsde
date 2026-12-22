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
}

impl Action {
    pub const ALL: [Action; 12] = [
        Action::Build,
        Action::Debug,
        Action::OpenProject,
        Action::Settings,
        Action::Save,
        Action::Program,
        Action::Run,
        Action::Halt,
        Action::Step,
        Action::StepOver,
        Action::Reset,
        Action::RunToCursor,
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
}

// MPSDE's own folder: ~/Library/Application Support/mpsde on macOS,
// $XDG_CONFIG_HOME/mpsde (default ~/.config/mpsde) elsewhere.
pub fn config_dir() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").filter(|h| !h.is_empty()).map(PathBuf::from);
    if cfg!(target_os = "macos") {
        return Some(home?.join("Library/Application Support/mpsde"));
    }
    let base = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).filter(|p| p.is_absolute()).or_else(|| Some(home?.join(".config")))?;
    Some(base.join("mpsde"))
}

impl Settings {
    pub fn file() -> Option<PathBuf> {
        Some(config_dir()?.join("settings.toml"))
    }

    pub fn load() -> Settings {
        let mut s: Settings = Self::file().and_then(|f| std::fs::read_to_string(f).ok()).and_then(|t| toml::from_str(&t).ok()).unwrap_or_default();
        s.recent.retain(|p| p.is_absolute());
        s
    }

    pub fn save(&self) -> Result<(), String> {
        let f = Self::file().ok_or("HOME is not set")?;
        if let Some(d) = f.parent() {
            std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
        }
        std::fs::write(&f, toml::to_string_pretty(self).map_err(|e| e.to_string())?).map_err(|e| e.to_string())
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
        Stroke { cmd: m.mac_cmd || m.command && !m.ctrl, ctrl: m.ctrl && !m.command, alt: m.alt, shift: m.shift, key }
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

// The second key of a chord may be pressed with Cmd still held: Cmd+K O also takes Cmd+K Cmd+O.
fn stroke_matches(i: usize, got: &Stroke, want: &Stroke) -> bool {
    got == want || i > 0 && want.no_mods() && got.key == want.key && got.cmd && !got.ctrl && !got.alt && !got.shift
}

#[cfg(test)]
mod tests {
    use super::*;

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
