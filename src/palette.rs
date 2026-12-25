// The quick menu (Cmd+Shift+P): one field, and below it the commands that match. Some commands
// turn it into another list: variables to watch, changed files to git add, branches, files. Commit
// and the terminal have a window of their own in the same place.

use crate::app::Target;
use crate::egui::{self, Align2, Id, Key, Margin, Modifiers, Rect, RichText, ScrollArea, Sense, Stroke as Line, StrokeKind, Ui, pos2, vec2};
use crate::git::{Branch, Change, Kind, Staged, Worktree};
use crate::gui::Gui;
use crate::icons::{self, Icon};
use crate::panes::{Mark, append_line, file_icon, source_id, status_mark};
use crate::settings::{self, Action};
use crate::syntax::{self, Span};
use crate::terminal::Terminal;
use crate::theme;
use crate::widgets;
use std::collections::HashMap;
use std::path::PathBuf;

const WIDTH: f32 = 620.0;
const ROW: f32 = 30.0;
const ROWS: f32 = 12.0;
const MOST: usize = 300;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Mode {
    Commands,
    Watch,
    GitAdd,
    Branch,
    Worktree,
    File,
    Commit,
    Terminal,
}

impl Mode {
    fn prompt(self) -> &'static str {
        match self {
            Mode::Commands => "What do you want to do?",
            Mode::Watch => "Variable, struct or expression to watch",
            Mode::GitAdd => "Filter changed files",
            Mode::Branch => "Branch to switch to",
            Mode::Worktree => "Worktree to open this project in",
            Mode::File => "File to open",
            Mode::Commit | Mode::Terminal => "",
        }
    }
}

#[derive(Clone, PartialEq, Debug)]
enum Act {
    Do(Action),
    Go(Mode),
    NewProject,
    Connect,
    Disconnect,
    CleanBuild,
    CleanProgram,
    CleanDebug,
    Push,
    Pull,
    // run this in the terminal
    Shell(String),
    Watch(String),
    Switch(Branch),
    Open(PathBuf),
    Tree(Worktree),
    // the row with Select all, Deselect all and the button that does it
    Top,
    Tick(PathBuf, Change),
}

struct Item {
    text: String,
    // grey, after the text
    more: String,
    // grey, at the right: the shortcut, or why it is not possible now
    right: String,
    on: bool,
    act: Act,
}

impl Item {
    fn new(text: impl Into<String>, act: Act) -> Item {
        Item { text: text.into(), more: String::new(), right: String::new(), on: true, act }
    }
}

pub struct Menu {
    mode: Mode,
    query: String,
    pick: usize,
    // the picked column of the top row
    column: usize,
    // files ticked or unticked here; the others are as git has them
    ticks: HashMap<PathBuf, bool>,
    items: Vec<Item>,
    // what `items` were made from: the query, the git state and the Files tree
    made: Option<(String, usize, usize)>,
    // scroll to the picked row: it was moved with the keys
    follow: bool,
    // what had the keyboard before
    before: Option<Id>,
    // opened with its own shortcut or button and not from the commands: Esc closes it
    direct: bool,
    preview: Option<Preview>,
}

// The picked file's text beside the list of files.
struct Preview {
    path: PathBuf,
    // or why there is none
    text: Result<Vec<String>, String>,
    spans: Vec<Vec<Span>>,
    cut: bool,
}

// How well `text` fits what was typed: lower is better, None is not at all. Every word must be in it.
fn fit(text: &str, query: &str) -> Option<usize> {
    let t = text.to_lowercase();
    let mut sum = 0;
    for w in query.to_lowercase().split_whitespace() {
        let starts = |i: usize| i == 0 || !t[..i].ends_with(char::is_alphanumeric);
        let best = t.match_indices(w).map(|(i, _)| if i == 0 { 0 } else if starts(i) { 1 } else { 2 }).min();
        sum += match best {
            Some(b) => b,
            // the letters in their order: `gad` finds git add
            None => {
                let mut left = t.chars();
                w.chars().all(|c| left.any(|x| x == c)).then_some(10)?
            }
        };
    }
    Some(sum)
}

fn best(items: Vec<Item>, query: &str) -> Vec<Item> {
    let mut v: Vec<(usize, Item)> = items.into_iter().filter_map(|i| Some((fit(&i.text, query)?, i))).collect();
    v.sort_by_key(|(s, _)| *s);
    v.into_iter().map(|(_, i)| i).collect()
}

// `terminal >> "make size"`, or just `>> make size`: the command for the terminal.
fn typed_command(query: &str) -> Option<String> {
    let q = query.trim_start();
    let word = q.split(['>', ' ']).next().unwrap_or("").to_lowercase();
    let rest = if matches!(word.as_str(), "terminal" | "term") { q[word.len()..].trim_start() } else { q };
    let command = rest.strip_prefix('>')?.trim_start_matches('>').trim();
    let inner = ['"', '\''].iter().find_map(|c| command.strip_prefix(*c)?.strip_suffix(*c));
    // a quote that is not closed yet
    let open = |c: &str| c.starts_with('"') && c.matches('"').count() == 1;
    Some(inner.unwrap_or(if open(command) { &command[1..] } else { command }).trim().to_string())
}

fn files(n: usize) -> String {
    format!("{n} file{}", if n == 1 { "" } else { "s" })
}

impl Menu {
    fn new(mode: Mode, before: Option<Id>) -> Menu {
        Menu { mode, query: String::new(), pick: 0, column: 0, ticks: HashMap::new(), items: Vec::new(), made: None, follow: true, before, direct: false, preview: None }
    }

    fn go(&mut self, mode: Mode) {
        *self = Menu::new(mode, self.before);
    }

    // The shortcuts that work while it is open. In the terminal Ctrl+P is the shell's, where Ctrl is
    // also what stands for Cmd.
    pub fn takes(&self, a: Action) -> bool {
        a == Action::QuickMenu || a == Action::FindFile && (self.mode != Mode::Terminal || cfg!(target_os = "macos"))
    }

    // Move the pick with the arrow keys.
    fn arrows(&mut self, i: &mut egui::InputState) {
        let n = self.items.len().max(1);
        for (key, by) in [(Key::ArrowDown, 1), (Key::ArrowUp, n - 1)] {
            for _ in 0..i.count_and_consume_key(Modifiers::NONE, key) {
                self.pick = (self.pick + by) % n;
                self.follow = true;
            }
        }
    }

    // Esc, and Backspace with nothing typed: (back to the commands, close)
    fn leaves(&self, i: &mut egui::InputState) -> (bool, bool) {
        let first = self.direct || self.mode == Mode::Commands;
        if i.consume_key(Modifiers::NONE, Key::Escape) {
            return (!first, first);
        }
        (!first && self.query.is_empty() && i.consume_key(Modifiers::NONE, Key::Backspace), false)
    }

    fn esc(&self) -> &'static str {
        if self.direct { "Esc closes" } else { "Esc goes back" }
    }

    // The field at the top. It keeps the keyboard.
    fn field(&mut self, ui: &mut Ui, width: f32) {
        let c = theme::c();
        let (r, _) = ui.allocate_exact_size(vec2(width, 46.0), Sense::hover());
        icons::paint(ui.painter(), Rect::from_center_size(pos2(r.left() + 22.0, r.center().y), vec2(16.0, 16.0)), Icon::Search, c.tx3);
        let field = egui::TextEdit::singleline(&mut self.query)
            .id(Id::unique("mpsde-menu").with("query"))
            .frame(egui::Frame::NONE)
            .font(theme::ui(15.0))
            .hint_text(RichText::new(self.mode.prompt()).font(theme::ui(15.0)).color(c.tx3))
            .margin(Margin::same(0))
            .align(Align2::LEFT_CENTER);
        let field = ui.put(Rect::from_min_max(r.min + vec2(40.0, 8.0), r.max - vec2(14.0, 8.0)), field);
        if !field.has_focus() {
            field.request_focus();
        }
        widgets::hline(ui);
    }

    fn ticked(&self, p: &PathBuf, c: Change) -> bool {
        self.ticks.get(p).copied().unwrap_or(c.staged == Staged::Yes)
    }

    // What the ticks change: files to add, files to take back out.
    fn changes<'a>(&self, all: impl Iterator<Item = (&'a PathBuf, &'a Change)>) -> (Vec<PathBuf>, Vec<PathBuf>) {
        let (mut add, mut remove) = (Vec::new(), Vec::new());
        for (p, c) in all {
            match self.ticks.get(p) {
                Some(true) if c.staged != Staged::Yes => add.push(p.clone()),
                Some(false) if c.staged != Staged::No => remove.push(p.clone()),
                _ => {}
            }
        }
        (add, remove)
    }

    // Tick or untick what is listed. A conflict is not taken along: adding it says it is solved.
    fn tick_all(&mut self, on: bool) {
        for i in &self.items {
            if let Act::Tick(p, c) = &i.act
                && !(on && c.kind == Kind::Conflict)
            {
                self.ticks.insert(p.clone(), on);
            }
        }
    }
}

impl Gui {
    // The shortcut again closes it. The one of the files and the one of the commands change over.
    pub fn toggle_menu(&mut self, mode: Mode) {
        match self.menu.as_ref().map(|m| m.mode) {
            Some(Mode::File) if mode != Mode::File => self.open_menu(mode),
            Some(m) if m == mode || mode == Mode::Commands => self.close_menu(),
            _ if self.app.is_some() || mode == Mode::Commands => self.open_menu(mode),
            _ => {}
        }
    }

    pub fn open_menu(&mut self, mode: Mode) {
        // from one list to another: the keyboard goes back to where it was before the first one
        let before = match self.menu.take() {
            Some(m) => m.before,
            None => self.ctx.memory(|m| m.focused()),
        };
        self.menu = Some(Menu { direct: true, ..Menu::new(mode, before) });
        self.menu_opened(mode);
    }

    // What a list needs before it is shown.
    fn menu_opened(&mut self, mode: Mode) {
        let Some(app) = self.app.as_mut().filter(|_| mode == Mode::Terminal) else { return };
        if self.terminal.as_ref().is_some_and(|t| t.alive() && t.dir == app.cfg.dir) {
            return;
        }
        self.terminal = None;
        match Terminal::start(&app.cfg.dir, self.ctx.clone()) {
            Ok(t) => self.terminal = Some(t),
            Err(e) => app.status = format!("terminal: {e}"),
        }
    }

    fn close_menu(&mut self) {
        // back to the editor, or wherever the keyboard was
        if let Some(id) = self.menu.take().and_then(|m| m.before) {
            self.focus(id);
        }
    }

    // egui lets nothing under a window like this have the keyboard until the frame after the next,
    // so it is given again then.
    fn focus(&mut self, id: Id) {
        self.ctx.memory_mut(|m| m.request_focus(id));
        self.refocus = Some((id, 1));
    }

    // Why a command cannot be used now.
    fn missing(&self, a: Action) -> Option<&'static str> {
        let Some(app) = &self.app else {
            return (!matches!(a, Action::OpenProject | Action::Settings)).then_some("no project is open");
        };
        let halted = app.target == Target::Halted;
        match a {
            Action::Build if app.cfg.build_command.is_empty() => Some("no build command"),
            Action::Build | Action::Debug if app.build.running || app.chain.is_some() => Some("busy"),
            Action::Program if app.cfg.tool == "sim" => Some("not with the simulator"),
            Action::Program if !app.can_program() => Some("busy"),
            Action::Run | Action::Step | Action::StepOver | Action::RunToCursor if !halted => Some("target not halted"),
            Action::Halt if app.target != Target::Running => Some("target not running"),
            Action::Reset if app.mdb.is_none() => Some("not connected"),
            Action::Save if !app.source.buf.dirty() => Some("nothing to save"),
            Action::RunToCursor | Action::DuplicateUp | Action::DuplicateDown if app.source.cursor.is_none() => Some("no cursor in the source"),
            _ => None,
        }
    }

    fn commands(&self) -> Vec<Item> {
        let mut v = Vec::new();
        let has = self.app.is_some();
        let repo = self.app.as_ref().and_then(|a| a.git.repo.as_deref());
        let git = repo.is_some();
        let lists = [
            ("New watch…", Mode::Watch, has, "no project is open"),
            ("Git add…", Mode::GitAdd, git, "not in a git repository"),
            ("Git commit…", Mode::Commit, git, "not in a git repository"),
            ("Git switch branch…", Mode::Branch, git, "not in a git repository"),
            ("Git switch worktree…", Mode::Worktree, git, "not in a git repository"),
            ("Open file…", Mode::File, has, "no project is open"),
            ("Terminal", Mode::Terminal, has, "no project is open"),
        ];
        for (name, mode, on, why) in lists {
            let note = match mode {
                Mode::Commit => repo.map_or(0, |r| r.changes.values().filter(|c| c.staged != Staged::No).count()),
                _ => 0,
            };
            let keys = |a: Action| self.table.iter().find(|(b, _)| *b == a).map_or(String::new(), |(_, s)| settings::symbols(s));
            let note = if note > 0 { format!("{} added", files(note)) } else if mode == Mode::File { keys(Action::FindFile) } else { String::new() };
            v.push(Item { on, right: if on { note } else { why.into() }, ..Item::new(name, Act::Go(mode)) });
            if mode == Mode::Commit {
                let commits = |n: u32| format!("{n} commit{}", if n == 1 { "" } else { "s" });
                let missing = match repo {
                    None => Some(why),
                    Some(r) if r.remotes.is_empty() => Some("no remote"),
                    Some(r) if r.branch.is_none() => Some("no branch is checked out"),
                    Some(_) if self.app.as_ref().is_some_and(|a| a.git.busy) => Some("busy"),
                    _ => None,
                };
                let (push, pull) = match repo {
                    Some(r) if r.upstream.is_none() => ("a new branch there".into(), String::new()),
                    Some(r) => (if r.ahead > 0 { commits(r.ahead) } else { String::new() }, if r.behind > 0 { commits(r.behind) } else { String::new() }),
                    None => Default::default(),
                };
                let no_upstream = repo.is_some_and(|r| r.upstream.is_none()).then_some("this branch follows none: push it first");
                for (name, act, missing, note) in [("Git push", Act::Push, missing, push), ("Git pull", Act::Pull, missing.or(no_upstream), pull)] {
                    v.push(Item { on: missing.is_none(), right: missing.map_or(note, String::from), ..Item::new(name, act) });
                }
            }
        }
        if let Some(app) = &self.app {
            v.push(if app.mdb.is_none() { Item::new(format!("Connect to {}", app.cfg.tool), Act::Connect) } else { Item::new("Disconnect", Act::Disconnect) });
        }
        // the ones that can be used now come first
        let (now, later): (Vec<Action>, Vec<Action>) = Action::ALL.into_iter().filter(|a| !matches!(a, Action::QuickMenu | Action::FindFile)).partition(|a| self.missing(*a).is_none());
        for a in now.into_iter().chain(later) {
            let keys = self.table.iter().find(|(b, _)| *b == a).map_or(String::new(), |(_, s)| settings::symbols(s));
            let why = self.missing(a);
            let name = if a == Action::OpenProject { "Open project…" } else { a.label() };
            v.push(Item { on: why.is_none(), right: why.map_or(keys, String::from), ..Item::new(name, Act::Do(a)) });
            let clean = match a {
                Action::Build => ("Clean and build", Act::CleanBuild),
                Action::Program => ("Clean, build and program", Act::CleanProgram),
                Action::Debug => ("Clean, build and debug", Act::CleanDebug),
                _ => continue,
            };
            let why = why.or((!self.app.as_ref().is_some_and(|a| a.can_clean())).then_some("no clean command"));
            v.push(Item { on: why.is_none(), right: why.unwrap_or_default().into(), ..Item::new(clean.0, clean.1) });
        }
        v.push(Item::new("New project…", Act::NewProject));
        v
    }

    fn items(&self, mode: Mode, query: &str) -> Vec<Item> {
        if mode == Mode::Commands {
            if let Some(command) = typed_command(query).filter(|_| self.app.is_some()) {
                let text = if command.is_empty() { "Terminal".to_string() } else { format!("Run in the terminal: {command}") };
                return vec![Item::new(text, Act::Shell(command))];
            }
            return best(self.commands(), query);
        }
        let Some(app) = &self.app else { return Vec::new() };
        let repo = app.git.repo.as_deref();
        let root = &app.cfg.source_root;
        let rel = |p: &PathBuf| p.strip_prefix(root).or_else(|_| p.strip_prefix(repo.map_or(root, |r| &r.root))).unwrap_or(p).to_path_buf();
        let named = |p: &PathBuf, act: Act| {
            let r = rel(p);
            let name = r.file_name().map_or(String::new(), |n| n.to_string_lossy().into_owned());
            Item { more: r.parent().map_or(String::new(), |d| d.to_string_lossy().into_owned()), ..Item::new(name, act) }
        };
        match mode {
            Mode::Commands | Mode::Commit | Mode::Terminal => Vec::new(),
            Mode::Watch => {
                let func = app.frames.first().and_then(|f| f.text.split(" (").next()).map(str::trim);
                let locals = func.map(|f| app.dwarf.locals_of(f)).unwrap_or_default();
                let all = locals.into_iter().chain(app.dwarf.globals().into_iter().map(|(n, _, t)| (n, t))).filter(|(n, _)| !n.starts_with("__"));
                let q = query.trim();
                let mut v = best(all.map(|(n, t)| Item { right: app.dwarf.type_name(t), ..Item::new(n, Act::Watch(n.into())) }).collect(), q);
                v.truncate(MOST);
                // anything else MDB can work out, such as motor.speed or buf[3]
                if !q.is_empty() && !v.iter().any(|i| i.text == q) {
                    let at = if v.is_empty() || q.contains(['.', '[', '-', '*', '&']) { 0 } else { v.len() };
                    v.insert(at, Item { more: "as typed".into(), ..Item::new(q, Act::Watch(q.into())) });
                }
                v
            }
            Mode::GitAdd => {
                let hit = |p: &PathBuf| fit(&rel(p).to_string_lossy(), query).is_some_and(|f| f < 10);
                let mut v: Vec<Item> = repo.iter().flat_map(|r| &r.changes).filter(|(p, _)| hit(p)).map(|(p, c)| {
                    let right = match (c.kind, c.staged) {
                        (Kind::Conflict, _) => "conflict",
                        (_, Staged::No) => "",
                        (_, Staged::Partly) => "added, changed again",
                        (_, Staged::Yes) => "added",
                    };
                    Item { right: right.into(), ..named(p, Act::Tick(p.clone(), *c)) }
                }).collect();
                if !v.is_empty() {
                    v.insert(0, Item::new("", Act::Top));
                }
                v
            }
            Mode::Branch => best(
                repo.iter().flat_map(|r| &r.branches).map(|b| {
                    let right = match &b.elsewhere {
                        _ if b.current => "current".into(),
                        Some(w) => format!("in the worktree {}", w.file_name().unwrap_or_default().to_string_lossy()),
                        None if b.remote => "remote".into(),
                        None => String::new(),
                    };
                    Item { right, on: !b.current && b.elsewhere.is_none(), ..Item::new(&b.name, Act::Switch(b.clone())) }
                }).collect(),
                query,
            ),
            Mode::Worktree => best(
                repo.iter().flat_map(|r| &r.worktrees).map(|w| Item {
                    more: w.branch.clone().unwrap_or_default(),
                    right: if w.current { "current".into() } else { String::new() },
                    on: !w.current,
                    ..Item::new(w.name(), Act::Tree(w.clone()))
                }).collect(),
                query,
            ),
            Mode::File => {
                // of files that fit as well: the ones opened before, but not the one that is open
                let opened = |p: &PathBuf| match app.source.opened.iter().position(|o| o == p) {
                    Some(0) if app.source.path.as_ref() == Some(p) => usize::MAX,
                    Some(n) => n,
                    None => usize::MAX - 1,
                };
                let mut hits: Vec<(usize, usize, PathBuf, &PathBuf)> = app.tree.all_files().into_iter().filter_map(|p| {
                    let r = rel(p);
                    let name = r.file_name().map_or(String::new(), |n| n.to_string_lossy().into_owned());
                    // the name counts before the folders it is in
                    let f = fit(&name, query).or_else(|| fit(&r.to_string_lossy(), query).map(|f| f + 20))?;
                    Some((f, opened(p), r, p))
                }).collect();
                hits.sort_by(|a, b| (a.0, a.1, a.2.components().count(), &a.2).cmp(&(b.0, b.1, b.2.components().count(), &b.2)));
                hits.into_iter().take(MOST).map(|(_, _, r, p)| Item { more: r.to_string_lossy().into_owned(), ..named(p, Act::Open(p.clone())) }).collect()
            }
        }
    }

    // The list, made again only when something it shows changed.
    fn fill(&self, m: &mut Menu) {
        let repo = self.app.as_ref().and_then(|a| a.git.repo.clone());
        let made = (m.query.clone(), repo.as_ref().map_or(0, |r| std::sync::Arc::as_ptr(r) as usize), self.app.as_ref().map_or(0, |a| std::sync::Arc::as_ptr(&a.tree) as usize));
        if m.mode == Mode::Commands || m.made.as_ref() != Some(&made) {
            let typed = m.made.as_ref().is_some_and(|x| x.0 != made.0);
            m.items = self.items(m.mode, &m.query);
            if typed {
                // typing picks the best one: below the top row when files are filtered
                m.pick = (m.mode == Mode::GitAdd && !m.query.is_empty()) as usize;
                m.follow = true;
            }
            m.made = Some(made);
        }
        m.pick = m.pick.min(m.items.len().saturating_sub(1));
    }

    pub fn quick_menu(&mut self, ui: &mut Ui) {
        let Some(mut m) = self.menu.take() else { return };
        match m.mode {
            Mode::Commit => return self.commit_window(ui, m),
            Mode::Terminal => return self.terminal_window(ui, m),
            Mode::File => return self.files_window(ui, m),
            _ => {}
        }
        let c = theme::c();
        self.fill(&mut m);
        let repo = self.app.as_ref().and_then(|a| a.git.repo.clone());

        // keys, before the field sees them
        let top = m.items.get(m.pick).is_some_and(|i| i.act == Act::Top);
        let file = m.items.get(m.pick).is_some_and(|i| matches!(i.act, Act::Tick(..)));
        // git add: Space ticks, Enter does it
        let (mut enter, mut apply, mut back, mut leave) = (false, false, false, false);
        let (mut space, mut commit) = (false, false);
        ui.input_mut(|i| {
            m.arrows(i);
            if top {
                m.column = (m.column + i.count_and_consume_key(Modifiers::NONE, Key::ArrowRight)).min(2);
                m.column = m.column.saturating_sub(i.count_and_consume_key(Modifiers::NONE, Key::ArrowLeft));
            }
            commit = m.mode == Mode::GitAdd && i.consume_key(Modifiers::COMMAND, Key::Enter);
            enter = i.consume_key(Modifiers::NONE, Key::Enter);
            if (file || top) && i.consume_key(Modifiers::NONE, Key::Space) {
                i.events.retain(|e| !matches!(e, egui::Event::Text(t) if t == " "));
                space = true;
            }
            (back, leave) = m.leaves(i);
        });
        if back {
            m.go(Mode::Commands);
            self.menu = Some(m);
            ui.ctx().request_repaint();
            return;
        }

        let (add, remove) = m.changes(repo.iter().flat_map(|r| &r.changes));
        let busy = self.app.as_ref().is_some_and(|a| a.git.busy);
        let any = !(add.is_empty() && remove.is_empty());
        if m.mode == Mode::GitAdd {
            // with nothing to do yet, Enter on Select all still selects all
            apply = commit || enter && (any || !top);
            enter = space || enter && !any && top;
        }
        let mut chosen = enter.then_some(m.pick);
        let mut column = None;
        let shown = modal(ui, "list", WIDTH, |ui, width| {
            m.field(ui, width);
            if m.items.is_empty() {
                let text = match m.mode {
                    Mode::GitAdd if m.query.is_empty() => "Nothing has changed since the last commit.",
                    Mode::Watch if m.query.is_empty() => "Type a variable, or build first to have them listed.",
                    _ => "Nothing matches.",
                };
                egui::Frame::new().inner_margin(Margin::symmetric(16, 12)).show(ui, |ui| ui.label(widgets::small(text)));
            }
            let moved = ui.input(|i| i.pointer.delta() != egui::Vec2::ZERO);
            ui.add_space(4.0);
            let mut list = ScrollArea::vertical().id_salt(("menu", m.mode as u8)).max_height(ROW * ROWS).auto_shrink([false, true]);
            if std::mem::take(&mut m.follow) {
                // keep the picked row in the middle; the ends stop by themselves
                list = list.vertical_scroll_offset(((m.pick as f32 + 0.5 - ROWS / 2.0) * ROW).max(0.0));
            }
            list.show_rows(ui, ROW, m.items.len(), |ui, range| {
                for n in range {
                    let item = &m.items[n];
                    let (row, resp) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::click());
                    if resp.hovered() && moved {
                        m.pick = n;
                    }
                    let on = m.pick == n;
                    let body = row.shrink2(vec2(6.0, 0.0));
                    if item.act == Act::Top {
                        column = column.or(top_row(ui, body, on.then_some(&mut m.column), (add.len(), remove.len()), busy));
                        continue;
                    }
                    if on {
                        ui.painter().rect_filled(body, 6.0, c.sel);
                    }
                    let text = format!("{} {}", item.text, item.more);
                    let mut x = body.left() + 12.0;
                    if let Act::Tick(p, ch) = &item.act {
                        let (tick, touched) = (m.ticked(p, *ch), m.ticks.contains_key(p));
                        resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::CheckBox, true, tick, &text));
                        let b = Rect::from_center_size(pos2(x + 7.0, row.center().y), vec2(15.0, 15.0));
                        checkbox(ui, b, tick, !touched && ch.staged == Staged::Partly);
                        let tip = status_mark(ui.painter(), pos2(x + 33.0, row.center().y), Mark::Changed(Change { staged: if ch.kind == Kind::Conflict { ch.staged } else { Staged::No }, ..*ch }));
                        x += 50.0;
                        resp.clone().on_hover_text(tip);
                    } else {
                        resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, item.on, &text));
                    }
                    let mono = matches!(item.act, Act::Watch(_));
                    let font = if mono { theme::mono(13.0) } else { theme::ui(13.0) };
                    let p = ui.painter();
                    let right = p.text(pos2(body.right() - 12.0, row.center().y), Align2::RIGHT_CENTER, &item.right, if mono { theme::mono(12.0) } else { theme::ui(12.0) }, c.tx3);
                    let clip = p.with_clip_rect(Rect::from_min_max(pos2(x, row.top()), pos2(right.left() - 10.0, row.bottom())).intersect(p.clip_rect()));
                    let end = clip.text(pos2(x, row.center().y), Align2::LEFT_CENTER, &item.text, font, if item.on { c.tx } else { c.tx3 }).right();
                    clip.text(pos2(end + 8.0, row.center().y), Align2::LEFT_CENTER, &item.more, theme::ui(12.0), c.tx3);
                    if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                        chosen = Some(n);
                    }
                }
            });
            ui.add_space(4.0);
            widgets::hline(ui);
            let unsaved = self.app.as_ref().map_or(0, |a| a.source.dirty_files().len());
            let commits = settings::symbols(&settings::parse("Cmd+Enter").unwrap_or_default());
            let hint = match m.mode {
                Mode::Commands => "Enter runs it, Esc closes".to_string(),
                Mode::GitAdd if unsaved > 0 => format!("Space ticks, Enter adds, {commits} adds and commits. {} with unsaved changes: git sees them once saved", files(unsaved)),
                Mode::GitAdd => format!("Space ticks, Enter adds, {commits} adds and commits, {}", m.esc()),
                Mode::Watch => format!("Enter adds it to Watches, {}", m.esc()),
                _ => format!("Enter opens it, {}", m.esc()),
            };
            egui::Frame::new().inner_margin(Margin::symmetric(16, 7)).show(ui, |ui| ui.label(widgets::faint(hint)));
        });
        if leave || shown.backdrop_response.clicked() {
            self.menu = Some(m);
            return self.close_menu();
        }

        if top && chosen == Some(m.pick) {
            column = Some(m.column);
            chosen = None;
        }
        match column {
            Some(0) | Some(1) => {
                m.tick_all(column == Some(0));
            }
            Some(_) => apply = true,
            None => {}
        }
        if apply && !busy && (any || commit) {
            if !any {
                // everything is added already
                m.go(Mode::Commit);
                self.menu = Some(m);
                return;
            }
            self.menu = Some(m);
            self.close_menu();
            if let Some(app) = &mut self.app {
                app.commit_next = commit;
                app.stage(add, remove);
            }
            return;
        }
        let act = chosen.and_then(|n| m.items.get(n)).filter(|i| i.on).map(|i| i.act.clone());
        match act {
            Some(Act::Tick(p, c)) => {
                m.pick = chosen.unwrap_or(m.pick);
                let on = !m.ticked(&p, c);
                m.ticks.insert(p, on);
                self.menu = Some(m);
            }
            Some(Act::Go(mode)) => {
                m.go(mode);
                self.menu = Some(m);
                self.menu_opened(mode);
                ui.ctx().request_repaint();
            }
            Some(Act::Shell(command)) => {
                m.go(Mode::Terminal);
                self.menu = Some(m);
                self.menu_opened(Mode::Terminal);
                if let Some(t) = self.terminal.as_mut().filter(|_| !command.is_empty()) {
                    t.run(&command);
                }
                ui.ctx().request_repaint();
            }
            Some(a) => {
                self.menu = Some(m);
                self.close_menu();
                self.act(a);
            }
            None => self.menu = Some(m),
        }
    }

    // The commit message, and below it what is about to be committed.
    fn commit_window(&mut self, ui: &mut Ui, mut m: Menu) {
        let c = theme::c();
        let Some(app) = &mut self.app else { return };
        let repo = app.git.repo.clone();
        let root = app.cfg.source_root.clone();
        let changes = || repo.iter().flat_map(|r| &r.changes);
        let added: Vec<(&PathBuf, &Change)> = changes().filter(|(_, c)| c.staged != Staged::No).collect();
        let left = changes().filter(|(_, c)| c.staged != Staged::Yes).count();
        // before the text field sees them
        let (send, esc) = ui.input_mut(|i| (i.consume_key(Modifiers::COMMAND, Key::Enter), i.consume_key(Modifiers::NONE, Key::Escape)));
        let (back, leave) = (esc && !m.direct, esc && m.direct);
        let can = !added.is_empty() && !app.git.busy && !app.commit_text.trim().is_empty();
        let (mut commit, mut add) = (send && can, false);
        let shown = modal(ui, "commit", WIDTH, |ui, width| {
            let branch = repo.as_ref().map_or(String::new(), |r| r.head());
            widgets::bar(ui, 44.0, (18.0, 18.0), |ui| {
                ui.label(RichText::new("Commit").font(theme::semibold(15.0)));
                ui.label(RichText::new(format!("to {branch}")).font(theme::mono(12.0)).color(c.tx2));
            }, |_| {});
            egui::Frame::new().inner_margin(Margin { left: 16, right: 16, top: 0, bottom: 12 }).show(ui, |ui| {
                let field = egui::TextEdit::multiline(&mut app.commit_text)
                    .id(Id::unique("mpsde-commit-message"))
                    .font(theme::mono(13.0))
                    .hint_text(RichText::new("What changed, and why").font(theme::mono(13.0)).color(c.tx3))
                    .margin(Margin::symmetric(10, 8))
                    .desired_rows(5)
                    .desired_width(width - 32.0);
                let field = ScrollArea::vertical().id_salt("commit-message").max_height(180.0).show(ui, |ui| ui.add(field)).inner;
                if !field.has_focus() {
                    field.request_focus();
                }
            });
            widgets::hline(ui);
            ui.add_space(8.0);
            if added.is_empty() {
                egui::Frame::new().inner_margin(Margin::symmetric(18, 4)).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(widgets::small(if left > 0 { "Nothing is added yet, so there is nothing to commit." } else { "Nothing has changed since the last commit." }));
                        add = left > 0 && widgets::Btn::new("Add files…").line().small().show(ui).clicked();
                    });
                });
            }
            ScrollArea::vertical().id_salt("commit-files").max_height(24.0 * 9.0).auto_shrink([false, true]).show(ui, |ui| {
                for (p, ch) in &added {
                    let (row, r) = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::hover());
                    let y = row.center().y;
                    let tip = status_mark(ui.painter(), pos2(row.left() + 26.0, y), Mark::Changed(**ch));
                    let name = p.strip_prefix(&root).unwrap_or(p).to_string_lossy();
                    ui.painter().text(pos2(row.left() + 44.0, y), Align2::LEFT_CENTER, name, theme::ui(12.0), c.tx);
                    if ch.staged == Staged::Partly {
                        ui.painter().text(pos2(row.right() - 18.0, y), Align2::RIGHT_CENTER, "as it was when added", theme::ui(12.0), c.tx3);
                    }
                    r.on_hover_text(tip);
                }
            });
            ui.add_space(8.0);
            widgets::hline(ui);
            let keys = settings::symbols(&settings::parse("Cmd+Enter").unwrap_or_default());
            widgets::bar(ui, 46.0, (18.0, 14.0), |ui| {
                let more = if left > 0 && !added.is_empty() { format!(". {left} more changed file{} not added", if left == 1 { " is" } else { "s are" }) } else { String::new() };
                ui.add(egui::Label::new(widgets::faint(format!("{keys} commits, {}{more}", m.esc()))).truncate());
            }, |ui| {
                commit |= widgets::Btn::new(&format!("Commit {}", files(added.len()))).ink().enabled(can).show(ui).clicked();
            });
        });
        let outside = shown.backdrop_response.clicked();
        if commit {
            app.commit();
        }
        if add || back {
            m.go(if add { Mode::GitAdd } else { Mode::Commands });
        }
        self.menu = Some(m);
        if commit || outside || leave {
            self.close_menu();
        }
    }

    // Find a file: the names at the left, the picked one's text at the right.
    fn files_window(&mut self, ui: &mut Ui, mut m: Menu) {
        let c = theme::c();
        self.fill(&mut m);
        let (mut open, mut back, mut leave, mut page) = (false, false, false, 0.0);
        ui.input_mut(|i| {
            m.arrows(i);
            page += i.count_and_consume_key(Modifiers::NONE, Key::PageDown) as f32;
            page -= i.count_and_consume_key(Modifiers::NONE, Key::PageUp) as f32;
            open = i.consume_key(Modifiers::NONE, Key::Enter);
            (back, leave) = m.leaves(i);
        });
        if back {
            m.go(Mode::Commands);
            self.menu = Some(m);
            ui.ctx().request_repaint();
            return;
        }
        let Some(app) = &self.app else { return };
        let path = |i: &Item| if let Act::Open(p) = &i.act { Some(p.clone()) } else { None };
        let picked = m.items.get(m.pick).and_then(path);
        if picked.as_ref() != m.preview.as_ref().map(|p| &p.path) {
            m.preview = picked.map(|path| {
                let (text, cut) = match app.source.peek(&path) {
                    Ok((t, cut)) => (Ok(t.split('\n').map(|l| l.trim_end_matches('\r').to_string()).collect()), cut),
                    Err(e) => (Err(e), false),
                };
                let spans = text.as_ref().map_or(Vec::new(), |t: &Vec<String>| syntax::highlight(t));
                Preview { path, text, spans, cut }
            });
        }
        let all = app.tree.all_files().len();
        let height = (ui.ctx().content_rect().height() - 88.0 - 46.0 - 32.0 - 40.0).clamp(200.0, 640.0);
        let shown = modal(ui, "files", 1160.0, |ui, width| {
            m.field(ui, width);
            let (body, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
            let middle = (body.left() + width / 2.0).round();
            let side = |ui: &mut Ui, x: [f32; 2]| ui.new_child(egui::UiBuilder::new().id_salt(x[0] as i32).max_rect(Rect::from_x_y_ranges(x[0]..=x[1], body.y_range())));
            let mut left = side(ui, [body.left(), middle]);
            open |= file_list(&mut left, &mut m, height);
            let mut right = side(ui, [middle, body.right()]);
            right.painter().rect_filled(Rect::from_min_max(pos2(middle, body.top()), body.max), 0.0, c.code);
            if let Some(p) = &m.preview {
                let name = m.items.get(m.pick).map_or("", |i| i.more.as_str());
                preview(&mut right, p, name, page * (height - 60.0));
            }
            ui.painter().vline(middle, body.y_range(), Line::new(1.0, c.line));
            widgets::hline(ui);
            widgets::bar(ui, 31.0, (16.0, 16.0), |ui| {
                ui.label(widgets::faint(format!("Enter or a double click opens it, Page Up and Down scroll the preview, {}", m.esc())));
            }, |ui| {
                let found = if m.items.len() == MOST { format!("the first {MOST} of {}", files(all)) } else { format!("{} of {}", m.items.len(), files(all)) };
                ui.label(widgets::faint(found));
            });
        });
        let outside = shown.backdrop_response.clicked();
        let act = m.items.get(m.pick).filter(|_| open).map(|i| i.act.clone());
        self.menu = Some(m);
        if act.is_some() || leave || outside {
            self.close_menu();
        }
        if let Some(a) = act {
            self.act(a);
        }
    }

    fn terminal_window(&mut self, ui: &mut Ui, mut m: Menu) {
        let c = theme::c();
        let screen = ui.ctx().content_rect();
        let height = (screen.height() - 88.0 - 44.0 - 34.0 - 60.0).min(540.0);
        let Some(t) = &mut self.terminal else {
            // it did not start: the status line says why
            m.go(Mode::Commands);
            self.menu = Some(m);
            return;
        };
        let (alive, full) = (t.alive(), t.full_screen());
        let mut back = !full && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape));
        let again = !alive && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter));
        let dir = crate::gui::short_home(&t.dir);
        let shown = modal(ui, "terminal", 900.0, |ui, width| {
            widgets::bar(ui, 40.0, (18.0, 10.0), |ui| {
                ui.label(RichText::new("Terminal").font(theme::semibold(15.0)));
                ui.add_space(4.0);
                ui.add(egui::Label::new(RichText::new(dir).font(theme::mono(12.0)).color(c.tx2)).truncate());
            }, |ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                back |= widgets::Btn::icon_only(Icon::Close, "Close the terminal's window").small().quiet().show(ui).on_hover_text("Back to the commands. The shell goes on.").clicked();
                if widgets::Btn::new("Clear").small().quiet().show(ui).clicked() {
                    t.clear();
                }
            });
            widgets::hline(ui);
            t.show(ui, width, height);
            widgets::hline(ui);
            let hide = self.table.iter().find(|(a, _)| *a == Action::QuickMenu).map_or(String::new(), |(_, s)| format!("{} hides it, and it goes on running", settings::symbols(s)));
            let hint = match (alive, full) {
                (false, _) => "The shell has ended. Enter starts a new one, Esc goes back".to_string(),
                (_, true) => hide,
                _ => format!("Esc goes back. {hide}"),
            };
            egui::Frame::new().inner_margin(Margin::symmetric(18, 7)).show(ui, |ui| ui.label(widgets::faint(hint)));
        });
        let outside = shown.backdrop_response.clicked();
        if again {
            self.menu_opened(Mode::Terminal);
        }
        if back {
            m.go(Mode::Commands);
        }
        self.menu = Some(m);
        if outside {
            self.close_menu();
        }
    }

    fn act(&mut self, a: Act) {
        match a {
            Act::Do(a) => return self.dispatch(a),
            Act::NewProject => return self.new_project_dialog(),
            _ => {}
        }
        let Some(app) = &mut self.app else { return };
        match a {
            Act::Connect => app.connect(),
            Act::Disconnect => app.disconnect(),
            Act::CleanBuild => app.start_build_with(true),
            Act::CleanProgram => app.program_with(true),
            Act::CleanDebug => app.debug_with(true),
            Act::Push => app.push(),
            Act::Pull => app.pull(),
            Act::Watch(e) => {
                app.status = format!("watching {e}");
                app.add_watch(e);
            }
            Act::Switch(b) => app.switch_branch(&b),
            Act::Tree(w) => app.open_worktree(&w),
            Act::Open(p) => {
                app.source.open(&p);
                // ready to type in, at the top unless it was open before
                let id = source_id(&p);
                let mut state = egui::TextEdit::load_state(&self.ctx, id).unwrap_or_default();
                if state.cursor.char_range().is_none() {
                    state.cursor.set_char_range(Some(egui::text::CCursorRange::one(egui::text::CCursor::new(0))));
                    state.store(&self.ctx, id);
                }
                self.focus(id);
            }
            _ => {}
        }
    }
}

// The files that fit, each with where it is: the same name can be in two folders. True when one was
// double-clicked. The mouse passing over them picks nothing: it is on its way to the preview.
fn file_list(ui: &mut Ui, m: &mut Menu, height: f32) -> bool {
    const ROW: f32 = 42.0;
    let c = theme::c();
    let mut open = false;
    ui.spacing_mut().item_spacing.y = 0.0;
    ui.add_space(4.0);
    if m.items.is_empty() {
        egui::Frame::new().inner_margin(Margin::symmetric(16, 8)).show(ui, |ui| ui.label(widgets::small("No file matches.")));
    }
    let mut list = ScrollArea::vertical().id_salt("menu-files").max_height(height - 8.0).auto_shrink(false);
    if std::mem::take(&mut m.follow) {
        list = list.vertical_scroll_offset(((m.pick as f32 + 0.5) * ROW - height / 2.0).max(0.0));
    }
    list.show_rows(ui, ROW, m.items.len(), |ui, range| {
        for n in range {
            let item = &m.items[n];
            let Act::Open(path) = &item.act else { continue };
            let (row, r) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::click());
            r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &item.more));
            let body = row.shrink2(vec2(6.0, 0.0));
            if m.pick == n || r.hovered() {
                ui.painter().rect_filled(body, 6.0, if m.pick == n { c.sel } else { c.hover });
            }
            let x = body.left() + 34.0;
            let width = body.right() - x - 10.0;
            icons::paint(ui.painter(), Rect::from_center_size(pos2(body.left() + 18.0, row.top() + 14.0), vec2(15.0, 15.0)), file_icon(path), theme::file_color(path));
            let (big, small) = (theme::medium(13.0), theme::ui(11.0));
            let (name, more) = (widgets::elided(ui, &item.text, &big, width), widgets::elided(ui, &item.more, &small, width));
            let whole = more == item.more;
            ui.painter().text(pos2(x, row.top() + 14.0), Align2::LEFT_CENTER, name, big, c.tx);
            ui.painter().text(pos2(x, row.top() + 30.0), Align2::LEFT_CENTER, more, small, if m.pick == n { c.tx2 } else { c.tx3 });
            let r = r.on_hover_cursor(egui::CursorIcon::PointingHand);
            let r = if whole { r } else { r.on_hover_text(&item.more) };
            if r.clicked() {
                m.pick = n;
            }
            open |= r.double_clicked();
        }
    });
    open
}

// `scroll`: how far the page keys move it.
fn preview(ui: &mut Ui, p: &Preview, name: &str, scroll: f32) {
    let c = theme::c();
    ui.spacing_mut().item_spacing.y = 0.0;
    let count = match &p.text {
        Ok(_) if p.cut => "only the beginning".to_string(),
        // the end of the last line is not one more line
        Ok(t) => {
            let n = t.len() - t.last().is_some_and(|l| l.is_empty()) as usize;
            format!("{n} line{}", if n == 1 { "" } else { "s" })
        }
        Err(_) => String::new(),
    };
    widgets::bar(ui, 30.0, (16.0, 16.0), |ui| {
        ui.add(egui::Label::new(RichText::new(name).font(theme::mono(11.0)).color(c.tx2)).truncate());
    }, |ui| {
        ui.label(widgets::faint(count));
    });
    widgets::hline(ui);
    let lines = match &p.text {
        Ok(t) => t,
        Err(e) => {
            egui::Frame::new().inner_margin(Margin::symmetric(16, 12)).show(ui, |ui| ui.label(widgets::small(e)));
            return;
        }
    };
    let font = theme::mono(12.0);
    let digits = theme::mono(11.0);
    let gutter = 22.0 + widgets::text_w(ui, &"0".repeat(lines.len().to_string().len().max(3)), &digits);
    // another file starts at its top
    ScrollArea::both().id_salt(("menu-preview", &p.path)).auto_shrink(false).show_rows(ui, theme::LINE_H, lines.len(), |ui, range| {
        if scroll != 0.0 {
            ui.scroll_with_delta(vec2(0.0, -scroll));
        }
        for n in range {
            let mut job = egui::text::LayoutJob::default();
            job.wrap.max_width = f32::INFINITY;
            // a file on one endless line would take seconds to lay out
            let line = &lines[n];
            let short: String = line.chars().take(1000).collect();
            append_line(&mut job, &short, if short.len() == line.len() { &p.spans[n] } else { &[] }, &font, false);
            let g = ui.fonts_mut(|f| f.layout_job(job));
            let (row, _) = ui.allocate_exact_size(vec2((gutter + g.size().x + 16.0).max(ui.available_width()), theme::LINE_H), Sense::hover());
            let painter = ui.painter();
            painter.text(pos2(row.left() + gutter - 10.0, row.center().y), Align2::RIGHT_CENTER, (n + 1).to_string(), digits.clone(), c.tx3);
            painter.galley(pos2(row.left() + gutter, row.center().y - g.size().y / 2.0), g, c.tx);
        }
    });
}

// The menu's window: at the top in the middle, over the darkened rest.
fn modal<R>(ui: &Ui, name: &str, width: f32, add: impl FnOnce(&mut Ui, f32) -> R) -> egui::ModalResponse<R> {
    let c = theme::c();
    let id = Id::unique(("mpsde-menu", name));
    let area = egui::Modal::default_area(id).anchor(Align2::CENTER_TOP, [0.0, 88.0]);
    let frame = egui::Frame::new().fill(c.panel).stroke(Line::new(1.0, c.line2)).corner_radius(10.0).shadow(ui.visuals().window_shadow);
    egui::Modal::new(id).area(area).frame(frame).backdrop_color(egui::Color32::from_black_alpha(70)).show(ui.ctx(), |ui| {
        let width = width.min(ui.ctx().content_rect().width() - 40.0);
        ui.set_width(width);
        ui.spacing_mut().item_spacing.y = 0.0;
        add(ui, width)
    })
}

fn checkbox(ui: &Ui, r: Rect, on: bool, partly: bool) {
    let c = theme::c();
    let p = ui.painter();
    if on {
        p.rect_filled(r, 3.0, c.ink);
        icons::paint(p, r.shrink(1.5), Icon::Check, c.ink_tx);
        return;
    }
    p.rect(r, 3.0, c.field, Line::new(1.0, c.line2), StrokeKind::Inside);
    if partly {
        p.hline(r.shrink(4.0).x_range(), r.center().y, Line::new(1.5, c.tx));
    }
}

// Three columns in one row. `picked` is the column the keys are at. Returns the one clicked.
fn top_row(ui: &Ui, row: Rect, picked: Option<&mut usize>, (add, remove): (usize, usize), busy: bool) -> Option<usize> {
    let c = theme::c();
    let go = match (add, remove) {
        (0, 0) => "Nothing to add".to_string(),
        (a, 0) => format!("Add {}", files(a)),
        (0, r) => format!("Unstage {}", files(r)),
        (a, r) => format!("Add {a}, unstage {r}"),
    };
    let w = (row.width() - 12.0) / 3.0;
    let at = picked.as_deref().copied();
    let (mut hit, mut over) = (None, None);
    for (i, label) in ["Select all", "Deselect all", &go].into_iter().enumerate() {
        let r = Rect::from_min_size(pos2(row.left() + i as f32 * (w + 6.0), row.top() + 1.0), vec2(w, row.height() - 3.0));
        let on = i < 2 || !busy && add + remove > 0;
        let resp = ui.interact(r, Id::unique(("menu-top", i)), if on { Sense::click() } else { Sense::hover() });
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, on, label));
        let p = ui.painter();
        let ready = i == 2 && on;
        let fill = if ready { c.ink } else if resp.hovered() && on { c.hover } else { c.raised };
        p.rect(r, 6.0, fill, Line::new(1.0, if ready { c.ink } else { c.line2 }), StrokeKind::Inside);
        if at == Some(i) {
            p.rect_stroke(r.expand(1.0), 7.0, Line::new(2.0, c.blue), StrokeKind::Inside);
        }
        p.text(r.center(), Align2::CENTER_CENTER, label, theme::medium(12.0), if ready { c.ink_tx } else if on { c.tx } else { c.tx3 });
        if resp.hovered() {
            over = Some(i);
        }
        if resp.clicked() {
            hit = Some(i);
        }
    }
    if let (Some(col), Some(i)) = (picked, over.filter(|_| ui.input(|i| i.pointer.delta() != egui::Vec2::ZERO))) {
        *col = i;
    }
    hit
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::app::App;
    use crate::egui::Event;
    use crate::project::Config;

    struct Bench {
        g: Gui,
        dir: PathBuf,
        time: f64,
    }

    impl Bench {
        fn new(name: &str) -> Bench {
            let dir = crate::git::tests::sample(name);
            std::fs::write(dir.join("t.mpsde"), "name = \"t\"\n[build]\nsource_root = \".\"\n").unwrap();
            std::fs::write(dir.join(".git/info/exclude"), "*.mpsde\n").unwrap();
            let ctx = egui::Context::default();
            theme::install(&ctx);
            theme::sync(&ctx);
            let app = App::new(Config::load(&dir.join("t.mpsde")).unwrap(), ctx.clone());
            let mut b = Bench { g: Gui::bare(ctx, app), dir, time: 0.0 };
            b.git(|r| r.branch.is_some());
            b
        }

        fn app(&mut self) -> &mut App {
            self.g.app.as_mut().unwrap()
        }

        fn frame(&mut self, events: Vec<Event>) {
            self.time += 0.1;
            let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1500.0, 950.0))), time: Some(self.time), events, focused: true, ..Default::default() };
            let g = &mut self.g;
            g.ctx.clone().run_ui(input, |ui| g.show(ui)).drop_without_applying_deltas();
        }

        fn key(&mut self, key: Key, modifiers: Modifiers) {
            self.frame(vec![Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }]);
            self.frame(vec![Event::Key { key, physical_key: None, pressed: false, repeat: false, modifiers }]);
        }

        fn space(&mut self) {
            let key = |pressed| Event::Key { key: Key::Space, physical_key: None, pressed, repeat: false, modifiers: Modifiers::NONE };
            self.frame(vec![key(true), Event::Text(" ".into())]);
            self.frame(vec![key(false)]);
        }

        fn typed(&mut self, t: &str) {
            self.frame(vec![Event::Text(t.into())]);
            self.frame(vec![]);
        }

        fn open(&mut self, t: &str) {
            self.key(Key::P, Modifiers::COMMAND | Modifiers::SHIFT);
            assert_eq!(self.g.menu.as_ref().map(|m| m.mode), Some(Mode::Commands));
            self.typed(t);
            self.key(Key::Enter, Modifiers::NONE);
        }

        fn git(&mut self, done: impl Fn(&crate::git::Repo) -> bool) {
            let t = std::time::Instant::now();
            while !self.app().git.repo.as_deref().is_some_and(&done) || self.app().git.busy {
                assert!(t.elapsed().as_secs() < 10, "{:?}", self.app().git.repo);
                self.app().git.stale();
                self.app().poll();
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            self.frame(vec![]);
        }

        fn staged(&mut self) -> Vec<String> {
            let dir = self.dir.clone();
            let r = self.app().git.repo.clone().unwrap();
            r.changes.iter().filter(|(_, c)| c.staged != Staged::No).map(|(p, _)| p.strip_prefix(&dir).unwrap().display().to_string()).collect()
        }
    }

    impl Drop for Bench {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn typing_finds_the_command() {
        assert!(fit("Git add…", "git add") == Some(0 + 1) && fit("Git add…", "add") == Some(1) && fit("Git add…", "watch").is_none());
        assert!(fit("Run", "run") < fit("Run to cursor", "cursor") && fit("Git add…", "gad") == Some(10));
        let mut b = Bench::new("menu");
        b.open("new w");
        assert_eq!(b.g.menu.as_ref().unwrap().mode, Mode::Watch);
        b.typed("motor.speed");
        b.key(Key::Enter, Modifiers::NONE);
        assert!(b.g.menu.is_none());
        assert_eq!(b.app().watches.iter().map(|w| w.expr.clone()).collect::<Vec<_>>(), ["motor.speed"]);
        b.open("open file");
        b.typed("a.c");
        b.key(Key::Enter, Modifiers::NONE);
        assert!(b.app().source.path.as_ref().unwrap().ends_with("src/a.c"));
        // Esc goes back to the commands, and then closes; the shortcut closes at once
        b.open("switch b");
        b.key(Key::Escape, Modifiers::NONE);
        assert_eq!(b.g.menu.as_ref().unwrap().mode, Mode::Commands);
        b.key(Key::Escape, Modifiers::NONE);
        assert!(b.g.menu.is_none());
        b.key(Key::P, Modifiers::COMMAND | Modifiers::SHIFT);
        b.key(Key::P, Modifiers::COMMAND | Modifiers::SHIFT);
        assert!(b.g.menu.is_none());
        // a command that is not possible now stays and does nothing
        b.open("halt");
        assert!(b.g.menu.is_some());
        b.key(Key::Escape, Modifiers::NONE);
        b.open("switch b");
        b.typed("feat");
        b.key(Key::Enter, Modifiers::NONE);
        b.git(|r| r.branch.as_deref() == Some("feature"));
    }

    #[test]
    fn cmd_p_finds_a_file_and_previews_it() {
        let mut b = Bench::new("find");
        std::fs::write(b.dir.join("old/a.c"), "the old one\n").unwrap();
        b.app().scan_files();
        let t = std::time::Instant::now();
        while !b.app().tree.all_files().iter().any(|p| p.ends_with("old/a.c")) {
            assert!(t.elapsed().as_secs() < 10);
            b.app().poll();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let mode = |b: &Bench| b.g.menu.as_ref().map(|m| m.mode);
        let shown = |b: &Bench| -> Vec<String> { b.g.menu.as_ref().unwrap().items.iter().map(|i| i.more.clone()).collect() };
        let text = |b: &Bench| b.g.menu.as_ref().unwrap().preview.as_ref().unwrap().text.as_ref().unwrap()[0].clone();
        b.key(Key::P, Modifiers::COMMAND);
        assert_eq!((mode(&b), shown(&b).len()), (Some(Mode::File), b.g.app.as_ref().unwrap().tree.all_files().len()));
        // the same name twice: the path tells them apart, and the preview follows the pick
        b.typed("a.c");
        assert_eq!(shown(&b)[..2], ["old/a.c", "src/a.c"]);
        assert_eq!(text(&b), "the old one");
        b.key(Key::ArrowDown, Modifiers::NONE);
        assert_eq!(text(&b), "a");
        assert!(b.app().source.path.as_ref().is_none_or(|p| !p.ends_with("a.c")), "a preview opens nothing");
        b.key(Key::Enter, Modifiers::NONE);
        assert_eq!((mode(&b), b.app().source.path.clone()), (None, Some(b.dir.join("src/a.c"))));
        // ready to type in, at the top; and the preview shows what is not saved
        b.typed("new ");
        assert_eq!(b.app().source.buf.text, "new a\n");
        b.key(Key::P, Modifiers::COMMAND);
        b.typed("old/a");
        b.key(Key::Enter, Modifiers::NONE);
        // nothing typed: the file before this one is first, so Enter goes back to it
        b.key(Key::P, Modifiers::COMMAND);
        assert_eq!((shown(&b)[0].as_str(), text(&b).as_str()), ("src/a.c", "new a"));
        assert_eq!(shown(&b).last().map(String::as_str), Some("old/a.c"), "the open one is last");
        // Esc closes; from the commands it goes back to them. The two shortcuts change over
        b.key(Key::Escape, Modifiers::NONE);
        assert_eq!(mode(&b), None);
        b.key(Key::P, Modifiers::COMMAND | Modifiers::SHIFT);
        b.key(Key::P, Modifiers::COMMAND);
        assert_eq!(mode(&b), Some(Mode::File));
        b.key(Key::P, Modifiers::COMMAND | Modifiers::SHIFT);
        assert_eq!(mode(&b), Some(Mode::Commands));
        b.typed("open file");
        b.key(Key::Enter, Modifiers::NONE);
        b.key(Key::Escape, Modifiers::NONE);
        assert_eq!(mode(&b), Some(Mode::Commands));
        b.key(Key::Escape, Modifiers::NONE);
        b.key(Key::P, Modifiers::COMMAND);
        b.key(Key::P, Modifiers::COMMAND);
        assert_eq!(mode(&b), None);
    }

    #[test]
    fn git_add_ticks_files_and_adds_them_together() {
        let mut b = Bench::new("tick");
        for f in ["main.c", "src/a.c", "src/new.c"] {
            std::fs::write(b.dir.join(f), "changed\n").unwrap();
        }
        b.git(|r| r.changes.len() == 3);
        // one file: down, tick with space, Enter. Nothing happens in git before that
        b.open("git add");
        assert_eq!(b.g.menu.as_ref().unwrap().items.len(), 4);
        b.key(Key::ArrowDown, Modifiers::NONE);
        b.space();
        b.git(|_| true);
        assert_eq!(b.staged(), [""; 0]);
        assert_eq!(b.g.menu.as_ref().unwrap().ticks.len(), 1);
        b.key(Key::Enter, Modifiers::NONE);
        assert!(b.g.menu.is_none());
        b.git(|r| r.changes.values().any(|c| c.staged == Staged::Yes));
        assert_eq!(b.staged(), ["main.c"]);
        // the top row: space on Select all, Enter adds
        b.open("git add");
        b.space();
        assert_eq!(b.g.menu.as_ref().unwrap().ticks.len(), 3);
        b.key(Key::Enter, Modifiers::NONE);
        assert!(b.g.menu.is_none());
        b.git(|r| r.changes.values().all(|c| c.staged == Staged::Yes));
        assert_eq!(b.staged(), ["main.c", "src/a.c", "src/new.c"]);
        // Deselect all takes back what the filter lists; space ticks one again
        b.open("git add");
        b.typed("src");
        assert_eq!(b.g.menu.as_ref().unwrap().items.len(), 3);
        b.key(Key::ArrowUp, Modifiers::NONE);
        b.key(Key::ArrowRight, Modifiers::NONE);
        b.space();
        assert_eq!(b.g.menu.as_ref().unwrap().query, "src", "space is not typed into the filter");
        b.key(Key::Enter, Modifiers::NONE);
        b.git(|r| r.changes.values().filter(|c| c.staged == Staged::No).count() == 2);
        assert_eq!(b.staged(), ["main.c"]);
        // Esc: nothing
        b.open("git add");
        b.key(Key::ArrowDown, Modifiers::NONE);
        b.space();
        assert_eq!((b.g.menu.as_ref().unwrap().ticks.len(), b.g.menu.as_ref().unwrap().query.as_str()), (1, ""));
        b.key(Key::Escape, Modifiers::NONE);
        b.key(Key::Escape, Modifiers::NONE);
        b.git(|_| true);
        assert_eq!(b.staged(), ["main.c"]);
    }

    #[test]
    fn a_commit_is_written_in_its_window() {
        let mut b = Bench::new("commit");
        for (k, v) in [("user.name", "t"), ("user.email", "t@t"), ("commit.gpgsign", "false")] {
            crate::git::tests::run(&b.dir, &["config", k, v]);
        }
        std::fs::write(b.dir.join("main.c"), "changed\n").unwrap();
        std::fs::write(b.dir.join("src/a.c"), "changed\n").unwrap();
        b.git(|r| r.changes.len() == 2);
        // nothing added: Cmd+Enter does nothing, whatever is typed
        b.open("git commit");
        b.typed("Faster loop");
        b.key(Key::Enter, Modifiers::COMMAND);
        assert_eq!(b.g.menu.as_ref().unwrap().mode, Mode::Commit);
        b.key(Key::Escape, Modifiers::NONE);
        b.key(Key::Escape, Modifiers::NONE);
        // Cmd+Enter in the add list goes on to the message, which is still there
        b.open("git add");
        b.key(Key::ArrowDown, Modifiers::NONE);
        b.space();
        b.key(Key::Enter, Modifiers::COMMAND);
        b.git(|r| r.changes.values().any(|c| c.staged == Staged::Yes));
        b.frame(vec![]);
        assert_eq!(b.g.menu.as_ref().map(|m| m.mode), Some(Mode::Commit));
        assert_eq!(b.app().commit_text, "Faster loop");
        // Enter is a new line there
        b.key(Key::Enter, Modifiers::NONE);
        b.typed("1 ms");
        assert_eq!(b.app().commit_text, "Faster loop\n1 ms");
        b.key(Key::Enter, Modifiers::COMMAND);
        assert!(b.g.menu.is_none());
        b.git(|r| r.changes.len() == 1);
        assert!(b.app().status.contains("committed") && b.app().commit_text.is_empty(), "{}", b.app().status);
        // no remote: push says so in the list and does not start
        b.open("git push");
        assert!(b.g.menu.is_some() && !b.app().git.busy);
        assert_eq!(b.g.menu.as_ref().unwrap().items[0].right, "no remote");
    }

    #[test]
    fn a_command_typed_after_the_arrows_runs_in_the_terminal() {
        let c = |q: &str| typed_command(q);
        assert_eq!(c("terminal >> \"make size\"").as_deref(), Some("make size"));
        assert_eq!(c("Terminal>>make size").as_deref(), Some("make size"));
        assert_eq!(c(">> ls").as_deref(), Some("ls"));
        assert_eq!(c("terminal >> \"echo a > b").as_deref(), Some("echo a > b"));
        assert_eq!(c("terminal >> \"\"").as_deref(), Some(""));
        assert_eq!(c(">> echo \"a\" \"b\"").as_deref(), Some("echo \"a\" \"b\""));
        assert_eq!((c("terminal"), c("git add")), (None, None));
        let mut b = Bench::new("terminal");
        b.open("terminal >> \"echo $((40+2))-$(basename $PWD)\"");
        assert_eq!(b.g.menu.as_ref().unwrap().mode, Mode::Terminal);
        let want = format!("42-{}", b.dir.file_name().unwrap().to_string_lossy());
        let wait = |b: &mut Bench, want: &str| {
            let t = std::time::Instant::now();
            // the shell can break a long line
            while !b.g.terminal.as_ref().unwrap().text().replace('\n', "").contains(want) {
                assert!(t.elapsed().as_secs() < 10, "{}", b.g.terminal.as_ref().unwrap().text());
                std::thread::sleep(std::time::Duration::from_millis(20));
                b.frame(vec![]);
            }
        };
        wait(&mut b, &want);
        // closed and opened again: the same shell. The keys go to it
        b.key(Key::P, Modifiers::COMMAND | Modifiers::SHIFT);
        assert!(b.g.menu.is_none());
        b.open("terminal");
        b.typed("X=7");
        b.key(Key::Enter, Modifiers::NONE);
        b.key(Key::Escape, Modifiers::NONE);
        assert_eq!(b.g.menu.as_ref().unwrap().mode, Mode::Commands);
        b.key(Key::Escape, Modifiers::NONE);
        b.open(">> echo $((X*6))done");
        wait(&mut b, "42done");
    }

    #[test]
    fn ctrl_shift_arrows_duplicate_the_line_with_the_cursor() {
        let mut b = Bench::new("duplicate");
        let p = b.dir.join("main.c");
        std::fs::write(&p, "one\ntwo\nthree\n").unwrap();
        b.app().source.open(&p);
        b.frame(vec![]);
        b.g.ctx.memory_mut(|m| m.request_focus(source_id(&p)));
        b.frame(vec![]);
        for _ in 0..2 {
            b.key(Key::ArrowUp, Modifiers::NONE);
        }
        b.key(Key::Home, Modifiers::COMMAND);
        b.key(Key::ArrowDown, Modifiers::NONE);
        b.frame(vec![]);
        let line = b.app().source.cursor.unwrap() as usize - 1;
        let (up, down) = (Modifiers::CTRL | Modifiers::SHIFT, Modifiers::CTRL | Modifiers::SHIFT);
        let lines = |b: &mut Bench| b.app().source.buf.text.lines().map(str::to_string).collect::<Vec<_>>();
        let word = lines(&mut b)[line].clone();
        b.key(Key::ArrowDown, down);
        assert_eq!(lines(&mut b).iter().filter(|l| **l == word).count(), 2);
        assert_eq!(b.app().source.cursor, Some(line as u32 + 2), "on the copy below");
        b.key(Key::ArrowUp, up);
        assert_eq!(lines(&mut b).iter().filter(|l| **l == word).count(), 3);
        assert_eq!(b.app().source.cursor, Some(line as u32 + 2), "stays on the upper one");
        // nothing was selected on the way: typing goes in and replaces nothing
        b.typed("x");
        assert_eq!(lines(&mut b).len(), 5);
        // the shortcuts leave another text field alone
        b.key(Key::P, Modifiers::COMMAND | Modifiers::SHIFT);
        b.key(Key::ArrowDown, down);
        assert_eq!(lines(&mut b).len(), 5);
        // Cmd+S in the editor
        b.key(Key::Escape, Modifiers::NONE);
        b.key(Key::S, Modifiers::COMMAND);
        assert_eq!(std::fs::read_to_string(&p).unwrap().lines().count(), 5);
    }
}
