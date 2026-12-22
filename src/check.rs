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
    let debug_defined = app.cfg.file.build.defines.iter().any(|d| d.trim().split('=').next() == Some("__DEBUG"));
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
    cfg.tool = "sim".into();
    let mut app = App::new(cfg, egui::Context::default());
    println!("{} on the simulator  (MDB {})", app.cfg.device, path(&app.cfg.mdb));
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
        let found = app.watches.iter().find_map(|w| {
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
