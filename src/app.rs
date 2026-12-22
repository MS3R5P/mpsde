// Debugger state and everything that talks to MDB. Drawing lives in panes.rs.

use crate::egui;
use crate::cond;
use crate::files;
use crate::project::{Config, VOLTAGE_RANGE};
use crate::settings::Action;
use crate::device::{self, Breakpoints, Sfr};
use crate::dwarf::{self, Dwarf, Edit, Fmt, Node, TypeId};
use crate::elf::{LineTable, Symbols};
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
    Flashed,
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
    // every breakpoint of the chip is in use: set as soon as one is free
    Waiting,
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
    // Program (without Debug): connect as a plain programmer, write the firmware, disconnect
    FlashConnect,
    Flash,
}

impl Chain {
    pub fn flashing(self) -> bool {
        matches!(self, Chain::FlashConnect | Chain::Flash)
    }
}

// Things the toolbar asks of the window around the project.
pub enum Request {
    Open,
    New,
    Settings,
    // software breakpoints were turned on outside the Settings window
    SoftwareBreakpointsOn,
}

// A message in the window's corner, with buttons.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Notice {
    // more breakpoints than the chip has
    TooMany,
    // software breakpoints are on, but the running session started without them
    NewSession,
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
    pub hw: Option<Breakpoints>,
    pub sw_support: Option<bool>,
    pub notice: Option<Notice>,
    // MDB refused a breakpoint. Nothing can be set or deleted from then on: its Delete reports
    // no error, but the tool keeps the old breakpoints until a new session.
    pub bp_stuck: bool,
    // breakpoints deleted here while MDB was still setting them: they hold a place until then
    bp_leaving: usize,
    // the settings the running session was started with
    setup: Vec<String>,
    session_tool: String,
    session_sw: bool,
    pub modules: Vec<(u32, String)>,
    pub source: SourceView,
    pub tree: Arc<files::Dir>,
    // the project folder being read, and how long the last time took
    scan: Option<files::Scan>,
    scan_took: Duration,
    pub tree_file: Option<PathBuf>,
    pub file_filter: String,
    // the files that match it: the filter, the tree they are from, and each with its shown name
    pub filtered: Option<(String, Arc<files::Dir>, Vec<(PathBuf, String)>)>,
    // the file or folder being renamed in the Files tree, and the text typed so far
    pub renaming: Option<(PathBuf, String)>,
    pub breakpoints: Vec<Breakpoint>,
    pub new_bp: String,
    pub frames: Vec<Frame>,
    // the frame picked in the call stack; every stop goes back to 0, where the target is
    pub frame: usize,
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
    pub bottom_tab: BottomTab,
    // the Console and Build text: whether the last click was in there, and whether Cmd+A took it all
    pub text_active: bool,
    pub text_all: bool,
    pub chain: Option<Chain>,
    pub request: Option<Request>,
    pub hints: HashMap<Action, String>,
    pub mods: Mods,
    // the ELF as last loaded, and as last seen on disk (reloaded once it stops changing)
    elf_stamp: Option<(SystemTime, u64)>,
    elf_seen: Option<(SystemTime, u64)>,
    disk_checked: Instant,
    scanned: Instant,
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
            hw: None,
            sw_support: None,
            notice: None,
            bp_stuck: false,
            bp_leaving: 0,
            setup: Vec::new(),
            session_tool: String::new(),
            session_sw: false,
            modules: Vec::new(),
            source: SourceView::default(),
            tree: Arc::default(),
            scan: None,
            scan_took: Duration::ZERO,
            tree_file: None,
            file_filter: String::new(),
            filtered: None,
            renaming: None,
            breakpoints: Vec::new(),
            new_bp: String::new(),
            frames: Vec::new(),
            frame: 0,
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
            bottom_tab: BottomTab::Console,
            text_active: false,
            text_all: false,
            chain: None,
            request: None,
            hints: HashMap::new(),
            mods: Mods::new(PathBuf::new()),
            elf_stamp: None,
            elf_seen: None,
            disk_checked: Instant::now(),
            scanned: Instant::now(),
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
        if self.session_outdated() {
            self.status = "the debug tool settings changed: press Debug to start a session with them".into();
        }
        self.apply_waiting();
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
        // Asking MDB for one breakpoint too many breaks the session, so what Microchip's files say
        // wins over the project's own numbers. Those are for chips the files do not cover (or
        // list with none, which is without a debug header).
        let known = self.cfg.breakpoints();
        self.sw_support = known.and_then(|b| b.software);
        self.hw = match known {
            _ if self.cfg.tool == "sim" => None,
            Some(b) if b.total() > 0 => Some(b),
            _ => {
                let complex = self.cfg.complex_breakpoints.or(known.map(|b| b.complex)).or_else(|| self.cfg.edc_path().and_then(|p| device::hw_breakpoints(&p)));
                complex.map(|complex| Breakpoints { complex, simple: self.cfg.simple_breakpoints.unwrap_or(0), software: self.sw_support })
            }
        };
        self.hw_bps = self.hw.map(Breakpoints::total);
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
        self.source.refresh();
        self.mods.reload();
        self.sync_mod_watches();
        if self.status.is_empty() {
            self.status = if status.is_empty() { "rescanned".into() } else { format!("rescanned ({status})") };
        }
    }

    // Changes made outside MPSDE (an editor, a terminal build, git): the Files tree follows the
    // folder and a new ELF is loaded once its writer is done with it.
    fn watch_disk(&mut self) {
        if self.take_scan(Duration::ZERO) && self.cfg.elf.is_file() {
            // code of files that were not known before
            self.load_lines();
        }
        if self.disk_checked.elapsed() < Duration::from_secs(1) {
            return;
        }
        self.disk_checked = Instant::now();
        // a folder that takes long is read less often: at most a tenth of the time
        if self.scan.is_none() && self.scanned.elapsed() >= self.scan_took * 10 {
            self.start_scan();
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
    // -D, and every folder with headers as -I.
    fn cond_flags(&self) -> Option<cond::Flags> {
        let mut args = self.cfg.chip_flags()?;
        if self.symbols.absolute.contains("__DEBUG") {
            args.push("-D__DEBUG".into());
        }
        args.extend(self.cfg.file.build.defines.iter().map(|d| format!("-D{}", d.trim())));
        args.extend(self.tree.include_dirs().iter().map(|d| format!("-I{}", d.display())));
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
        self.scan_files();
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
        self.load_lines();
        match Dwarf::load(&self.cfg.binutil("readelf"), &self.cfg.elf) {
            Ok(d) => self.dwarf = d,
            Err(e) => self.status = format!("readelf: {e}"),
        }
    }

    fn load_lines(&mut self) {
        match LineTable::load(&self.cfg.binutil("readelf"), &self.cfg.elf, &self.cfg.source_root, &self.sources) {
            Ok(t) => self.lines = t,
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
        self.open_tool(false);
    }

    // As a programmer (Hwtool ... -p) MDB writes the firmware as it is, without its debug code.
    // What a session starts with. MDB reads these when the tool connects, not later.
    fn setup_commands(&self) -> Vec<String> {
        let mut v = vec![format!("Device {}", self.cfg.device)];
        // Power is always set explicitly, so the tool never keeps a setting from an earlier session.
        if self.cfg.power_target {
            v.push(format!("set voltagevalue {}", self.cfg.voltage));
        }
        v.push(format!("set poweroptions.powerenable {}", self.cfg.power_target));
        v.push(format!("set debugoptions.useswbreakpoints {}", self.cfg.software_breakpoints));
        v.extend(self.cfg.mdb_options.iter().map(|(k, x)| format!("set {k} {x}")));
        v
    }

    // The settings changed since this session started: they need a new one.
    pub fn session_outdated(&self) -> bool {
        self.mdb.is_some() && (self.setup != self.setup_commands() || self.session_tool != self.cfg.tool)
    }

    // Software breakpoints as the running session has them, else as the next one will.
    pub fn software_bps(&self) -> bool {
        if self.mdb.is_some() { self.session_sw } else { self.cfg.software_breakpoints }
    }

    fn open_tool(&mut self, programmer: bool) {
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
        self.bp_stuck = false;
        self.bp_leaving = 0;
        if self.notice == Some(Notice::NewSession) {
            self.notice = None;
        }
        self.setup = self.setup_commands();
        self.session_sw = self.cfg.software_breakpoints;
        self.session_tool = self.cfg.tool.clone();
        for cmd in self.setup.clone() {
            self.send(cmd, Tag::Setup);
        }
        if programmer {
            // else MDB leaves the chip in reset after programming, and the firmware never starts
            self.send("set HoldInReset false", Tag::Setup);
        }
        self.send(hwtool_command(&self.cfg.tool, programmer), Tag::Connected);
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
        self.source.poll();
        self.watch_disk();
        self.poll_cond();
        self.poll_mods();
    }

    fn handle(&mut self, o: Out<Tag>) {
        // While flashing there is no debug session: nothing to halt, run or read. The same goes for
        // what MDB still said before it was closed.
        if matches!(o, Out::Event(_)) && (self.mdb.is_none() || self.chain.is_some_and(Chain::flashing)) {
            return;
        }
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
                        !l.contains("....") && (l.contains("failed") || l.contains("unable") || l.contains("error") || l.contains("not found") || l.contains("device must be set") || l.contains("invalid device id"))
                    });
                if failed {
                    self.status = format!("{cmd} failed, see the console");
                    self.kill_mdb();
                } else if self.chain == Some(Chain::FlashConnect) {
                    self.chain = Some(Chain::Flash);
                    self.send(format!("Program {}", self.cfg.image().display()), Tag::Flashed);
                } else {
                    self.target = Target::Halted;
                    self.status = format!("connected to {}", self.cfg.tool);
                    if self.chain == Some(Chain::Connect) {
                        self.debug_next();
                    } else {
                        self.resync_breakpoints();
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
            Tag::Flashed => {
                let ok = lines.iter().any(|l| l.contains("Program succeeded"));
                self.disconnect();
                self.status = if ok {
                    let image = self.cfg.image();
                    let what = image.file_name().filter(|_| image != self.cfg.elf).map_or(String::new(), |n| format!(" {}", n.to_string_lossy()));
                    format!("programmed{what}: the firmware stays on the chip and runs without {}", self.cfg.tool)
                } else {
                    "programming failed, see the console".into()
                };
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
        self.frame = 0;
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

    // ---- files

    pub fn save_file(&mut self, p: &Path, overwrite: bool) -> bool {
        match self.source.save(p, overwrite) {
            Ok(()) => {
                self.status = format!("saved {}", name_of(p));
                true
            }
            Err(e) => {
                self.status = e;
                false
            }
        }
    }

    pub fn save_open(&mut self, overwrite: bool) {
        if let Some(p) = self.source.path.clone()
            && self.source.is_dirty(&p)
        {
            self.save_file(&p, overwrite);
        }
    }

    fn save_all(&mut self) -> bool {
        self.source.dirty_files().iter().all(|p| self.save_file(p, false))
    }

    // Unsaved changes an earlier session left (quit, crash) come back as unsaved changes.
    pub fn restore_unsaved(&mut self) {
        let Some(dir) = crate::settings::config_dir() else { return };
        let mut h = std::hash::DefaultHasher::new();
        std::hash::Hash::hash(&self.cfg.path, &mut h);
        let n = self.source.restore(dir.join("unsaved").join(format!("{:016x}.json", std::hash::Hasher::finish(&h))));
        if n > 0 {
            self.status = format!("unsaved changes from the last session are back in {n} file{}", if n == 1 { "" } else { "s" });
        }
    }

    pub fn reload_file(&mut self, p: &Path) {
        let dropped = self.source.is_dirty(p);
        self.source.reload(p);
        self.status = format!("reloaded {}{}", name_of(p), if dropped { ", unsaved changes discarded" } else { "" });
    }

    // Everything in a folder is read from disk again: its list of files, and the files open here.
    pub fn reload_folder(&mut self, dir: &Path) {
        let dirty: Vec<PathBuf> = self.source.dirty_files().into_iter().filter(|p| p.starts_with(dir)).collect();
        for p in &dirty {
            self.source.reload(p);
        }
        if self.source.path.as_ref().is_some_and(|p| p.starts_with(dir)) {
            self.source.refresh();
        }
        self.scan_files();
        self.status = match dirty.len() {
            0 => format!("reloaded {}", name_of(dir)),
            n => format!("reloaded {}, unsaved changes in {n} file{} discarded", name_of(dir), if n == 1 { "" } else { "s" }),
        };
    }

    // Read the project folder now. A normal one is done at once; a huge one goes on in the
    // background and watch_disk takes it when it is ready.
    fn scan_files(&mut self) {
        self.start_scan();
        self.take_scan(Duration::from_millis(200));
    }

    fn start_scan(&mut self) {
        if self.tree.path != self.cfg.source_root {
            self.tree = Arc::new(files::Dir::empty(&self.cfg.source_root));
            self.sources.clear();
        }
        let ctx = self.ctx.clone();
        self.scan = Some(files::Scan::start(self.cfg.source_root.clone(), self.tree.clone(), move || ctx.request_repaint()));
    }

    // True when the folder was read and something in it changed.
    fn take_scan(&mut self, wait: Duration) -> bool {
        let Some(s) = self.scan.as_ref().and_then(|s| s.wait(wait)) else { return false };
        self.scan = None;
        self.scanned = Instant::now();
        self.scan_took = s.took;
        let Some((tree, sources)) = s.changed else { return false };
        self.tree = tree;
        let new = sources != self.sources;
        self.sources = sources;
        new
    }

    // Still reading the folder for the first time.
    pub fn scanning(&self) -> bool {
        self.scan.is_some() && self.tree.dirs.is_empty() && self.tree.files.is_empty()
    }

    // Wait until the whole folder is read (`mpsde check`).
    pub fn finish_scan(&mut self) {
        if self.take_scan(Duration::from_secs(120)) && self.cfg.elf.is_file() {
            self.load_lines();
        }
    }

    pub fn rename_path(&mut self, from: &Path, name: &str) {
        match files::check_name(name) {
            Ok(n) if from.file_name().is_some_and(|f| f == n) => {}
            Ok(n) => {
                let to = from.with_file_name(n);
                self.relocate(from, &to, format!("renamed {} to {n}", name_of(from)));
            }
            Err(e) => self.status = format!("not renamed: {e}"),
        }
    }

    pub fn move_into(&mut self, from: &Path, dir: &Path) {
        let Some(name) = from.file_name().filter(|_| from.parent() != Some(dir)) else { return };
        self.relocate(from, &dir.join(name), format!("moved {} to {}", name_of(from), name_of(dir)));
    }

    fn relocate(&mut self, from: &Path, to: &Path, done: String) {
        if self.cfg.path.starts_with(from) {
            self.status = format!("{} stays: this project is open from it", name_of(from));
            return;
        }
        if let Err(e) = files::rename(from, to) {
            self.status = format!("{} not moved: {e}", name_of(from));
            return;
        }
        // the open file, unsaved changes and breakpoints go along
        self.source.relocate(|p| files::moved(p, from, to));
        self.tree_file = self.tree_file.take().map(|p| files::moved(&p, from, to));
        for b in &mut self.breakpoints {
            if let Where::Line(f, _) = &mut b.at {
                *f = files::moved(f, from, to);
            }
        }
        self.scan_files();
        self.status = format!("{done}; #include lines and the build files are not changed");
    }

    // ---- toolbar actions

    // Program: write the firmware so that it stays on the chip and runs without the probe. A debug
    // session ends first, because MDB programs differently there (debug code, chip held by the probe).
    pub fn program(&mut self) {
        if !self.can_program() {
            return;
        }
        let image = self.cfg.image();
        if !image.is_file() {
            self.status = format!("no firmware to program: {} is missing, build first", image.display());
            return;
        }
        if self.mdb.is_some() {
            self.disconnect();
        }
        self.stop = None;
        self.frames.clear();
        self.status.clear();
        self.chain = Some(Chain::FlashConnect);
        self.open_tool(true);
        if self.mdb.is_none() {
            self.chain = None;
        }
    }

    // The simulator has no chip to keep the firmware on.
    pub fn can_program(&self) -> bool {
        self.chain.is_none() && !self.build.running && (self.mdb.is_none() || self.target != Target::Connecting) && self.cfg.tool != "sim"
    }

    // Programs for debugging, inside the open debug session.
    fn load(&mut self) {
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
        let id = self.new_breakpoint(Where::Line(file, line));
        if let Some(b) = self.breakpoints.iter_mut().find(|b| b.id == id) {
            b.temporary = true;
            if matches!(b.state, BpState::Error(_) | BpState::Waiting) {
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
        if self.mdb.is_some() && (self.bp_stuck || self.session_outdated()) {
            self.disconnect();
        }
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
        self.load();
    }

    pub fn start_build(&mut self) {
        if self.build.running || self.cfg.build_command.is_empty() || self.chain.is_some_and(Chain::flashing) {
            return;
        }
        // the compiler reads the files on disk: build what the editor shows
        if !self.save_all() {
            self.chain = None;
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
        let id = self.new_breakpoint(at);
        self.check_count();
        id
    }

    // Tell when more are turned on than the chip has. With no session they would wait at the next one.
    fn check_count(&mut self) {
        if self.too_many() {
            self.notice = Some(if self.cfg.software_breakpoints { Notice::NewSession } else { Notice::TooMany });
        }
    }

    pub fn too_many(&self) -> bool {
        let on = self.breakpoints.iter().filter(|b| b.enabled && !b.temporary).count();
        !self.software_bps() && self.hw_bps.is_some_and(|n| on > n as usize)
    }

    // The notice's button: on in the project file, and with the next session in MDB.
    pub fn enable_software_breakpoints(&mut self) {
        let mut file = self.cfg.file.clone();
        file.tool.software_breakpoints = true;
        if let Err(e) = file.save(&self.cfg.path) {
            self.status = e;
            return;
        }
        let path = self.cfg.path.clone();
        self.set_config(Config::resolve(file, &path));
        self.request = Some(Request::SoftwareBreakpointsOn);
        self.notice = self.session_outdated().then_some(Notice::NewSession);
    }

    fn new_breakpoint(&mut self, at: Where) -> u64 {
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
        self.breakpoints.iter().filter(|b| matches!(b.state, BpState::Pending | BpState::Set(_))).count() + self.bp_leaving
    }

    fn apply_breakpoint(&mut self, id: u64) {
        let in_use = self.hw_in_use();
        let connected = self.mdb.is_some() && self.target != Target::Connecting;
        let limit = if self.software_bps() { None } else { self.hw_bps };
        let stuck = self.bp_stuck;
        let Some(i) = self.breakpoints.iter().position(|b| b.id == id) else { return };
        if self.breakpoints[i].state == BpState::Pending {
            return; // its reply decides
        }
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
                } else if stuck {
                    b.state = BpState::Error(BP_STUCK.into());
                } else if limit.is_some_and(|n| in_use as u32 >= n) {
                    b.state = BpState::Waiting;
                } else {
                    b.state = BpState::Pending;
                    self.send(cmd, Tag::BreakSet(id));
                }
            }
        }
    }

    fn on_break_set(&mut self, id: u64, lines: &[String]) {
        let result = parse::parse_break_set(lines);
        if parse::break_refused(lines) {
            self.bp_stuck = true;
            self.status = BP_STUCK.into();
            // that is how many this chip has, whatever the project says
            let set = self.breakpoints.iter().filter(|b| matches!(b.state, BpState::Set(_))).count() as u32;
            if set > 0 && !self.software_bps() {
                self.hw_bps = Some(self.hw_bps.map_or(set, |n| n.min(set)));
            }
        }
        let Some(b) = self.breakpoints.iter_mut().find(|b| b.id == id) else {
            // deleted while MDB was setting it
            self.bp_leaving = self.bp_leaving.saturating_sub(1);
            if let Ok(n) = result {
                self.send(format!("Delete {n}"), Tag::BreakDelete);
            }
            self.apply_waiting();
            return;
        };
        b.state = match result {
            Ok(n) => BpState::Set(n),
            Err(_) if self.bp_stuck => BpState::Error(BP_STUCK.into()),
            Err(e) => BpState::Error(e),
        };
        if !b.enabled {
            if let BpState::Set(n) = b.state {
                self.send(format!("Delete {n}"), Tag::BreakDelete);
            }
            self.set_off(id);
        }
    }

    fn set_off(&mut self, id: u64) {
        if let Some(b) = self.breakpoints.iter_mut().find(|b| b.id == id) {
            b.state = BpState::Off;
        }
        self.apply_waiting();
    }

    // A place is free: set the breakpoints that wait for one, oldest first.
    fn apply_waiting(&mut self) {
        let ids: Vec<u64> = self.breakpoints.iter().filter(|b| b.enabled && b.state == BpState::Waiting).map(|b| b.id).collect();
        for id in ids {
            self.apply_breakpoint(id);
        }
    }

    // Take a breakpoint out of MDB; one still being set is taken out when its reply comes.
    fn release(&mut self, state: BpState) {
        match state {
            BpState::Set(n) => {
                self.send(format!("Delete {n}"), Tag::BreakDelete);
                if self.bp_stuck {
                    self.status = BP_STUCK.into();
                }
            }
            BpState::Pending => self.bp_leaving += 1,
            _ => {}
        }
    }

    pub fn set_enabled(&mut self, id: u64, on: bool) {
        let Some(b) = self.breakpoints.iter_mut().find(|b| b.id == id) else { return };
        b.enabled = on;
        if on {
            self.apply_breakpoint(id);
            self.check_count();
        } else if b.state != BpState::Pending {
            let state = b.state.clone();
            self.release(state);
            self.set_off(id);
        }
    }

    pub fn delete_breakpoint(&mut self, id: u64) {
        if let Some(i) = self.breakpoints.iter().position(|b| b.id == id) {
            let b = self.breakpoints.remove(i);
            self.release(b.state);
            self.apply_waiting();
        }
    }

    pub fn delete_all_breakpoints(&mut self) {
        for b in std::mem::take(&mut self.breakpoints) {
            self.release(b.state);
        }
        // also the ones typed in the console
        self.send("Delete", Tag::BreakDelete);
    }

    // After connect or program: addresses may have moved, so set everything again.
    fn resync_breakpoints(&mut self) {
        self.send("Delete", Tag::BreakDelete);
        self.bp_leaving = 0;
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

const BP_STUCK: &str = "MDB refused a breakpoint: the chip has no more, and breakpoints cannot change in this session. Press Debug to start a new one";

fn name_of(p: &Path) -> String {
    p.file_name().map_or_else(|| p.to_string_lossy().into_owned(), |n| n.to_string_lossy().into_owned())
}

// "pickit5", or with an index "pickit5 1": -p goes right after the tool's name.
fn hwtool_command(tool: &str, programmer: bool) -> String {
    let (name, rest) = tool.split_once(' ').unwrap_or((tool, ""));
    format!("Hwtool {name}{} {rest}", if programmer { " -p" } else { "" }).trim_end().to_string()
}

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

#[cfg(test)]
mod tests {
    use super::hwtool_command;

    #[test]
    fn programming_connects_as_a_programmer_and_debugging_does_not() {
        assert_eq!(hwtool_command("pickit5", false), "Hwtool pickit5");
        assert_eq!(hwtool_command("pickit5", true), "Hwtool pickit5 -p");
        assert_eq!(hwtool_command("pickit5 1", true), "Hwtool pickit5 -p 1");
        assert_eq!(hwtool_command("pickit5 1", false), "Hwtool pickit5 1");
    }
}

#[cfg(all(test, unix))]
mod session_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    // Like the real MDB on a chip with one breakpoint: one too many is refused with number -1, and
    // from then on nothing can be set and Delete does nothing.
    const FAKE: &str = r#"#!/bin/sh
used=; next=0; stuck=; sw=
while read -r cmd arg rest; do
  [ "$cmd" = echo ] || echo "$cmd $arg $rest" >> "$0.log"
  case "$cmd" in
    echo) echo ">/*$arg*/" ;;
    set) [ "$arg $rest" = "debugoptions.useswbreakpoints true" ] && sw=1 ;;
    Hwtool) echo "Target device PIC16F18877 found." ;;
    Program) echo "Program succeeded." ;;
    Break) if [ -z "$sw" ] && [ -n "$used$stuck" ]; then stuck=1; echo "Breakpoint -1 at $arg."; else used=$next; next=$((next+1)); echo "Breakpoint $used at $arg."; fi ;;
    Delete) if [ -z "$stuck" ]; then if [ -z "$arg" ] || [ "$arg" = "$used" ]; then used=; fi; fi ;;
    Quit) exit 0 ;;
  esac
done
"#;

    struct Fake {
        app: App,
        dir: PathBuf,
    }

    impl Fake {
        fn new(name: &str, limit: u32) -> Fake {
            let dir = std::env::temp_dir().canonicalize().unwrap().join(format!("mpsde-session-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let mdb = dir.join("mdb.sh");
            std::fs::write(&mdb, FAKE).unwrap();
            std::fs::set_permissions(&mdb, std::fs::Permissions::from_mode(0o755)).unwrap();
            std::fs::write(dir.join("t.mpsde"), format!("name = \"t\"\npic = \"PIC16F18877\"\n[tool]\ncomplex_breakpoints = 1\n[build]\nelf = \"t.elf\"\n[paths]\nmdb = {mdb:?}\n")).unwrap();
            let cfg = Config::load(&dir.join("t.mpsde")).unwrap();
            assert_eq!(cfg.mdb, Some(mdb));
            let mut app = App::new(cfg, egui::Context::default());
            app.hw_bps = Some(limit);
            Fake { app, dir }
        }

        fn until(&mut self, what: &str, done: impl Fn(&App) -> bool) {
            let t = Instant::now();
            while !done(&self.app) {
                assert!(t.elapsed() < Duration::from_secs(10), "no {what}: {:?} {:?}", self.states(), self.app.status);
                std::thread::sleep(Duration::from_millis(10));
                self.app.poll();
            }
        }

        fn settle(&mut self) {
            self.until("reply", |a| !a.breakpoints.iter().any(|b| b.state == BpState::Pending) && a.bp_leaving == 0);
        }

        fn states(&self) -> Vec<BpState> {
            self.app.breakpoints.iter().map(|b| b.state.clone()).collect()
        }

        // is this text in the window
        fn shows(&mut self, text: &str) -> bool {
            fn find(s: &egui::Shape, text: &str) -> bool {
                match s {
                    egui::Shape::Vec(v) => v.iter().any(|s| find(s, text)),
                    egui::Shape::Text(t) => t.galley.text().contains(text),
                    _ => false,
                }
            }
            let ctx = egui::Context::default();
            crate::theme::install(&ctx);
            crate::theme::sync(&ctx);
            let mut found = false;
            for _ in 0..2 {
                let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1500.0, 950.0))), ..Default::default() };
                let out = ctx.run_ui(input, |ui| self.app.draw(ui));
                found = out.shapes.iter().any(|s| find(&s.shape, text));
                out.drop_without_applying_deltas();
            }
            found
        }

        fn log(&self) -> String {
            std::fs::read_to_string(self.dir.join("mdb.sh.log")).unwrap_or_default()
        }
    }

    impl Drop for Fake {
        fn drop(&mut self) {
            self.app.kill_mdb();
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn at(f: &str) -> Where {
        Where::Function(f.into())
    }

    #[test]
    fn a_breakpoint_that_does_not_fit_waits_for_a_free_one() {
        let mut f = Fake::new("wait", 1);
        let (a, b) = (f.app.add_breakpoint(at("a")), f.app.add_breakpoint(at("b")));
        f.app.connect();
        f.until("connection", |a| a.target == Target::Halted);
        f.settle();
        assert_eq!(f.states(), [BpState::Set(0), BpState::Waiting]);
        // turned off: the other one takes its place, and back
        f.app.set_enabled(a, false);
        f.settle();
        assert_eq!(f.states(), [BpState::Off, BpState::Set(1)]);
        f.app.set_enabled(a, true);
        f.app.delete_breakpoint(b);
        f.settle();
        assert_eq!(f.states(), [BpState::Set(2)]);
        // quick clicks, faster than MDB answers
        f.app.delete_breakpoint(a);
        for name in ["c", "d", "e"] {
            let id = f.app.add_breakpoint(at(name));
            f.app.set_enabled(id, false);
            f.app.set_enabled(id, true);
            f.app.delete_breakpoint(id);
        }
        let g = f.app.add_breakpoint(at("g"));
        f.settle();
        assert!(matches!(f.states()[..], [BpState::Set(_)]), "{:?}", f.states());
        // programming again sets it again
        f.app.status.clear();
        f.app.load();
        f.until("program", |a| !a.status.is_empty());
        f.settle();
        assert!(matches!(f.states()[..], [BpState::Set(_)]), "{:?}", f.states());
        f.app.set_enabled(g, false);
        assert_eq!(f.app.hw_in_use(), 0);
        assert!(!f.app.bp_stuck, "{}", f.log());
    }

    #[test]
    fn a_refused_breakpoint_says_so_and_debug_starts_a_new_session() {
        let mut f = Fake::new("refused", 4);
        std::fs::write(f.dir.join("t.elf"), "").unwrap();
        f.app.add_breakpoint(at("a"));
        let b = f.app.add_breakpoint(at("b"));
        f.app.connect();
        f.until("connection", |a| a.target == Target::Halted);
        f.settle();
        assert_eq!(f.states()[0], BpState::Set(0));
        assert_eq!(f.states()[1], BpState::Error(BP_STUCK.into()));
        assert_eq!((f.app.bp_stuck, f.app.hw_bps), (true, Some(1)));
        f.app.set_enabled(b, false);
        f.app.set_enabled(b, true);
        assert_eq!(f.states()[1], BpState::Error(BP_STUCK.into()));
        f.app.debug();
        f.until("debug", |a| a.chain.is_none());
        f.settle();
        assert_eq!(f.states(), [BpState::Set(0), BpState::Waiting]);
        assert_eq!((f.app.bp_stuck, f.log().matches("Hwtool").count()), (false, 2));
    }

    #[test]
    fn software_breakpoints_turned_on_while_connected_start_with_the_next_debug() {
        let mut f = Fake::new("software", 1);
        std::fs::write(f.dir.join("t.elf"), "").unwrap();
        f.app.add_breakpoint(at("a"));
        f.app.add_breakpoint(at("b"));
        f.app.connect();
        f.until("connection", |a| a.target == Target::Halted);
        f.settle();
        let mut cfg = f.app.cfg.clone();
        cfg.software_breakpoints = true;
        cfg.complex_breakpoints = Some(1);
        f.app.set_config(cfg);
        f.settle();
        // this session still has one
        assert!(f.app.session_outdated() && !f.app.bp_stuck);
        assert_eq!(f.states(), [BpState::Set(0), BpState::Waiting]);
        f.app.debug();
        f.until("debug", |a| a.chain.is_none());
        f.settle();
        assert_eq!(f.states(), [BpState::Set(0), BpState::Set(1)]);
        assert!(!f.app.session_outdated() && !f.app.bp_stuck, "{}", f.log());
        assert!(f.shows("2 software breakpoints, no limit"));
        // turned off again: the chip's own count is back at once, and the next Debug uses it
        let mut cfg = f.app.cfg.clone();
        cfg.software_breakpoints = false;
        f.app.set_config(cfg);
        assert!(f.shows("1 of 1 hardware breakpoints used") && f.shows("Press Debug to switch (1 will wait)"));
        f.app.debug();
        f.until("debug", |a| a.chain.is_none());
        f.settle();
        assert_eq!(f.states(), [BpState::Set(0), BpState::Waiting]);
        assert!(f.shows("1 of 1 hardware breakpoints used") && !f.shows("Press Debug to switch"));
    }

    #[test]
    fn too_many_breakpoints_show_a_message_that_turns_on_software_ones() {
        let mut f = Fake::new("notice", 1);
        std::fs::write(f.dir.join("t.elf"), "").unwrap();
        f.app.add_breakpoint(at("a"));
        assert!(!f.shows("Breakpoint limit exceeded"));
        // told at once, also without a session; gone when it fits again
        let b = f.app.add_breakpoint(at("b"));
        assert!(f.shows("Breakpoint limit exceeded") && f.shows("Enable software breakpoints") && f.shows("Close"));
        f.app.set_enabled(b, false);
        assert!(!f.shows("Breakpoint limit exceeded"));
        // closed: stays away until one more is added
        f.app.set_enabled(b, true);
        f.app.notice = None;
        assert!(!f.shows("Breakpoint limit exceeded"));
        f.app.connect();
        f.until("connection", |a| a.target == Target::Halted);
        f.settle();
        assert_eq!((f.states(), f.app.notice), (vec![BpState::Set(0), BpState::Waiting], None));
        // no button where the tool cannot do it
        f.app.add_breakpoint(at("c"));
        f.app.sw_support = Some(false);
        assert!(f.shows("cannot use software breakpoints") && !f.shows("Enable software breakpoints"));
        f.app.sw_support = None;
        f.app.enable_software_breakpoints();
        assert!(Config::load(&f.dir.join("t.mpsde")).unwrap().software_breakpoints, "saved in the project");
        assert!(matches!(f.app.request, Some(Request::SoftwareBreakpointsOn)));
        assert!(f.shows("Software breakpoints are on") && !f.shows("Breakpoint limit exceeded"));
        f.app.debug();
        f.until("debug", |a| a.chain.is_none());
        f.settle();
        assert_eq!(f.states(), [BpState::Set(0), BpState::Set(1), BpState::Set(2)]);
        assert!(!f.shows("Software breakpoints are on") && f.app.notice.is_none());
    }

    #[test]
    fn program_lets_the_chip_run() {
        let mut f = Fake::new("program", 1);
        std::fs::write(f.dir.join("t.elf"), "").unwrap();
        f.app.program();
        f.until("programming", |a| a.mdb.is_none());
        assert!(f.app.status.starts_with("programmed"), "{}", f.app.status);
        let log = f.log();
        assert!(log.find("set HoldInReset false").unwrap() < log.find("Hwtool pickit5 -p").unwrap(), "{log}");
    }
}
