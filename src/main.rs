use eframe::egui;
mod app;
mod cond;
mod device;
mod dwarf;
mod elf;
mod files;
mod mcp;
mod mods;
mod gui;
mod icons;
mod mdb;
mod panes;
mod parse;
mod project;
mod settings;
mod settings_page;
mod source;
mod syntax;
mod syslog;
mod theme;
mod widgets;

use std::path::PathBuf;

// mpsde [project.mpsde]   (without one it opens the last project)
// mpsde mcp                (the MCP server for AI sessions; talks to the open window)
fn main() {
    if std::env::args().nth(1).as_deref() == Some("mcp") {
        mcp::serve_stdio();
        return;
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
    let result = eframe::run_native("mpsde", options, Box::new(|cc| {
        theme::install(&cc.egui_ctx);
        Ok(Box::new(gui::Gui::new(cc.egui_ctx.clone(), project)))
    }));
    if let Err(e) = result {
        eprintln!("{e}");
        std::process::exit(1);
    }
}
