// The window: the open project (if any), the start page, the settings page and the shortcuts.

use crate::dialog;
use crate::palette::Mode;
use crate::app::{App, Request, Target};
use crate::egui::{self, Align2, Rect, RichText, Sense, Ui, pos2, vec2};
use crate::icons::{self, Icon};
use crate::project::{self, Config, ProjectFile};
use crate::branch_page::Branches;
use crate::remote::api::Uuid;
use crate::remote::branches::Branch;
use crate::remote::look::Looks;
use crate::remote::servers::{Fingerprint, Server, Servers};
use crate::remote_page::Opening;
use crate::settings::{self, Action, Matcher, Settings, Stroke};
use crate::settings_page::Page;
use crate::theme;
use crate::widgets::{self, Btn};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub struct Gui {
    pub ctx: egui::Context,
    pub settings: Settings,
    pub servers: Servers,
    // what they say
    pub looks: Looks,
    // a server's certificate that the user is asked about
    pub certificate: Option<(Server, Fingerprint)>,
    // the project that is being read from one, or put there
    pub opening: Option<Opening>,
    // what is done with its branches
    pub branches: Branches,
    // where the folders for building remote projects are
    pub build_in: PathBuf,
    // the copies of what was typed and a server does not have yet. None: nowhere
    pub keep_in: Option<PathBuf>,
    // waiting for the server to have what was typed, before this is done
    pub leaving: Option<Leaving>,
    pub app: Option<App>,
    pub page: Page,
    pub menu: Option<crate::palette::Menu>,
    // gets the keyboard after the menu closed, in this many frames
    pub refocus: Option<(egui::Id, u8)>,
    // the shell of the quick menu's terminal, also while the menu is closed
    pub terminal: Option<crate::terminal::Terminal>,
    keys: Matcher,
    pub table: Vec<(Action, Vec<Stroke>)>,
    pub error: Option<String>,
    // tool calls from AI sessions (`mpsde mcp`)
    bridge: Option<crate::mcp::Bridge>,
}

// What ends the project that is open.
#[derive(Clone)]
pub enum Leave {
    Quit,
    Close,
    Open(PathBuf),
    // another branch of the remote project; None: main
    Branch(Option<Box<Branch>>),
    // a locked project that is on this PC
    Lock(Uuid),
}

pub struct Leaving {
    pub to: Leave,
    since: Instant,
    asks: bool,
    // the person said that it is to be done all the same
    pub now: bool,
}

// So long without a word: usually the server has everything by then.
const GRACE: Duration = Duration::from_millis(1500);

// the dialogs' ids
fn open_id() -> egui::Id {
    egui::Id::unique("open-project")
}

fn new_id() -> egui::Id {
    egui::Id::unique("new-project")
}

impl Gui {
    pub fn new(ctx: egui::Context, project: Option<PathBuf>) -> Gui {
        // a slow disk does not hold up the window
        std::thread::spawn(crate::remote::work::delete_left_over);
        let bridge = crate::mcp::listen(ctx.clone()).map_err(|e| eprintln!("MCP socket: {e}")).ok();
        let mut g = Gui { ctx, settings: Settings::load(), servers: Servers::load(), looks: Looks::new(true), certificate: None, opening: None, branches: Branches::default(), build_in: "/tmp".into(), keep_in: crate::settings::config_dir().map(|d| d.join("unsaved")), leaving: None, app: None, page: Page::default(), menu: None, refocus: None, terminal: None, keys: Matcher::default(), table: Vec::new(), error: None, bridge };
        theme::apply(&g.ctx, g.settings.appearance);
        theme::sync(&g.ctx);
        g.shortcuts_changed();
        #[cfg(target_os = "macos")]
        crate::mac::wake(&g.ctx);
        g.start(project);
        // the file that started MPSDE: before the first frame, so the start page does not show
        g.take_opened();
        g
    }

    // The project on the command line opens at once; without one there is the start page.
    fn start(&mut self, project: Option<PathBuf>) {
        match project {
            Some(p) => self.open_project(&p),
            None => self.set_title(),
        }
    }

    // Files double-clicked in Finder come to the MPSDE that runs. A Linux file manager starts another
    // one with the file as its argument.
    fn take_opened(&mut self) {
        #[cfg(target_os = "macos")]
        self.open_files(crate::mac::opened_files(), |p| new_window(Some(p)));
    }

    // Open projects without disturbing the one that is open here: others get windows of their own.
    #[cfg(any(target_os = "macos", test))]
    fn open_files(&mut self, files: Vec<PathBuf>, window: impl Fn(&Path) -> Result<(), String>) {
        for p in files {
            match &mut self.app {
                None => self.open_project(&p),
                Some(app) if p.canonicalize().is_ok_and(|p| p == app.cfg.path) => {}
                Some(app) => match Config::load(&p).and_then(|c| window(&c.path)) {
                    // that window comes to the front, not this one
                    Ok(()) => continue,
                    Err(e) => app.message = Some(crate::app::Message { title: "Project not opened".into(), text: e, offer: None }),
                },
            }
            self.ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            self.ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        }
    }

    pub fn shortcuts_changed(&mut self) {
        self.table = self.settings.table();
        let hints = self.table.iter().map(|(a, s)| (*a, settings::symbols(s))).collect();
        if let Some(app) = &mut self.app {
            app.hints = hints;
        }
    }

    // Change and save the settings. Another window may have changed others: they apply here too.
    pub fn change_settings(&mut self, f: impl FnOnce(&mut Settings)) -> Result<(), String> {
        let r = self.settings.change(f);
        theme::apply(&self.ctx, self.settings.appearance);
        self.page.settings_changed();
        self.shortcuts_changed();
        r
    }

    pub fn set_title(&self) {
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
        if !self.may_leave(Leave::Open(path.to_path_buf())) {
            return;
        }
        self.leave_project();
        let path = cfg.path.clone();
        let mut app = App::new(cfg, self.ctx.clone());
        app.restore_unsaved();
        self.app = Some(app);
        let _ = self.change_settings(|s| s.add_recent(&path));
        self.set_title();
    }

    // May the project be closed now? If the server does not have all that was typed it is done a
    // moment later, or the person is asked.
    pub fn may_leave(&mut self, to: Leave) -> bool {
        if self.leaving.as_ref().is_some_and(|l| l.now) {
            return true;
        }
        let (since, asks) = self.leaving.take().map_or_else(|| (Instant::now(), false), |l| (l.since, l.asks));
        // a locked project stays locked, and that is said
        let asks = asks || self.app.as_ref().is_some_and(|a| a.locked.is_some());
        if self.may_go() {
            return true;
        }
        self.leaving = Some(Leaving { to, since, asks, now: false });
        false
    }

    // Without a word.
    fn may_go(&mut self) -> bool {
        !self.app.as_mut().is_some_and(|a| a.locked.is_some() || a.has_unsent())
    }

    pub(crate) fn leave(&mut self, to: Leave) {
        match to {
            Leave::Quit => self.ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            Leave::Close => {
                if let Some(app) = &mut self.app {
                    app.request = Some(Request::Close);
                }
            }
            Leave::Open(p) => self.open_project(&p),
            Leave::Branch(b) => self.open_branch(b),
            Leave::Lock(id) => self.go_on_with(id),
        }
        self.ctx.request_repaint();
    }

    pub fn leaving_window(&mut self, ui: &mut Ui) {
        let Some(l) = self.leaving.as_ref().filter(|l| l.asks && !l.now) else { return };
        let to = l.to.clone();
        let Some(app) = &self.app else { return };
        if let Some(h) = &app.locked {
            let text = format!("Your copy of {} stays as it is, also when this PC restarts, and nobody else sees what you changed. To go on, choose it under Locked on the start page.", h.note.lock.branch);
            return self.locked_leaving(ui, to, &text);
        }
        let (texts, letters) = app.remote.as_ref().map_or((0, 0), |r| r.typing.live.unsent());
        let what = if letters == 1 { "1 letter".into() } else if letters > 0 { format!("{letters} letters") } else { "Changes".to_string() };
        let kept = app.remote.as_ref().is_some_and(|r| r.typing.keep.is_some());
        let (mut yes, mut no) = (false, false);
        crate::remote_page::window(ui, "leaving", |ui| {
            ui.label(RichText::new("Not everything you typed is on the server").font(theme::semibold(15.0)));
            ui.add_space(10.0);
            let after = if kept { "What is missing is kept on this PC, and offered to you when you open this project again." } else { "It would be lost: MPSDE cannot keep it on this PC." };
            let text = format!("{what} in {texts} file{} did not get there yet. {after}", if texts == 1 { "" } else { "s" });
            ui.add(egui::Label::new(RichText::new(text).color(theme::c().tx2)).wrap());
            ui.add_space(18.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                no = Btn::new("Stay").ink().show(ui).clicked();
                yes = Btn::new(if matches!(to, Leave::Quit) { "Quit all the same" } else { "Close all the same" }).line().show(ui).clicked();
            });
        });
        if no || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.leaving = None;
        } else if yes {
            if let Some(l) = &mut self.leaving {
                l.now = true;
            }
            self.leave(to);
        }
    }

    // The window is to be closed, or MPSDE quit from the Dock or with Cmd+Q. Not while a frame is
    // drawn: a minimized window has none.
    pub fn watch_closing(&mut self) {
        let sent = self.may_go();
        #[cfg(target_os = "macos")]
        let quit = crate::mac::quit_asked();
        #[cfg(not(target_os = "macos"))]
        let quit = false;
        #[cfg(target_os = "macos")]
        crate::mac::may_quit(sent || self.leaving.as_ref().is_some_and(|l| l.now));
        if self.ctx.input(|i| i.viewport().close_requested()) || quit {
            if !self.may_leave(Leave::Quit) {
                self.ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            } else if quit {
                self.ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
        match &mut self.leaving {
            Some(l) if l.now => {}
            Some(l) if sent => {
                let to = l.to.clone();
                self.leaving = None;
                self.leave(to);
            }
            // now it asks, so it has to be seen
            Some(l) if !l.asks && l.since.elapsed() > GRACE => {
                l.asks = true;
                self.ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                self.ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            }
            Some(l) if !l.asks => self.ctx.request_repaint_after(Duration::from_millis(50)),
            _ => {}
        }
    }

    // Ends what the window shows, before another project or the start page.
    pub fn leave_project(&mut self) {
        self.leaving = None;
        if let Some(mut old) = self.app.take() {
            old.push_typing();
            old.keep_typing(true);
            old.source.write_backup();
            old.disconnect();
        }
        self.terminal = None;
        self.error = None;
        self.opening = None;
        (self.branches.win, self.branches.first) = (None, None);
        self.page.draft = None;
    }

    pub fn open_dialog(&mut self) {
        let mut d = rfd::AsyncFileDialog::new().set_title("Open MPSDE project").add_filter("MPSDE project", &[project::EXTENSION]);
        if let Some(dir) = self.app.as_ref().filter(|a| a.remote.is_none()).map(|a| a.cfg.dir.clone()) {
            d = d.set_directory(dir);
        }
        dialog::open(&self.ctx, open_id(), dialog::Kind::File, d);
    }

    pub fn new_project_dialog(&mut self) {
        let d = rfd::AsyncFileDialog::new().set_title("New MPSDE project").set_file_name("project.mpsde").add_filter("MPSDE project", &[project::EXTENSION]);
        dialog::open(&self.ctx, new_id(), dialog::Kind::Save, d);
    }

    // Every project needs its own .mpsde file: make one with defaults and edit it in Settings.
    fn new_project(&mut self, mut p: PathBuf) {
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
            Action::NewFile => {
                if self.app.as_mut().is_none_or(|a| a.may_change("Cannot make a new file")) {
                    self.toggle_menu(Mode::NewFile);
                }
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
            Action::Save if app.remote.is_some() => app.make_version(),
            Action::Save => app.save_open(false),
            Action::Program => app.program(),
            Action::DuplicateUp | Action::DuplicateDown => {
                // typing in another field: the source is not what is meant
                let other = self.ctx.memory(|m| m.focused()).is_some_and(|f| app.source.path.as_deref().map(crate::panes::source_id) != Some(f));
                if !other {
                    app.duplicate_lines(&self.ctx, a == Action::DuplicateUp);
                }
            }
            Action::Find | Action::Replace => {
                app.open_find(&self.ctx, a == Action::Replace);
                // from the quick menu the keyboard is still on its way back
                self.refocus = app.find.open.then(|| (crate::find::query_id(), 1));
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

    fn start_page(&mut self, ui: &mut Ui) {
        let c = theme::c();
        let open_keys = self.table.iter().find(|(a, _)| *a == Action::OpenProject).map_or(String::new(), |(_, s)| settings::symbols(s));
        egui::CentralPanel::no_frame().frame(egui::Frame::new().fill(c.code)).show(ui, |ui| {
            let area = ui.max_rect();
            let width = 920.0_f32.min(area.width() - 48.0);
            let top = (area.height() * 0.14).max(56.0);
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
            ui.add_space(36.0);
            if self.has_locks() {
                let rows = self.branches.locks.list.len().min(3) as f32;
                let area = Rect::from_min_size(ui.cursor().min - vec2(12.0, 0.0), vec2(column.width() + 24.0, 32.0 + rows * 56.0));
                ui.allocate_rect(area, Sense::hover());
                start_list(ui, area, "Locked", |_| {}, |ui| self.lock_list(ui));
                ui.add_space(28.0);
            }
            // the rows reach 12 past the text on both sides, so their names line up with the title
            let lists = Rect::from_min_max(ui.cursor().min - vec2(12.0, 0.0), column.max + vec2(12.0, 0.0));
            let (local, remote) = lists.split_left_right_at_fraction(0.5);
            let recent: Vec<PathBuf> = self.settings.recent.iter().filter(|p| p.exists()).cloned().collect();
            // Enter opens the last project, unless the keyboard is somewhere else
            let free = !self.page.open && self.menu.is_none() && ui.memory(|m| m.focused()).is_none();
            let enter = free && ui.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Key { key: egui::Key::Enter, pressed: true, repeat: false, modifiers, .. } if modifiers.is_none())));
            let mut open = recent.first().filter(|_| enter).cloned();
            start_list(ui, local, "Local", |_| {}, |ui| {
                if recent.is_empty() {
                    start_note(ui, "The projects you open are listed here.");
                }
                for (i, p) in recent.iter().enumerate() {
                    let name = p.file_stem().map_or(String::new(), |s| s.to_string_lossy().into_owned());
                    let r = start_row(ui, &name, &short_home(p.parent().unwrap_or(p)), if i == 0 { "Enter" } else { "" });
                    if r.on_hover_text(p.to_string_lossy()).clicked() {
                        open = Some(p.clone());
                    }
                }
            });
            let mut add = false;
            start_list(ui, remote, "Remote", |ui| add = Btn::new("Add server…").small().line().show(ui).clicked(), |ui| self.remote_list(ui));
            if add {
                self.page.open = true;
                self.page.tab = crate::settings_page::Tab::Servers;
                self.edit_server(None);
            }
            if let Some(p) = open {
                self.open_project(&p);
            }
        });
    }
}

// One of the start page's two lists: its title with a button at the right, and its rows.
fn start_list(ui: &mut Ui, area: Rect, title: &str, button: impl FnOnce(&mut Ui), rows: impl FnOnce(&mut Ui)) {
    let mut ui = ui.new_child(egui::UiBuilder::new().id_salt(title).max_rect(area));
    widgets::bar(&mut ui, 28.0, (12.0, 12.0), |ui| ui.label(RichText::new(title).font(theme::semibold(13.0))), button);
    ui.add_space(4.0);
    egui::ScrollArea::vertical().auto_shrink(false).show(&mut ui, rows);
}

pub fn start_note(ui: &mut Ui, text: &str) {
    egui::Frame::new().inner_margin(egui::Margin::symmetric(12, 8)).show(ui, |ui| ui.add(egui::Label::new(widgets::small(text)).wrap()));
}

// `hint`: the key that opens it.
pub fn start_row(ui: &mut Ui, name: &str, place: &str, hint: &str) -> egui::Response {
    let c = theme::c();
    let (row, r) = ui.allocate_exact_size(vec2(ui.available_width(), 56.0), Sense::click());
    r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, format!("Open {name}")));
    if r.hovered() || r.has_focus() {
        ui.painter().rect_filled(row, 6.0, c.hover);
    }
    let paint = ui.painter().with_clip_rect(row.shrink2(vec2(12.0, 0.0)).intersect(ui.clip_rect()));
    let key = paint.text(row.right_top() + vec2(-12.0, 19.0), Align2::RIGHT_CENTER, hint, theme::ui(12.0), c.tx3);
    let (big, small) = (theme::semibold(13.0), theme::mono(12.0));
    let width = row.width() - 24.0;
    paint.text(row.left_top() + vec2(12.0, 19.0), Align2::LEFT_CENTER, widgets::elided(ui, name, &big, width - key.width() - 8.0), big, c.tx);
    paint.text(row.left_top() + vec2(12.0, 38.0), Align2::LEFT_CENTER, widgets::elided(ui, place, &small, width), small, c.tx2);
    r.on_hover_cursor(egui::CursorIcon::PointingHand)
}

// Another MPSDE, on its own: it goes on when this one is closed. Without a project it shows the start
// page.
pub fn new_window(project: Option<&Path>) -> Result<(), String> {
    start_alone(&std::env::current_exe().map_err(|e| e.to_string())?, project)
}

fn start_alone(exe: &Path, project: Option<&Path>) -> Result<(), String> {
    use std::process::{Command, Stdio};
    let mut c = Command::new(exe);
    c.args(project);
    c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut c, 0);
    let mut child = c.spawn().map_err(|e| e.to_string())?;
    std::thread::spawn(move || child.wait());
    Ok(())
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
        self.take_opened();
        // mods keep the colors their script asked for, so they run again in the new theme
        if theme::sync(ctx)
            && let Some(app) = &mut self.app
        {
            app.mods_run_now();
        }
        if let Some(app) = &mut self.app {
            app.poll();
        }
        self.watch_closing();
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
            app.push_typing();
            app.keep_typing(true);
            app.disconnect();
            // what was changed here a moment ago still goes to the server, if that is quick
            let start = Instant::now();
            let patience = Duration::from_secs(if self.leaving.as_ref().is_some_and(|l| l.now) { 0 } else { 4 });
            while (app.has_unsent() || app.remote.as_ref().is_some_and(|r| r.store.has_unsent())) && start.elapsed() < patience {
                app.poll_live();
                std::thread::sleep(Duration::from_millis(20));
            }
            app.keep_typing(true);
        }
        // the folder it was built in goes now
        self.app = None;
    }
}

impl Gui {
    // The window around one project, without the user's settings and without the MCP socket.
    #[cfg(test)]
    pub fn bare(ctx: egui::Context, app: App) -> Gui {
        let mut g = Gui { ctx, settings: Settings::default(), servers: Servers::default(), looks: Looks::new(false), certificate: None, opening: None, branches: Branches::default(), build_in: std::env::temp_dir(), keep_in: None, leaving: None, app: Some(app), page: Page::default(), menu: None, refocus: None, terminal: None, keys: Matcher::default(), table: Vec::new(), error: None, bridge: None };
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
        if let Some(p) = dialog::picked(&self.ctx, open_id()) {
            self.open_project(&p);
        }
        if let Some(p) = dialog::picked(&self.ctx, new_id()) {
            self.new_project(p);
        }
        self.handle_keys(ui);
        match &mut self.app {
            Some(app) => app.draw(ui),
            None => self.start_page(ui),
        }
        self.settings_window(ui);
        self.poll_opening();
        self.remote_windows(ui);
        self.branch_windows(ui);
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
                Request::Close => {
                    if self.may_leave(Leave::Close) {
                        self.leave_project();
                        self.set_title();
                    }
                }
                Request::Branch(a) => self.branch_asked(a),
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

#[cfg(test)]
pub mod tests {
    use super::*;

    fn frame(g: &mut Gui) {
        let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1500.0, 950.0))), focused: true, ..Default::default() };
        g.ctx.clone().run_ui(input, |ui| g.show(ui)).drop_without_applying_deltas();
    }

    #[test]
    fn what_the_file_dialogs_return_is_used_by_a_later_frame() {
        let dir = std::env::temp_dir().canonicalize().unwrap().join(format!("mpsde-dialogs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let first = dir.join("first.mpsde");
        ProjectFile::new("first").save(&first).unwrap();
        let ctx = egui::Context::default();
        theme::install(&ctx);
        theme::sync(&ctx);
        let app = App::new(Config::load(&first).unwrap(), ctx.clone());
        let mut g = Gui::bare(ctx.clone(), app);
        frame(&mut g);
        // New project: the file is made, opened and shown in Settings
        dialog::choose(&ctx, new_id(), dir.join("second.txt"));
        frame(&mut g);
        let second = dir.join("second.mpsde");
        assert!(second.is_file() && g.error.is_none(), "{:?}", g.error);
        assert_eq!((g.app.as_ref().unwrap().cfg.name.as_str(), g.page.open), ("second", true));
        // Browse in Settings: into its own field only, relative to the project
        frame(&mut g);
        dialog::choose(&ctx, crate::settings_page::browse_id("elf", &dir), dir.join("build/app.elf"));
        frame(&mut g);
        let b = &g.page.draft.as_ref().unwrap().build;
        assert_eq!((b.elf.as_str(), b.source_root.as_str(), &b.image), ("build/app.elf", ProjectFile::new("").build.source_root.as_str(), &None));
        // Open project, and each choice counts once
        dialog::choose(&ctx, open_id(), first);
        frame(&mut g);
        assert_eq!(g.app.as_ref().unwrap().cfg.name, "first");
        assert!(dialog::picked(&ctx, open_id()).is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }

    // One frame, and the texts in it.
    pub fn draw(g: &mut Gui, events: Vec<egui::Event>) -> Vec<(String, Rect)> {
        fn walk(s: &egui::Shape, out: &mut Vec<(String, Rect)>) {
            match s {
                egui::Shape::Vec(v) => v.iter().for_each(|s| walk(s, out)),
                egui::Shape::Text(t) => out.push((t.galley.text().to_string(), t.visual_bounding_rect())),
                _ => {}
            }
        }
        let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1500.0, 1600.0))), focused: true, events, ..Default::default() };
        let out = g.ctx.clone().run_ui(input, |ui| g.show(ui));
        let mut texts = Vec::new();
        out.shapes.iter().for_each(|s| walk(&s.shape, &mut texts));
        out.drop_without_applying_deltas();
        texts
    }

    // The first text that starts like this.
    pub fn click(g: &mut Gui, text: &str) {
        let texts = draw(g, vec![]);
        let r = texts.iter().find(|(t, _)| t.starts_with(text)).unwrap_or_else(|| panic!("no `{text}`: {texts:?}")).1;
        let pos = pos2(r.left() + 5.0, r.center().y);
        draw(g, vec![egui::Event::PointerMoved(pos)]);
        for pressed in [true, false] {
            draw(g, vec![egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE }]);
        }
    }

    #[test]
    fn the_start_page_opens_the_last_project_with_enter() {
        let dir = std::env::temp_dir().canonicalize().unwrap().join(format!("mpsde-start-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let [last, before, gone] = ["last", "before", "gone"].map(|n| dir.join(n).with_extension("mpsde"));
        ProjectFile::new("last").save(&last).unwrap();
        ProjectFile::new("before").save(&before).unwrap();
        let ctx = egui::Context::default();
        theme::install(&ctx);
        theme::sync(&ctx);
        let mut g = Gui::bare(ctx.clone(), App::new(Config::load(&last).unwrap(), ctx.clone()));
        g.app = None;
        g.settings.recent = vec![gone.clone(), last.clone(), before.clone()];
        // nothing opens on its own
        g.start(None);
        let texts = draw(&mut g, vec![]);
        let at = |t: &str| texts.iter().find(|(s, _)| s == t).unwrap_or_else(|| panic!("no `{t}`: {texts:?}")).1;
        assert!(g.app.is_none() && at("last").top() < at("before").top() && at("Local").right() < at("Remote").left());
        assert!((at("Enter").center().y - at("last").center().y).abs() < 2.0 && at("Add server…").left() > at("Remote").right());
        assert!(!texts.iter().any(|(t, _)| t == "gone"));
        let enter = || [true, false].map(|pressed| egui::Event::Key { key: egui::Key::Enter, physical_key: None, pressed, repeat: false, modifiers: egui::Modifiers::NONE }).to_vec();
        // the keyboard belongs to the Settings window while that is open
        g.page.open = true;
        draw(&mut g, enter());
        assert!(g.app.is_none());
        g.page.open = false;
        draw(&mut g, enter());
        assert_eq!(g.app.as_ref().unwrap().cfg.name, "last");
        // a click opens the other one, which is the last one from then on
        g.app = None;
        click(&mut g, "before");
        assert_eq!((g.app.as_ref().unwrap().cfg.name.as_str(), &g.settings.recent[0]), ("before", &before));
        // the command line opens at once, or says why not
        g.app = None;
        g.start(Some(last));
        assert_eq!(g.app.take().unwrap().cfg.name, "last");
        g.start(Some(gone));
        assert!(g.app.is_none() && draw(&mut g, vec![]).iter().any(|(t, _)| t.contains("gone.mpsde: ")));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_file_from_finder_opens_without_disturbing_the_open_project() {
        let dir = std::env::temp_dir().canonicalize().unwrap().join(format!("mpsde-finder-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("moj č projekt")).unwrap();
        let [a, b, wrong, gone] = ["moj č projekt/a.mpsde", "b.mpsde", "wrong.mpsde", "gone.mpsde"].map(|n| dir.join(n));
        ProjectFile::new("a").save(&a).unwrap();
        ProjectFile::new("b").save(&b).unwrap();
        std::fs::write(&wrong, "not a project").unwrap();
        let ctx = egui::Context::default();
        theme::install(&ctx);
        theme::sync(&ctx);
        let mut g = Gui::bare(ctx.clone(), App::new(Config::load(&b).unwrap(), ctx));
        g.app = None;
        // the windows that were started, and whether this one came to the front
        let open = |g: &mut Gui, files: &[&PathBuf]| {
            let started = std::cell::RefCell::new(Vec::new());
            g.open_files(files.iter().map(|p| p.to_path_buf()).collect(), |p| {
                started.borrow_mut().push(p.to_path_buf());
                Ok(())
            });
            let mut out = g.ctx.clone().run_ui(egui::RawInput::default(), |_| {});
            let front = out.viewport_output.values_mut().flat_map(|v| std::mem::take(&mut v.commands)).any(|c| c == egui::ViewportCommand::Focus);
            out.drop_without_applying_deltas();
            (started.into_inner(), front)
        };
        let here = (Vec::new(), true);
        // the start page, also of an MPSDE that this file started: a project opens there, and what is
        // no project is said there
        for p in [&wrong, &gone] {
            assert_eq!(open(&mut g, &[p]), here);
            assert!(g.app.is_none() && g.error.take().unwrap().contains(p.to_str().unwrap()));
        }
        assert_eq!(open(&mut g, &[&a]), here);
        assert_eq!((&g.app.as_ref().unwrap().cfg.path, &g.settings.recent), (&a, &vec![a.clone()]));
        // the same project, however its path is written: only to the front, with what was typed
        g.app.as_mut().unwrap().commit_text = "typed".into();
        assert_eq!(open(&mut g, &[&dir.join("moj č projekt/../moj č projekt/a.mpsde")]), here);
        // another one: a window of its own, which comes to the front itself
        assert_eq!(open(&mut g, &[&b]), (vec![b.clone()], false));
        // no project: said here, and no window for it
        for p in [&wrong, &gone] {
            assert_eq!(open(&mut g, &[p]), here);
            let m = g.app.as_mut().unwrap().message.take().unwrap();
            assert!(m.title == "Project not opened" && m.text.contains(p.to_str().unwrap()));
        }
        let app = g.app.as_ref().unwrap();
        assert!(app.cfg.path == a && app.commit_text == "typed" && app.message.is_none() && g.settings.recent == [a.clone()]);
        // several at once on the start page: the first one opens there
        g.app = None;
        assert_eq!(open(&mut g, &[&b, &a]), (vec![a], true));
        assert_eq!(g.app.as_ref().unwrap().cfg.path, b);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn servers_are_added_edited_and_removed_and_no_pat_is_drawn() {
        use crate::remote::servers::tests::{PAT, sample, server};
        let (dir, servers) = sample("window");
        let ctx = egui::Context::default();
        theme::install(&ctx);
        theme::sync(&ctx);
        std::fs::create_dir_all(&dir).unwrap();
        let project = dir.join("t.mpsde");
        ProjectFile::new("t").save(&project).unwrap();
        let mut g = Gui::bare(ctx.clone(), App::new(Config::load(&project).unwrap(), ctx));
        let app = g.app.take();
        g.servers = servers;
        let shows = |g: &mut Gui, text: &str| {
            let texts = draw(g, vec![]);
            assert!(!texts.iter().any(|(t, _)| t.contains("S3cret")), "{texts:?}");
            texts.iter().any(|(t, _)| t.contains(text))
        };
        let typed = |g: &mut Gui, field: &str, text: &str| {
            click(g, field);
            draw(g, vec![egui::Event::Text(text.into())]);
        };
        assert!(shows(&mut g, "No server is added yet"));
        click(&mut g, "Add server…");
        assert!(g.page.open && shows(&mut g, "Fingerprint"));
        // nothing is saved while something is wrong
        typed(&mut g, "10.0.0.5 or", "fw..example");
        typed(&mut g, "mpsde_pat_…", PAT);
        click(&mut g, "Save");
        assert!(shows(&mut g, "not an IPv4 address or a DNS name") && shows(&mut g, "•••") && g.servers.list.is_empty());
        click(&mut g, "Cancel");
        g.page.open = false;
        click(&mut g, "Add server…");
        typed(&mut g, "10.0.0.5 or", "fw.example");
        typed(&mut g, "mpsde_pat_…", PAT);
        click(&mut g, "Save");
        assert_eq!(g.servers.list, [server("fw.example:8420", PAT)]);
        // changed, and the PAT stays when none is typed (the start page behind it has the address too)
        g.app = app;
        click(&mut g, "Edit");
        typed(&mut g, "fw.example:8420", "x");
        click(&mut g, "Save");
        assert!(g.servers.list[0].address.to_string() != "fw.example:8420" && g.servers.list[0].pat == server("a", PAT).pat);
        let address = g.servers.list[0].address.to_string();
        g.page.open = false;
        g.app = None;
        assert!(shows(&mut g, &address));
        // Remove asks once more
        click(&mut g, &address);
        click(&mut g, "Remove");
        assert!(g.servers.list.len() == 1 && shows(&mut g, "Remove it?"));
        click(&mut g, "Keep");
        click(&mut g, "Remove");
        // the question starts with the same word: the button is the last one
        assert!(shows(&mut g, "Remove it?"));
        let r = draw(&mut g, vec![]).into_iter().rfind(|(t, _)| t == "Remove").unwrap().1;
        for pressed in [true, false] {
            draw(&mut g, vec![egui::Event::PointerMoved(r.center()), egui::Event::PointerButton { pos: r.center(), button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE }]);
        }
        assert!(g.servers.list.is_empty() && !std::fs::read_to_string(g.servers.file.as_ref().unwrap()).unwrap().contains("S3cret"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    // Draws until this text is there.
    fn wait_for(g: &mut Gui, text: &str) {
        let t = std::time::Instant::now();
        while !draw(g, vec![]).iter().any(|(s, _)| s.contains(text)) {
            assert!(t.elapsed().as_secs() < 10, "no `{text}`: {:?}", draw(g, vec![]));
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn the_start_page_shows_what_each_server_says() {
        use crate::remote::fake::{Fake, error};
        use crate::remote::servers::tests::sample;
        use crate::remote::team::Team;
        let (dir, mut servers) = sample("looks");
        let team = Team::new("maintainer", &[]);
        let mut slow = Team::new("admin", &[]);
        slow.state().slow = Duration::from_secs(60);
        let old = Fake::start(&team.cert, false, |_, s| std::io::Write::write_all(s, &error(400, "client_too_old", Default::default())).unwrap());
        // not confirmed yet, and one whose PAT is no longer good
        servers.put(None, Server { fingerprint: None, ..team.server() }).unwrap();
        servers.put(None, slow.server()).unwrap();
        servers.put(None, old.server(Some(&team.cert))).unwrap();
        let ctx = egui::Context::default();
        theme::install(&ctx);
        theme::sync(&ctx);
        std::fs::create_dir_all(&dir).unwrap();
        let project = dir.join("t.mpsde");
        ProjectFile::new("t").save(&project).unwrap();
        let mut g = Gui::bare(ctx.clone(), App::new(Config::load(&project).unwrap(), ctx));
        g.app = None;
        (g.servers, g.looks.on) = (servers, true);
        // the slow one holds up nobody
        wait_for(&mut g, "needs a newer MPSDE");
        wait_for(&mut g, "is not confirmed yet");
        assert!(draw(&mut g, vec![]).iter().any(|(t, _)| t == "Asking the server…"));
        // cancelled, nothing is remembered; confirmed, only this one counts from then on
        let shown = team.cert.fingerprint().to_string();
        click(&mut g, "Look at the certificate");
        assert!(draw(&mut g, vec![]).iter().any(|(t, _)| *t == shown[..47]));
        click(&mut g, "Cancel");
        assert!(g.certificate.is_none() && g.servers.list[0].fingerprint.is_none());
        click(&mut g, "Look at the certificate");
        click(&mut g, "It is the same");
        assert_eq!(g.servers.list[0].fingerprint, Some(team.cert.fingerprint()));
        wait_for(&mut g, "Motor control");
        wait_for(&mut g, "Maintainer");
        // the PAT is revoked: seen when it is asked again
        team.state().instead.push(("/me".into(), error(401, "unauthorized", Default::default())));
        let first = g.servers.list[0].clone();
        g.looks.ask(&g.ctx, &first);
        wait_for(&mut g, "does not accept this PAT");
        // Settings say it too, and nothing shows a PAT
        click(&mut g, &first.address.to_string());
        wait_for(&mut g, "Servers with projects your team shares");
        assert!(!draw(&mut g, vec![]).iter().any(|(t, _)| t.contains("S3cret")));
        slow.fake.port = 0;
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_new_window_is_a_process_of_its_own() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().canonicalize().unwrap().join(format!("mpsde-second-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (exe, out) = (dir.join("mpsde"), dir.join("out"));
        // only the project as argument, and the leader of its own process group: Ctrl+C in a terminal ends only the first
        std::fs::write(&exe, format!("#!/bin/sh\necho $# $$ $(ps -o pgid= -p $$) \"$1\" > '{0}.part'\nmv '{0}.part' '{0}'\n", out.display())).unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        for project in [None, Some(Path::new("/p/moj č projekt.mpsde"))] {
            start_alone(&exe, project).unwrap();
            let t = std::time::Instant::now();
            while !out.exists() {
                assert!(t.elapsed().as_secs() < 10);
                std::thread::sleep(Duration::from_millis(10));
            }
            let text = std::fs::read_to_string(&out).unwrap();
            std::fs::remove_file(&out).unwrap();
            let [args, pid, group, path] = text.trim_end_matches('\n').splitn(4, ' ').collect::<Vec<_>>()[..] else { panic!("{text}") };
            assert!(args == project.iter().len().to_string() && pid == group && Path::new(path) == project.unwrap_or(Path::new("")), "{text}");
        }
        assert!(start_alone(&dir.join("gone"), None).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_build_command_follows_the_chip_until_it_is_edited() {
        let dir = std::env::temp_dir().canonicalize().unwrap().join(format!("mpsde-autobuild-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.mpsde");
        // a compiler and a pack that are always there
        let mut file = ProjectFile::new("t");
        file.paths.toolchain_bin = Some("xc8/bin".into());
        file.paths.toolchain_prefix = Some("xc8".into());
        file.paths.pack = Some("pack".into());
        file.save(&path).unwrap();
        let ctx = egui::Context::default();
        theme::install(&ctx);
        theme::sync(&ctx);
        let mut g = Gui::bare(ctx.clone(), App::new(Config::load(&path).unwrap(), ctx));
        g.page.open = true;
        g.page.tab = crate::settings_page::Tab::Project;
        fn draw(g: &mut Gui, events: Vec<egui::Event>) -> Vec<(String, Rect)> {
            fn walk(s: &egui::Shape, out: &mut Vec<(String, Rect)>) {
                match s {
                    egui::Shape::Vec(v) => v.iter().for_each(|s| walk(s, out)),
                    egui::Shape::Text(t) => out.push((t.galley.text().to_string(), t.visual_bounding_rect())),
                    _ => {}
                }
            }
            let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1500.0, 1600.0))), focused: true, events, ..Default::default() };
            let out = g.ctx.clone().run_ui(input, |ui| g.show(ui));
            let mut texts = Vec::new();
            out.shapes.iter().for_each(|s| walk(&s.shape, &mut texts));
            out.drop_without_applying_deltas();
            texts
        }
        fn click(g: &mut Gui, text: &str) {
            let texts = draw(g, vec![]);
            let r = texts.iter().find(|(t, _)| t.starts_with(text)).unwrap_or_else(|| panic!("no `{text}`: {texts:?}")).1;
            let pos = pos2(r.left() + 5.0, r.center().y);
            draw(g, vec![egui::Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                draw(g, vec![egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE }]);
            }
        }
        let shows = |g: &mut Gui, text: &str| draw(g, vec![]).iter().any(|(t, _)| t.contains(text));
        draw(&mut g, vec![]);
        assert!(shows(&mut g, "Filled in when you enter the chip") && !shows(&mut g, "minimal build"));
        // the chip as typed, before Save
        g.page.draft.as_mut().unwrap().pic = "PIC16F18877".into();
        assert!(shows(&mut g, "bin/xc8-cc -mcpu=16F18877") && shows(&mut g, "build/app.elf"));
        // the note fits on the 780 wide page
        let note = draw(&mut g, vec![]).into_iter().find(|(t, _)| t.starts_with("XC8, from the chip")).unwrap().1;
        assert!(note.right() < 1116.0 && note.height() < 20.0, "{note:?}");
        g.page.draft.as_mut().unwrap().pic = "PIC18F47Q10".into();
        assert!(shows(&mut g, "-mcpu=18F47Q10") && !shows(&mut g, "16F18877"));
        // the file stays without a command, so the next chip gets its own too
        click(&mut g, "Save");
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("PIC18F47Q10") && text.contains("command = \"\"") && text.contains("elf = \"\""), "{text}");
        let cfg = &g.app.as_ref().unwrap().cfg;
        assert!(cfg.build.command.contains("-mcpu=18F47Q10") && cfg.build.builds_first() && cfg.elf == dir.join("build/app.elf"));
        assert_eq!(cfg.build.clean_command().as_deref(), Some("rm -f build/app.elf"));
        // edited: the project's own from now on, with the same ELF
        click(&mut g, "mkdir -p build");
        draw(&mut g, vec![egui::Event::Text("X".into())]);
        let b = g.page.draft.as_ref().unwrap().build.clone();
        assert!(b.command.contains('X') && b.command.contains("-mcpu=18F47Q10") && b.elf == "build/app.elf", "{b:?}");
        g.page.draft.as_mut().unwrap().pic = "PIC16F18877".into();
        assert!(shows(&mut g, "-mcpu=18F47Q10"));
        click(&mut g, "Use the automatic command");
        assert!(g.page.draft.as_ref().unwrap().build.is_automatic() && shows(&mut g, "-mcpu=16F18877"));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
