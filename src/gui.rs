// The window: the open project (if any), the welcome page, the settings page and the shortcuts.

use crate::app::{App, Request, Target};
use crate::egui::{self, RichText, Ui};
use crate::project::{self, Config, ProjectFile};
use crate::settings::{self, Action, Matcher, Settings, Stroke};
use crate::settings_page::Page;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub struct Gui {
    ctx: egui::Context,
    pub settings: Settings,
    pub app: Option<App>,
    pub page: Page,
    keys: Matcher,
    table: Vec<(Action, Vec<Stroke>)>,
    error: Option<String>,
    // tool calls from AI sessions (`mpsde mcp`)
    bridge: Option<crate::mcp::Bridge>,
}

impl Gui {
    pub fn new(ctx: egui::Context, project: Option<PathBuf>) -> Gui {
        let bridge = crate::mcp::listen(ctx.clone()).map_err(|e| eprintln!("MCP socket: {e}")).ok();
        let mut g = Gui { ctx, settings: Settings::load(), app: None, page: Page::default(), keys: Matcher::default(), table: Vec::new(), error: None, bridge };
        g.shortcuts_changed();
        // the project on the command line, else the last one opened
        match project.or_else(|| g.settings.recent.iter().find(|p| p.exists()).cloned()) {
            Some(p) => g.open_project(&p),
            None => g.set_title(),
        }
        g
    }

    pub fn shortcuts_changed(&mut self) {
        self.table = self.settings.table();
        let hints = self.table.iter().map(|(a, s)| (*a, settings::symbols(s))).collect();
        if let Some(app) = &mut self.app {
            app.hints = hints;
        }
    }

    fn set_title(&self) {
        let title = match &self.app {
            Some(a) => format!("MPSDE - {}", a.cfg.name),
            None => "MPSDE".into(),
        };
        self.ctx.send_viewport_cmd(egui::ViewportCommand::Title(title));
    }

    pub fn open_project(&mut self, path: &Path) {
        let cfg = match Config::load(path) {
            Ok(c) => c,
            Err(e) => {
                self.error = Some(e);
                return;
            }
        };
        if let Some(mut old) = self.app.take() {
            old.disconnect();
        }
        self.error = None;
        self.page.draft = None;
        self.settings.add_recent(&cfg.path);
        self.app = Some(App::new(cfg, self.ctx.clone()));
        let _ = self.settings.save();
        self.shortcuts_changed();
        self.set_title();
    }

    fn open_dialog(&mut self) {
        let mut d = rfd::FileDialog::new().set_title("Open MPSDE project").add_filter("MPSDE project", &[project::EXTENSION]);
        if let Some(dir) = self.app.as_ref().map(|a| a.cfg.dir.clone()) {
            d = d.set_directory(dir);
        }
        if let Some(p) = d.pick_file() {
            self.open_project(&p);
        }
    }

    // Every project needs its own .mpsde file: make one with defaults and edit it in Settings.
    fn new_project_dialog(&mut self) {
        let Some(mut p) = rfd::FileDialog::new().set_title("New MPSDE project").set_file_name("project.mpsde").add_filter("MPSDE project", &[project::EXTENSION]).save_file() else {
            return;
        };
        if p.extension().and_then(|x| x.to_str()) != Some(project::EXTENSION) {
            p.set_extension(project::EXTENSION);
        }
        let name = p.file_stem().map_or(String::new(), |s| s.to_string_lossy().into_owned());
        if let Err(e) = ProjectFile::new(&name).save(&p) {
            self.error = Some(e);
            return;
        }
        self.open_project(&p);
        self.page.open = true;
        self.page.tab = crate::settings_page::Tab::Project;
    }

    fn handle_keys(&mut self, ui: &Ui) {
        let typing = ui.ctx().egui_wants_keyboard_input();
        let strokes: Vec<Stroke> = ui.input(|i| {
            i.events
                .iter()
                .filter_map(|e| match e {
                    egui::Event::Key { key, pressed: true, repeat: false, modifiers, .. } => Some(Stroke::from_event(*key, *modifiers)),
                    _ => None,
                })
                .collect()
        });
        for s in strokes {
            if self.page.record(s) {
                continue;
            }
            if typing && s.types_text() && self.keys.pending().is_none() {
                continue;
            }
            if let Some(a) = self.keys.feed(s, &self.table) {
                self.dispatch(a);
            }
        }
    }

    pub fn dispatch(&mut self, a: Action) {
        match a {
            Action::OpenProject => return self.open_dialog(),
            Action::Settings => {
                self.page.open = !self.page.open;
                return;
            }
            _ => {}
        }
        let Some(app) = &mut self.app else { return };
        let on = app.mdb.is_some();
        let halted = on && app.target == Target::Halted;
        match a {
            Action::Build => app.start_build(),
            Action::Debug => app.debug(),
            Action::Program if halted => app.program(),
            Action::Run if halted => app.run(),
            Action::Halt if on && app.target == Target::Running => app.halt(),
            Action::Step if halted => app.step(),
            Action::StepOver if halted => app.step_over(),
            Action::Reset if on => app.reset(),
            Action::RunToCursor if halted => {
                if let Some((f, l)) = app.source.path.clone().zip(app.source.cursor) {
                    app.run_to(f, l);
                }
            }
            _ => {}
        }
    }

    fn welcome(&mut self, ui: &mut Ui) {
        egui::CentralPanel::default_margins().show(ui, |ui| {
            ui.add_space(60.0);
            ui.vertical_centered(|ui| {
                ui.heading(RichText::new("MPSDE").size(32.0));
                ui.weak("Debugger for Microchip PIC, dsPIC and PIC32, driving MDB");
                ui.add_space(20.0);
                let open = self.table.iter().find(|(a, _)| *a == Action::OpenProject).map_or(String::new(), |(_, s)| format!(" ({})", settings::symbols(s)));
                if ui.button(format!("Open project…{open}")).clicked() {
                    self.open_dialog();
                }
                if ui.button("New project…").clicked() {
                    self.new_project_dialog();
                }
                if let Some(e) = &self.error {
                    ui.colored_label(egui::Color32::from_rgb(220, 60, 60), e);
                }
                let recent: Vec<PathBuf> = self.settings.recent.iter().filter(|p| p.exists()).cloned().collect();
                if !recent.is_empty() {
                    ui.add_space(20.0);
                    ui.label(RichText::new("Recent").strong());
                    for p in recent {
                        if ui.link(p.to_string_lossy()).clicked() {
                            self.open_project(&p);
                        }
                    }
                }
            });
        });
    }
}

impl eframe::App for Gui {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if let Some(app) = &mut self.app {
            app.poll();
        }
        if let Some(b) = &self.bridge {
            while let Ok(call) = b.calls.try_recv() {
                let r = match &mut self.app {
                    Some(app) => app.mcp(&call.tool, &call.args),
                    None => Err("no project is open in MPSDE".into()),
                };
                call.answer(r);
            }
        }
        let soon = self.keys.pending().is_some() || self.page.recording();
        ctx.request_repaint_after(Duration::from_millis(if soon { 50 } else { 250 }));
    }

    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        self.handle_keys(ui);
        match &mut self.app {
            Some(app) => app.draw(ui),
            None => self.welcome(ui),
        }
        self.settings_window(ui);
        if let Some(r) = self.app.as_mut().and_then(|a| a.request.take()) {
            match r {
                Request::Open => self.open_dialog(),
                Request::New => self.new_project_dialog(),
                Request::Settings => self.page.open = true,
            }
        }
        if let Some(p) = self.keys.pending() {
            let text = format!("{} … waiting for the next key", settings::symbols(p));
            egui::Area::new(egui::Id::unique("mpsde-chord")).anchor(egui::Align2::RIGHT_BOTTOM, [-12.0, -12.0]).show(ui.ctx(), |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| ui.label(text));
            });
        }
    }

    fn on_exit(&mut self) {
        if let Some(app) = &mut self.app {
            app.disconnect();
        }
    }
}
