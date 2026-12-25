// The window: the open project (if any), the welcome page, the settings page and the shortcuts.

use crate::palette::Mode;
use crate::app::{App, Request, Target};
use crate::egui::{self, Align2, Rect, RichText, Sense, Ui, pos2, vec2};
use crate::icons::{self, Icon};
use crate::project::{self, Config, ProjectFile};
use crate::settings::{self, Action, Matcher, Settings, Stroke};
use crate::settings_page::Page;
use crate::theme;
use crate::widgets::{self, Btn};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub struct Gui {
    pub ctx: egui::Context,
    pub settings: Settings,
    pub app: Option<App>,
    pub page: Page,
    pub menu: Option<crate::palette::Menu>,
    // gets the keyboard after the menu closed, in this many frames
    pub refocus: Option<(egui::Id, u8)>,
    // the shell of the quick menu's terminal, also while the menu is closed
    pub terminal: Option<crate::terminal::Terminal>,
    keys: Matcher,
    pub table: Vec<(Action, Vec<Stroke>)>,
    error: Option<String>,
    // tool calls from AI sessions (`mpsde mcp`)
    bridge: Option<crate::mcp::Bridge>,
}

impl Gui {
    pub fn new(ctx: egui::Context, project: Option<PathBuf>) -> Gui {
        let bridge = crate::mcp::listen(ctx.clone()).map_err(|e| eprintln!("MCP socket: {e}")).ok();
        let mut g = Gui { ctx, settings: Settings::load(), app: None, page: Page::default(), menu: None, refocus: None, terminal: None, keys: Matcher::default(), table: Vec::new(), error: None, bridge };
        theme::apply(&g.ctx, g.settings.appearance);
        theme::sync(&g.ctx);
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
            old.source.write_backup();
            old.disconnect();
        }
        self.terminal = None;
        self.error = None;
        self.page.draft = None;
        self.settings.add_recent(&cfg.path);
        let mut app = App::new(cfg, self.ctx.clone());
        app.restore_unsaved();
        self.app = Some(app);
        let _ = self.settings.save();
        self.shortcuts_changed();
        self.set_title();
    }

    pub fn open_dialog(&mut self) {
        let mut d = rfd::FileDialog::new().set_title("Open MPSDE project").add_filter("MPSDE project", &[project::EXTENSION]);
        if let Some(dir) = self.app.as_ref().map(|a| a.cfg.dir.clone()) {
            d = d.set_directory(dir);
        }
        if let Some(p) = d.pick_file() {
            self.open_project(&p);
        }
    }

    // Every project needs its own .mpsde file: make one with defaults and edit it in Settings.
    pub fn new_project_dialog(&mut self) {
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
        let mut actions = Vec::new();
        // the text field with the focus must not get a shortcut's keys: Ctrl+Shift+Up would move its
        // cursor, and the O of Cmd+K O would be typed into it
        let mut taken = false;
        ui.input_mut(|i| {
            i.events.retain(|e| match e {
                egui::Event::Key { key, pressed: true, repeat, modifiers, .. } => {
                    let s = Stroke::from_event(*key, *modifiers);
                    let plain = typing && s.types_text() && self.keys.pending().is_none();
                    if *repeat {
                        // held down: nothing happens again
                        taken = !plain && settings::starts_shortcut(s, &self.table);
                        return !taken;
                    }
                    taken = false;
                    // the quick menu has the keyboard, except for the shortcuts that open and close it
                    if let Some(m) = &self.menu
                        && !self.table.iter().any(|(a, k)| m.takes(*a) && settings::starts_shortcut(s, &[(*a, k.clone())]))
                    {
                        return true;
                    }
                    if self.page.record(s) || plain {
                        return true;
                    }
                    let a = self.keys.feed(s, &self.table);
                    taken = a.is_some() || self.keys.pending().is_some();
                    actions.extend(a);
                    !taken
                }
                egui::Event::Text(_) => !std::mem::take(&mut taken),
                _ => true,
            });
        });
        for a in actions {
            self.dispatch(a);
        }
    }

    pub fn dispatch(&mut self, a: Action) {
        match a {
            Action::OpenProject => return self.open_dialog(),
            Action::Settings => {
                self.page.open = !self.page.open;
                return;
            }
            Action::QuickMenu => return self.toggle_menu(Mode::Commands),
            Action::FindFile => return self.toggle_menu(Mode::File),
            _ => {}
        }
        let Some(app) = &mut self.app else { return };
        let on = app.mdb.is_some();
        let halted = on && app.target == Target::Halted;
        match a {
            Action::Build => app.start_build(),
            Action::Debug => app.debug(),
            Action::Save => app.save_open(false),
            Action::Program => app.program(),
            Action::DuplicateUp | Action::DuplicateDown => {
                // typing in another field: the source is not what is meant
                let other = self.ctx.memory(|m| m.focused()).is_some_and(|f| app.source.path.as_deref().map(crate::panes::source_id) != Some(f));
                if !other {
                    app.duplicate_lines(&self.ctx, a == Action::DuplicateUp);
                }
            }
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
        let c = theme::c();
        let open_keys = self.table.iter().find(|(a, _)| *a == Action::OpenProject).map_or(String::new(), |(_, s)| settings::symbols(s));
        egui::CentralPanel::no_frame().frame(egui::Frame::new().fill(c.code)).show(ui, |ui| {
            let area = ui.max_rect();
            let width = 468.0_f32.min(area.width() - 48.0);
            let top = (area.height() * 0.2).max(56.0);
            let column = Rect::from_min_max(pos2(area.center().x - width / 2.0, area.top() + top), pos2(area.center().x + width / 2.0, area.bottom() - 16.0));
            let mut ui = ui.new_child(egui::UiBuilder::new().max_rect(column));
            let ui = &mut ui;
            ui.spacing_mut().item_spacing.y = 0.0;
            ui.horizontal(|ui| {
                widgets::logo(ui, 64.0);
                ui.add_space(10.0);
                ui.vertical(|ui| {
                    ui.add_space(8.0);
                    ui.label(RichText::new("MPSDE").font(theme::bold(28.0)).color(c.tx));
                    ui.add_space(2.0);
                    ui.label(RichText::new("Debugger for Microchip PIC, dsPIC and PIC32").color(c.tx2));
                });
            });
            ui.add_space(32.0);
            ui.horizontal(|ui| {
                if Btn::new("Open project…").after(&open_keys).ink().height(34.0).show(ui).clicked() {
                    self.open_dialog();
                }
                if Btn::new("New project…").line().height(34.0).show(ui).clicked() {
                    self.new_project_dialog();
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if Btn::icon_only(Icon::Settings, "Settings").quiet().show(ui).on_hover_text("Settings").clicked() {
                        self.page.open = true;
                    }
                });
            });
            if let Some(e) = &self.error {
                ui.add_space(16.0);
                ui.horizontal(|ui| {
                    let (r, _) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
                    icons::paint(ui.painter(), r, Icon::Error, c.err);
                    ui.add(egui::Label::new(RichText::new(e).color(c.err)).wrap());
                });
            }
            let recent: Vec<PathBuf> = self.settings.recent.iter().filter(|p| p.exists()).cloned().collect();
            if recent.is_empty() {
                return;
            }
            ui.add_space(36.0);
            ui.label(RichText::new("Recent").font(theme::semibold(13.0)));
            ui.add_space(8.0);
            // the rows reach 12 past the text on both sides, so their names line up with the title
            let rows = Rect::from_min_max(ui.cursor().min - vec2(12.0, 0.0), column.max + vec2(12.0, 0.0));
            let mut ui = ui.new_child(egui::UiBuilder::new().max_rect(rows));
            let mut open = None;
            egui::ScrollArea::vertical().auto_shrink(false).show(&mut ui, |ui| {
                for p in recent {
                    let (row, r) = ui.allocate_exact_size(vec2(ui.available_width(), 56.0), Sense::click());
                    let name = p.file_stem().map_or(String::new(), |s| s.to_string_lossy().into_owned());
                    r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, format!("Open {name}")));
                    let paint = ui.painter().with_clip_rect(row.shrink2(vec2(12.0, 0.0)).intersect(ui.clip_rect()));
                    if r.hovered() || r.has_focus() {
                        ui.painter().rect_filled(row, 6.0, c.hover);
                    }
                    paint.text(row.left_top() + vec2(12.0, 19.0), Align2::LEFT_CENTER, &name, theme::semibold(13.0), c.tx);
                    paint.text(row.left_top() + vec2(12.0, 38.0), Align2::LEFT_CENTER, short_home(p.parent().unwrap_or(&p)), theme::mono(12.0), c.tx2);
                    if r.on_hover_text(p.to_string_lossy()).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                        open = Some(p.clone());
                    }
                }
            });
            if let Some(p) = open {
                self.open_project(&p);
            }
        });
    }
}

// The path with the home folder as ~.
pub fn short_home(p: &Path) -> String {
    match std::env::var_os("HOME").filter(|h| !h.is_empty()).and_then(|h| p.strip_prefix(h).ok().map(Path::to_path_buf)) {
        Some(rest) if rest.as_os_str().is_empty() => "~".into(),
        Some(rest) => format!("~/{}", rest.display()),
        None => p.display().to_string(),
    }
}

impl eframe::App for Gui {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // mods keep the colors their script asked for, so they run again in the new theme
        if theme::sync(ctx)
            && let Some(app) = &mut self.app
        {
            app.mods_run_now();
        }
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
        self.show(ui);
    }

    fn on_exit(&mut self) {
        if let Some(app) = &mut self.app {
            app.source.write_backup();
            app.disconnect();
        }
    }
}

impl Gui {
    // The window around one project, without the user's settings and without the MCP socket.
    #[cfg(test)]
    pub fn bare(ctx: egui::Context, app: App) -> Gui {
        let mut g = Gui { ctx, settings: Settings::default(), app: Some(app), page: Page::default(), menu: None, refocus: None, terminal: None, keys: Matcher::default(), table: Vec::new(), error: None, bridge: None };
        g.shortcuts_changed();
        g
    }

    pub fn show(&mut self, ui: &mut Ui) {
        if let Some((id, n)) = self.refocus.take().filter(|_| self.menu.is_none()) {
            if n > 0 {
                self.refocus = Some((id, n - 1));
                ui.ctx().request_repaint();
            } else if ui.ctx().memory(|m| m.focused()).is_none() {
                ui.ctx().memory_mut(|m| m.request_focus(id));
            }
        }
        self.handle_keys(ui);
        match &mut self.app {
            Some(app) => app.draw(ui),
            None => self.welcome(ui),
        }
        self.settings_window(ui);
        self.quick_menu(ui);
        if let Some(r) = self.app.as_mut().and_then(|a| a.request.take()) {
            match r {
                Request::Open => self.open_dialog(),
                Request::New => self.new_project_dialog(),
                Request::Settings => self.page.open = true,
                Request::ProjectSettings => {
                    self.page.open = true;
                    self.page.tab = crate::settings_page::Tab::Project;
                }
                Request::Menu(m) => self.open_menu(m),
                Request::OpenPath(p) => {
                    self.open_project(&p);
                    // it could not be opened: the one that was open stays, and says why
                    if let (Some(e), Some(app)) = (self.error.take(), &mut self.app) {
                        app.message = Some(crate::app::Message { title: "Project not opened".into(), text: e, offer: None });
                    }
                }
                Request::SoftwareBreakpointsOn => {
                    // else an open Settings page would turn them off again with its next Save
                    if let Some(d) = &mut self.page.draft {
                        d.tool.software_breakpoints = true;
                    }
                }
            }
        }
        if let Some(p) = self.keys.pending() {
            let text = format!("{} … waiting for the next key", settings::symbols(p));
            egui::Area::new(egui::Id::unique("mpsde-chord")).anchor(egui::Align2::RIGHT_BOTTOM, [-12.0, -12.0]).show(ui.ctx(), |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| ui.label(text));
            });
        }
    }
}
