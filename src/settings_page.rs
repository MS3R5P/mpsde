// The settings page: keyboard shortcuts, and the open project's .mpsde file.

use crate::egui::{self, Color32, Key, RichText, TextEdit, Ui};
use crate::gui::Gui;
use crate::project::{self, Config, ProjectFile, Syslog, TOOLS, VOLTAGE_RANGE};
use crate::settings::{self, Action, Stroke};
use std::collections::HashMap;
use std::path::Path;
use std::time::{Duration, Instant};

const RED: Color32 = Color32::from_rgb(220, 60, 60);
const ORANGE: Color32 = Color32::from_rgb(230, 150, 40);

#[derive(Default, Clone, Copy, PartialEq)]
pub enum Tab {
    #[default]
    Shortcuts,
    Project,
}

#[derive(Default)]
pub struct Page {
    pub open: bool,
    pub tab: Tab,
    // the project file being edited; None = not started (or saved)
    pub draft: Option<ProjectFile>,
    recording: Option<Recording>,
    texts: HashMap<Action, String>,
    message: Option<String>,
    new_option: (String, String),
}

struct Recording {
    action: Action,
    strokes: Vec<Stroke>,
    last: Instant,
}

impl Page {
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

impl Gui {
    pub fn settings_window(&mut self, ui: &mut Ui) {
        if !self.page.open {
            self.page.recording = None;
            return;
        }
        let mut open = true;
        egui::Window::new("Settings").open(&mut open).default_size([700.0, 600.0]).collapsible(false).show(ui.ctx(), |ui| {
            ui.horizontal(|ui| {
                ui.selectable_value(&mut self.page.tab, Tab::Shortcuts, "Shortcuts");
                ui.selectable_value(&mut self.page.tab, Tab::Project, "Project");
            });
            ui.separator();
            egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| match self.page.tab {
                Tab::Shortcuts => self.shortcuts_tab(ui),
                Tab::Project => self.project_tab(ui),
            });
        });
        self.page.open = open;
    }

    fn shortcuts_tab(&mut self, ui: &mut Ui) {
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
        ui.weak("Type keys like Cmd+B, Shift+F5 or a chord Cmd+K O (second key with or without Cmd held), or click Record and press them. Empty = no shortcut.");
        ui.add_space(6.0);
        let table = self.settings.table();
        let mut apply = None;
        egui::Grid::new("shortcuts").num_columns(5).striped(true).spacing([12.0, 6.0]).show(ui, |ui| {
            for a in Action::ALL {
                ui.label(a.label());
                let recording = self.page.recording.as_ref().filter(|r| r.action == a);
                if let Some(r) = recording {
                    let t = if r.strokes.is_empty() { "press keys… (Esc cancels)".to_string() } else { format!("{} …", settings::symbols(&r.strokes)) };
                    ui.add_sized([160.0, 20.0], egui::Label::new(RichText::new(t).color(ORANGE)));
                } else {
                    let text = self.page.texts.entry(a).or_insert_with(|| self.settings.keys_text(a));
                    let r = ui.add(TextEdit::singleline(text).desired_width(160.0).font(egui::TextStyle::Monospace));
                    if r.lost_focus() {
                        apply = Some((a, text.clone()));
                    }
                }
                let label = if recording.is_some() { "Cancel" } else { "Record" };
                if ui.button(label).clicked() {
                    self.page.recording = if recording.is_some() { None } else { Some(Recording { action: a, strokes: Vec::new(), last: Instant::now() }) };
                }
                if ui.add_enabled(self.settings.keys_text(a) != a.default_keys(), egui::Button::new("Default")).on_hover_text(a.default_keys()).clicked() {
                    apply = Some((a, a.default_keys().to_string()));
                }
                let text = self.page.texts.get(&a).cloned().unwrap_or_default();
                match settings::parse(&text) {
                    Err(e) => {
                        ui.colored_label(ORANGE, e);
                    }
                    Ok(s) if s.is_empty() => {
                        ui.weak("none");
                    }
                    Ok(s) => match table.iter().find(|(b, t)| *b != a && (t.starts_with(&s) || s.starts_with(t))) {
                        Some((b, _)) => {
                            ui.colored_label(ORANGE, format!("clashes with {}", b.label()));
                        }
                        None => {
                            ui.weak(settings::symbols(&s));
                        }
                    },
                }
                ui.end_row();
            }
        });
        if let Some((a, text)) = apply {
            self.apply_keys(a, &text);
        }
        if let Some(f) = settings::Settings::file() {
            ui.add_space(8.0);
            ui.weak(format!("Saved in {}", f.display()));
        }
    }

    fn apply_keys(&mut self, a: Action, text: &str) {
        match settings::parse(text) {
            Ok(s) => {
                let text = settings::format(&s);
                self.settings.set_keys(a, &text);
                self.page.texts.insert(a, text);
                if let Err(e) = self.settings.save() {
                    self.page.message = Some(e);
                }
                self.shortcuts_changed();
            }
            Err(_) => {
                self.page.texts.insert(a, text.to_string());
            }
        }
    }

    fn project_tab(&mut self, ui: &mut Ui) {
        let Some(app) = &mut self.app else {
            ui.weak("Open or create a project first.");
            return;
        };
        let cfg = app.cfg.clone();
        let draft = self.page.draft.get_or_insert_with(|| cfg.file.clone());
        ui.horizontal(|ui| {
            ui.label(RichText::new(cfg.path.to_string_lossy()).monospace());
            if ui.small_button("Reveal").clicked() {
                crate::files::open_external(cfg.path.as_os_str(), true);
            }
        });
        ui.weak("Relative paths are relative to the project file's folder.");
        ui.add_space(6.0);

        section(ui, "Device");
        egui::Grid::new("device").num_columns(2).spacing([12.0, 6.0]).show(ui, |ui| {
            ui.label("Name");
            ui.add(TextEdit::singleline(&mut draft.name).hint_text(&cfg.name).desired_width(300.0));
            ui.end_row();
            ui.label("PIC");
            ui.horizontal(|ui| {
                ui.add(TextEdit::singleline(&mut draft.pic).hint_text("dsPIC33CK1024MP710").desired_width(200.0));
                if draft.pic == cfg.file.pic {
                    match &cfg.sfr_header {
                        Some(h) => ui.weak("pack found").on_hover_text(h.to_string_lossy()),
                        None if draft.pic.is_empty() => ui.weak(""),
                        None => ui.colored_label(ORANGE, "no device pack found for this PIC"),
                    };
                }
            });
            ui.end_row();
        });

        section(ui, "Debug tool");
        egui::Grid::new("tool").num_columns(2).spacing([12.0, 6.0]).show(ui, |ui| {
            ui.label("Tool");
            egui::ComboBox::from_id_salt("hwtool").selected_text(&draft.tool.hwtool).show_ui(ui, |ui| {
                for t in TOOLS {
                    ui.selectable_value(&mut draft.tool.hwtool, t.to_string(), t);
                }
            });
            ui.end_row();
            ui.label("Power");
            ui.checkbox(&mut draft.tool.power_target, "The tool powers the target");
            ui.end_row();
            ui.label("Voltage");
            ui.add_enabled(
                draft.tool.power_target,
                egui::DragValue::new(&mut draft.tool.voltage).range(VOLTAGE_RANGE).speed(0.05).fixed_decimals(2).suffix(" V"),
            );
            ui.end_row();
            ui.label("Breakpoints");
            ui.checkbox(&mut draft.tool.software_breakpoints, "Software breakpoints (no limit; each one rewrites a flash page)");
            ui.end_row();
            let edc = cfg.edc_path().and_then(|p| crate::device::hw_breakpoints(&p));
            ui.label("Complex");
            count_field(ui, "complex-bps", &mut draft.tool.complex_breakpoints, &edc.map_or("from the EDC file".into(), |n| format!("{n} (from the EDC file)")))
                .on_hover_text("Hardware breakpoints that can also watch data: datasheet, Debugger Development Support");
            ui.end_row();
            ui.label("Simple");
            count_field(ui, "simple-bps", &mut draft.tool.simple_breakpoints, "0").on_hover_text("Hardware breakpoints for program addresses only");
            ui.end_row();
        });
        if draft.tool.power_target {
            ui.colored_label(RED, "Only for a board without a supply of its own. Leave it off when the board is powered.");
        } else {
            ui.weak("The tool does not power the target (MDB: set poweroptions.powerenable false).");
        }

        section(ui, "Build");
        egui::Grid::new("build").num_columns(2).spacing([12.0, 6.0]).show(ui, |ui| {
            ui.label("Command");
            ui.add(TextEdit::singleline(&mut draft.build.command).hint_text("./build.sh debug   (runs in the project folder)").desired_width(460.0));
            ui.end_row();
            ui.label("ELF");
            path_field(ui, &mut draft.build.elf, &cfg.dir, false);
            ui.end_row();
            ui.label("Source root");
            path_field(ui, &mut draft.build.source_root, &cfg.dir, true);
            ui.end_row();
        });
        ui.weak("Source root is the folder the compiler ran in; the Files tree shows it.");

        section(ui, "More MDB options");
        ui.weak("Sent as `set <key> <value>` before connecting. MDB does not check the keys: a typo is ignored silently.");
        let mut remove = None;
        egui::Grid::new("options").num_columns(3).spacing([12.0, 4.0]).show(ui, |ui| {
            for (k, v) in &mut draft.mdb_options {
                ui.monospace(k);
                ui.add(TextEdit::singleline(v).desired_width(160.0));
                if ui.small_button("Remove").clicked() {
                    remove = Some(k.clone());
                }
                ui.end_row();
            }
            let (k, v) = &mut self.page.new_option;
            ui.add(TextEdit::singleline(k).hint_text("programoptions.pgmspeed").desired_width(220.0));
            ui.add(TextEdit::singleline(v).hint_text("Med").desired_width(160.0));
            let key = k.trim().to_string();
            let own = project::OWN_OPTIONS.contains(&key.as_str());
            if ui.add_enabled(!key.is_empty() && !own, egui::Button::new("Add")).on_disabled_hover_text("power, voltage and breakpoints are set above").clicked() {
                draft.mdb_options.insert(key, v.trim().to_string());
                *k = String::new();
                *v = String::new();
            }
            ui.end_row();
        });
        if let Some(k) = remove {
            draft.mdb_options.remove(&k);
        }

        section(ui, "RAM log");
        let mut on = draft.syslog.is_some();
        if ui.checkbox(&mut on, "Decode the syslog ring (Log tab)").changed() {
            draft.syslog = on.then(Syslog::default);
        }
        if let Some(s) = &mut draft.syslog {
            egui::Grid::new("syslog").num_columns(2).spacing([12.0, 6.0]).show(ui, |ui| {
                ui.label("syslog.h");
                path_field(ui, &mut s.header, &cfg.dir, false);
                ui.end_row();
                ui.label("Module enum");
                ui.add(TextEdit::singleline(&mut s.module_enum).desired_width(200.0));
                ui.end_row();
            });
        }

        egui::CollapsingHeader::new(RichText::new("Paths (found automatically when empty)").strong()).show(ui, |ui| {
            egui::Grid::new("paths").num_columns(2).spacing([12.0, 6.0]).show(ui, |ui| {
                let p = &mut draft.paths;
                let shown = |o: &Option<std::path::PathBuf>| o.as_ref().map_or("not found".to_string(), |p| p.to_string_lossy().into_owned());
                opt_field(ui, "mdb.sh", &mut p.mdb, &shown(&cfg.mdb));
                opt_field(ui, "Compiler bin", &mut p.toolchain_bin, &shown(&cfg.toolchain_bin));
                opt_field(ui, "Tool prefix", &mut p.toolchain_prefix, &cfg.toolchain_prefix);
                opt_field(ui, "Device pack", &mut p.pack, &shown(&cfg.pack));
                opt_field(ui, "Device header", &mut p.sfr_header, &shown(&cfg.sfr_header));
                opt_field(ui, "Linker script", &mut p.sfr_linker_script, &shown(&cfg.linker_script()));
                opt_field(ui, "Device EDC", &mut p.device_edc, &shown(&cfg.edc_path()));
            });
        });

        ui.add_space(10.0);
        let dirty = *draft != cfg.file;
        let mut saved = false;
        ui.horizontal(|ui| {
            if ui.add_enabled(dirty, egui::Button::new(RichText::new("Save").strong())).clicked() {
                match draft.save(&cfg.path) {
                    Ok(()) => {
                        app.set_config(Config::resolve(draft.clone(), &cfg.path));
                        self.page.message = Some(if app.mdb.is_some() { "Saved. Tool and power changes apply on the next Connect." } else { "Saved." }.into());
                        saved = true;
                    }
                    Err(e) => self.page.message = Some(e),
                }
            }
            if ui.add_enabled(dirty, egui::Button::new("Revert")).clicked() {
                *draft = cfg.file.clone();
                self.page.message = None;
            }
            if dirty {
                ui.colored_label(ORANGE, "not saved");
            }
            if let Some(m) = &self.page.message {
                ui.label(m);
            }
        });
        if saved {
            let name = app.cfg.name.clone();
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Title(format!("MPSDE - {name}")));
        }
    }
}

fn section(ui: &mut Ui, title: &str) {
    ui.add_space(10.0);
    ui.label(RichText::new(title).strong());
}

fn path_field(ui: &mut Ui, value: &mut String, dir: &Path, folder: bool) {
    ui.horizontal(|ui| {
        ui.add(TextEdit::singleline(value).desired_width(400.0));
        if ui.button("Browse…").clicked() {
            let d = rfd::FileDialog::new().set_directory(dir);
            let picked = if folder { d.pick_folder() } else { d.pick_file() };
            if let Some(p) = picked {
                *value = project::relative_to(dir, &p);
            }
        }
    });
}

fn opt_field(ui: &mut Ui, label: &str, value: &mut Option<String>, found: &str) {
    ui.label(label);
    let mut text = value.clone().unwrap_or_default();
    if ui.add(TextEdit::singleline(&mut text).hint_text(found).desired_width(460.0)).changed() {
        *value = (!text.trim().is_empty()).then_some(text);
    }
    ui.end_row();
}

// A whole number that may be left empty (then `empty` says what is used instead).
fn count_field(ui: &mut Ui, id: &str, value: &mut Option<u32>, empty: &str) -> egui::Response {
    let mut text = value.map_or(String::new(), |n| n.to_string());
    let r = ui.add(TextEdit::singleline(&mut text).id_salt(id).hint_text(empty).desired_width(160.0));
    if r.changed() {
        *value = text.trim().parse().ok();
    }
    r
}
