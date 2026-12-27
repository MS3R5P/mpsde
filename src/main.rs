use eframe::egui;
mod app;
mod autobuild;
mod branch_page;
mod check;
mod cond;
mod device;
mod dialog;
mod dwarf;
mod elf;
mod family;
mod files;
mod find;
mod git;
#[cfg(target_os = "macos")]
mod mac;
mod mcp;
mod merge_page;
mod mods;
mod gui;
mod icons;
mod lock_page;
mod icsp;
mod mdb;
mod palette;
mod panes;
mod parse;
mod probe;
mod project;
mod remote;
mod remote_page;
mod settings;
mod settings_page;
mod source;
mod syntax;
mod syslog;
mod terminal;
mod theme;
mod unsaved;
mod widgets;
mod workspace;

use std::path::PathBuf;

// mpsde [project.mpsde]   (without one it shows the start page)
// mpsde mcp                (the MCP server for AI sessions; talks to the open window)
// mpsde check p.mpsde      (what MPSDE finds for a project: compiler, pack, SFRs, ELF)
// mpsde check p.mpsde --sim  (the same project debugged on MDB's simulator)
fn main() {
    if std::env::args().nth(1).as_deref() == Some("mcp") {
        mcp::serve_stdio();
        return;
    }
    if std::env::args().nth(1).as_deref() == Some("check") {
        let Some(p) = std::env::args().nth(2) else {
            eprintln!("usage: mpsde check project.mpsde [--sim]");
            std::process::exit(2);
        };
        let sim = std::env::args().skip(3).any(|a| a == "--sim");
        let p = std::path::Path::new(&p);
        std::process::exit(if sim { check::sim(p) } else { check::run(p) });
    }
    let project = std::env::args().nth(1).map(PathBuf::from);
    let options = eframe::NativeOptions {
        // the toolbar sits in the title bar row, next to the macOS window buttons
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1500.0, 950.0])
            .with_min_inner_size([1280.0, 800.0])
            .with_title("MPSDE")
            .with_fullsize_content_view(true)
            .with_titlebar_shown(false)
            .with_title_shown(false),
        ..Default::default()
    };
    let create: eframe::AppCreator = Box::new(|cc| {
        theme::install(&cc.egui_ctx);
        #[cfg(target_os = "macos")]
        mac::free_cmd_h();
        Ok(Box::new(gui::Gui::new(cc.egui_ctx.clone(), project)))
    });
    #[cfg(target_os = "macos")]
    let result = mac::run("mpsde", options, create);
    #[cfg(not(target_os = "macos"))]
    let result = eframe::run_native("mpsde", options, create);
    if let Err(e) = result {
        eprintln!("{e}");
        std::process::exit(1);
    }
}
