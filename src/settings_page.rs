// The settings page: the theme and keyboard shortcuts, the open project's .mpsde file, and the servers.

use crate::app::App;
use crate::dialog;
use crate::egui::{self, Align, Frame, Key, Layout, Margin, Rect, RichText, Sense, Stroke as Line, Ui, pos2, vec2};
use crate::gui::{Gui, short_home};
use crate::icons::{self, Icon};
use crate::project::{self, Build, Config, DebugWith, ProjectFile, Syslog, TOOLS, VOLTAGE_RANGE};
use crate::remote::servers::{Fingerprint, Pat, Server, Servers};
use crate::settings::{self, Action, Stroke};
use crate::theme::{self, Appearance};
use crate::widgets::{self, Btn, Tab as PageTab};
use std::collections::HashMap;
use std::path::Path;
use std::time::{Duration, Instant};

#[derive(Default, Clone, Copy, PartialEq)]
pub enum Tab {
    #[default]
    General,
    Project,
    Servers,
}

#[derive(Default)]
pub struct Page {
    pub open: bool,
    pub tab: Tab,
    // the project file being edited; None = not started (or saved)
    pub draft: Option<ProjectFile>,
    // of a remote project: the file the draft was made from, and the server's revision of it
    base: Option<(ProjectFile, u64)>,
    recording: Option<Recording>,
    texts: HashMap<Action, String>,
    message: Option<String>,
    new_option: (String, String),
    server: Option<ServerForm>,
    // the server whose Remove was pressed: asked once more
    removing: Option<Server>,
    // why it was not removed
    not_removed: Option<String>,
}

// A server being added or changed.
struct ServerForm {
    old: Option<Server>,
    address: String,
    // only what is typed now: the saved PAT is not shown again
    pat: String,
    fingerprint: String,
    message: Option<String>,
}

impl ServerForm {
    fn read(&self) -> Result<Server, String> {
        let fingerprint = Some(self.fingerprint.clone()).filter(|f| !f.trim().is_empty()).map(Fingerprint::try_from).transpose()?;
        let pat = match &self.old {
            Some(o) if self.pat.trim().is_empty() => o.pat.clone(),
            _ => Pat::try_from(self.pat.clone())?,
        };
        let projects = self.old.as_ref().map(|o| o.projects.clone()).unwrap_or_default();
        let address = self.address.parse()?;
        // what was let run for one server is not for another
        let approved = self.old.as_ref().filter(|o| o.address == address).map(|o| o.approved.clone()).unwrap_or_default();
        Ok(Server { address, pat, fingerprint, projects, approved })
    }
}

struct Recording {
    action: Action,
    strokes: Vec<Stroke>,
    last: Instant,
}

impl Page {
    // The shortcut fields show the settings again, except for a text that is no shortcut yet.
    pub fn settings_changed(&mut self) {
        self.texts.retain(|_, t| settings::parse(t).is_err());
    }

    pub fn recording(&self) -> bool {
        self.recording.is_some()
    }

    // While a shortcut is being recorded every key press goes here. Esc first cancels.
    pub fn record(&mut self, s: Stroke) -> bool {
        let Some(r) = &mut self.recording else { return false };
        if r.strokes.is_empty() && s.key == Key::Escape && !s.cmd && !s.shift && !s.alt && !s.ctrl {
            self.recording = None;
        } else {
            r.strokes.push(s);
            r.last = Instant::now();
        }
        true
    }
}

const WIDTH: f32 = 780.0;
const SIDE: f32 = 24.0;
const LABEL_W: f32 = 132.0;

impl Gui {
    pub fn settings_window(&mut self, ui: &mut Ui) {
        if !self.page.open {
            self.page.recording = None;
            // a typed PAT does not wait here
            self.page.server = None;
            self.page.removing = None;
            return;
        }
        let c = theme::c();
        let screen = ui.ctx().content_rect();
        let height = (screen.height() - 80.0).min(860.0);
        egui::Window::new("Settings")
            .title_bar(false)
            .resizable(false)
            .collapsible(false)
            .fixed_size([WIDTH, height])
            .default_pos(screen.center() - vec2(WIDTH, height) / 2.0)
            .frame(Frame::new().fill(c.panel).stroke(Line::new(1.0, c.line2)).corner_radius(10.0).shadow(ui.visuals().window_shadow))
            .show(ui.ctx(), |ui| {
                ui.set_min_size(vec2(WIDTH, height));
                ui.spacing_mut().item_spacing.y = 0.0;
                let mut close = false;
                widgets::bar(
                    ui,
                    52.0,
                    (SIDE, 12.0),
                    |ui| {
                        ui.label(RichText::new("Settings").font(theme::semibold(15.0)));
                        ui.add_space(12.0);
                        let tabs = [PageTab::new(Tab::General, "General"), PageTab::new(Tab::Project, "Project"), PageTab::new(Tab::Servers, "Servers")];
                        widgets::tabs(ui, "settings-tabs", &mut self.page.tab, &tabs, 52.0);
                    },
                    |ui| close = Btn::icon_only(Icon::Close, "Close settings").quiet().show(ui).clicked(),
                );
                widgets::hline(ui);
                match self.page.tab {
                    Tab::General => self.general_tab(ui),
                    Tab::Project => self.project_tab(ui),
                    Tab::Servers => self.servers_tab(ui),
                }
                if close {
                    self.page.open = false;
                }
            });
    }

    fn general_tab(&mut self, ui: &mut Ui) {
        // a recording ends 1 s after the last key, or after the second key of a chord
        if let Some(r) = &self.page.recording
            && !r.strokes.is_empty()
            && (r.last.elapsed() > Duration::from_secs(1) || r.strokes.len() >= 2)
        {
            let text = settings::format(&r.strokes);
            let a = r.action;
            self.page.recording = None;
            self.apply_keys(a, &text);
        }
        egui::ScrollArea::vertical().id_salt("general").auto_shrink(false).show(ui, |ui| {
            Frame::new().inner_margin(Margin::same(SIDE as i8)).show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                self.appearance(ui);
                ui.add_space(28.0);
                self.shortcuts(ui);
            });
        });
    }

    fn appearance(&mut self, ui: &mut Ui) {
        title(ui, "Appearance");
        ui.add_space(12.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 12.0;
            let (dark, light) = (&theme::DARK, &theme::LIGHT);
            for (a, name, l, r) in [(Appearance::System, "Same as system", light, dark), (Appearance::Light, "Light", light, light), (Appearance::Dark, "Dark", dark, dark)] {
                if widgets::theme_card(ui, name, l, r, self.settings.appearance == a).clicked()
                    && let Err(e) = self.change_settings(|s| s.appearance = a)
                {
                    self.page.message = Some(e);
                }
            }
        });
    }

    fn shortcuts(&mut self, ui: &mut Ui) {
        let c = theme::c();
        title(ui, "Shortcuts");
        ui.add_space(6.0);
        ui.label(RichText::new("Record a key, or type it: Cmd+B, Shift+F5, or two keys in a row such as Cmd+K O.").color(c.tx2)).on_hover_text("The second key works with or without Cmd held. Empty: no shortcut.");
        ui.add_space(6.0);
        let table = self.settings.table();
        let mut apply = None;
        for (i, a) in Action::ALL.into_iter().enumerate() {
            if i > 0 {
                widgets::hline(ui);
            }
            let recording = self.page.recording.as_ref().filter(|r| r.action == a).map(|r| settings::symbols(&r.strokes));
            let mut record = false;
            let left = |ui: &mut Ui| {
                // fixed columns: the name, the keys, what they mean
                let row = ui.max_rect();
                let (name, more) = if a == Action::Debug { ("Debug", " build, program, run") } else { (a.label(), "") };
                ui.painter().text(row.left_center(), egui::Align2::LEFT_CENTER, name, theme::ui(13.0), c.tx);
                if !more.is_empty() {
                    let x = row.left() + widgets::text_w(ui, name, &theme::ui(13.0)) + 4.0;
                    ui.painter().text(pos2(x, row.center().y), egui::Align2::LEFT_CENTER, more, theme::ui(13.0), c.tx3);
                }
                ui.add_space(270.0);
                if let Some(keys) = &recording {
                    let (r, _) = ui.allocate_exact_size(vec2(160.0, 28.0), Sense::hover());
                    ui.painter().rect(r, 6.0, c.field, Line::new(2.0, c.blue), egui::StrokeKind::Inside);
                    let t = if keys.is_empty() { "Press keys…".to_string() } else { format!("{keys} …") };
                    ui.painter().text(r.left_center() + vec2(9.0, 0.0), egui::Align2::LEFT_CENTER, t, theme::mono(12.0), if keys.is_empty() { c.tx3 } else { c.tx });
                    ui.add_space(8.0);
                    ui.label(widgets::small("Esc cancels"));
                    return;
                }
                let text = self.page.texts.entry(a).or_insert_with(|| self.settings.keys_text(a));
                let r = ui.add(widgets::mono_field(text, "None", 160.0).id_salt(("keys", a.id())));
                // only what was typed: another window may have changed the shortcut meanwhile
                if r.lost_focus() && *text != self.settings.keys_text(a) {
                    apply = Some((a, text.clone()));
                }
                ui.add_space(8.0);
                match settings::parse(text) {
                    Err(e) => {
                        widgets::warning(ui, &e);
                    }
                    Ok(s) if s.is_empty() => {}
                    Ok(s) => match table.iter().find(|(b, t)| *b != a && (t.starts_with(&s) || s.starts_with(t))) {
                        Some((b, _)) => {
                            widgets::warning(ui, &format!("Also {}", b.label()));
                        }
                        None => {
                            ui.label(widgets::small(settings::symbols(&s)));
                        }
                    },
                }
            };
            let changed = self.settings.keys_text(a) != a.default_keys();
            let mut default = false;
            widgets::bar(ui, 38.0, (0.0, 0.0), left, |ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                record = Btn::new(if recording.is_some() { "Cancel" } else { "Record" }).small().show(ui).clicked();
                if changed && recording.is_none() {
                    let keys = if a.default_keys().is_empty() { "none" } else { a.default_keys() };
                    default = Btn::new("Use default").small().quiet().show(ui).on_hover_text(keys).clicked();
                }
            });
            if record {
                self.page.recording = if recording.is_some() { None } else { Some(Recording { action: a, strokes: Vec::new(), last: Instant::now() }) };
            }
            if default {
                apply = Some((a, a.default_keys().to_string()));
            }
        }
        if let Some((a, text)) = apply {
            self.apply_keys(a, &text);
        }
        if let Some(f) = &self.settings.file {
            ui.add_space(8.0);
            ui.label(RichText::new(short_home(f)).font(theme::mono(12.0)).color(c.tx3)).on_hover_text("These settings are saved here");
        }
    }

    fn apply_keys(&mut self, a: Action, text: &str) {
        match settings::parse(text) {
            Ok(s) => {
                let text = settings::format(&s);
                if let Err(e) = self.change_settings(|s| s.set_keys(a, &text)) {
                    self.page.message = Some(e);
                }
                self.page.texts.insert(a, text);
            }
            Err(_) => {
                self.page.texts.insert(a, text.to_string());
            }
        }
    }

    // The form for a new server, or for one in the list.
    pub fn edit_server(&mut self, old: Option<&Server>) {
        // the field's undo has what was typed there before
        egui::text_edit::TextEditState::default().store(&self.ctx, pat_id());
        self.page.removing = None;
        self.page.not_removed = None;
        self.page.server = Some(ServerForm {
            address: old.map_or(String::new(), |s| s.address.to_string()),
            pat: String::new(),
            fingerprint: old.and_then(|s| s.fingerprint.clone()).map_or(String::new(), String::from),
            old: old.cloned(),
            message: None,
        });
    }

    fn servers_tab(&mut self, ui: &mut Ui) {
        let c = theme::c();
        self.servers.refresh();
        self.looks.follow(&self.ctx, &self.servers.list);
        egui::ScrollArea::vertical().id_salt("servers").auto_shrink(false).show(ui, |ui| {
            Frame::new().inner_margin(Margin::same(SIDE as i8)).show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                let mut add = false;
                let changing = self.page.server.is_some();
                widgets::bar(ui, 28.0, (0.0, 0.0), |ui| title(ui, "Servers"), |ui| add = Btn::new("Add server…").small().line().enabled(!changing).show(ui).clicked());
                ui.add_space(6.0);
                ui.add(egui::Label::new(RichText::new("Servers with projects your team shares. You get a PAT for each from who runs it. The projects are on the start page.").color(c.tx2)).wrap());
                ui.add_space(10.0);
                if let Some(e) = &self.servers.error {
                    widgets::warning(ui, e);
                    ui.add_space(10.0);
                }
                // a new one, or one that another window has changed or removed meanwhile
                if self.page.server.as_ref().is_some_and(|f| f.old.as_ref().is_none_or(|o| !self.servers.list.contains(o))) {
                    self.server_form(ui);
                }
                let mut edit = None;
                for s in self.servers.list.clone() {
                    if self.page.server.as_ref().is_some_and(|f| f.old.as_ref() == Some(&s)) {
                        self.server_form(ui);
                        continue;
                    }
                    let asked = self.page.removing.as_ref() == Some(&s);
                    let note = match (asked, &s.fingerprint) {
                        (true, _) => "Remove it? Its PAT is then gone from this PC.",
                        (_, Some(_)) => "PAT ••••••••, one certificate only",
                        (_, None) => "PAT ••••••••",
                    };
                    let (mut yes, mut no) = (false, false);
                    widgets::bar(ui, 52.0, (0.0, 0.0), |ui| {
                        ui.vertical(|ui| {
                            ui.add_space(9.0);
                            ui.add(egui::Label::new(RichText::new(s.address.to_string()).font(theme::mono(13.0))).truncate());
                            ui.add_space(3.0);
                            ui.label(widgets::small(note));
                        });
                    }, |ui| {
                        ui.spacing_mut().item_spacing.x = 2.0;
                        yes = Btn::new("Remove").small().quiet().enabled(!changing).show(ui).clicked();
                        no = Btn::new(if asked { "Keep" } else { "Edit" }).small().enabled(!changing).show(ui).clicked();
                    });
                    self.server_state(ui, &s);
                    ui.add_space(10.0);
                    widgets::hline(ui);
                    match (asked, yes, no) {
                        (true, true, _) => {
                            self.page.removing = None;
                            self.page.not_removed = self.servers.remove(&s).err();
                        }
                        (true, _, true) => self.page.removing = None,
                        (false, true, _) => self.page.removing = Some(s),
                        (false, _, true) => edit = Some(s),
                        _ => {}
                    }
                }
                if let Some(e) = &self.page.not_removed {
                    ui.add_space(8.0);
                    widgets::warning(ui, e);
                }
                if let Some(f) = &self.servers.file {
                    ui.add_space(8.0);
                    ui.label(RichText::new(short_home(f)).font(theme::mono(12.0)).color(c.tx3)).on_hover_text("The servers and PATs are saved here, readable only by you");
                }
                if add || edit.is_some() {
                    self.edit_server(edit.as_ref());
                }
            });
        });
    }

    fn server_form(&mut self, ui: &mut Ui) {
        let Some(f) = &mut self.page.server else { return };
        let (mut save, mut cancel) = (false, false);
        let mut enter = |ui: &Ui, r: egui::Response| save |= r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
        row(ui, "Address", |ui| {
            let r = ui.add(widgets::mono_field(&mut f.address, "10.0.0.5 or fw.example.com", 260.0));
            enter(ui, r);
            ui.label(widgets::small(format!("port {} when none is given", crate::remote::servers::PORT)));
        });
        row(ui, "PAT", |ui| {
            let hint = if f.old.is_some() { "••••••••  empty: stays as it is" } else { "mpsde_pat_…" };
            let w = ui.available_width();
            let r = ui.add(widgets::mono_field(&mut f.pat, hint, w).id(pat_id()).password(true)).on_hover_text("The access token you got for this server");
            enter(ui, r);
        });
        row(ui, "Fingerprint", |ui| {
            let w = ui.available_width();
            let r = ui.add(widgets::mono_field(&mut f.fingerprint, "may stay empty", w)).on_hover_text("The SHA-256 of the server's certificate, when it made that itself. No other certificate is accepted then.");
            enter(ui, r);
        });
        if let Some(e) = &f.message {
            row(ui, "", |ui| {
                widgets::warning(ui, e);
            });
        }
        row(ui, "", |ui| {
            save |= Btn::new("Save").ink().show(ui).clicked();
            cancel = Btn::new("Cancel").show(ui).clicked();
        });
        ui.add_space(8.0);
        widgets::hline(ui);
        if save {
            match f.read().and_then(|new| self.servers.put(f.old.as_ref(), new)) {
                Ok(()) => cancel = true,
                Err(e) => f.message = Some(e),
            }
        }
        if cancel {
            self.page.server = None;
            egui::text_edit::TextEditState::default().store(&self.ctx, pat_id());
        }
    }

    fn project_tab(&mut self, ui: &mut Ui) {
        let c = theme::c();
        let Some(app) = &mut self.app else {
            Frame::new().inner_margin(Margin::same(SIDE as i8)).show(ui, |ui| ui.label(RichText::new("Open or create a project first.").color(c.tx2)));
            return;
        };
        let cfg = app.cfg.clone();
        // why the project itself is not changed here, only the paths of this PC
        let locked = app.no_settings();
        let message = &mut self.page.message;
        if let Some(r) = &mut app.remote {
            // somebody saved another one: a draft without changes follows, one with changes stays
            // and the server refuses it
            if self.page.base.as_ref().is_none_or(|(f, rev)| (*rev != r.rev || *f != cfg.file) && self.page.draft.as_ref().is_none_or(|d| d == f || *d == cfg.file)) {
                self.page.draft = None;
                self.page.base = Some((cfg.file.clone(), r.rev));
            }
            match r.saved.take() {
                Some(Ok(())) => {
                    self.page.draft = None;
                    *message = Some("Saved.".into());
                }
                Some(Err(e)) => *message = Some(e),
                None => {}
            }
        }
        let draft = self.page.draft.get_or_insert_with(|| cfg.file.clone());
        let dirty = *draft != cfg.file;
        // a failed save keeps its reason on screen; "Saved." goes once there is something to save again
        let text = match message.as_deref() {
            Some(m) if !dirty || !m.starts_with("Saved") => m.to_string(),
            _ if dirty => "Unsaved changes".into(),
            _ => String::new(),
        };
        let mut saved = false;
        egui::Panel::bottom("settings-save").exact_size(56.0).resizable(false).frame(Frame::new().fill(c.win).corner_radius(egui::CornerRadius { nw: 0, ne: 0, sw: 10, se: 10 })).show(ui, |ui| {
            widgets::bar(
                ui,
                55.0,
                (SIDE, SIDE),
                |ui| {
                    ui.add(egui::Label::new(widgets::small(text)).truncate());
                },
                |ui| {
                    let busy = app.remote.as_ref().is_some_and(|r| r.is_saving());
                    let save = Btn::new("Save").ink().busy(busy).enabled(dirty && !busy).show(ui).clicked();
                    if save && app.remote.is_some() {
                        *message = save_remote(app, &mut self.servers, draft, &cfg, self.page.base.as_ref().map_or(0, |b| b.1)).err();
                    } else if save && app.locked.is_some() {
                        *message = Some(match save_locked(app, &mut self.servers, draft, &cfg) {
                            Ok(()) => {
                                (*draft, saved) = (app.cfg.file.clone(), true);
                                if app.session_outdated() { "Saved. Tool changes start with the next Debug." } else { "Saved." }.into()
                            }
                            Err(e) => e,
                        });
                    } else if save {
                        match draft.save_to(&app.files, &cfg.path) {
                            Ok(()) => {
                                app.set_config(Config::resolve(draft.clone(), &cfg.path));
                                *message = Some(if app.session_outdated() { "Saved. Tool changes start with the next Debug." } else { "Saved." }.into());
                                saved = true;
                            }
                            Err(e) => *message = Some(e),
                        }
                    }
                    if Btn::new("Revert").enabled(dirty).show(ui).clicked() {
                        *draft = cfg.file.clone();
                        self.page.base = app.remote.as_ref().map(|r| (cfg.file.clone(), r.rev));
                        *message = None;
                    }
                },
            );
        });
        egui::CentralPanel::no_frame().show(ui, |ui| {
            egui::ScrollArea::vertical().id_salt("project").auto_shrink(false).show(ui, |ui| {
                Frame::new().inner_margin(Margin { left: SIDE as i8, right: SIDE as i8, top: 10, bottom: 14 }).show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    widgets::bar(
                        ui,
                        28.0,
                        (0.0, 0.0),
                        |ui| {
                            let place = app.remote.as_ref().map_or(short_home(&cfg.path), |r| format!("{} on {}", r.store.name(), r.server.address));
                            ui.add(egui::Label::new(RichText::new(place).font(theme::mono(12.0)).color(c.tx2)).truncate()).on_hover_text("Relative paths below are relative to this file's folder.");
                        },
                        |ui| {
                            if app.remote.is_none() && Btn::new(if cfg!(target_os = "macos") { "Reveal in Finder" } else { "Show folder" }).small().quiet().show(ui).clicked() {
                                crate::files::open_external(cfg.path.as_os_str(), true);
                            }
                        },
                    );
                    if let Some(e) = app.remote.as_ref().and_then(|r| r.wrong.as_deref()) {
                        widgets::warning(ui, e);
                    }
                    if let Some(why) = locked {
                        hint(ui, &format!("{why}. The paths at the end are yours."));
                        ui.add_space(8.0);
                    }
                    project_form(ui, draft, &cfg, &mut self.page.new_option, locked.is_some());
                });
            });
        });
        if saved {
            let name = app.cfg.name.clone();
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Title(format!("MPSDE - {name}")));
        }
    }
}

// The paths of this PC go to servers.toml, all else into the folder.
fn save_locked(app: &mut App, servers: &mut Servers, draft: &ProjectFile, cfg: &Config) -> Result<(), String> {
    let Some(h) = &app.locked else { return Ok(()) };
    if draft.paths != cfg.file.paths {
        let now = keep_paths(servers, &h.server, &h.note.project.slug, draft)?;
        app.server_changed(now);
    }
    if (ProjectFile { paths: cfg.file.paths.clone(), ..draft.clone() }) != cfg.file { app.save_locked_project(draft.clone()) } else { Ok(()) }
}

fn keep_paths(servers: &mut Servers, server: &Server, slug: &str, draft: &ProjectFile) -> Result<Server, String> {
    if crate::remote::session::has_relative(&draft.paths) {
        return Err("Not saved: the paths have to be full ones, from / on.".into());
    }
    servers.keep(server, |s| {
        s.projects.insert(slug.into(), draft.paths.clone());
    })
}

// The paths of this PC go to servers.toml, all else to the server. Its answer comes later.
fn save_remote(app: &mut App, servers: &mut Servers, draft: &ProjectFile, cfg: &Config, base: u64) -> Result<(), String> {
    let Some(r) = &app.remote else { return Ok(()) };
    if draft.paths != cfg.file.paths {
        let now = keep_paths(servers, &r.server, &r.store.goal.project.slug, draft)?;
        app.server_changed(now);
    }
    if (ProjectFile { paths: cfg.file.paths.clone(), ..draft.clone() }) != cfg.file {
        app.save_remote_project(draft.clone(), base);
    }
    Ok(())
}

// `locked`: only the paths of this PC can be changed.
fn project_form(ui: &mut Ui, draft: &mut ProjectFile, cfg: &Config, new_option: &mut (String, String), locked: bool) {
    ui.add_enabled_ui(!locked, |ui| own_form(ui, draft, cfg, new_option));
    let shown = |o: &Option<std::path::PathBuf>| o.as_ref().map_or("not found".to_string(), |p| p.to_string_lossy().into_owned());
    let missing = [("MDB", cfg.mdb.is_none() && cfg.debugger == DebugWith::Mdb), ("the compiler", cfg.toolchain_bin.is_none()), ("the device pack", cfg.pack.is_none())];
    let missing: Vec<&str> = missing.into_iter().filter(|(_, m)| *m).map(|(n, _)| n).collect();
    let note = if missing.is_empty() { "All found".to_string() } else { format!("Not found: {}", missing.join(", ")) };
    fold(ui, "Paths", &note, |ui| {
        hint(ui, "Found automatically when empty.");
        let p = &mut draft.paths;
        opt_field(ui, "MDB", &mut p.mdb, &shown(&cfg.mdb));
        opt_field(ui, "Compiler bin", &mut p.toolchain_bin, &shown(&cfg.toolchain_bin));
        opt_field(ui, "Tool prefix", &mut p.toolchain_prefix, &cfg.toolchain_prefix);
        opt_field(ui, "Device pack", &mut p.pack, &shown(&cfg.pack));
        opt_field(ui, "Device header", &mut p.sfr_header, &shown(&cfg.sfr_header));
        opt_field(ui, "Linker script", &mut p.sfr_linker_script, &shown(&cfg.linker_script()));
        opt_field(ui, "Device EDC", &mut p.device_edc, &shown(&cfg.edc_path()));
    });
}

// What the .mpsde file says.
fn own_form(ui: &mut Ui, draft: &mut ProjectFile, cfg: &Config, new_option: &mut (String, String)) {
    let c = theme::c();
    let icsp = draft.tool.debugger == DebugWith::OpenIcsp;
    section(ui, "Device", false);
    row(ui, "Name", |ui| {
        ui.add(widgets::field(&mut draft.name, &cfg.name, 260.0));
    });
    row(ui, "Chip", |ui| {
        ui.add(widgets::mono_field(&mut draft.pic, "dsPIC33CK1024MP710", 260.0));
        if draft.pic == cfg.file.pic {
            match &cfg.sfr_header {
                Some(h) => {
                    let (r, _) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
                    icons::paint(ui.painter(), r, Icon::Check, c.run);
                    ui.label(widgets::small("Device pack found")).on_hover_text(h.to_string_lossy());
                }
                None if draft.pic.is_empty() => {}
                None => {
                    widgets::warning(ui, "No device pack found for this chip");
                }
            };
        }
    });

    section(ui, "Debug tool", true);
    row(ui, "Debugger", |ui| {
        combo("debugger").selected_text(draft.tool.debugger.label()).show_ui(ui, |ui| {
            for d in DebugWith::ALL {
                ui.selectable_value(&mut draft.tool.debugger, d, d.label());
            }
        });
        if icsp {
            box_state(ui);
        }
    });
    if icsp {
        let pic = draft.pic.trim();
        if let Some(why) = crate::icsp::unsupported(pic).filter(|_| !pic.is_empty()) {
            row(ui, "", |ui| {
                widgets::warning(ui, &why);
            });
        } else if !pic.is_empty() && !crate::icsp::can_debug(pic) {
            row(ui, "", |ui| {
                widgets::warning(ui, "OPEN-ICSP can program this chip, but not debug it. For Debug, choose MDB.");
            });
        }
    } else {
        row(ui, "Tool", |ui| {
            combo("hwtool").selected_text(RichText::new(&draft.tool.hwtool).font(theme::mono(12.0))).show_ui(ui, |ui| {
                for t in TOOLS {
                    ui.selectable_value(&mut draft.tool.hwtool, t.to_string(), RichText::new(t).font(theme::mono(12.0)));
                }
            });
        });
        row(ui, "Power", |ui| {
            ui.checkbox(&mut draft.tool.power_target, "The tool powers the target at");
            ui.add_enabled(draft.tool.power_target, egui::DragValue::new(&mut draft.tool.voltage).range(VOLTAGE_RANGE).speed(0.05).fixed_decimals(2).suffix(" V"));
        });
        if draft.tool.power_target {
            row(ui, "", |ui| {
                widgets::warning(ui, "Only for a board without a supply of its own. Leave it off when the board is powered.");
            });
        }
    }
    let mut support = None;
    row(ui, "Breakpoints", |ui| {
        // filled in from Microchip's files; the fields are for what those do not cover
        let known = if icsp {
            crate::icsp::can_debug(draft.pic.trim()).then_some(crate::icsp::BREAKPOINTS)
        } else if draft.pic == cfg.file.pic && draft.tool.debugger == cfg.file.tool.debugger && draft.tool.hwtool == cfg.file.tool.hwtool {
            cfg.breakpoints()
        } else {
            cfg.mdb.as_deref().and_then(|m| crate::device::breakpoints(m, draft.pic.trim(), draft.tool.hwtool.trim()))
        };
        support = known.and_then(|b| b.software);
        match known {
            None if icsp => {
                ui.label(RichText::new("Not for this chip").color(c.tx2));
            }
            _ if draft.tool.hwtool == "sim" && !icsp => {
                ui.label(RichText::new("No limit in the simulator").color(c.tx2));
            }
            Some(b) if b.total() > 0 => {
                ui.label(format!("{} hardware", b.text())).on_hover_text(if icsp { "The chip has one. More go into flash, with software breakpoints." } else { "From Microchip's files for this chip and debug tool." });
            }
            _ => {
                ui.label(RichText::new("Complex").color(c.tx2));
                count_field(ui, "complex-bps", &mut draft.tool.complex_breakpoints, &known.map_or("?".into(), |b| b.complex.to_string()))
                    .on_hover_text("Microchip's files do not list this chip's breakpoints. Hardware breakpoints that can also watch data: see the datasheet, Debugger Development Support.");
                ui.add_space(8.0);
                ui.label(RichText::new("Simple").color(c.tx2));
                count_field(ui, "simple-bps", &mut draft.tool.simple_breakpoints, "0").on_hover_text("Hardware breakpoints for program addresses only");
            }
        }
    });
    row(ui, "", |ui| {
        ui.checkbox(&mut draft.tool.software_breakpoints, "Software breakpoints");
        ui.label(widgets::small(if support == Some(false) { "this debug tool cannot use them on this chip" } else { "no limit, but each one rewrites a flash page" }));
    });

    section(ui, "Build", true);
    let (automatic, compiler) = automatic(ui, draft, cfg);
    let auto = automatic.as_deref().ok();
    row(ui, "Command", |ui| {
        let w = ui.available_width();
        let mut text = draft.build.with_automatic(auto).command;
        if ui.add(widgets::mono_field(&mut text, "./build.sh debug", w)).on_hover_text("Runs in the project's folder").changed() {
            // an edited automatic command still makes the same ELF
            draft.build = Build { command: text, ..draft.build.with_automatic(auto) };
        }
    });
    row(ui, "", |ui| match &automatic {
        Ok(_) if draft.build.is_automatic() => {
            ui.label(widgets::small(format!("{compiler}, from the chip: builds the .c files next to the project file. You can edit it.")));
        }
        Ok(command) => {
            if Btn::new("Use the automatic command").small().line().show(ui).on_hover_text(command).clicked() {
                draft.build = Build { command: String::new(), elf: String::new(), clean: None, ..draft.build.clone() };
            }
        }
        Err(why) if draft.build.is_automatic() => {
            ui.label(widgets::small(if draft.pic.trim().is_empty() { "Filled in when you enter the chip".into() } else { format!("Not filled in: {why}") }));
        }
        Err(_) => {}
    });
    row(ui, "Clean command", |ui| {
        let found = Build { clean: None, ..draft.build.clone() }.with_automatic(auto).clean_command();
        let mut text = draft.build.clean.clone().unwrap_or_default();
        let w = ui.available_width();
        ui.add(widgets::mono_field(&mut text, found.as_deref().unwrap_or("none, for example rm -rf build"), w)).on_hover_text("Runs before the build when you pick Clean and build. Empty: worked out from the command when that is automatic, make or cmake.");
        draft.build.clean = (!text.trim().is_empty()).then_some(text);
    });
    row(ui, "ELF", |ui| {
        let shown = draft.build.with_automatic(auto).elf;
        let mut text = shown.clone();
        path_field(ui, "elf", &mut text, &cfg.dir, false);
        // without a command of its own the project then programs that file as it is
        if text != shown {
            draft.build.elf = text;
        }
    });
    let by_default = draft.build.with_automatic(auto).builds_by_default();
    row(ui, "Program with", |ui| opt_path_field(ui, "image", &mut draft.build.image, &cfg.dir, &project::relative_to(&cfg.dir, &cfg.image())));
    if by_default && !draft.build.with_automatic(auto).builds_by_default() {
        // an ELF was just chosen to be programmed as it is
        draft.build.build_before_program = None;
    }
    hint(ui, "For firmware built from two projects (bootloader and application, secure and non-secure): the combined hex. Debug still loads the ELF.");
    row(ui, "", |ui| {
        let build = draft.build.with_automatic(auto);
        let command = !build.command.trim().is_empty();
        let mut on = build.builds_first();
        if ui.add_enabled(command, egui::Checkbox::new(&mut on, "Always build on Program")).changed() {
            draft.build.build_before_program = (on != build.builds_by_default()).then_some(on);
        }
        let note = match (command, on) {
            (false, _) => "there is no build command: Program writes the file as it is",
            (true, false) => "off: Program writes the file as it is",
            (true, true) => "a failed build programs nothing",
        };
        ui.label(widgets::small(note));
    });
    row(ui, "Source root", |ui| path_field(ui, "source-root", &mut draft.build.source_root, &cfg.dir, true));
    hint(ui, "The source root is the folder the compiler ran in. The Files list shows it.");

    if !icsp {
        section(ui, "More MDB options", true);
        let mut remove = None;
        for (k, v) in &mut draft.mdb_options {
            option_row(ui, |ui| {
                if Btn::new("Remove").small().quiet().width(76.0).show(ui).clicked() {
                    remove = Some(k.clone());
                }
                ui.add(widgets::mono_field(v, "", 148.0));
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| ui.label(RichText::new(k).font(theme::mono(12.0))));
            });
        }
        if let Some(k) = remove {
            draft.mdb_options.remove(&k);
        }
        option_row(ui, |ui| {
            let (k, v) = new_option;
            let key = k.trim().to_string();
            let own = project::OWN_OPTIONS.contains(&key.as_str());
            let mut r = Btn::new("Add").small().line().width(76.0).enabled(!key.is_empty() && !own).show(ui);
            if own {
                r = r.on_hover_text("Power, voltage and breakpoints are set above");
            }
            ui.add(widgets::mono_field(v, "Med", 148.0));
            let w = ui.available_width();
            ui.add(widgets::mono_field(k, "programoptions.pgmspeed", w));
            if r.clicked() {
                draft.mdb_options.insert(key, v.trim().to_string());
                k.clear();
                v.clear();
            }
        });
        hint(ui, "Sent as `set <option> <value>` before connecting. MDB does not check option names, so a typo is ignored silently.");
    }

    ui.add_space(10.0);
    widgets::hline(ui);
    ui.add_space(6.0);
    let note = draft.syslog.as_ref().map_or("Off".to_string(), |s| format!("Decoded with {}", if s.header.is_empty() { "a header you set here" } else { &s.header }));
    fold(ui, "RAM log", &note, |ui| {
        row(ui, "", |ui| {
            let mut on = draft.syslog.is_some();
            if ui.checkbox(&mut on, "Decode the syslog ring (Log tab)").changed() {
                draft.syslog = on.then(Syslog::default);
            }
        });
        if let Some(s) = &mut draft.syslog {
            row(ui, "Header", |ui| path_field(ui, "log-header", &mut s.header, &cfg.dir, false));
            row(ui, "Module enum", |ui| {
                ui.add(widgets::mono_field(&mut s.module_enum, "", 260.0));
            });
        }
    });
}

// The build command for the chip as typed (or what is missing for one) and its compiler's name.
// Looking for compilers and packs reads folders, so only when something it depends on changed.
fn automatic(ui: &Ui, draft: &ProjectFile, cfg: &Config) -> (Result<String, String>, String) {
    let same = |a: &ProjectFile, b: &ProjectFile| a.pic == b.pic && a.paths == b.paths && a.build.defines == b.build.defines;
    let found = |c: &Config| (c.automatic.clone(), c.toolchain_prefix.to_uppercase());
    if same(draft, &cfg.file) {
        return found(cfg);
    }
    let id = egui::Id::unique(("automatic-build", &cfg.path));
    if let Some((of, r)) = ui.data(|m| m.get_temp::<(ProjectFile, (Result<String, String>, String))>(id))
        && same(draft, &of)
    {
        return r;
    }
    let r = found(&Config::resolve(draft.clone(), &cfg.path));
    ui.data_mut(|m| m.insert_temp(id, (draft.clone(), r.clone())));
    r
}

// Is an OPEN-ICSP box on USB? Asked once a second while the page is open.
fn box_state(ui: &mut Ui) {
    let id = egui::Id::unique("icsp-ports");
    let now = std::time::Instant::now();
    let known = ui.data(|m| m.get_temp::<(std::time::Instant, Vec<String>)>(id));
    let ports = match known {
        Some((at, p)) if now.duration_since(at).as_secs() < 1 => p,
        _ => {
            let p = openicsp::link::ports();
            ui.data_mut(|m| m.insert_temp(id, (now, p.clone())));
            p
        }
    };
    ui.ctx().request_repaint_after(std::time::Duration::from_secs(1));
    match ports.first() {
        Some(p) => {
            let (r, _) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
            icons::paint(ui.painter(), r, Icon::Check, theme::c().run);
            ui.label(widgets::small("Box found")).on_hover_text(p);
        }
        None => {
            widgets::warning(ui, "No OPEN-ICSP box on USB");
        }
    }
}

fn pat_id() -> egui::Id {
    egui::Id::unique("server-pat")
}

fn combo(id: &str) -> egui::ComboBox<'_> {
    egui::ComboBox::from_id_salt(id).width(160.0).icon(|ui, r, _, _| {
        icons::paint(ui.painter(), Rect::from_center_size(r.center(), vec2(12.0, 12.0)), Icon::ChevronDown, theme::c().tx2);
    })
}

fn title(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text).font(theme::semibold(15.0)));
}

// A part of the form: a line above it (not for the first) and its title.
fn section(ui: &mut Ui, text: &str, line: bool) {
    if line {
        ui.add_space(9.0);
        widgets::hline(ui);
        ui.add_space(13.0);
    } else {
        ui.add_space(6.0);
    }
    title(ui, text);
    ui.add_space(6.0);
}

// One line of the form: the label, then its fields.
fn row(ui: &mut Ui, label: &str, add: impl FnOnce(&mut Ui)) {
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 36.0), Sense::hover());
    ui.painter().text(r.left_center(), egui::Align2::LEFT_CENTER, label, theme::ui(13.0), theme::c().tx2);
    let fields = Rect::from_min_max(pos2(r.left() + LABEL_W + 16.0, r.top()), r.max);
    let mut ui = ui.new_child(egui::UiBuilder::new().max_rect(fields).layout(Layout::left_to_right(Align::Center)));
    add(&mut ui);
}

fn option_row(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 36.0), Sense::hover());
    let mut ui = ui.new_child(egui::UiBuilder::new().max_rect(r).layout(Layout::right_to_left(Align::Center)));
    add(&mut ui);
}

fn hint(ui: &mut Ui, text: &str) {
    ui.add_space(4.0);
    ui.add(egui::Label::new(widgets::small(text)).wrap());
}

// A part of the form that starts closed; `note` says what is in it.
fn fold(ui: &mut Ui, name: &str, note: &str, add: impl FnOnce(&mut Ui)) {
    let c = theme::c();
    let id = ui.scope_id().with(("fold", name));
    let mut open = ui.data(|d| d.get_temp::<bool>(id)).unwrap_or(false);
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 32.0), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, open, name));
    let y = r.center().y;
    let p = ui.painter();
    icons::paint(p, Rect::from_center_size(pos2(r.left() + 8.0, y), vec2(14.0, 14.0)), if open { Icon::ChevronDown } else { Icon::ChevronRight }, if resp.hovered() { c.tx } else { c.tx3 });
    p.text(pos2(r.left() + 24.0, y), egui::Align2::LEFT_CENTER, name, theme::semibold(15.0), c.tx);
    let x = r.left() + 24.0 + widgets::text_w(ui, name, &theme::semibold(15.0)) + 10.0;
    p.text(pos2(x, y + 0.5), egui::Align2::LEFT_CENTER, note, theme::ui(12.0), c.tx2);
    if resp.clicked() {
        open = !open;
        ui.data_mut(|d| d.insert_temp(id, open));
    }
    if open {
        add(ui);
        ui.add_space(8.0);
    }
}

// The Browse button of a path field, and what was chosen with it. `name` tells the fields apart.
fn browse(ui: &mut Ui, name: &str, dir: &Path, folder: bool) -> Option<String> {
    let id = browse_id(name, dir);
    if Btn::new("Browse…").line().show(ui).clicked() {
        let kind = if folder { dialog::Kind::Folder } else { dialog::Kind::File };
        dialog::open(ui.ctx(), id, kind, rfd::AsyncFileDialog::new().set_directory(dir));
    }
    dialog::picked(ui.ctx(), id).map(|p| project::relative_to(dir, &p))
}

pub fn browse_id(name: &str, dir: &Path) -> egui::Id {
    egui::Id::unique(("browse", name, dir))
}

fn path_field(ui: &mut Ui, name: &str, value: &mut String, dir: &Path, folder: bool) {
    let w = ui.available_width() - 86.0;
    ui.add(widgets::mono_field(value, "", w));
    if let Some(p) = browse(ui, name, dir, folder) {
        *value = p;
    }
}

// A file that may be left empty (then `found` is used).
fn opt_path_field(ui: &mut Ui, name: &str, value: &mut Option<String>, dir: &Path, found: &str) {
    let mut text = value.clone().unwrap_or_default();
    let w = ui.available_width() - 86.0;
    ui.add(widgets::mono_field(&mut text, found, w));
    if let Some(p) = browse(ui, name, dir, false) {
        text = p;
    }
    *value = (!text.trim().is_empty()).then_some(text);
}

fn opt_field(ui: &mut Ui, label: &str, value: &mut Option<String>, found: &str) {
    row(ui, label, |ui| {
        let mut text = value.clone().unwrap_or_default();
        let w = ui.available_width();
        if ui.add(widgets::mono_field(&mut text, found, w)).on_hover_text(found).changed() {
            *value = (!text.trim().is_empty()).then_some(text);
        }
    });
}

// A whole number that may be left empty (then `empty` says what is used instead).
fn count_field(ui: &mut Ui, id: &str, value: &mut Option<u32>, empty: &str) -> egui::Response {
    let mut text = value.map_or(String::new(), |n| n.to_string());
    let r = ui.add(widgets::mono_field(&mut text, empty, 48.0).id_salt(id));
    if r.changed() {
        *value = text.trim().parse().ok();
    }
    r
}
