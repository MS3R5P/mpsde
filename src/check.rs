// `mpsde check project.mpsde`: what MPSDE finds for a project, without opening a window or
// starting MDB. The same code the window uses, so it shows why something is missing.

use crate::app::App;
use crate::egui;
use crate::project::Config;
use std::path::Path;
use std::time::{Duration, Instant};

fn row(label: &str, value: impl std::fmt::Display) {
    println!("  {label:<14} {value}");
}

fn path(p: &Option<std::path::PathBuf>) -> String {
    match p {
        Some(p) if p.exists() => p.display().to_string(),
        Some(p) => format!("{} (missing)", p.display()),
        None => "not found".into(),
    }
}

pub fn run(project: &Path) -> i32 {
    let cfg = match Config::load(project) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    println!("{}  ({})", cfg.name, cfg.path.display());
    row("chip", if cfg.device.is_empty() { "not set".to_string() } else { cfg.device.clone() });
    row("family", cfg.family.map_or("unknown: set pic to a PIC10/12/16/18, PIC24, dsPIC or PIC32 name", |f| f.label()));
    row("compiler", path(&Some(cfg.compiler())));
    row("nm", cfg.binutil("nm").display());
    row("readelf", cfg.binutil("readelf").display());
    row("MDB", path(&cfg.mdb));
    row("pack", path(&cfg.pack));
    row("header", path(&cfg.sfr_header));
    if let Some(g) = cfg.linker_script() {
        row("linker script", path(&Some(g)));
    }
    row("EDC", path(&cfg.edc_path()));
    if let Some(flags) = cfg.chip_flags() {
        row("chip flags", flags.join(" "));
    }
    row("build", cfg.no_build().unwrap_or_else(|| format!("{}{}", cfg.build.command, if cfg.file.build.is_automatic() { "  (automatic)" } else { "" })));

    let mut app = App::new(cfg, egui::Context::default());
    println!();
    row("breakpoints", app.hw.map_or("unknown".to_string(), |b| format!("{} hardware{}", b.text(), match b.software { Some(true) => ", software breakpoints possible", Some(false) => ", no software breakpoints with this tool", None => "" })));
    row("SFRs", match app.sfrs.len() {
        0 => "none".to_string(),
        n => {
            let named: Vec<String> = app.sfrs.iter().filter(|r| !r.fields.is_empty()).take(3).map(|r| format!("{} @0x{:x} ({} fields)", r.name, r.address, r.fields.len())).collect();
            format!("{n}, e.g. {}", named.join(", "))
        }
    });
    if let Some(r) = app.sfrs.iter().find(|r| r.name == "PORTA") {
        let f: Vec<String> = r.fields.iter().map(|f| if f.width == 1 { format!("{}:{}", f.name, f.bit) } else { format!("{}:{}+{}", f.name, f.bit, f.width) }).collect();
        row("PORTA", format!("0x{:x}, {} bytes, {}", r.address, r.bytes, f.join(" ")));
    }
    if app.cfg.elf.as_os_str().is_empty() || !app.cfg.elf.is_file() {
        row("ELF", format!("{} ({})", app.cfg.elf.display(), app.status));
        return 0;
    }
    row("ELF", app.cfg.elf.display());
    if app.cfg.image() != app.cfg.elf {
        row("programs", app.cfg.image().display());
    }
    row("symbols", app.symbols.len());
    let main = app.symbols.get("main").map(|s| format!("0x{:x}", s.address));
    row("main()", main.unwrap_or_else(|| "not found".into()));
    let globals = app.dwarf.globals();
    row("variables", globals.len());
    for (name, addr, ty) in globals.iter().filter(|g| !g.0.starts_with("__")).take(12) {
        let size = app.dwarf.size_of(*ty);
        let n = app.dwarf.decode(name, *ty, &vec![0; size.min(4096) as usize], addr.unwrap_or(0));
        let fields: Vec<&str> = n.children.iter().map(|c| c.name.as_str()).take(6).collect();
        let fields = if fields.is_empty() { String::new() } else { format!("  {{{}}}", fields.join(", ")) };
        println!("    {name:<16} {:<18} {size:>4} B  {}{fields}", app.dwarf.type_name(*ty), addr.map_or("-".to_string(), |a| format!("0x{a:x}")));
    }
    if !app.status.is_empty() {
        row("status", &app.status);
    }

    // the file with main(), as the source view shows it: code lines and greyed #if branches
    app.finish_scan();
    let Some(file) = app.sources.iter().find(|f| std::fs::read_to_string(f).is_ok_and(|t| t.contains("main("))).cloned() else { return 0 };
    let code = app.lines.code_lines(&file).map_or(0, |l| l.len());
    row("source", format!("{} ({code} lines with code)", file.display()));
    app.source.open(&file);
    let start = Instant::now();
    while (app.cond_job.is_some() || app.source.cond_wanted) && start.elapsed() < Duration::from_secs(30) {
        app.poll_cond();
        std::thread::sleep(Duration::from_millis(20));
    }
    let debug_defined = app.cfg.build.defines.iter().any(|d| d.trim().split('=').next() == Some("__DEBUG"));
    if app.cfg.family == Some(crate::family::Family::Pic8) && !app.symbols.absolute.contains("__DEBUG") && !debug_defined {
        row("note", "XC8 leaves no mark of a debug build in the ELF: for one, add defines = [\"__DEBUG\"] under [build]");
    }
    match &app.source.cond_error {
        Some(e) => row("#if greying", format!("not available: {e}")),
        None => {
            let grey: Vec<String> = app.source.inactive.iter().enumerate().filter(|(_, x)| **x).map(|(i, _)| (i + 1).to_string()).collect();
            row("#if greying", if grey.is_empty() { "no line greyed".to_string() } else { format!("lines {} greyed", grey.join(", ")) });
        }
    }
    0
}

// `mpsde check project.mpsde --sim`: the debugger itself, on MDB's simulator: program, stop at
// main, step, read and change a variable, read memory and registers, reset.
pub fn sim(project: &Path) -> i32 {
    let mut cfg = match Config::load(project) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    cfg.debugger = crate::project::DebugWith::Mdb;
    cfg.tool = "sim".into();
    println!("{} on the simulator  (MDB {})", cfg.device, path(&cfg.mdb));
    walk(App::new(cfg, egui::Context::default()))
}

// A debug session from Debug to disconnect.
fn walk(mut app: App) -> i32 {
    let fail = |app: &mut App, what: &str| {
        row("failed", format!("{what}: {}", app.status));
        let tail: Vec<&str> = app.console.iter().map(|(l, _)| l.as_str()).filter(|l| !l.trim().is_empty()).collect();
        for l in &tail[tail.len().saturating_sub(12)..] {
            println!("    | {l}");
        }
        app.kill_mdb();
        1
    };

    app.add_breakpoint(crate::app::Where::Function("main".into()));
    app.debug();
    if !wait(&mut app, 120, |a| a.stop.is_some()) {
        return fail(&mut app, "no stop at main");
    }
    row("stopped", stop_text(&app));
    for _ in 0..2 {
        let before = app.stop.as_ref().map(|s| s.address);
        app.step_over();
        if !wait(&mut app, 20, |a| a.stop.as_ref().map(|s| s.address) != before) {
            return fail(&mut app, "step over did not stop");
        }
        row("step over", stop_text(&app));
    }
    idle(&mut app);
    row("call stack", app.frames.iter().map(|f| f.text.clone()).collect::<Vec<_>>().join(" / "));

    // a watch for every global the program has, read as the window reads them
    let globals: Vec<String> = app.dwarf.globals().into_iter().map(|g| g.0.to_string()).filter(|n| !n.starts_with("__")).take(6).collect();
    for g in &globals {
        app.add_watch(g.clone());
    }
    if !wait(&mut app, 20, |a| a.watches.iter().all(|w| w.value.is_some())) {
        return fail(&mut app, "watches not read");
    }
    for w in &app.watches {
        println!("    {:<16} {}", w.expr, show(w.value.as_ref()));
    }

    // change a whole number, a bitfield and a single byte (the last two are read-modify-write
    // inside a word), then read all back
    let mut targets: Vec<(String, crate::dwarf::Edit, &str, f64)> = Vec::new();
    let kinds: [(&str, f64, fn(&crate::dwarf::Edit) -> bool); 3] = [
        ("4660", 4660.0, |e| e.bits.is_none() && e.size >= 2),
        ("1", 1.0, |e| e.bits.is_some()),
        ("100", 100.0, |e| e.bits.is_none() && e.size == 1),
    ];
    for (text, want, fits) in kinds {
        // not a register: some of its bits may not exist
        let found = app.watches.iter().filter(|w| !app.sfrs.iter().any(|r| r.name == w.expr)).find_map(|w| {
            let mut hit = None;
            if let Some(Ok(n)) = &w.value {
                n.visit(&w.expr, &mut |p, n| {
                    if hit.is_none() && n.children.is_empty() && n.val.num().is_some() && n.edit.as_ref().is_some_and(fits) {
                        hit = Some((p.to_string(), n.edit.clone().unwrap()));
                    }
                });
            }
            hit
        });
        if let Some((p, e)) = found {
            targets.push((p, e, text, want));
        }
    }
    let mut bad = false;
    for (p, edit, text, want) in &targets {
        app.write_value(edit, text);
        for w in &mut app.watches {
            w.value = None;
        }
        if !wait(&mut app, 20, |a| a.watches.iter().all(|w| w.value.is_some())) {
            return fail(&mut app, "watches not read after a write");
        }
        let mut now = None;
        for w in &app.watches {
            if let Some(Ok(n)) = &w.value {
                n.visit(&w.expr, &mut |q, n| {
                    if q == p {
                        now = n.val.num();
                    }
                });
            }
        }
        let ok = now == Some(*want);
        bad |= !ok;
        row("edit", format!("{p} = {text} -> reads back {}  {}", now.map_or("nothing".into(), |v| v.to_string()), if ok { "ok" } else { "WRONG" }));
    }
    if targets.is_empty() {
        row("edit", "no number to change");
    }
    // the earlier writes must have survived the later ones next to them
    for w in &app.watches {
        if w.expr == targets.first().map_or("", |t| t.0.split(['.', '[']).next().unwrap_or("")) {
            println!("    {:<16} {}", w.expr, show(w.value.as_ref()));
        }
    }
    if bad {
        app.kill_mdb();
        return 1;
    }

    if let Some(g) = globals.first() {
        app.memory.input = g.clone();
        app.memory.count = 4;
        app.memory.base = None;
        app.read_memory();
        if !wait(&mut app, 20, |a| a.memory.base.is_some() || a.memory.error.is_some()) {
            return fail(&mut app, "memory not read");
        }
        let words: Vec<String> = app.memory.words.iter().map(|w| format!("{w:0n$x}", n = 2 * app.unit() as usize)).collect();
        row("memory", format!("{g} @0x{:x}: {}", app.memory.base.unwrap_or(0), app.memory.error.clone().unwrap_or(words.join(" "))));
    }

    app.sfr_view.filter = "PORTA".into();
    app.read_sfrs();
    if !wait(&mut app, 20, |a| a.sfrs.iter().find(|r| r.name == "PORTA").is_some_and(|r| a.sfr_value(r).is_some())) {
        row("PORTA", "not read");
    } else if let Some(r) = app.sfrs.iter().find(|r| r.name == "PORTA") {
        row("PORTA", format!("0x{:x}", app.sfr_value(r).unwrap_or(0)));
    }

    app.reset();
    let t = Instant::now();
    wait(&mut app, 20, |a| a.stop.as_ref().is_none_or(|s| s.line.is_none()) && t.elapsed() > Duration::from_millis(500));
    idle(&mut app);
    row("reset", app.stop.as_ref().map_or("halted at the reset vector".to_string(), |s| format!("PC 0x{:x}", s.address)));
    app.disconnect();
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{BpState, Target, Where};
    use crate::parse::Stop;

    // With an OPEN-ICSP box and the project's chip, any it can program. Writes the project's image.
    // MPSDE_ICSP_PROJECT=x.mpsde cargo test --release open_icsp_programs -- --ignored --nocapture
    #[test]
    #[ignore]
    fn open_icsp_programs_a_real_chip() {
        let project = std::env::var("MPSDE_ICSP_PROJECT").expect("MPSDE_ICSP_PROJECT");
        let cfg = Config::load(Path::new(&project)).unwrap();
        assert_eq!(cfg.debugger, crate::project::DebugWith::OpenIcsp);
        let mut app = App::new(cfg, egui::Context::default());
        row("debug", app.no_debug().unwrap_or("possible".into()));
        let t = Instant::now();
        app.program();
        let ended = wait(&mut app, 600, |a| a.chain.is_none() && a.status.starts_with("program"));
        for (l, _) in &app.console {
            println!("    | {l}");
        }
        row("program", format!("{} after {:.1} s", app.status, t.elapsed().as_secs_f64()));
        assert!(ended && app.console.iter().any(|(l, _)| l.contains("Program succeeded")), "{}", app.status);
    }

    // With an OPEN-ICSP box and a PIC16F18877, which it ERASES. The project needs functions main,
    // update(uint8_t step) and square(uint8_t x), called one from the other in a loop.
    // MPSDE_ICSP_PROJECT=x.mpsde cargo test --release real_chip -- --ignored --nocapture
    #[test]
    #[ignore]
    fn open_icsp_debugs_a_real_chip() {
        let project = std::env::var("MPSDE_ICSP_PROJECT").expect("MPSDE_ICSP_PROJECT");
        let load = || {
            let mut cfg = Config::load(Path::new(&project)).unwrap();
            assert_eq!(cfg.debugger, crate::project::DebugWith::OpenIcsp);
            cfg.software_breakpoints = true;
            App::new(cfg, egui::Context::default())
        };
        assert_eq!(walk(load()), 0);

        let mut app = load();
        let func = |a: &App| a.frames.first().map(|f| f.text.split(" (").next().unwrap_or("").to_string()).unwrap_or_default();
        let timed = |app: &mut App, what: &str, go: &dyn Fn(&mut App)| -> Stop {
            app.stop = None;
            let t = Instant::now();
            go(app);
            assert!(wait(app, 30, |a| a.stop.is_some() && a.target == Target::Halted), "{what}: {}", app.status);
            let took = t.elapsed();
            idle(app);
            row(what, format!("{}  in {} ms, frames {}", stop_text(app), took.as_millis(), app.frames.iter().map(|f| f.text.split(" at ").next().unwrap_or("")).collect::<Vec<_>>().join(" < ")));
            app.stop.clone().unwrap()
        };
        // three breakpoints on a chip that has one, all hit in the order of the calls
        for f in ["main", "update", "square"] {
            app.add_breakpoint(Where::Function(f.into()));
        }
        timed(&mut app, "debug", &|a| a.debug());
        assert!(app.breakpoints.iter().all(|b| matches!(b.state, BpState::Set(_))));
        assert_eq!(func(&app), "main");
        for f in ["update", "square", "update", "square"] {
            timed(&mut app, "run", &|a| a.run());
            assert_eq!(func(&app), f);
        }
        let names: Vec<&str> = app.frames.iter().map(|f| f.text.split(" (").next().unwrap()).collect();
        assert_eq!(names[..3], ["square", "update", "main"]);
        // locals of every frame, with addresses
        let (level, twice) = (7.0, 14.0);
        let value = |a: &App, frame: usize, name: &str| a.locals[frame].iter().find(|n| n.name == name).and_then(|n| n.val.num());
        assert_eq!((value(&app, 1, "step"), value(&app, 1, "twice")), (Some(level), Some(twice)));

        // over a call with a breakpoint in it: stops there; without it: the next line
        let ids: Vec<u64> = app.breakpoints.iter().map(|b| b.id).collect();
        timed(&mut app, "run", &|a| a.run());
        assert_eq!(func(&app), "update");
        app.set_enabled(ids[2], false);
        let mut lines = Vec::new();
        for _ in 0..5 {
            timed(&mut app, "step over", &|a| a.step_over());
            lines.push(app.stop.as_ref().unwrap().line.unwrap());
            assert!(matches!(func(&app).as_str(), "update" | "main"), "{}", func(&app));
        }
        assert!(lines.windows(2).all(|w| w[0] != w[1]), "{lines:?}");
        app.set_enabled(ids[2], true);
        timed(&mut app, "run", &|a| a.run());
        // up to the call of square, and over it
        while func(&app) == "update" {
            timed(&mut app, "over into a bp", &|a| a.step_over());
        }
        assert_eq!(func(&app), "square", "a breakpoint in the function stops a step over it");
        // r = 0; for (...); r += x; the loop is one line in XC8's ELF
        let r: Vec<Option<f64>> = (0..4)
            .map(|_| {
                timed(&mut app, "through a loop", &|a| a.step_over());
                value(&app, 0, "r")
            })
            .collect();
        assert_eq!(r[1..], [Some(0.0), Some(0.0), Some(twice * twice)], "the whole loop has run");
        app.set_enabled(ids[2], false);
        app.set_enabled(ids[1], false);
        app.set_enabled(ids[0], false);
        // into both functions
        let mut into = std::collections::HashSet::new();
        for _ in 0..24 {
            timed(&mut app, "step into", &|a| a.step());
            into.insert(func(&app));
        }
        assert!(["main", "update", "square"].iter().all(|f| into.contains(*f)), "{into:?}");

        // running: a breakpoint set and deleted on the way, live values, halt
        app.run();
        assert!(wait(&mut app, 5, |a| a.target == Target::Running));
        app.stop = None;
        app.set_enabled(ids[1], true);
        assert!(wait(&mut app, 5, |a| a.stop.is_some()), "breakpoint set while running");
        app.set_enabled(ids[1], false);
        app.add_watch_live("counter".into(), true);
        app.sample.on = true;
        app.run();
        let count = |a: &App| a.watches.iter().find(|w| w.expr == "counter").and_then(|w| w.value.as_ref()?.as_ref().ok()?.val.num());
        assert!(wait(&mut app, 5, |a| a.target == Target::Running));
        idle(&mut app);
        let first = count(&app);
        assert!(wait(&mut app, 5, |a| count(a).is_some() && count(a) != first), "live values");
        app.sample.on = false;
        idle(&mut app);
        timed(&mut app, "halt", &|a| a.halt());

        // with the chip's own breakpoint only
        let mut cfg = app.cfg.clone();
        cfg.software_breakpoints = false;
        app.set_config(cfg);
        app.set_enabled(ids[1], true);
        timed(&mut app, "debug", &|a| a.debug());
        assert_eq!(func(&app), "update");
        for _ in 0..4 {
            timed(&mut app, "over, 1 breakpoint", &|a| a.step_over());
            assert!(matches!(func(&app).as_str(), "update" | "main"));
        }
        timed(&mut app, "run", &|a| a.run());
        assert_eq!(func(&app), "update", "the breakpoint is back after the steps");
        // Halt ends a step that never would
        app.set_enabled(ids[1], false);
        if let Some(s) = app.symbols.get("forever").map(|s| s.address) {
            app.set_enabled(ids[0], false);
            let stay = app.dwarf.resolve("stay").unwrap();
            app.write_value(&crate::dwarf::Edit { addr: stay.0, size: 1, bits: None, kind: crate::dwarf::EditKind::Int { signed: false } }, "1");
            idle(&mut app);
            app.add_breakpoint(Where::Function("forever".into()));
            timed(&mut app, "run", &|a| a.run());
            assert_eq!(app.stop.as_ref().unwrap().address, s);
            app.stop = None;
            app.step_over();
            assert!(!wait(&mut app, 1, |a| a.stop.is_some()), "an endless line");
            timed(&mut app, "halt in a step", &|a| a.halt());
            assert_eq!(func(&app), "forever");
        }

        // program to stay, then a new session right after
        app.program();
        assert!(wait(&mut app, 60, |a| a.chain.is_none() && !a.build.running));
        row("program", &app.status);
        assert!(app.status.starts_with("programmed"));
        app.debug();
        assert!(wait(&mut app, 60, |a| a.chain.is_none() && a.target != Target::Connecting), "{}", app.status);
        app.kill_mdb();
        assert_eq!(app.target, Target::Off);
    }
}

fn stop_text(app: &App) -> String {
    match &app.stop {
        Some(s) => format!("0x{:x}  {}:{}", s.address, s.file.as_deref().map_or("?", |f| f.rsplit('/').next().unwrap_or(f)), s.line.map_or("?".into(), |l| l.to_string())),
        None => "-".into(),
    }
}

fn show(v: Option<&Result<crate::dwarf::Node, String>>) -> String {
    match v {
        Some(Ok(n)) => {
            let mut parts = Vec::new();
            n.visit("", &mut |p, n| {
                if n.children.is_empty() {
                    parts.push(if p.is_empty() { n.val.show(false) } else { format!("{}={}", p.trim_start_matches('.'), n.val.show(false)) });
                }
            });
            parts.join(" ")
        }
        Some(Err(e)) => format!("error: {e}"),
        None => "-".into(),
    }
}

// Keeps the app's MDB conversation going until `done` holds or `secs` pass.
fn wait(app: &mut App, secs: u64, done: impl Fn(&App) -> bool) -> bool {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(secs) {
        app.poll();
        if done(app) {
            return true;
        }
        if app.mdb.is_none() && app.target == crate::app::Target::Off && start.elapsed() > Duration::from_secs(1) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

// until MDB has answered everything asked so far
fn idle(app: &mut App) {
    wait(app, 20, |a| a.busy.is_none());
    for _ in 0..10 {
        app.poll();
        std::thread::sleep(Duration::from_millis(30));
    }
}
