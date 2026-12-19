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
    row("breakpoints", app.hw_bps.map_or("unknown".to_string(), |n| format!("{n} hardware")));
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
