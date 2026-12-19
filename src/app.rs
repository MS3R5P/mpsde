// Debugger state and everything that talks to MDB. Drawing lives in panes.rs.

use crate::egui;
use crate::cond;
use crate::files;
use crate::project::{Config, VOLTAGE_RANGE};
use crate::settings::Action;
use crate::device::{self, Sfr};
use crate::dwarf::{self, Dwarf, Edit, Fmt, Node, TypeId};
use crate::elf::{self, LineTable, Symbols};
use crate::mdb::{LineKind, Out, Session};
use crate::parse::{self, Event, Frame, Stop};
use crate::mods::{self, Mods, Sample};
use crate::source::{self, SourceView};
use crate::syslog;
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

#[derive(Debug)]
pub enum Tag {
    Console,
    Setup,
    Connected,
    Programmed,
    Control,
    Reset,
    Pc,
    BreakSet(u64),
    BreakDelete,
    Backtrace,
    Watch(u64),
    // a watch read straight from memory: id, its address and type, first address read
    WatchMem(u64, u32, TypeId, u32),
    // an edit of a byte or bitfield: the words around it are read first
    EditRead(Box<(Edit, u64)>),
    Write,
    Memory(u32),
    Sfr(u32),
    LogStore,
    LogHead,
    LogUsed,
    LogSize,
    SampleResume,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Target {
    Off,
    Connecting,
    Halted,
    Running,
}

#[derive(Clone, PartialEq, Debug)]
pub enum Where {
    Function(String),
    Line(PathBuf, u32),
}

#[derive(Clone, PartialEq, Debug)]
pub enum BpState {
    Off,
    Pending,
    Set(u32),
    Error(String),
}

pub struct Breakpoint {
    pub id: u64,
    pub at: Where,
    pub enabled: bool,
    pub state: BpState,
    pub address: Option<u32>,
    pub temporary: bool,
}

pub struct Watch {
    pub id: u64,
    pub expr: String,
    // read while the target runs (Live sampling); a struct is live as a whole
    pub live: bool,
    pub value: Option<Result<Node, String>>,
    // paths of the values that changed at the last read
    pub changed: HashSet<String>,
    // the mod that needs this value; None for the user's own watches (only those are listed)
    pub owner: Option<String>,
}

// How often live watches are read while running. Fixed: not a setting.
pub const LIVE_PERIOD: Duration = Duration::from_millis(500);

pub struct Sampler {
    // the Live switch above the watches
    pub on: bool,
    pub active: Option<Instant>,
    last: Instant,
}

#[derive(Default)]
pub struct MemoryView {
    pub input: String,
    pub count: u32,
    pub program: bool,
    pub base: Option<u32>,
    pub words: Vec<u32>,
    pub error: Option<String>,
}

#[derive(Default)]
pub struct SfrView {
    pub filter: String,
    pub auto: bool,
    pub values: HashMap<u32, u32>,
    pub selected: Option<String>,
}

#[derive(Default)]
pub struct LogView {
    store: Vec<u32>,
    head: u32,
    used: u32,
    size: u32,
    pub entries: Vec<syslog::Entry>,
    pub error: Option<String>,
}

#[derive(Default)]
pub struct Build {
    pub running: bool,
    pub lines: Arc<Mutex<Vec<String>>>,
    result: Arc<Mutex<Option<bool>>>,
}

// Debug (Cmd+D): build, connect if needed, program, run. Each step starts when the one before succeeds.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Chain {
    Build,
    Connect,
    Program,
}

// Things the toolbar asks of the window around the project.
pub enum Request {
    Open,
    New,
    Settings,
}

#[derive(Clone, Copy, PartialEq)]
pub enum LeftTab {
    Files,
    Breakpoints,
    Variables,
    Watches,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum BottomTab {
    Console,
    Memory,
    Sfr,
    Log,
    Build,
    // a mod shown as a tab: its index in mods.list
    Mod(usize),
}

pub struct App {
    pub cfg: Config,
    pub mdb: Option<Session<Tag>>,
    pub target: Target,
    pub busy: Option<String>,
    pub stop: Option<Stop>,
    pub status: String,
    pub symbols: Symbols,
    pub lines: LineTable,
    pub sources: Vec<PathBuf>,
    pub sfrs: Vec<Sfr>,
    // hardware breakpoints: all of them, and how many of those are complex
    pub hw_bps: Option<u32>,
    pub hw_complex: Option<u32>,
    pub modules: Vec<(u32, String)>,
    pub source: SourceView,
    pub tree: files::Dir,
    pub tree_file: Option<PathBuf>,
    pub file_filter: String,
    pub breakpoints: Vec<Breakpoint>,
    pub new_bp: String,
    pub frames: Vec<Frame>,
    // each frame's locals as value trees, and what changed since the last stop
    pub locals: Vec<Vec<Node>>,
    pub locals_changed: HashSet<String>,
    pub dwarf: Dwarf,
    // the value being edited: tree path and text
    pub editing: Option<(String, String)>,
    pub watches: Vec<Watch>,
    pub new_watch: String,
    // number format per expression (watches and locals); missing = the type's own
    pub formats: HashMap<String, Fmt>,
    pub sample: Sampler,
    pub memory: MemoryView,
    pub sfr_view: SfrView,
    pub log: LogView,
    pub console: Vec<(String, LineKind)>,
    // console lines dropped from the front (the log is capped), so line numbers stay stable
    pub console_dropped: usize,
    pub console_input: String,
    pub show_noise: bool,
    pub build: Build,
    pub left_tab: LeftTab,
    pub bottom_tab: BottomTab,
    pub chain: Option<Chain>,
    pub request: Option<Request>,
    pub hints: HashMap<Action, String>,
    pub mods: Mods,
    // the ELF as last loaded, and as last seen on disk (reloaded once it stops changing)
    elf_stamp: Option<(SystemTime, u64)>,
    elf_seen: Option<(SystemTime, u64)>,
    disk_checked: Instant,
    // the preprocessor run that greys the open file's inactive #if branches
    pub(crate) cond_job: Option<(PathBuf, std::sync::mpsc::Receiver<cond::Result>)>,
    // the time base of value history (seconds since this project was opened)
    started: Instant,
    next_id: u64,
    ctx: egui::Context,
}

impl App {
    pub fn new(cfg: Config, ctx: egui::Context) -> App {
        let mut app = App {
            cfg,
            mdb: None,
            target: Target::Off,
            busy: None,
            stop: None,
            status: String::new(),
            symbols: Symbols::default(),
            lines: LineTable::default(),
            sources: Vec::new(),
            sfrs: Vec::new(),
            hw_bps: None,
            hw_complex: None,
            modules: Vec::new(),
            source: SourceView::default(),
            tree: files::Dir::default(),
            tree_file: None,
            file_filter: String::new(),
            breakpoints: Vec::new(),
            new_bp: String::new(),
            frames: Vec::new(),
            locals: Vec::new(),
            locals_changed: HashSet::new(),
            dwarf: Dwarf::default(),
            editing: None,
            watches: Vec::new(),
            new_watch: String::new(),
            formats: HashMap::new(),
            sample: Sampler { on: false, active: None, last: Instant::now() },
            memory: MemoryView { count: 64, ..Default::default() },
            sfr_view: SfrView { auto: true, ..Default::default() },
            log: LogView::default(),
            console: Vec::new(),
            console_dropped: 0,
            console_input: String::new(),
            show_noise: false,
            build: Build::default(),
            left_tab: LeftTab::Breakpoints,
            bottom_tab: BottomTab::Console,
            chain: None,
            request: None,
            hints: HashMap::new(),
            mods: Mods::new(PathBuf::new()),
            elf_stamp: None,
            elf_seen: None,
            disk_checked: Instant::now(),
            cond_job: None,
            started: Instant::now(),
            next_id: 1,
            ctx,
        };
        app.mods.set_dir(app.cfg.mods_dir.clone());
        app.sync_mod_watches();
        app.load_project_files();
        if let Some((f, l)) = app.symbols.get("main").and_then(|s| app.lines.location(s.address)) {
            app.source.show_line(&f, l);
        }
        app
    }

    // After the project file was edited. A running MDB keeps its tool settings until the next connect.
    pub fn set_config(&mut self, cfg: Config) {
        self.cfg = cfg;
        self.status.clear();
        self.load_project_files();
        self.mods.set_dir(self.cfg.mods_dir.clone());
        self.sync_mod_watches();
    }

    fn load_project_files(&mut self) {
        let mut problems = Vec::new();
        self.sfrs.clear();
        self.modules.clear();
        if let Some(h) = self.cfg.sfr_header.clone() {
            match device::load_sfrs(&h, self.cfg.linker_script().as_deref()) {
                Ok(s) => self.sfrs = s,
                Err(e) => problems.push(e),
            }
        }
        self.hw_complex = self.cfg.complex_breakpoints.or_else(|| self.cfg.edc_path().and_then(|p| device::hw_breakpoints(&p)));
        self.hw_bps = self.hw_complex.map(|c| c + self.cfg.simple_breakpoints.unwrap_or(0));
        if let Some(s) = &self.cfg.syslog {
            match std::fs::read_to_string(&s.header) {
                Ok(h) => self.modules = syslog::parse_enum(&h, &s.module_enum),
                Err(e) => problems.push(format!("{}: {e}", s.header)),
            }
        }
        self.reload_elf();
        if !problems.is_empty() {
            self.status = problems.join("; ");
        }
    }

    // Read everything from disk again: the folder, the open file, the ELF, the SFR and syslog headers.
    pub fn rescan(&mut self) {
        let status = self.status.clone();
        self.status.clear();
        self.load_project_files();
        self.source.load();
        self.mods.reload();
        self.sync_mod_watches();
        if self.status.is_empty() {
            self.status = if status.is_empty() { "rescanned".into() } else { format!("rescanned ({status})") };
        }
    }

    // Changes made outside MPSDE (an editor, a terminal build, git): the Files tree follows the
    // folder and a new ELF is loaded once its writer is done with it.
    fn watch_disk(&mut self) {
        if self.disk_checked.elapsed() < Duration::from_secs(1) {
            return;
        }
        self.disk_checked = Instant::now();
        let tree = files::scan(&self.cfg.source_root);
        if tree != self.tree {
            self.tree = tree;
            self.sources = elf::source_files(&self.cfg.source_root);
        }
        if self.build.running {
            return;
        }
        let now = source::stamp(&self.cfg.elf);
        // unchanged, or still being written: wait a second more
        if now == self.elf_stamp || now != self.elf_seen {
            self.elf_seen = now;
        } else if now.is_some() {
            let before = self.status.clone();
            self.reload_elf();
            if self.status == before {
                self.status = match self.target {
                    Target::Off => "new ELF on disk: symbols and lines reloaded".into(),
                    _ => "new ELF on disk: symbols and lines reloaded; program to run it".into(),
                };
            }
        }
    }

    // The flags the build compiles with, as far as the preprocessor cares: the chip and its pack,
    // -D, and every source folder as -I.
    fn cond_flags(&self) -> Option<cond::Flags> {
        let mut args = self.cfg.chip_flags()?;
        if self.symbols.absolute.contains("__DEBUG") {
            args.push("-D__DEBUG".into());
        }
        args.extend(self.cfg.file.build.defines.iter().map(|d| format!("-D{}", d.trim())));
        let mut dirs = vec![&self.tree];
        while let Some(d) = dirs.pop() {
            args.push(format!("-I{}", d.path.display()));
            dirs.extend(&d.dirs);
        }
        Some(cond::Flags { gcc: self.cfg.compiler(), args })
    }

    pub(crate) fn poll_cond(&mut self) {
        if let Some((path, rx)) = &self.cond_job {
            match rx.try_recv() {
                Err(std::sync::mpsc::TryRecvError::Empty) => return,
                Ok(r) if self.source.path.as_ref() == Some(path) && !self.source.cond_wanted => match r {
                    Ok(off) => {
                        self.source.inactive = off;
                        self.source.cond_error = None;
                    }
                    Err(e) => {
                        self.source.inactive.clear();
                        self.source.cond_error = Some(e);
                    }
                },
                _ => {}
            }
            self.cond_job = None;
        }
        if !self.source.cond_wanted {
            return;
        }
        self.source.cond_wanted = false;
        let Some(path) = self.source.path.clone() else { return };
        let flags = self.cond_flags();
        let c = matches!(path.extension().and_then(|x| x.to_str()), Some("c" | "h"));
        let (Some(flags), true) = (flags, c) else {
            self.source.inactive.clear();
            self.source.cond_error = None;
            return;
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let (lines, spans, file, ctx) = (self.source.lines.clone(), self.source.spans.clone(), path.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            let _ = tx.send(cond::inactive(&file, &lines, &spans, &flags));
            ctx.request_repaint();
        });
        self.cond_job = Some((path, rx));
    }

    pub fn reload_elf(&mut self) {
        // a debug build or not: __DEBUG may change
        self.source.cond_wanted = true;
        self.elf_stamp = source::stamp(&self.cfg.elf);
        self.elf_seen = self.elf_stamp;
        self.sources = elf::source_files(&self.cfg.source_root);
        self.tree = files::scan(&self.cfg.source_root);
        if !self.cfg.elf.is_file() {
            self.symbols = Symbols::default();
            self.lines = LineTable::default();
            self.dwarf = Dwarf::default();
            self.status = if self.cfg.elf.as_os_str().is_empty() {
                "no ELF set: Settings > Project".into()
            } else {
                format!("no ELF yet at {} (build first)", self.cfg.elf.display())
            };
            return;
        }
        match Symbols::load(&self.cfg.binutil("nm"), &self.cfg.elf, self.cfg.family.is_none_or(|f| f.underscore())) {
            Ok(s) => self.symbols = s,
            Err(e) => self.status = format!("nm: {e}"),
        }
        match LineTable::load(&self.cfg.binutil("readelf"), &self.cfg.elf, &self.cfg.source_root, &self.sources) {
            Ok(t) => self.lines = t,
            Err(e) => self.status = format!("readelf: {e}"),
        }
        match Dwarf::load(&self.cfg.binutil("readelf"), &self.cfg.elf) {
            Ok(d) => self.dwarf = d,
            Err(e) => self.status = format!("readelf: {e}"),
        }
    }

    pub fn elf_time(&self) -> Option<std::time::SystemTime> {
        std::fs::metadata(&self.cfg.elf).and_then(|m| m.modified()).ok()
    }

    // ---- MDB plumbing

    fn send(&self, cmd: impl Into<String>, tag: Tag) {
        if let Some(m) = &self.mdb {
            m.send(cmd, tag);
        }
    }

    fn send_quiet(&self, cmd: impl Into<String>, tag: Tag) {
        if let Some(m) = &self.mdb {
            m.send_quiet(cmd, tag);
        }
    }

    pub fn connect(&mut self) {
        if self.cfg.device.is_empty() {
            self.status = "set the PIC in Settings > Project".into();
            return;
        }
        let Some(mdb) = self.cfg.mdb.clone() else {
            self.status = "MDB not found: install MPLAB X or set paths.mdb in the project".into();
            return;
        };
        if self.cfg.power_target && !VOLTAGE_RANGE.contains(&self.cfg.voltage) {
            self.status = format!("target voltage {} V is outside {:?} V", self.cfg.voltage, VOLTAGE_RANGE);
            return;
        }
        let ctx = self.ctx.clone();
        match Session::start(&mdb, move || ctx.request_repaint()) {
            Ok(s) => self.mdb = Some(s),
            Err(e) => {
                self.status = format!("cannot start MDB: {e}");
                return;
            }
        }
        self.target = Target::Connecting;
        self.send(format!("Device {}", self.cfg.device), Tag::Setup);
        // Power is always set explicitly, so the tool never keeps a setting from an earlier session.
        if self.cfg.power_target {
            self.send(format!("set voltagevalue {}", self.cfg.voltage), Tag::Setup);
            self.send("set poweroptions.powerenable true", Tag::Setup);
        } else {
            self.send("set poweroptions.powerenable false", Tag::Setup);
        }
        self.send(format!("set debugoptions.useswbreakpoints {}", self.cfg.software_breakpoints), Tag::Setup);
        for (k, v) in &self.cfg.mdb_options {
            self.send(format!("set {k} {v}"), Tag::Setup);
        }
        self.send(format!("Hwtool {}", self.cfg.tool), Tag::Connected);
    }

    pub fn disconnect(&mut self) {
        if let Some(mut m) = self.mdb.take() {
            m.quit();
        }
        self.after_exit();
    }

    pub fn kill_mdb(&mut self) {
        if let Some(mut m) = self.mdb.take() {
            m.kill();
        }
        self.after_exit();
    }

    fn after_exit(&mut self) {
        self.target = Target::Off;
        self.chain = None;
        self.busy = None;
        self.sample.active = None;
        for b in &mut self.breakpoints {
            b.state = BpState::Off;
        }
    }

    pub fn poll(&mut self) {
        let mut outs = Vec::new();
        if let Some(m) = &self.mdb {
            while let Ok(o) = m.from_worker.try_recv() {
                outs.push(o);
            }
        }
        for o in outs {
            self.handle(o);
        }
        self.poll_build();
        self.poll_sampler();
        self.source.check_reload();
        self.watch_disk();
        self.poll_cond();
        self.poll_mods();
    }

    fn handle(&mut self, o: Out<Tag>) {
        match o {
            Out::Console(line, kind) => {
                self.console.push((line, kind));
                if self.console.len() > 5000 {
                    self.console.drain(..1000);
                    self.console_dropped += 1000;
                }
            }
            Out::Busy(b) => self.busy = b,
            Out::Exited => {
                self.mdb = None;
                self.after_exit();
                self.status = "MDB exited".into();
            }
            Out::Event(Event::Running) => {
                self.target = Target::Running;
                self.mods.dirty = true;
            }
            Out::Event(Event::Halted) => {
                self.target = Target::Halted;
                self.mods.dirty = true;
            }
            Out::Event(Event::Stop(s)) => {
                self.target = Target::Halted;
                if self.sample.active.is_some() {
                    self.read_live_watches();
                    self.send_quiet("Run", Tag::SampleResume);
                } else {
                    self.on_stop(s);
                }
            }
            Out::Reply { tag, cmd, lines } => self.on_reply(tag, &cmd, &lines),
        }
    }

    fn on_reply(&mut self, tag: Tag, cmd: &str, lines: &[String]) {
        match tag {
            Tag::Console | Tag::Setup | Tag::Control | Tag::BreakDelete => {}
            Tag::Connected => {
                // "Target device X found." means connected; the tool's version table can say
                // "BLE version ....Query failed" even then, so it is not read for errors.
                let found = lines.iter().any(|l| l.starts_with("Target device") && l.ends_with(" found.") && !l.contains("not found"));
                // "W0107-SIM: ... Error Interrupt may not be supported" is a warning, not a failure
                let warning = |l: &str| l.len() > 6 && l.starts_with('W') && l[1..5].bytes().all(|b| b.is_ascii_digit()) && l.as_bytes()[5] == b'-';
                let failed = !found
                    && lines.iter().filter(|l| !warning(l.trim_start())).any(|l| {
                        let l = l.to_lowercase();
                        !l.contains("....") && (l.contains("failed") || l.contains("unable") || l.contains("error") || l.contains("not found") || l.contains("device must be set"))
                    });
                if failed {
                    self.status = format!("{cmd} failed, see the console");
                    self.kill_mdb();
                } else {
                    self.target = Target::Halted;
                    self.status = format!("connected to {}", self.cfg.tool);
                    self.resync_breakpoints();
                    if self.chain == Some(Chain::Connect) {
                        self.debug_next();
                    }
                }
            }
            Tag::Programmed => {
                if lines.iter().any(|l| l.contains("Program succeeded")) {
                    self.status = "programmed".into();
                    self.reload_elf();
                    self.stop = None;
                    self.frames.clear();
                    self.target = Target::Halted;
                    self.resync_breakpoints();
                    if self.chain.take() == Some(Chain::Program) {
                        self.status = "programmed, running".into();
                        self.run();
                    }
                } else {
                    self.chain = None;
                    self.status = "programming failed, see the console".into();
                }
            }
            Tag::Reset => self.send("Print /x PC", Tag::Pc),
            Tag::Pc => match parse::parse_print(lines).ok().and_then(|v| parse::parse_hex(&v)) {
                Some(pc) => self.on_stop(Stop { address: pc, file: None, line: None }),
                // MDB has no PC symbol for PIC32: the chip waits at its reset vector, which has no
                // source line
                None => {
                    self.stop = None;
                    self.refresh();
                }
            },
            Tag::BreakSet(id) => self.on_break_set(id, lines),
            Tag::Backtrace => {
                self.frames = parse::parse_backtrace(lines);
                self.build_locals();
            }
            Tag::Watch(id) => {
                let v = parse::parse_print(lines).map(|text| {
                    let expr = self.watches.iter().find(|w| w.id == id).map_or(String::new(), |w| w.expr.clone());
                    self.dwarf.label(&expr, None, &dwarf::parse_raw(&text), None)
                });
                self.set_watch(id, v);
            }
            Tag::WatchMem(id, addr, ty, start) => {
                let unit = self.unit();
                let v = parse::parse_x(lines).map(|words| {
                    let bytes = to_bytes(&words, unit);
                    let expr = self.watches.iter().find(|w| w.id == id).map_or(String::new(), |w| w.expr.clone());
                    self.dwarf.decode(&expr, ty, bytes.get((addr - start) as usize..).unwrap_or(&[]), addr)
                });
                self.set_watch(id, v);
            }
            Tag::EditRead(e) => {
                let (edit, value) = *e;
                match parse::parse_x(lines) {
                    Ok(words) => self.write_words(&edit, value, to_bytes(&words, self.unit())),
                    Err(err) => self.status = format!("edit: cannot read 0x{:x}: {err}", edit.addr),
                }
            }
            Tag::Write => {
                if let Some(l) = lines.iter().find(|l| !l.trim().is_empty()) {
                    self.status = format!("write: {}", l.trim());
                }
                self.refresh();
            }
            Tag::Memory(base) => match parse::parse_x(lines) {
                Ok(words) => {
                    self.memory.base = Some(base);
                    self.memory.words = words;
                    self.memory.error = None;
                }
                Err(e) => self.memory.error = Some(e),
            },
            Tag::Sfr(start) => {
                if let Ok(words) = parse::parse_x(lines) {
                    for (i, w) in words.into_iter().enumerate() {
                        self.sfr_view.values.insert(start + self.unit() * i as u32, w);
                    }
                }
            }
            Tag::LogStore => self.log.store = parse::parse_x(lines).unwrap_or_default(),
            Tag::LogHead => self.log.head = first_word(lines),
            Tag::LogUsed => self.log.used = first_word(lines),
            Tag::LogSize => {
                self.log.size = first_word(lines);
                self.decode_log();
            }
            Tag::SampleResume => self.sample.active = None,
        }
    }

    fn on_stop(&mut self, mut s: Stop) {
        if s.file.is_none()
            && let Some((f, l)) = self.lines.location(s.address) {
                s.file = Some(f.to_string_lossy().into_owned());
                s.line = Some(l);
            }
        if let (Some(f), Some(l)) = (&s.file, s.line) {
            self.source.show_line(Path::new(f), l);
        }
        // nothing is set at the reset vector, so a stop there means the chip reset itself
        if s.address == 0 && !self.breakpoints.iter().any(|b| b.address == Some(0)) {
            self.status = "the target reset itself (stopped at 0x0): read RCON in Memory to see why".into();
        }
        self.stop = Some(s);
        let temporary: Vec<u64> = self.breakpoints.iter().filter(|b| b.temporary).map(|b| b.id).collect();
        for id in temporary {
            self.delete_breakpoint(id);
        }
        self.refresh();
    }

    // Everything shown that depends on target state; called on every user-visible halt.
    pub fn refresh(&mut self) {
        if self.mdb.is_none() {
            return;
        }
        self.send_quiet("backtrace full", Tag::Backtrace);
        self.read_watches();
        if self.memory.base.is_some() {
            self.read_memory();
        }
        if self.sfr_view.auto && self.bottom_tab == BottomTab::Sfr {
            self.read_sfrs();
        }
        if self.bottom_tab == BottomTab::Log {
            self.read_log();
        }
    }

    // ---- toolbar actions

    pub fn program(&mut self) {
        self.send(format!("Program {}", self.cfg.elf.display()), Tag::Programmed);
    }

    pub fn run(&mut self) {
        self.send("Run", Tag::Control);
    }

    pub fn halt(&mut self) {
        if let Some(m) = &self.mdb {
            m.urgent("Halt", true);
        }
    }

    pub fn step(&mut self) {
        self.send("Step", Tag::Control);
    }

    pub fn step_over(&mut self) {
        self.send("Next", Tag::Control);
    }

    pub fn reset(&mut self) {
        if self.target == Target::Running {
            self.halt();
        }
        self.send("Reset", Tag::Reset);
    }

    pub fn run_to(&mut self, file: PathBuf, line: u32) {
        let id = self.add_breakpoint(Where::Line(file, line));
        if let Some(b) = self.breakpoints.iter_mut().find(|b| b.id == id) {
            b.temporary = true;
            if matches!(b.state, BpState::Error(_)) {
                self.status = "run to cursor: no breakpoint available".into();
                self.breakpoints.retain(|b| b.id != id);
                return;
            }
        }
        self.run();
    }

    pub fn debug(&mut self) {
        if self.chain.is_some() || self.build.running {
            return;
        }
        if self.cfg.build_command.is_empty() {
            self.debug_next();
        } else {
            self.chain = Some(Chain::Build);
            self.start_build();
        }
    }

    fn debug_next(&mut self) {
        if self.mdb.is_none() {
            self.chain = Some(Chain::Connect);
            self.connect();
            if self.mdb.is_none() {
                self.chain = None;
            }
            return;
        }
        if self.target == Target::Connecting {
            self.chain = Some(Chain::Connect);
            return;
        }
        if self.target == Target::Running {
            self.halt();
        }
        self.chain = Some(Chain::Program);
        self.program();
    }

    pub fn start_build(&mut self) {
        if self.build.running || self.cfg.build_command.is_empty() {
            return;
        }
        self.bottom_tab = BottomTab::Build;
        self.build.running = true;
        self.build.lines.lock().unwrap().clear();
        *self.build.result.lock().unwrap() = None;
        let cmd = self.cfg.build_command.clone();
        let dir = self.cfg.dir.clone();
        let lines = self.build.lines.clone();
        let result = self.build.result.clone();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            lines.lock().unwrap().push(format!("$ {cmd}"));
            let child = Command::new("sh").arg("-c").arg(format!("{cmd} 2>&1")).current_dir(dir).env("PATH", build_path()).stdout(Stdio::piped()).spawn();
            let ok = match child {
                Ok(mut c) => {
                    for l in BufReader::new(c.stdout.take().unwrap()).lines().map_while(Result::ok) {
                        lines.lock().unwrap().push(l);
                        ctx.request_repaint();
                    }
                    c.wait().map(|s| s.success()).unwrap_or(false)
                }
                Err(e) => {
                    lines.lock().unwrap().push(e.to_string());
                    false
                }
            };
            *result.lock().unwrap() = Some(ok);
            ctx.request_repaint();
        });
    }

    pub fn build_result(&self) -> Option<bool> {
        *self.build.result.lock().unwrap()
    }

    fn poll_build(&mut self) {
        if !self.build.running {
            return;
        }
        let Some(ok) = *self.build.result.lock().unwrap() else { return };
        self.build.running = false;
        if ok {
            self.status = "build OK".into();
            self.reload_elf();
            if self.chain == Some(Chain::Build) {
                self.debug_next();
            }
        } else {
            self.chain = None;
            self.status = "build FAILED".into();
        }
    }

    // ---- breakpoints

    pub fn add_breakpoint(&mut self, at: Where) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        self.breakpoints.push(Breakpoint { id, at, enabled: true, state: BpState::Off, address: None, temporary: false });
        self.apply_breakpoint(id);
        id
    }

    pub fn toggle_line_breakpoint(&mut self, file: &Path, line: u32) {
        let line = self.lines.address(file, line).map_or(line, |(l, _)| l);
        let found = self.breakpoints.iter().find(|b| b.at == Where::Line(file.to_path_buf(), line)).map(|b| b.id);
        match found {
            Some(id) => self.delete_breakpoint(id),
            None => {
                self.add_breakpoint(Where::Line(file.to_path_buf(), line));
            }
        }
    }

    pub fn hw_in_use(&self) -> usize {
        self.breakpoints.iter().filter(|b| matches!(b.state, BpState::Pending | BpState::Set(_))).count()
    }

    fn apply_breakpoint(&mut self, id: u64) {
        let in_use = self.hw_in_use();
        let connected = self.mdb.is_some() && self.target != Target::Connecting;
        let limit = if self.cfg.software_breakpoints { None } else { self.hw_bps };
        let Some(i) = self.breakpoints.iter().position(|b| b.id == id) else { return };
        let cmd = match &self.breakpoints[i].at {
            Where::Function(name) => match self.symbols.get(name) {
                // by address: MDB cannot find static functions by name
                Some(s) if s.is_code() => Ok((format!("Break *0x{:x}", s.address), s.address)),
                Some(_) => Err(format!("{name} is not a function")),
                None if self.symbols.len() == 0 => Ok((format!("Break {name}"), 0)),
                None => Err(format!("no function {name} in the ELF")),
            },
            Where::Line(f, l) => match self.lines.address(f, *l) {
                Some((_, a)) => Ok((format!("Break *0x{a:x}"), a)),
                None => Err("no code on or after this line".into()),
            },
        };
        let b = &mut self.breakpoints[i];
        match cmd {
            Err(e) => b.state = BpState::Error(e),
            Ok((cmd, addr)) => {
                b.address = (addr != 0).then_some(addr);
                if !b.enabled || !connected {
                    b.state = BpState::Off;
                } else if limit.is_some_and(|n| in_use as u32 >= n) {
                    b.state = BpState::Error(format!("all {} hardware breakpoints in use", limit.unwrap()));
                } else {
                    b.state = BpState::Pending;
                    self.send(cmd, Tag::BreakSet(id));
                }
            }
        }
    }

    fn on_break_set(&mut self, id: u64, lines: &[String]) {
        let result = parse::parse_break_set(lines);
        let Some(b) = self.breakpoints.iter_mut().find(|b| b.id == id) else {
            // deleted while MDB was setting it
            if let Ok(n) = result {
                self.send(format!("Delete {n}"), Tag::BreakDelete);
            }
            return;
        };
        b.state = match result {
            Ok(n) => BpState::Set(n),
            Err(e) => BpState::Error(e),
        };
        if !b.enabled
            && let BpState::Set(n) = b.state {
                b.state = BpState::Off;
                self.send(format!("Delete {n}"), Tag::BreakDelete);
            }
    }

    pub fn set_enabled(&mut self, id: u64, on: bool) {
        let Some(b) = self.breakpoints.iter_mut().find(|b| b.id == id) else { return };
        b.enabled = on;
        if on {
            self.apply_breakpoint(id);
        } else if let BpState::Set(n) = b.state {
            b.state = BpState::Off;
            self.send(format!("Delete {n}"), Tag::BreakDelete);
        } else if !matches!(b.state, BpState::Pending) {
            b.state = BpState::Off;
        }
    }

    pub fn delete_breakpoint(&mut self, id: u64) {
        if let Some(b) = self.breakpoints.iter().find(|b| b.id == id)
            && let BpState::Set(n) = b.state {
                self.send(format!("Delete {n}"), Tag::BreakDelete);
            }
        self.breakpoints.retain(|b| b.id != id);
    }

    pub fn delete_all_breakpoints(&mut self) {
        self.breakpoints.clear();
        self.send("Delete", Tag::BreakDelete);
    }

    // After connect or program: addresses may have moved, so set everything again.
    fn resync_breakpoints(&mut self) {
        self.send("Delete", Tag::BreakDelete);
        for b in &mut self.breakpoints {
            b.state = BpState::Off;
        }
        let ids: Vec<u64> = self.breakpoints.iter().filter(|b| b.enabled).map(|b| b.id).collect();
        for id in ids {
            self.apply_breakpoint(id);
        }
    }

    // ---- watches and sampling

    pub fn add_watch(&mut self, expr: String) {
        self.add_watch_live(expr, false);
    }

    // Add a watch, or mark an existing one live when asked from the source view.
    pub fn add_watch_live(&mut self, expr: String, live: bool) {
        let expr = expr.trim().to_string();
        if expr.is_empty() {
            return;
        }
        if let Some(w) = self.watches.iter_mut().find(|w| w.expr == expr && w.owner.is_none()) {
            w.live |= live;
            return;
        }
        let id = self.next_id;
        self.next_id += 1;
        self.watches.push(Watch { id, expr, live, value: None, changed: HashSet::new(), owner: None });
        if self.target == Target::Halted {
            self.read_watches();
        }
    }

    // The same expression watched twice (by the user and a mod) is read once: the scripts take
    // values from any watch, and history gets one sample per read.
    pub fn read_watches(&self) {
        let mut seen = HashSet::new();
        for w in self.watches_user_first().filter(|w| seen.insert(w.expr.as_str())) {
            self.read_watch(w);
        }
    }

    // the user's watches first, so theirs is the copy that gets read and shown
    fn watches_user_first(&self) -> impl Iterator<Item = &Watch> {
        self.watches.iter().filter(|w| w.owner.is_none()).chain(self.watches.iter().filter(|w| w.owner.is_some()))
    }

    // During live sampling only the watches marked live are read, to keep the pause short.
    fn read_live_watches(&self) {
        let mut seen = HashSet::new();
        for w in self.watches_user_first().filter(|w| w.live && seen.insert(w.expr.as_str())) {
            self.read_watch(w);
        }
    }

    fn read_watch(&self, w: &Watch) {
        match self.dwarf.resolve(&w.expr) {
            // straight from memory: every field, decoded with the ELF's types
            Some((addr, ty)) => {
                let size = self.dwarf.size_of(ty).clamp(1, MAX_WATCH_BYTES);
                let u = self.unit();
                let start = addr - addr % u;
                let words = (addr + size - start).div_ceil(u);
                self.send_quiet(format!("x /rx{}{words} 0x{start:x}", self.unit_letter()), Tag::WatchMem(w.id, addr, ty, start));
            }
            None => self.send_quiet(format!("Print {}", w.expr), Tag::Watch(w.id)),
        }
    }

    fn set_watch(&mut self, id: u64, v: Result<Node, String>) {
        let Some(w) = self.watches.iter_mut().find(|w| w.id == id) else { return };
        w.changed = match (&w.value, &v) {
            (Some(Ok(old)), Ok(new)) => changed_paths(old, new, ""),
            _ => HashSet::new(),
        };
        w.value = Some(v);
        // every number read becomes history, for plots and for AI sessions
        if let Some(Ok(n)) = &w.value {
            let t = self.started.elapsed().as_secs_f64();
            let mut sh = self.mods.shared.borrow_mut();
            n.visit(&w.expr, &mut |path, n| {
                if let Some(v) = n.val.num() {
                    sh.record(path, t, v);
                }
            });
        }
        self.mods.dirty = true;
    }

    // Locals as trees: MDB's values with the names from the function's types.
    fn build_locals(&mut self) {
        let mut old = HashMap::new();
        for (i, f) in self.locals.iter().enumerate() {
            for n in f {
                n.flatten(&format!("#{i}"), &mut old);
            }
        }
        self.locals = self
            .frames
            .iter()
            .map(|f| {
                let func = f.text.split(" (").next().map(str::trim);
                f.locals
                    .iter()
                    .map(|(name, value)| {
                        let var = self.dwarf.variable(func, name);
                        self.dwarf.label(name, var.map(|v| v.ty), &dwarf::parse_raw(value), var.and_then(|v| v.address))
                    })
                    .collect()
            })
            .collect();
        let mut new = HashMap::new();
        for (i, f) in self.locals.iter().enumerate() {
            for n in f {
                n.flatten(&format!("#{i}"), &mut new);
            }
        }
        self.locals_changed = new.into_iter().filter(|(k, v)| old.get(k).is_some_and(|o| o != v)).map(|(k, _)| k).collect();
        self.mods.dirty = true;
    }

    // ---- mods

    // Every mod's `watch` list becomes hidden watches owned by that mod.
    pub fn sync_mod_watches(&mut self) {
        let wanted: Vec<(String, String, bool)> =
            self.mods.list.iter().filter(|m| m.place.shown).flat_map(|m| m.manifest.watch.iter().map(|w| (m.id.clone(), w.trim().to_string(), m.manifest.live))).filter(|w| !w.1.is_empty()).collect();
        self.watches.retain(|w| w.owner.as_ref().is_none_or(|o| wanted.iter().any(|(id, e, _)| id == o && *e == w.expr)));
        let mut added = false;
        for (id, expr, live) in wanted {
            match self.watches.iter_mut().find(|w| w.owner.as_deref() == Some(id.as_str()) && w.expr == expr) {
                Some(w) => w.live = live,
                None => {
                    let wid = self.next_id;
                    self.next_id += 1;
                    self.watches.push(Watch { id: wid, expr, live, value: None, changed: HashSet::new(), owner: Some(id) });
                    added = true;
                }
            }
        }
        if added && self.target == Target::Halted {
            self.read_watches();
        }
        if let BottomTab::Mod(i) = self.bottom_tab
            && self.mods.list.get(i).is_none_or(|m| !m.as_tab())
        {
            self.bottom_tab = BottomTab::Console;
        }
    }

    // Show, hide, pop out or dock a mod. A hidden mod reads nothing from the target.
    pub fn place_mod(&mut self, i: usize, place: mods::Place) {
        self.mods.set_place(i, place);
        if place.shown && !place.window {
            self.bottom_tab = BottomTab::Mod(i);
        }
        self.sync_mod_watches();
    }

    fn poll_mods(&mut self) {
        if self.mods.check_reload() {
            self.sync_mod_watches();
        }
        if !self.mods.dirty {
            return;
        }
        self.fill_mod_values();
        self.mods.run_if_needed();
        if self.mods.dirty {
            // rate-limited: come back for it
            self.ctx.request_repaint_after(Duration::from_millis(120));
        }
    }

    pub fn mods_run_now(&mut self) {
        self.fill_mod_values();
        self.mods.run_now();
    }

    fn fill_mod_values(&mut self) {
        // the values the scripts can read: every watch, then the locals where the target stopped
        let mut values = HashMap::new();
        for w in &self.watches {
            if let Some(Ok(n)) = &w.value {
                n.visit(&w.expr, &mut |path, n| {
                    values.insert(path.to_string(), Sample { num: n.val.num(), text: n.val.show(false) });
                });
            }
        }
        for n in self.locals.first().into_iter().flatten() {
            n.visit(&n.name, &mut |path, n| {
                values.entry(path.to_string()).or_insert_with(|| Sample { num: n.val.num(), text: n.val.show(false) });
            });
        }
        {
            let mut sh = self.mods.shared.borrow_mut();
            sh.values = values;
            sh.target = self.target_name().into();
        }
    }

    // the watches the user added (the Watches pane); mods have their own
    pub fn user_watches(&self) -> impl Iterator<Item = &Watch> {
        self.watches.iter().filter(|w| w.owner.is_none())
    }

    pub fn target_name(&self) -> &'static str {
        match self.target {
            Target::Off => "off",
            Target::Connecting => "connecting",
            Target::Halted => "halted",
            Target::Running => "running",
        }
    }

    // A button in a mod.
    pub fn mod_action(&mut self, a: mods::Action) {
        let halted = self.mdb.is_some() && self.target == Target::Halted;
        let running = self.mdb.is_some() && self.target == Target::Running;
        match a {
            mods::Action::Control(c) => match c.as_str() {
                "run" if halted => self.run(),
                "halt" if running => self.halt(),
                "step" if halted => self.step(),
                "step_over" if halted => self.step_over(),
                "reset" if self.mdb.is_some() => self.reset(),
                "build" => self.start_build(),
                _ if c.starts_with("https://") || c.starts_with("http://") => {
                    crate::files::open_external(c.as_ref(), false);
                }
                "run" | "halt" | "step" | "step_over" | "reset" => self.status = format!("mod: cannot {c} now (target {})", self.target_name()),
                _ => self.status = format!("mod: unknown action {c:?}"),
            },
            mods::Action::Write(path, text) => {
                let mut edit = None;
                for w in &self.watches {
                    if let Some(Ok(n)) = &w.value {
                        n.visit(&w.expr, &mut |p, n| {
                            if p == path && edit.is_none() {
                                edit = n.edit.clone();
                            }
                        });
                    }
                }
                match edit {
                    Some(e) => self.write_value(&e, &text),
                    None => self.status = format!("mod: cannot write {path}: add it (or its struct) to the mod's watch list; locals cannot be written"),
                }
            }
        }
    }

    // Write a new value typed into a watch or a local. Whole aligned words are written at once;
    // a byte or a bitfield needs the words around it first.
    pub fn write_value(&mut self, edit: &Edit, text: &str) {
        if self.target != Target::Halted {
            self.status = "halt the target to change a value".into();
            return;
        }
        let value = match self.dwarf.encode(edit, text) {
            Ok(v) => v,
            Err(e) => {
                self.status = format!("edit: {e}");
                return;
            }
        };
        let u = self.unit();
        let (start, words) = edit_span(edit, u);
        if edit.bits.is_none() && edit.addr == start && edit.size == words * u {
            self.write_words(edit, value, vec![0; edit.size as usize]);
        } else {
            self.send_quiet(format!("x /rx{}{words} 0x{start:x}", self.unit_letter()), Tag::EditRead(Box::new((edit.clone(), value))));
        }
    }

    fn write_words(&mut self, edit: &Edit, value: u64, mut bytes: Vec<u8>) {
        let u = self.unit();
        let (start, words) = edit_span(edit, u);
        bytes.resize((words * u) as usize, 0);
        splice(&mut bytes, (edit.addr - start) as usize, edit.size as usize, edit.bits, value);
        let list: Vec<String> = bytes.chunks(u as usize).map(|c| format!("0x{:0w$x}", c.iter().rev().fold(0u32, |a, b| a << 8 | *b as u32), w = 2 * u as usize)).collect();
        self.send(format!("write /r 0x{start:x} {}", list.join(" ")), Tag::Write);
    }

    fn poll_sampler(&mut self) {
        if let Some(t) = self.sample.active {
            if t.elapsed() > Duration::from_secs(5) {
                self.sample.active = None;
            }
            return;
        }
        if !self.sample.on || self.target != Target::Running || !self.watches.iter().any(|w| w.live) {
            return;
        }
        if self.sample.last.elapsed() >= LIVE_PERIOD {
            self.sample.last = Instant::now();
            self.sample.active = Some(Instant::now());
            if let Some(m) = &self.mdb {
                m.urgent("Halt", false);
            }
        }
    }

    // ---- memory, SFRs, log

    // An address, a symbol from the ELF or an SFR name.
    pub fn resolve(&self, s: &str) -> Option<u32> {
        let s = s.trim();
        parse::parse_number(s)
            .or_else(|| self.symbols.get(s).map(|x| x.address))
            .or_else(|| self.sfrs.iter().find(|r| r.name.eq_ignore_ascii_case(s)).map(|r| r.address))
    }

    pub fn read_memory(&mut self) {
        let Some(addr) = self.resolve(&self.memory.input) else {
            self.memory.error = Some(format!("unknown address or symbol: {}", self.memory.input));
            return;
        };
        let count = self.memory.count.clamp(1, 4096);
        if self.memory.program && self.cfg.family.is_none_or(|f| f.program_memory()) {
            self.send_quiet(format!("x /pxw{count} 0x{:x}", addr & !1), Tag::Memory(addr & !1));
        } else {
            let start = addr - addr % self.unit();
            self.send_quiet(format!("x /rx{}{count} 0x{start:x}", self.unit_letter()), Tag::Memory(start));
        }
    }

    pub fn shown_sfrs(&self) -> Vec<&Sfr> {
        let f = self.sfr_view.filter.to_uppercase();
        self.sfrs.iter().filter(|r| f.is_empty() || r.name.contains(&f)).collect()
    }

    // Reads only the listed registers, grouped into short contiguous runs.
    pub fn read_sfrs(&mut self) {
        let u = self.unit();
        let shown: Vec<(u32, u32)> = self.shown_sfrs().iter().take(256).map(|r| (r.address - r.address % u, r.address + r.bytes)).collect();
        let mut runs: Vec<(u32, u32)> = Vec::new();
        for (a, end) in shown {
            match runs.last_mut() {
                Some(r) if a <= r.1 + 8 => r.1 = r.1.max(end),
                _ => runs.push((a, end)),
            }
        }
        for (start, end) in runs {
            let n = (end - start).div_ceil(u);
            self.send_quiet(format!("x /rx{}{n} 0x{start:x}", self.unit_letter()), Tag::Sfr(start));
        }
    }

    // The register's bytes, from the data words they were read in (little endian).
    pub fn sfr_value(&self, r: &Sfr) -> Option<u32> {
        let u = self.unit();
        let mut v = 0u32;
        for k in (0..r.bytes.min(4)).rev() {
            let a = r.address + k;
            let w = *self.sfr_view.values.get(&(a - a % u))?;
            v = v << 8 | (w >> (8 * (a % u))) & 0xff;
        }
        Some(v)
    }

    // Bytes per word in MDB's memory commands for this chip: 1, 2 or 4.
    pub fn unit(&self) -> u32 {
        self.cfg.family.map_or(2, |f| f.data_unit())
    }

    pub fn unit_letter(&self) -> char {
        self.cfg.family.map_or('h', |f| f.unit_letter())
    }

    pub fn read_log(&mut self) {
        let Some(cfg) = self.cfg.syslog.clone() else { return };
        let Some(store) = self.symbols.get(&cfg.store).cloned() else {
            self.log.error = Some(format!(
                "`{}` is not in the ELF. The compiler drops a static array that nothing reads; \
                 make it volatile (or read it somewhere) and rebuild.",
                cfg.store
            ));
            self.log.entries.clear();
            return;
        };
        let mut reads = vec![];
        for (name, tag) in [(&cfg.head, Tag::LogHead), (&cfg.used, Tag::LogUsed), (&cfg.size, Tag::LogSize)] {
            match self.symbols.get(name) {
                Some(s) => reads.push((s.address, s.size.unwrap_or(1), tag)),
                None => {
                    self.log.error = Some(format!("`{name}` is not in the ELF"));
                    return;
                }
            }
        }
        self.log.error = None;
        let words = store.size.unwrap_or(64) / 2;
        self.send_quiet(format!("x /rxh{words} 0x{:x}", store.address), Tag::LogStore);
        for (addr, size, tag) in reads {
            let unit = if size == 1 { 'b' } else { 'h' };
            self.send_quiet(format!("x /rx{unit}1 0x{addr:x}"), tag);
        }
    }

    fn decode_log(&mut self) {
        let size = (self.log.size as usize).min(self.log.store.len());
        if size == 0 {
            self.log.entries.clear();
            self.log.error = Some("RAM log is off (store_size = 0), or the firmware has not set up the log yet".into());
            return;
        }
        let words: Vec<u16> = self.log.store[..size].iter().map(|w| *w as u16).collect();
        self.log.entries = syslog::decode(&words, self.log.head as usize, self.log.used as usize, &self.modules);
    }

    pub fn console_command(&mut self) {
        let cmd = std::mem::take(&mut self.console_input);
        let cmd = cmd.trim();
        if cmd.is_empty() {
            return;
        }
        if cmd.eq_ignore_ascii_case("halt") {
            self.halt();
        } else if cmd.eq_ignore_ascii_case("quit") {
            self.disconnect();
        } else {
            self.send(cmd, Tag::Console);
        }
    }

    pub fn label_of(&self, b: &Breakpoint) -> String {
        match &b.at {
            Where::Function(f) => format!("{f}()"),
            Where::Line(p, l) => format!("{}:{l}", p.file_name().map_or(String::new(), |n| n.to_string_lossy().into_owned())),
        }
    }
}

const MAX_WATCH_BYTES: u32 = 4096;

// Opened from Finder or Spotlight the app gets only /usr/bin:/bin:/usr/sbin:/sbin;
// build scripts often need Homebrew's tools too.
fn build_path() -> String {
    let mut path = std::env::var("PATH").unwrap_or_default();
    for extra in ["/opt/homebrew/bin", "/usr/local/bin"] {
        if !path.split(':').any(|p| p == extra) {
            path = if path.is_empty() { extra.to_string() } else { format!("{path}:{extra}") };
        }
    }
    path
}

// "x /rx" words of `unit` bytes -> bytes, low byte first
fn to_bytes(words: &[u32], unit: u32) -> Vec<u8> {
    words.iter().flat_map(|w| (0..unit).map(move |i| (*w >> (8 * i)) as u8)).collect()
}

// the aligned data words that hold an edited value: (first address, number of words)
fn edit_span(e: &Edit, unit: u32) -> (u32, u32) {
    let start = e.addr - e.addr % unit;
    (start, (e.addr + e.size - start).div_ceil(unit))
}

// Put `value` into bytes[at..at + size] (little endian), only into `bits` when it is a bitfield.
fn splice(bytes: &mut [u8], at: usize, size: usize, bits: Option<(u32, u32)>, value: u64) {
    let old = bytes[at..at + size].iter().rev().fold(0u64, |a, b| a << 8 | *b as u64);
    let new = match bits {
        Some((shift, width)) => {
            let m = if width >= 64 { u64::MAX } else { (1u64 << width) - 1 } << shift;
            (old & !m) | ((value << shift) & m)
        }
        None => value,
    };
    for i in 0..size {
        bytes[at + i] = (new >> (8 * i)) as u8;
    }
}

fn changed_paths(old: &Node, new: &Node, prefix: &str) -> HashSet<String> {
    let (mut a, mut b) = (HashMap::new(), HashMap::new());
    old.flatten(prefix, &mut a);
    new.flatten(prefix, &mut b);
    b.into_iter().filter(|(k, v)| a.get(k).is_some_and(|o| o != v)).map(|(k, _)| k).collect()
}

fn first_word(lines: &[String]) -> u32 {
    parse::parse_x(lines).ok().and_then(|w| w.first().copied()).unwrap_or(0)
}
