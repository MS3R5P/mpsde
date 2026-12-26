// The OPEN-ICSP box as the debugger, in place of MDB. It takes the same text commands and gives
// the same replies and events as an MDB session (see mdb.rs), so the rest of the program does not
// care which of the two it talks to. The openicsp crate does the work on the chip; here is what an
// IDE needs on top: source line stepping, breakpoints spread over the chip's one hardware
// breakpoint and flash, and breakpoints that can change while the program runs.

use crate::device::Breakpoints;
use crate::mdb::{LineKind, Out};
use crate::parse::{Event, Stop, parse_hex, parse_number};
use openicsp::{Canceller, Debugger, Error, Options, Programmer, UsbLink, chips, debug};
use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

pub const NAME: &str = "OPEN-ICSP";
// the interrupt vector of the chips that can be debugged
const VECTOR: u32 = 4;
const PAGE: u32 = 0x800;

// of the chips below
pub const BREAKPOINTS: Breakpoints = Breakpoints { complex: 1, simple: 0, software: Some(true) };

// Only chips the debugger was tried on; programming works for many more.
pub fn can_debug(device: &str) -> bool {
    chips::by_name(device).is_ok_and(|c| c.name == "PIC16F18877")
}

// Why the box cannot program this chip.
pub fn unsupported(device: &str) -> Option<String> {
    chips::by_name(device).and_then(|c| c.supported()).err().map(|e| e.to_string())
}

// Where each source line starts, for stepping: address -> a number that stands for file and line.
pub type Lines = BTreeMap<u32, u64>;

enum In<T> {
    Request(String, T, bool),
    Halt(bool),
    Quit,
}

pub struct Session<T> {
    to_worker: Sender<In<T>>,
    pub from_worker: Receiver<Out<T>>,
    lines: Arc<Mutex<Lines>>,
    // the program is to end now, whatever it is doing
    ending: Arc<AtomicBool>,
    cancel: Arc<Mutex<Option<Canceller>>>,
    worker: Option<JoinHandle<()>>,
}

impl<T: Send + 'static> Session<T> {
    pub fn start(device: &str, compiler: PathBuf, wake: impl Fn() + Send + Sync + 'static) -> Self {
        let (to_worker, inbox) = mpsc::channel();
        let (outbox, from_worker) = mpsc::channel();
        let (lines, ending, cancel) = (Arc::default(), Arc::default(), Arc::default());
        let mut w = Worker {
            say: Say { outbox, wake: Arc::new(wake) },
            inbox,
            queue: VecDeque::new(),
            halt: None,
            quit: false,
            lines: Arc::clone(&lines),
            ending: Arc::clone(&ending),
            cancel: Arc::clone(&cancel),
            device: device.to_string(),
            compiler,
            link: None,
            dbg: None,
            loaded: false,
            running: false,
            software: false,
            breakpoints: BTreeMap::new(),
            next: 0,
            code: BTreeMap::new(),
            told: false,
        };
        let worker = thread::spawn(move || w.work());
        Session { to_worker, from_worker, lines, ending, cancel, worker: Some(worker) }
    }
}

impl<T> Session<T> {
    pub fn send(&self, cmd: String, tag: T, loud: bool) {
        let _ = self.to_worker.send(In::Request(cmd, tag, loud));
    }

    pub fn halt(&self, loud: bool) {
        let _ = self.to_worker.send(In::Halt(loud));
    }

    pub fn set_lines(&self, lines: Lines) {
        *self.lines.lock().unwrap() = lines;
    }

    // Lets the box finish what it is doing and free the chip, but not for longer than 5 s.
    pub fn quit(&mut self) {
        let _ = self.to_worker.send(In::Quit);
        if !self.ended(Duration::from_secs(5)) {
            self.kill();
        }
    }

    // Stops a job in the middle: a chip that was being written is then only partly written.
    pub fn kill(&mut self) {
        self.ending.store(true, Ordering::Relaxed);
        let _ = self.to_worker.send(In::Quit);
        if let Some(c) = &*self.cancel.lock().unwrap() {
            c.cancel();
        }
        self.ended(Duration::from_secs(2));
    }

    fn ended(&mut self, limit: Duration) -> bool {
        let start = Instant::now();
        while self.worker.as_ref().is_some_and(|w| !w.is_finished()) {
            if start.elapsed() > limit {
                return false;
            }
            thread::sleep(Duration::from_millis(5));
        }
        self.worker = None;
        true
    }
}

impl<T> Drop for Session<T> {
    fn drop(&mut self) {
        if self.worker.is_some() {
            self.kill();
        }
    }
}

struct Say<T> {
    outbox: Sender<Out<T>>,
    wake: Arc<dyn Fn() + Send + Sync>,
}

impl<T> Clone for Say<T> {
    fn clone(&self) -> Self {
        Say { outbox: self.outbox.clone(), wake: Arc::clone(&self.wake) }
    }
}

impl<T> Say<T> {
    fn out(&self, o: Out<T>) {
        let _ = self.outbox.send(o);
        (self.wake)();
    }

    fn line(&self, text: impl Into<String>) {
        self.out(Out::Console(text.into(), LineKind::Reply));
    }
}

type Debug = Debugger<'static, UsbLink>;
type Reply = Result<Vec<String>, Error>;

struct Worker<T> {
    say: Say<T>,
    inbox: Receiver<In<T>>,
    queue: VecDeque<(String, T, bool)>,
    // Halt was asked for; true when it is to be seen in the console
    halt: Option<bool>,
    quit: bool,
    lines: Arc<Mutex<Lines>>,
    ending: Arc<AtomicBool>,
    cancel: Arc<Mutex<Option<Canceller>>>,
    device: String,
    compiler: PathBuf,
    // the box: here until the debugger takes it
    link: Option<UsbLink>,
    dbg: Option<Debug>,
    // the chip holds a program for debugging
    loaded: bool,
    running: bool,
    software: bool,
    // number -> address
    breakpoints: BTreeMap<u32, u32>,
    next: u32,
    // the program in the chip, for stepping
    code: BTreeMap<u32, u16>,
    // said once that a breakpoint had to give way to a step
    told: bool,
}

fn input(text: impl Into<String>) -> Error {
    Error::Input(text.into())
}

// These end the session: the chip or the box is in an unknown state.
fn fatal(e: &Error) -> bool {
    matches!(e, Error::Debug(_) | Error::Link(_) | Error::Restarted(_) | Error::Cancelled)
}

enum Went {
    There,
    // something else stopped the program on the way
    Stopped,
}

impl<T: Send + 'static> Worker<T> {
    fn work(&mut self) {
        let end = self.serve();
        if let Some(d) = &mut self.dbg {
            let _ = d.stop();
        }
        // frees the port before the window hears of the end: a new session can start at once
        (self.dbg, self.link) = (None, None);
        self.say.out(Out::Exited(end));
    }

    fn serve(&mut self) -> String {
        let mut idle = false;
        loop {
            self.take_input(if self.running || !self.queue.is_empty() { Duration::from_millis(0) } else { Duration::from_millis(500) });
            if self.quit {
                return format!("{NAME} session ended");
            }
            let result = if self.halt.is_some() {
                self.halt = None;
                self.stop_now()
            } else if let Some((cmd, tag, loud)) = self.queue.pop_front() {
                if loud {
                    self.say.out(Out::Console(cmd.clone(), LineKind::Command));
                }
                self.say.out(Out::Busy(Some(cmd.clone())));
                idle = false;
                let (lines, result) = match self.run_command(&cmd) {
                    Ok(lines) => (lines, Ok(())),
                    Err(e) => (vec![e.to_string()], if fatal(&e) && self.loaded { Err(e) } else { Ok(()) }),
                };
                if loud {
                    lines.iter().for_each(|l| self.say.line(l));
                }
                self.say.out(Out::Reply { tag, cmd, lines });
                result
            } else {
                if !idle {
                    self.say.out(Out::Busy(None));
                    idle = true;
                }
                if self.running { self.look() } else { Ok(()) }
            };
            if let Err(e) = result {
                let why = format!("{NAME} session lost: {e}. Press Debug to start a new one");
                self.say.line(&why);
                return why;
            }
        }
    }

    // Everything that waits, and the first one for up to `wait`.
    fn take_input(&mut self, wait: Duration) {
        let mut next = match self.inbox.recv_timeout(wait) {
            Ok(i) => Some(i),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => Some(In::Quit),
        };
        while let Some(i) = next {
            match i {
                In::Request(cmd, tag, loud) => self.queue.push_back((cmd, tag, loud)),
                In::Halt(loud) => {
                    if loud {
                        self.say.out(Out::Console("Halt".into(), LineKind::Command));
                    }
                    self.halt = Some(loud);
                }
                In::Quit => self.quit = true,
            }
            next = self.inbox.try_recv().ok();
        }
        self.quit |= self.ending.load(Ordering::Relaxed);
    }

    // Halt or Quit came while a command is at work.
    fn interrupted(&mut self) -> bool {
        self.take_input(Duration::ZERO);
        self.halt.is_some() || self.quit
    }

    fn debugger(&mut self) -> Result<&mut Debug, Error> {
        match &mut self.dbg {
            Some(d) if self.loaded => Ok(d),
            _ => Err(input("no program for debugging in the chip yet: press Debug")),
        }
    }

    fn halted(&mut self) -> Result<&mut Debug, Error> {
        if self.running {
            return Err(input("the program is running: halt it first"));
        }
        self.debugger()
    }

    fn run_command(&mut self, cmd: &str) -> Reply {
        let mut words = cmd.split_whitespace();
        let name = words.next().unwrap_or("").to_ascii_lowercase();
        let rest: Vec<&str> = words.collect();
        match name.as_str() {
            "device" => Ok(vec![]),
            "set" => match rest[..] {
                ["debugoptions.useswbreakpoints", v] => {
                    self.software = v.eq_ignore_ascii_case("true");
                    Ok(vec![])
                }
                _ => Err(input(format!("{NAME} has no such option"))),
            },
            "connect" => self.connect(),
            "flash" => self.flash(Path::new(cmd[name.len()..].trim())),
            "program" => self.program(Path::new(cmd[name.len()..].trim())),
            "run" | "continue" => {
                self.halted()?;
                self.go(None)?;
                self.say.out(Out::Event(Event::Running));
                Ok(vec![])
            }
            "step" => self.step(false),
            "next" => self.step(true),
            "stepi" => {
                self.halted()?.step()?;
                self.report()
            }
            "reset" => {
                self.debugger()?.reset()?;
                self.running = false;
                self.say.out(Out::Event(Event::Halted));
                Ok(vec![])
            }
            "break" => self.set_breakpoint(rest.first().copied().unwrap_or("")),
            "delete" => {
                match rest.first() {
                    None => self.breakpoints.clear(),
                    Some(n) => {
                        let n = n.parse().ok().filter(|n| self.breakpoints.contains_key(n));
                        self.breakpoints.remove(&n.ok_or_else(|| input("there is no breakpoint with this number"))?);
                    }
                }
                self.breakpoints_changed()?;
                Ok(vec![])
            }
            // the program counter and the return addresses; the window knows what is there
            "backtrace" => {
                let d = self.halted()?;
                let mut at = vec![u32::from(d.pc()?)];
                at.extend(d.stack()?.into_iter().map(u32::from));
                Ok(at.iter().enumerate().map(|(i, a)| format!("#{i}  0x{a:x}")).collect())
            }
            "print" => self.print(rest.last().copied().unwrap_or("")),
            "x" => self.examine(&rest),
            "write" => self.write(&rest),
            // read 0x74,2 0x20,8: one line of bytes for each
            "read" => {
                let d = self.halted()?;
                let mut out = Vec::new();
                for r in rest {
                    let (a, n) = r.split_once(',').and_then(|(a, n)| Some((parse_number(a)?, parse_number(n)?))).ok_or_else(|| input("read <address>,<bytes>"))?;
                    out.push(match d.read_data(a, n) {
                        Ok(bytes) => hex(&bytes),
                        Err(e) if fatal(&e) => return Err(e),
                        Err(e) => e.to_string(),
                    });
                }
                Ok(out)
            }
            "quit" => {
                self.quit = true;
                Ok(vec![])
            }
            _ => Err(input(format!(
                "{NAME} does not know \"{name}\". Commands: Run, Halt, Step, Next, Stepi, Reset, Break *<address>, Delete [number], Backtrace, Print <register>, x /rxb<count> <address>, x /px<count> <address>, write /r <address> <bytes>"
            ))),
        }
    }

    // ---- the box and the chip

    fn log(&self) -> impl FnMut(&str) + Send + 'static {
        let say = self.say.clone();
        move |text: &str| say.line(text)
    }

    fn open(&mut self) -> Result<&mut UsbLink, Error> {
        if self.link.is_none() {
            if openicsp::link::ports().is_empty() {
                return Err(Error::Link(format!("no {NAME} box found on USB")));
            }
            let link = UsbLink::open(None)?;
            *self.cancel.lock().unwrap() = Some(link.canceller());
            self.link = Some(link);
        }
        Ok(self.link.as_mut().unwrap())
    }

    // Looks for the box and reads the chip's ID. Writes nothing.
    fn connect(&mut self) -> Reply {
        let result = self.identify();
        result.map(|()| vec![format!("Target device {} found.", self.device)]).map_err(|e| Error::Failed(format!("Connection failed: {e}")))
    }

    fn identify(&mut self) -> Result<(), Error> {
        let (chip, log) = (chips::by_name(&self.device)?, self.log());
        Programmer::new(self.open()?, chip, Options::default(), log)?.identify()
    }

    // The firmware as it is, to stay on the chip.
    fn flash(&mut self, image: &Path) -> Reply {
        let result = self.flash_file(image);
        Ok(vec![done(result)])
    }

    fn flash_file(&mut self, image: &Path) -> Result<(), Error> {
        let (chip, log) = (chips::by_name(&self.device)?, self.log());
        let hex = hex_of(image, &self.compiler)?;
        Programmer::new(self.open()?, chip, Options::default(), log)?.flash(&hex)
    }

    // The firmware with our debug program next to it; stops before its first instruction.
    fn program(&mut self, elf: &Path) -> Reply {
        (self.loaded, self.running) = (false, false);
        let result = self.load(elf);
        self.loaded = result.is_ok();
        Ok(vec![done(result)])
    }

    fn load(&mut self, elf: &Path) -> Result<(), Error> {
        let chip = chips::by_name(&self.device)?;
        let hex = hex_of(elf, &self.compiler)?;
        self.code = words(&hex)?;
        if self.dbg.is_none() {
            self.open()?;
            self.dbg = Some(Debugger::new(self.link.take().unwrap(), chip, self.log())?);
        }
        self.say.line("erasing and writing the chip");
        let t = Instant::now();
        self.dbg.as_mut().unwrap().start(&hex)?;
        self.say.line(format!("written in {:.1} s", t.elapsed().as_secs_f64()));
        Ok(())
    }

    // ---- run, halt and breakpoints

    // One breakpoint is in the chip, the others are in flash. Which is which is decided here, just
    // before the program runs: what is set and deleted again while it is halted costs no write, and
    // one that is in flash already stays there. `goal`: where a step has to stop.
    fn place_breakpoints(&mut self, goal: Option<u32>) -> Result<(), Error> {
        let software = self.software;
        let newest: Vec<u32> = self.breakpoints.values().rev().copied().collect();
        let Some(d) = self.dbg.as_mut() else { return Ok(()) };
        let in_flash: BTreeSet<u32> = d.sw_breakpoints().collect();
        let (hw, flash) = share(&newest, d.hw_breakpoint(), &in_flash, goal);
        d.set_hw_breakpoint(hw)?;
        if software {
            d.set_sw_breakpoints(&flash)?;
        } else if !flash.is_empty() && goal.is_some() && !self.told {
            self.told = true;
            self.say.line("The chip has one hardware breakpoint, and steps over calls and loops need it: your breakpoint is not watched during such a step. With software breakpoints (Settings > Project) it is.");
        }
        Ok(())
    }

    fn go(&mut self, goal: Option<u32>) -> Result<(), Error> {
        self.place_breakpoints(goal)?;
        self.debugger()?.run()?;
        self.running = true;
        Ok(())
    }

    // Did the running program stop on its own?
    fn look(&mut self) -> Result<(), Error> {
        if let Some(why) = self.debugger()?.wait_stopped(Duration::from_millis(5))? {
            self.stopped(why)?;
        }
        Ok(())
    }

    fn stop_now(&mut self) -> Result<(), Error> {
        if !self.running {
            return Ok(());
        }
        let why = self.debugger()?.halt()?;
        self.stopped(why)
    }

    fn stopped(&mut self, why: debug::Stop) -> Result<(), Error> {
        self.running = false;
        if why != debug::Stop::Halt {
            self.say.line(format!("Stopped: {why}"));
        }
        self.report().map(|_| ())
    }

    // Tells the window where the program is.
    fn report(&mut self) -> Reply {
        let address = u32::from(self.debugger()?.pc()?);
        self.say.out(Out::Event(Event::Stop(Stop { address, file: None, line: None })));
        Ok(vec![])
    }

    fn set_breakpoint(&mut self, at: &str) -> Reply {
        let a = at.strip_prefix('*').and_then(parse_number).ok_or_else(|| input("Break *<address>, for example Break *0x7d6"))?;
        if !self.software && self.breakpoints.values().any(|b| *b != a) {
            return Err(input("the chip has one hardware breakpoint, and it is in use"));
        }
        let n = self.next;
        self.next += 1;
        self.breakpoints.insert(n, a);
        self.breakpoints_changed()?;
        Ok(vec![format!("Breakpoint {n} at 0x{a:x}.")])
    }

    // While the program runs, it is halted for some milliseconds to change them.
    fn breakpoints_changed(&mut self) -> Result<(), Error> {
        if !self.running {
            return Ok(());
        }
        match self.debugger()?.halt()? {
            debug::Stop::Halt => self.go(None),
            // it got to a breakpoint just now
            why => self.stopped(why),
        }
    }

    // ---- stepping

    // To the start of another source line; a loop inside one line runs to its end. `over`: calls run
    // through. Without a source line, one instruction.
    fn step(&mut self, over: bool) -> Reply {
        self.halted()?;
        self.say.out(Out::Event(Event::Running));
        self.step_line(over)?;
        if self.running {
            // interrupted by Halt or the end of the session
            self.running = false;
            self.debugger()?.halt()?;
        }
        self.halt = None;
        self.report()
    }

    fn step_line(&mut self, over: bool) -> Result<(), Error> {
        let lines = self.lines.lock().unwrap().clone();
        let d = self.debugger()?;
        let (mut pc, mut depth) = (u32::from(d.pc()?), depth(d)?);
        let Some((_, &line)) = lines.range(..=pc).next_back() else {
            d.step()?;
            return Ok(());
        };
        let mut seen = HashSet::from([pc]);
        loop {
            if self.interrupted() {
                return Ok(());
            }
            // stepping one instruction takes some 10 ms, so the rest runs at full speed when it is
            // clear where it ends: a loop inside the line, such as a delay, or code without jumps
            let exit = seen.contains(&pc).then(|| loop_end(&self.code, pc)).flatten();
            let exit = exit.filter(|(first, end)| lines.range(first..end).all(|(_, l)| *l == line)).map(|e| e.1);
            // a breakpoint must not lose its place in the chip for that
            let free = self.software || self.breakpoints.is_empty();
            let exit = exit.or_else(|| {
                let end = straight_end(&self.code, pc, |a| lines.contains_key(&a) || self.is_breakpoint(a));
                (free && end - pc >= 4).then_some(end)
            });
            if let Some(end) = exit {
                if let Went::Stopped = self.run_to(end, depth)? {
                    return Ok(());
                }
                pc = end;
            } else {
                let from = pc;
                let d = self.debugger()?;
                pc = u32::from(d.step()?);
                let now = self::depth(self.debugger()?)?;
                if now > depth {
                    // a call, or an interrupt that came first
                    let into = !over && pc != VECTOR && lines.contains_key(&pc);
                    if into || self.is_breakpoint(pc) {
                        return Ok(());
                    }
                    let back = self.debugger()?.stack()?.first().map_or(from + 1, |a| u32::from(*a));
                    if let Went::Stopped = self.run_to(back, depth)? {
                        return Ok(());
                    }
                    pc = back;
                } else {
                    depth = now;
                }
            }
            if lines.get(&pc).is_some_and(|l| *l != line) || self.is_breakpoint(pc) {
                return Ok(());
            }
            // out in code without lines, such as the startup code
            if lines.is_empty() || pc < *lines.keys().next().unwrap() {
                return Ok(());
            }
            seen.insert(pc);
        }
    }

    fn is_breakpoint(&self, a: u32) -> bool {
        self.breakpoints.values().any(|b| *b == a)
    }

    // Runs until the program is at `to` and not deeper in calls than `limit`.
    fn run_to(&mut self, to: u32, limit: u8) -> Result<Went, Error> {
        loop {
            self.go(Some(to))?;
            let why = loop {
                if self.interrupted() {
                    return Ok(Went::Stopped);
                }
                if let Some(why) = self.debugger()?.wait_stopped(Duration::from_millis(5))? {
                    break why;
                }
            };
            self.running = false;
            let d = self.debugger()?;
            let (pc, now) = (u32::from(d.pc()?), depth(d)?);
            if pc == to && now <= limit {
                return Ok(Went::There);
            }
            if pc != to || self.is_breakpoint(to) {
                self.say.line(format!("Stopped: {why}"));
                return Ok(Went::Stopped);
            }
        }
    }

    // ---- memory and registers

    fn print(&mut self, what: &str) -> Reply {
        let d = self.halted()?;
        let r = d.registers()?;
        let value = match what.to_ascii_uppercase().as_str() {
            "PC" => r.pc,
            "W" | "WREG" => r.w.into(),
            "STATUS" => r.status.into(),
            "BSR" => r.bsr.into(),
            "PCLATH" => r.pclath.into(),
            "FSR0" => r.fsr0,
            "FSR1" => r.fsr1,
            "STKPTR" => r.stkptr.into(),
            _ => return Err(input(format!("{what}: only the ELF's variables and the CPU registers can be read"))),
        };
        Ok(vec![format!("{what}=0x{value:x}")])
    }

    // x /rxb16 0x20 (data memory in bytes, h: 2, w: 4), x /px8 0x7d6 (program memory in words)
    fn examine(&mut self, rest: &[&str]) -> Reply {
        let usage = || input("x /rxb<count> <address>, or x /px<count> <address> for program memory");
        let [format, address] = rest else { return Err(usage()) };
        let address = parse_number(address).ok_or_else(usage)?;
        let format = format.strip_prefix('/').ok_or_else(usage)?;
        let digits = format.find(|c: char| c.is_ascii_digit()).unwrap_or(format.len());
        let count: u32 = if digits == format.len() { 1 } else { format[digits..].parse().map_err(|_| usage())? };
        let count = count.clamp(1, 0x8000);
        let d = self.halted()?;
        if format.starts_with('p') {
            let words = d.read_program(address, count)?;
            return Ok(words.chunks(16).map(|c| c.iter().map(|w| format!("{w:04x}")).collect::<Vec<_>>().join(" ")).collect());
        }
        let unit = match format[..digits].chars().last() {
            Some('h') => 2,
            Some('w') => 4,
            _ => 1,
        };
        let bytes = d.read_data(address, count * unit)?;
        let words: Vec<String> = bytes.chunks(unit as usize).map(|c| c.iter().rev().map(|b| format!("{b:02x}")).collect()).collect();
        Ok(words.chunks(16).map(|c| c.join(" ")).collect())
    }

    fn write(&mut self, rest: &[&str]) -> Reply {
        let usage = || input("write /r <address> <byte> ...");
        let [_, address, values @ ..] = rest else { return Err(usage()) };
        let address = parse_number(address).ok_or_else(usage)?;
        let bytes: Option<Vec<u8>> = values.iter().map(|v| parse_number(v).and_then(|v| v.try_into().ok())).collect();
        let bytes = bytes.filter(|b| !b.is_empty()).ok_or_else(usage)?;
        self.halted()?.write_data(address, &bytes)?;
        Ok(vec![])
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(" ")
}

fn done(result: Result<(), Error>) -> String {
    result.map_or_else(|e| format!("Program failed: {e}"), |()| "Program succeeded.".into())
}

// How many calls deep the program is; the chip counts from 1Fh, which is none.
fn depth(d: &mut Debug) -> Result<u8, Error> {
    Ok((d.registers()?.stkptr + 1) & 0x1F)
}

// The breakpoint for the chip and those for flash. `newest`: the wanted ones, the last set first.
fn share(newest: &[u32], in_chip: Option<u32>, in_flash: &BTreeSet<u32>, goal: Option<u32>) -> (Option<u32>, Vec<u32>) {
    let hw = goal
        .or(in_chip.filter(|a| newest.contains(a) && !in_flash.contains(a)))
        .or_else(|| newest.iter().find(|a| !in_flash.contains(a)).copied());
    let flash: BTreeSet<u32> = newest.iter().copied().filter(|a| Some(*a) != hw).collect();
    (hw, flash.into_iter().collect())
}

// `at` was reached a second time while stepping through one line, so it is in a loop. When all ways
// out of the loop lead to the instruction after it, that is its address: the program can run there.
// The loop's first address comes
// with it. None: step on. Program words of the 14-bit PIC16.
fn loop_end(code: &BTreeMap<u32, u16>, at: u32) -> Option<(u32, u32)> {
    let page = at / PAGE;
    let target = |a: u32, w: u16| match w {
        0x2800..=0x2FFF => Some(page * PAGE + u32::from(w & 0x7FF)),
        0x3200..=0x33FF => Some((a + 1).wrapping_add_signed(i32::from((w << 7) as i16 >> 7))),
        _ => None,
    };
    // the first jump back to `at` or before it
    let (last, first) = (at..at + 64).find_map(|a| target(a, *code.get(&a)?).filter(|t| *t <= at).map(|t| (a, t)))?;
    let inside = first..=last + 1;
    let simple = (first..=last).all(|a| {
        let Some(&w) = code.get(&a) else { return false };
        match w {
            _ if leaves(w) => false,
            // MOVLP: a jump to another page
            0x3180..=0x31FF => u32::from(w & 0x7F) >> 3 == page,
            _ => target(a, w).is_none_or(|t| inside.contains(&t)),
        }
    });
    (simple && first / PAGE == (last + 1) / PAGE).then_some((first, last + 1))
}

// The first address from `at` on that stops a run through plain code: an instruction that can jump or
// skip, or one where `stop` holds.
fn straight_end(code: &BTreeMap<u32, u16>, at: u32, stop: impl Fn(u32) -> bool) -> u32 {
    let plain = |w: u16| !leaves(w) && !matches!(w, 0x2800..=0x2FFF | 0x3200..=0x33FF | 0x0B00..=0x0BFF | 0x0F00..=0x0FFF | 0x1800..=0x1FFF);
    let mut a = at;
    while code.get(&a).is_some_and(|w| plain(*w)) {
        a += 1;
        if stop(a) {
            break;
        }
    }
    a
}

// Calls, returns, jumps by a register, writes to PCL, SLEEP, RESET and the debugger's own instructions.
fn leaves(w: u16) -> bool {
    match w {
        0x2000..=0x27FF | 0x3400..=0x34FF | 0x0001..=0x0004 | 0x0008..=0x000B | 0x0063 => true,
        0x1000..=0x17FF => w & 0x7F == 2,
        0x0080..=0x0FFF => w & 0xFF == 0x82,
        _ => false,
    }
}

fn words(hex: &str) -> Result<BTreeMap<u32, u16>, Error> {
    let mut out: BTreeMap<u32, u16> = BTreeMap::new();
    for (a, b) in openicsp::hexfile::parse(hex)? {
        *out.entry(a / 2).or_default() |= u16::from(b) << (8 * (a % 2));
    }
    Ok(out)
}

// The box writes HEX files. XC8 makes one next to the ELF; the other compilers have a tool for it.
fn hex_of(image: &Path, compiler: &Path) -> Result<String, Error> {
    let read = |p: &Path| std::fs::read_to_string(p).map_err(|e| input(format!("{}: {e}", p.display())));
    let is = |x: &str| image.extension().is_some_and(|e| e.eq_ignore_ascii_case(x));
    if !is("elf") {
        return read(image);
    }
    let time = |p: &Path| p.metadata().and_then(|m| m.modified()).ok();
    let next = image.with_extension("hex");
    // the compiler writes both in one go, the HEX file sometimes first
    let slack = Duration::from_secs(10);
    if let (Some(h), Some(e)) = (time(&next), time(image))
        && h + slack >= e
    {
        return read(&next);
    }
    let name = compiler.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let tool = name.strip_suffix("-gcc").map(|p| compiler.with_file_name(format!("{p}-bin2hex")));
    let Some(tool) = tool.filter(|t| t.is_file()) else {
        let what = if next.is_file() { "is older than the ELF" } else { "is missing" };
        return Err(input(format!("{} {what}: {NAME} writes HEX files, build again", next.display())));
    };
    // it writes next to its input: not into the project
    let dir = std::env::temp_dir().join("mpsde").join(format!("hex-{}", std::process::id()));
    let copy = dir.join("app.elf");
    let made = std::fs::create_dir_all(&dir).and_then(|_| std::fs::copy(image, &copy)).map_err(|e| input(format!("{}: {e}", dir.display())));
    let result = made.and_then(|_| {
        let out = std::process::Command::new(&tool).arg(&copy).output().map_err(|e| input(format!("{}: {e}", tool.display())))?;
        if out.status.success() { read(&copy.with_extension("hex")) } else { Err(input(String::from_utf8_lossy(&out.stderr).trim())) }
    });
    let _ = std::fs::remove_dir_all(&dir);
    result
}

// "#0  0x7d6" of a backtrace
pub fn parse_backtrace(lines: &[String]) -> Vec<u32> {
    lines.iter().filter(|l| l.starts_with('#')).filter_map(|l| parse_hex(l.split_whitespace().nth(1)?)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn breakpoints_go_to_the_chip_first_and_move_as_little_as_possible() {
        let none = BTreeSet::new();
        assert_eq!(share(&[], Some(5), &none, None), (None, vec![]));
        // the newest is in the chip, the older ones in flash
        assert_eq!(share(&[30, 20, 10], None, &none, None), (Some(30), vec![10, 20]));
        // one that is in the chip already stays there when another comes
        assert_eq!(share(&[30, 20], Some(20), &none, None), (Some(20), vec![30]));
        // what is in flash is not written again
        let flash = BTreeSet::from([20]);
        assert_eq!(share(&[20], None, &flash, None), (None, vec![20]));
        assert_eq!(share(&[30, 20], None, &flash, None), (Some(30), vec![20]));
        // a step needs the chip's one
        assert_eq!(share(&[30, 20], Some(30), &flash, Some(7)), (Some(7), vec![20, 30]));
        assert_eq!(share(&[30, 20], Some(30), &flash, Some(20)), (Some(20), vec![30]));
    }

    #[test]
    fn a_loop_is_run_through_only_when_there_is_one_way_out() {
        let code = |words: &[u16]| (0x700..).zip(words.iter().copied()).collect::<BTreeMap<u32, u16>>();
        // XC8's delay: decfsz f,f; goto $-1; decfsz; goto $-3; nop
        let delay = code(&[0x0BF0, 0x2F00, 0x0BF1, 0x2F00, 0x0000]);
        assert_eq!(loop_end(&delay, 0x700), Some((0x700, 0x702)));
        assert_eq!(loop_end(&delay, 0x702), Some((0x700, 0x704)));
        // the same with bra
        assert_eq!(loop_end(&code(&[0x0BF0, 0x33FE, 0]), 0x700), Some((0x700, 0x702)));
        // not a loop
        assert_eq!(loop_end(&code(&[0, 0, 0x2F04, 0, 0]), 0x700), None);
        // a jump out of the middle, a call, a return, a jump by PCL, a jump into another page
        for w in [0x2F20, 0x2010, 0x0008, 0x0782, 0x3190] {
            assert_eq!(loop_end(&code(&[0x0BF0, w, 0x2F00, 0]), 0x700), None, "{w:04x}");
        }
        // reading PCL and staying in the page is harmless
        assert_eq!(loop_end(&code(&[0x0802, 0x3180, 0x2F00, 0]), 0x700), Some((0x700, 0x703)));
    }

    #[test]
    fn plain_code_runs_to_the_next_jump_line_or_breakpoint() {
        let code: BTreeMap<u32, u16> = (0x700..).zip([0x3001, 0x07F6, 0x0877, 0x0276, 0x1C03, 0x2F00]).collect();
        assert_eq!(straight_end(&code, 0x700, |_| false), 0x704);
        assert_eq!(straight_end(&code, 0x700, |a| a == 0x702), 0x702);
        assert_eq!(straight_end(&code, 0x704, |_| false), 0x704);
        assert_eq!(straight_end(&code, 0x800, |_| false), 0x800);
        // addwf PCL,f and call; reading PCL is plain
        assert!(leaves(0x0782) && leaves(0x2010) && leaves(0x0008) && !leaves(0x0802));
    }

    #[test]
    fn the_hex_file_must_belong_to_the_elf() {
        let dir = std::env::temp_dir().join(format!("mpsde-hex-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (elf, hex) = (dir.join("a.elf"), dir.join("a.hex"));
        std::fs::write(&elf, "elf").unwrap();
        let none = Path::new("xc8-cc");
        assert!(hex_of(&elf, none).unwrap_err().to_string().contains("is missing"));
        std::fs::write(&hex, ":00000001FF\n").unwrap();
        assert_eq!(hex_of(&elf, none).unwrap(), ":00000001FF\n");
        assert_eq!(hex_of(&hex, none).unwrap(), ":00000001FF\n");
        let old = std::time::SystemTime::now() - Duration::from_secs(60);
        std::fs::File::options().write(true).open(&hex).unwrap().set_modified(old).unwrap();
        assert!(hex_of(&elf, none).unwrap_err().to_string().contains("older than the ELF"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn chips_that_can_be_programmed_and_debugged() {
        assert!(can_debug("PIC16F18877") && can_debug("16f18877") && !can_debug("PIC18F47Q10") && !can_debug(""));
        assert_eq!(unsupported("PIC18F47Q10"), None);
        assert!(unsupported("PIC32CK2051SG01100").is_some());
        assert_eq!(parse_backtrace(&["#0  0x7d6".into(), "#1  0x1f".into()]), [0x7d6, 0x1f]);
    }
}
