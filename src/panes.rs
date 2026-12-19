// Drawing. Each pane is one method; actions go back through App methods.

use crate::app::{App, BottomTab, BpState, Chain, LeftTab, Request, Target, Watch, Where};
use crate::files::{self, Dir};
use crate::mods;
use crate::dwarf::{Edit, Fmt, Node, Val};
use crate::icons::{self, Icon};
use crate::syntax::{self, Span};
use crate::theme;
use crate::widgets::{self, Pill, ToolBtn};
use crate::settings::Action;
use std::collections::{HashMap, HashSet};
use crate::mdb::LineKind;
use crate::egui::{self, Align2, Color32, FontId, Frame, Id, Key, Margin, Rect, RichText, ScrollArea, Sense, Stroke, TextEdit, Ui, pos2, vec2};
use std::path::{Path, PathBuf};

const RED: Color32 = theme::ERR;
const ORANGE: Color32 = theme::WARN;

impl App {
    pub fn draw(&mut self, ui: &mut Ui) {
        egui::Panel::top("toolbar")
            .exact_size(theme::TOOLBAR_H)
            .resizable(false)
            .frame(Frame::new().fill(theme::WIN).inner_margin(Margin { left: theme::TRAFFIC_LIGHTS_W as i8, right: 10, top: 0, bottom: 0 }))
            .show(ui, |ui| self.toolbar(ui));
        egui::Panel::bottom("status")
            .exact_size(theme::STATUS_H)
            .resizable(false)
            .frame(Frame::new().fill(theme::WIN).inner_margin(Margin::symmetric(12, 0)))
            .show(ui, |ui| self.status_bar(ui));
        egui::Panel::left("left")
            .default_size(theme::SIDEBAR_W)
            .min_size(220.0)
            .max_size(700.0)
            .resizable(true)
            .frame(Frame::new().fill(theme::PANEL))
            .show(ui, |ui| self.left_panel(ui));
        egui::Panel::bottom("bottom")
            .default_size(theme::BOTTOM_H)
            .min_size(120.0)
            .resizable(true)
            .frame(Frame::new().fill(theme::PANEL))
            .show(ui, |ui| self.bottom_panel(ui));
        egui::CentralPanel::no_frame().frame(Frame::new().fill(theme::SUNKEN).inner_margin(Margin::symmetric(8, 4))).show(ui, |ui| self.source_pane(ui));
        self.mod_windows(ui);
    }

    // " (⌘B)" for hover text and buttons, or nothing when the action has no shortcut.
    fn hint(&self, a: Action) -> String {
        self.hints.get(&a).map_or(String::new(), |k| format!(" ({k})"))
    }

    fn toolbar(&mut self, ui: &mut Ui) {
        // the empty parts of the toolbar move the window (there is no title bar); added first so
        // the buttons on top of it get the clicks
        let bg = ui.interact(ui.max_rect(), ui.scope_id().with("window-drag"), Sense::click_and_drag());
        if bg.drag_started() {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
        }
        if bg.double_clicked() {
            let max = ui.input(|i| i.viewport().maximized.unwrap_or(false));
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Maximized(!max));
        }
        let on = self.mdb.is_some();
        let halted = on && self.target == Target::Halted;
        let running = on && self.target == Target::Running;
        ui.horizontal_centered(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            let r = ToolBtn::new(&self.cfg.name).strong().chevron().show(ui);
            egui::Popup::menu(&r).show(|ui| {
                if ui.button("New project…").clicked() {
                    self.request = Some(Request::New);
                }
                if ui.add(egui::Button::new("Open project…").shortcut_text(self.hints.get(&Action::OpenProject).cloned().unwrap_or_default())).clicked() {
                    self.request = Some(Request::Open);
                }
                ui.separator();
                if ui.button(if cfg!(target_os = "macos") { "Reveal project file in Finder" } else { "Show project folder" }).on_hover_text(self.cfg.path.to_string_lossy()).clicked() {
                    crate::files::open_external(self.cfg.path.as_os_str(), true);
                }
            });
            if ToolBtn::icon_only(Icon::Settings, "Settings").show(ui).on_hover_text(format!("Settings{}", self.hint(Action::Settings))).clicked() {
                self.request = Some(Request::Settings);
            }
            self.mods_menu(ui);
            widgets::vsep(ui);
            if on {
                if ToolBtn::new("Disconnect").icon(Icon::Disconnect).show(ui).clicked() {
                    self.disconnect();
                }
                if ToolBtn::new("Kill MDB").quiet().show(ui).on_hover_text("Stop the MDB process at once (if it hangs)").clicked() {
                    self.kill_mdb();
                }
            } else if ToolBtn::new("Connect").icon(Icon::Connect).show(ui).on_hover_text(format!("Connect to {}", self.cfg.tool)).clicked() {
                self.connect();
            }
            widgets::vsep(ui);
            let can_build = !self.build.running && !self.cfg.build_command.is_empty();
            let label = if self.build.running && self.chain.is_none() { "Building" } else { "Build" };
            if ToolBtn::new(label).icon(Icon::Build).busy(self.build.running && self.chain.is_none()).enabled(can_build).show(ui).on_hover_text(format!("Build{}", self.hint(Action::Build))).clicked() {
                self.start_build();
            }
            let debug = match self.chain {
                Some(Chain::Build) => "Building",
                Some(Chain::Connect) => "Connecting",
                Some(Chain::Program) => "Programming",
                None => "Debug",
            };
            let can_debug = self.chain.is_none() && !self.build.running && self.target != Target::Connecting;
            if ToolBtn::new(debug)
                .icon(Icon::Debug)
                .busy(self.chain.is_some())
                .active(self.chain.is_some())
                .enabled(can_debug)
                .show(ui)
                .on_hover_text(format!("Build, connect, program and run{}", self.hint(Action::Debug)))
                .clicked()
            {
                self.debug();
            }
            if ToolBtn::new("Program").icon(Icon::Program).enabled(halted).show(ui).on_hover_text(format!("Program{}", self.hint(Action::Program))).clicked() {
                self.program();
            }
            widgets::vsep(ui);
            let cursor = self.source.path.clone().zip(self.source.cursor);
            let controls = [
                (Icon::Run, "Run", Action::Run, halted),
                (Icon::Halt, "Halt", Action::Halt, running),
                (Icon::StepInto, "Step into", Action::Step, halted),
                (Icon::StepOver, "Step over", Action::StepOver, halted),
                (Icon::Reset, "Reset", Action::Reset, on && self.target != Target::Connecting),
                (Icon::RunToCursor, "Run to cursor", Action::RunToCursor, halted && cursor.is_some()),
            ];
            for (icon, name, action, enabled) in controls {
                let r = ToolBtn::icon_only(icon, name).enabled(enabled).show(ui).on_hover_text(format!("{name}{}", self.hint(action)));
                if r.clicked() {
                    match action {
                        Action::Run => self.run(),
                        Action::Halt => self.halt(),
                        Action::Step => self.step(),
                        Action::StepOver => self.step_over(),
                        Action::Reset => self.reset(),
                        _ => {
                            if let Some((f, l)) = cursor.clone() {
                                self.run_to(f, l);
                            }
                        }
                    }
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                let pc = self.stop.as_ref().map(|s| format!("PC 0x{:X}", s.address));
                match self.target {
                    Target::Off => widgets::pill(ui, Pill::Off, "Not connected", None),
                    Target::Connecting => widgets::pill(ui, Pill::Busy, if self.chain == Some(Chain::Program) { "Programming" } else { "Connecting" }, None),
                    Target::Halted => widgets::pill(ui, Pill::Halted, "Halted", pc.as_deref()),
                    Target::Running => widgets::pill(ui, Pill::Running, "Running", None),
                };
                widgets::vsep(ui);
                if self.cfg.power_target {
                    widgets::power_label(ui, &format!("{} powers the target at {} V", self.cfg.tool, self.cfg.voltage));
                } else {
                    ui.label(RichText::new("External power").font(theme::ui(11.0)).color(theme::TX2)).on_hover_text("The probe does not power the board");
                }
            });
        });
    }

    fn status_bar(&mut self, ui: &mut Ui) {
        let small = |t: &str| RichText::new(t).font(theme::ui(11.0)).color(theme::TX2);
        ui.horizontal_centered(|ui| {
            ui.spacing_mut().item_spacing.x = 16.0;
            if let Some(chain) = self.chain {
                let now = match chain {
                    Chain::Build => 0,
                    Chain::Connect => 1,
                    Chain::Program => 2,
                };
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    for (i, step) in ["Build", "Connect", "Program", "Run"].iter().enumerate() {
                        let (rect, _) = ui.allocate_exact_size(vec2(12.0, 12.0), Sense::hover());
                        let color = if i < now { theme::RUN } else if i == now { theme::ACC_TX } else { theme::TX3 };
                        if i < now {
                            icons::paint(ui.painter(), rect, Icon::Check, color);
                        } else if i == now {
                            widgets::spinner(ui, ui.painter(), rect.center(), 4.5, color);
                        } else {
                            icons::paint(ui.painter(), rect, Icon::Ring, color);
                        }
                        let t = RichText::new(*step).font(if i == now { theme::semibold(11.0) } else { theme::ui(11.0) });
                        ui.label(if i > now { t.color(theme::TX3) } else { t.color(theme::TX) });
                        ui.add_space(4.0);
                    }
                });
            } else if let Some(b) = &self.busy {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    let (rect, _) = ui.allocate_exact_size(vec2(10.0, 10.0), Sense::hover());
                    widgets::spinner(ui, ui.painter(), rect.center(), 4.0, theme::ACC_TX);
                    ui.label(RichText::new(b.chars().take(70).collect::<String>()).font(theme::mono(11.0)).color(theme::TX));
                });
            } else {
                ui.label(small(match self.target {
                    Target::Off => "Not connected",
                    Target::Connecting => "Connecting",
                    Target::Halted => "Ready",
                    Target::Running => "Target running",
                }));
            }
            if !self.status.is_empty() {
                ui.label(small(&self.status));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if let Some(s) = &self.stop
                    && let (Some(f), Some(l)) = (&s.file, s.line)
                {
                    let name = Path::new(f).file_name().map_or(f.clone(), |n| n.to_string_lossy().into_owned());
                    ui.label(RichText::new(format!("{name}:{l}")).font(theme::mono(11.0)).color(theme::TX2));
                }
                let bps = if self.cfg.software_breakpoints {
                    format!("SW breakpoints {}", self.hw_in_use())
                } else {
                    format!("HW breakpoints {} / {}", self.hw_in_use(), self.hw_bps.map_or("?".into(), |n| n.to_string()))
                };
                ui.label(small(&bps));
                if self.cfg.power_target {
                    ui.label(RichText::new(format!("Probe powers target, {} V", self.cfg.voltage)).font(theme::semibold(11.0)).color(theme::ERR));
                } else {
                    ui.label(small("External power"));
                }
                ui.label(small(&self.cfg.tool));
                ui.label(RichText::new(&self.cfg.device).font(theme::mono(11.0)).color(theme::TX2));
            });
        });
    }

    fn left_panel(&mut self, ui: &mut Ui) {
        Frame::new().inner_margin(Margin::symmetric(8, 4)).show(ui, |ui| {
            let items = [
                (LeftTab::Files, "Files", None),
                (LeftTab::Breakpoints, "Breakpoints", Some((self.breakpoints.len().to_string(), false))),
                (LeftTab::Variables, "Variables", None),
                (LeftTab::Watches, "Watches", Some((self.user_watches().count().to_string(), false))),
            ];
            widgets::segmented(ui, "left-tabs", &mut self.left_tab, &items, true);
        });
        widgets::hline(ui);
        match self.left_tab {
            LeftTab::Watches => self.watches_pane(ui),
            tab => {
                Frame::new().inner_margin(Margin::symmetric(8, 6)).show(ui, |ui| match tab {
                    LeftTab::Files => self.files_pane(ui),
                    LeftTab::Breakpoints => self.breakpoints_pane(ui),
                    _ => self.variables_pane(ui),
                });
            }
        }
    }

    fn files_pane(&mut self, ui: &mut Ui) {
        // right to left: the button first, then the filter takes exactly what is left
        // (sizing the filter from the full width made the panel grow a little every frame)
        let row = egui::vec2(ui.available_width(), ui.spacing().interact_size.y);
        ui.allocate_ui_with_layout(row, egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.small_button("Rescan").on_hover_text("Read the folder, the open file and the ELF again (also done on its own every second)").clicked() {
                self.rescan();
            }
            ui.add(TextEdit::singleline(&mut self.file_filter).hint_text("filter").desired_width(ui.available_width()));
        });
        // open the folders down to a file that was just shown (a stop, a breakpoint, ...)
        let reveal = self.source.path != self.tree_file;
        self.tree_file = self.source.path.clone();
        let current = self.source.path.clone();
        let f = self.file_filter.to_lowercase();
        let root = self.cfg.source_root.clone();
        let mut open = None;
        ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            if f.is_empty() {
                ui.label(RichText::new(&self.tree.name).strong());
                tree(ui, &self.tree, 0, current.as_deref(), reveal, &mut open);
            } else {
                for p in self.tree.all_files() {
                    let rel = p.strip_prefix(&root).unwrap_or(p).to_string_lossy();
                    let icon = if files::is_code(p) { Icon::FileCode } else { Icon::File };
                    let color = theme::file_color(p);
                    if rel.to_lowercase().contains(&f) && tree_row(ui, 0, None, icon, color, &rel, color, current.as_ref() == Some(p)).clicked() {
                        open = Some(p.clone());
                    }
                }
            }
        });
        if let Some(p) = open {
            self.source.open(&p);
            self.tree_file = Some(p);
        }
    }

    fn breakpoints_pane(&mut self, ui: &mut Ui) {
        if self.cfg.software_breakpoints {
            ui.label(format!("Software breakpoints in use: {} (no limit)", self.hw_in_use()));
            ui.weak("Each set or clear rewrites a flash page: slower, and it wears the flash. The chip halts after the breakpoint's instruction has run: on a function call you stop at the first line of that function.");
        } else {
            let total = self.hw_bps.map_or("?".to_string(), |n| n.to_string());
            ui.label(format!("Hardware breakpoints in use: {} / {total}", self.hw_in_use()));
            let split = match (self.hw_complex, self.cfg.simple_breakpoints) {
                (Some(c), Some(s)) => format!("{c} complex + {s} simple (from the project). "),
                (Some(c), None) => format!("{c} (Microchip's device file; the datasheet may list more: set complex_breakpoints and simple_breakpoints in the project). "),
                _ => String::new(),
            };
            ui.weak(format!("{split}Software breakpoints (Settings > Project) have no limit. The chip halts after the breakpoint's instruction has run: on a function call you stop at the first line of that function."));
        }
        ui.horizontal(|ui| {
            let r = ui.add(TextEdit::singleline(&mut self.new_bp).hint_text("function name").desired_width(150.0));
            let enter = r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            if (ui.button("Add").clicked() || enter) && !self.new_bp.trim().is_empty() {
                let name = std::mem::take(&mut self.new_bp).trim().to_string();
                self.add_breakpoint(Where::Function(name));
            }
            if ui.add_enabled(!self.breakpoints.is_empty(), egui::Button::new(RichText::new("DELETE ALL").color(RED))).clicked() {
                self.delete_all_breakpoints();
            }
        });
        ui.separator();
        let mut toggle = None;
        let mut delete = None;
        let mut goto = None;
        ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            for b in &self.breakpoints {
                ui.horizontal(|ui| {
                    let mut on = b.enabled;
                    if ui.checkbox(&mut on, "").changed() {
                        toggle = Some((b.id, on));
                    }
                    let text = self.label_of(b);
                    if ui.link(RichText::new(text).monospace()).clicked() {
                        goto = Some(b.at.clone());
                    }
                    if let Some(a) = b.address {
                        ui.weak(format!("0x{a:x}"));
                    }
                    match &b.state {
                        BpState::Set(n) => ui.weak(format!("#{n}")),
                        BpState::Pending => ui.spinner(),
                        BpState::Off => ui.weak(if b.enabled { "not set" } else { "disabled" }),
                        BpState::Error(e) => ui.colored_label(ORANGE, "error").on_hover_text(e),
                    };
                    if b.temporary {
                        ui.weak("(run to cursor)");
                    }
                    if ui.small_button("Remove").clicked() {
                        delete = Some(b.id);
                    }
                });
            }
        });
        if let Some((id, on)) = toggle {
            self.set_enabled(id, on);
        }
        if let Some(id) = delete {
            self.delete_breakpoint(id);
        }
        match goto {
            Some(Where::Line(f, l)) => self.source.show_line(&f, l),
            Some(Where::Function(name)) => {
                if let Some((f, l)) = self.symbols.get(&name).and_then(|s| self.lines.location(s.address)) {
                    self.source.show_line(&f, l);
                }
            }
            None => {}
        }
    }

    fn variables_pane(&mut self, ui: &mut Ui) {
        if self.frames.is_empty() {
            ui.weak("Locals appear here when the target stops.");
            return;
        }
        let mut cx = TreeCx::new(ui, self.target == Target::Halted && self.mdb.is_some(), self.locals_changed.clone(), self.editing.take());
        cx.formats = self.formats.clone();
        let mut goto = None;
        ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            for (i, f) in self.frames.iter().enumerate() {
                let head = egui::CollapsingHeader::new(RichText::new(&f.text).monospace()).id_salt(("frame", i)).default_open(i == 0);
                let r = head.show(ui, |ui| {
                    let locals = self.locals.get(i).map(Vec::as_slice).unwrap_or(&[]);
                    if locals.is_empty() {
                        ui.weak("no locals");
                    }
                    for n in locals {
                        node(ui, n, &format!("#{i}"), &n.name, 1, &mut cx);
                    }
                });
                if r.header_response.double_clicked() {
                    goto = f.file.clone().zip(f.line);
                }
            }
        });
        self.finish_tree(cx);
        if let Some((f, l)) = goto {
            self.source.show_line(Path::new(&f), l);
        }
    }

    fn watches_pane(&mut self, ui: &mut Ui) {
        Frame::new().inner_margin(Margin { left: 8, right: 8, top: 8, bottom: 8 }).show(ui, |ui| {
            let row = vec2(ui.available_width(), 24.0);
            ui.allocate_ui_with_layout(row, egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let add = ui.button("Add");
                let r = ui.add(TextEdit::singleline(&mut self.new_watch).hint_text("Variable, struct or expression").font(theme::mono(11.0)).desired_width(ui.available_width()));
                let enter = r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                if add.clicked() || enter {
                    let e = std::mem::take(&mut self.new_watch);
                    self.add_watch(e);
                }
            });
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                widgets::toggle(ui, &mut self.sample.on, "Live").on_hover_text("Live sampling: read the watches marked LIVE while the target runs. Marking a watch LIVE turns this on; turn it off to pause all of them.");
                ui.label(RichText::new("Live").font(theme::medium(12.0)));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    widgets::tag(ui, "INTRUSIVE", theme::WARN, theme::WARN_BG).on_hover_text("Each read halts the CPU for a moment; timers and peripherals keep running");
                });
            });
            let live = self.user_watches().filter(|w| w.live).count();
            let note = format!("{live} of {} watches are live. Each live read briefly halts the CPU.", self.user_watches().count());
            ui.label(RichText::new(note).font(theme::ui(11.0)).color(theme::TX2));
        });
        widgets::hline(ui);
        // column heads, at the same x as the rows below
        let (head, _) = ui.allocate_exact_size(vec2(ui.available_width(), 22.0), Sense::hover());
        let cols = WatchCols::new(head);
        let p = ui.painter();
        let hf = theme::semibold(11.0);
        p.text(pos2(cols.live.left(), head.center().y), Align2::LEFT_CENTER, "Live", hf.clone(), theme::TX2);
        p.text(pos2(cols.name_x(0) + 16.0, head.center().y), Align2::LEFT_CENTER, "Name", hf.clone(), theme::TX2);
        p.text(pos2(cols.value.right(), head.center().y), Align2::RIGHT_CENTER, "Value", hf.clone(), theme::TX2);
        p.text(pos2(cols.fmt.left() + 6.0, head.center().y), Align2::LEFT_CENTER, "Format", hf, theme::TX2);
        widgets::hline(ui);

        let changed: HashSet<String> = self.user_watches().flat_map(|w| w.changed.iter().cloned()).collect();
        let mut cx = WatchCx {
            formats: &self.formats,
            editing: &mut self.editing,
            changed: &changed,
            can_edit: self.target == Target::Halted && self.mdb.is_some(),
            running: self.target == Target::Running,
            acts: Vec::new(),
        };
        ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for w in self.watches.iter().filter(|w| w.owner.is_none()) {
                match &w.value {
                    Some(Ok(n)) => watch_rows(ui, n, &format!("/{}", n.name), &w.expr, 0, Some(w), &mut cx),
                    other => {
                        let (text, color) = match other {
                            Some(Err(e)) => (e.clone(), theme::ERR),
                            _ => ("not read yet".to_string(), theme::TX2),
                        };
                        message_row(ui, w, &text, color, &mut cx);
                    }
                }
            }
            if self.watches.iter().all(|w| w.owner.is_some()) {
                ui.add_space(24.0);
                ui.vertical_centered(|ui| {
                    ui.label(RichText::new("No watches").font(theme::semibold(12.0)));
                    ui.label(RichText::new("Add an expression above, or right-click a variable in Variables.").font(theme::ui(11.0)).color(theme::TX2));
                });
            }
        });
        let acts = std::mem::take(&mut cx.acts);
        for a in acts {
            match a {
                WatchAct::ToggleLive(id) => {
                    if let Some(w) = self.watches.iter_mut().find(|w| w.id == id) {
                        w.live = !w.live;
                        // marking a watch live starts sampling; the Live switch pauses all of them
                        self.sample.on |= w.live;
                    }
                }
                WatchAct::Remove(id) => self.watches.retain(|w| w.id != id),
                WatchAct::Format(expr, f) => {
                    self.formats.insert(expr, f);
                }
                WatchAct::NaturalFormat(expr) => {
                    self.formats.remove(&expr);
                }
                WatchAct::Watch(expr) => self.add_watch(expr),
                WatchAct::Commit(e, text) => self.write_value(&e, &text),
            }
        }
    }

    fn finish_tree(&mut self, cx: TreeCx) {
        self.editing = cx.editing;
        if let Some((e, text)) = cx.commit {
            self.write_value(&e, &text);
        }
        if let Some(expr) = cx.watch {
            self.add_watch(expr);
            self.left_tab = LeftTab::Watches;
        }
    }

    fn bottom_panel(&mut self, ui: &mut Ui) {
        let before = self.bottom_tab;
        Frame::new().inner_margin(Margin::symmetric(8, 3)).show(ui, |ui| {
            let mut items = vec![(BottomTab::Console, "MDB console", None), (BottomTab::Memory, "Memory", None), (BottomTab::Sfr, "SFRs", None)];
            if self.cfg.syslog.is_some() {
                items.push((BottomTab::Log, "Log", None));
            }
            items.push((BottomTab::Build, "Build", None));
            for (i, m) in self.mods.list.iter().enumerate().filter(|(_, m)| m.as_tab()) {
                items.push((BottomTab::Mod(i), m.title(), m.error.as_ref().map(|_| ("!".to_string(), true))));
            }
            widgets::segmented(ui, "bottom-tabs", &mut self.bottom_tab, &items, false);
        });
        if self.bottom_tab != before && self.target == Target::Halted {
            match self.bottom_tab {
                BottomTab::Log => self.read_log(),
                BottomTab::Sfr if self.sfr_view.auto => self.read_sfrs(),
                _ => {}
            }
        }
        widgets::hline(ui);
        Frame::new().inner_margin(Margin::symmetric(10, 6)).show(ui, |ui| match self.bottom_tab {
            BottomTab::Console => self.console_pane(ui),
            BottomTab::Memory => self.memory_pane(ui),
            BottomTab::Sfr => self.sfr_pane(ui),
            BottomTab::Log => self.log_pane(ui),
            BottomTab::Build => self.build_pane(ui),
            BottomTab::Mod(i) => {
                let mut actions = Vec::new();
                let mut place = None;
                if let Some(m) = self.mods.list.get(i) {
                    place = mod_body(ui, m, &mut self.sample.on, &mut actions);
                }
                for a in actions {
                    self.mod_action(a);
                }
                if let Some(p) = place {
                    self.place_mod(i, p);
                }
            }
        });
    }

    fn mods_menu(&mut self, ui: &mut Ui) {
        let r = ToolBtn::new("Mods").chevron().show(ui).on_hover_text("This project's custom screens");
        let mut reload = false;
        let mut new_mod = false;
        let mut placed = None;
        egui::Popup::menu(&r).show(|ui| {
            if self.mods.list.is_empty() {
                ui.label(RichText::new("No mods yet").color(theme::TX2));
            }
            for (i, m) in self.mods.list.iter().enumerate() {
                let label = if m.error.is_some() { format!("{}  (error)", m.title()) } else { m.title().to_string() };
                let mut shown = m.place.shown;
                let where_ = if m.place.window { "window" } else { "tab" };
                if ui.checkbox(&mut shown, label).on_hover_text(format!("Show as a {where_}; a hidden mod reads nothing from the target")).changed() {
                    placed = Some((i, mods::Place { shown, ..m.place }));
                }
            }
            ui.separator();
            if ui.button("New mod").clicked() {
                new_mod = true;
                ui.close();
            }
            if ui.button(if cfg!(target_os = "macos") { "Reveal mods folder in Finder" } else { "Show mods folder" }).on_hover_text(self.mods.dir.to_string_lossy()).clicked() {
                let _ = std::fs::create_dir_all(&self.mods.dir);
                crate::files::open_external(self.mods.dir.as_os_str(), false);
            }
            if ui.button("Reload mods").clicked() {
                reload = true;
            }
            ui.separator();
            if ui.button("Copy MCP setup command").on_hover_text(crate::mcp::setup_command()).clicked() {
                ui.ctx().copy_text(crate::mcp::setup_command());
                self.status = "copied: paste it in a terminal to connect Claude Code to MPSDE".into();
                ui.close();
            }
        });
        if let Some((i, p)) = placed {
            self.place_mod(i, p);
        }
        if new_mod {
            let n = (1..).find(|n| !self.mods.dir.join(format!("mod-{n}")).exists()).unwrap_or(1);
            let id = format!("mod-{n}");
            match mods::create(&self.mods.dir, &id) {
                Ok(folder) => {
                    self.status = format!("new mod in {}", folder.display());
                    reload = true;
                    crate::files::open_external(folder.as_os_str(), false);
                }
                Err(e) => self.status = format!("new mod: {e}"),
            }
        }
        if reload {
            self.mods.reload();
            self.sync_mod_watches();
            if new_mod
                && let Some(i) = self.mods.list.iter().position(|m| m.id.starts_with("mod-") && m.widgets.is_empty() && m.as_tab())
            {
                self.bottom_tab = BottomTab::Mod(i);
            }
        }
    }

    fn mod_windows(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        let mut actions = Vec::new();
        let mut placed = Vec::new();
        for (i, m) in self.mods.list.iter().enumerate().filter(|(_, m)| m.as_window()) {
            let mut open = true;
            let r = egui::Window::new(m.title().to_string())
                .id(Id::unique(("mod-window", &m.id)))
                .open(&mut open)
                .default_size([560.0, 440.0])
                .show(&ctx, |ui| mod_body(ui, m, &mut self.sample.on, &mut actions));
            if let Some(p) = r.and_then(|r| r.inner).flatten() {
                placed.push((i, p));
            } else if !open {
                placed.push((i, mods::Place { shown: false, window: true }));
            }
        }
        for a in actions {
            self.mod_action(a);
        }
        for (i, p) in placed {
            self.place_mod(i, p);
        }
    }

    fn console_pane(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            let r = ui.add(TextEdit::singleline(&mut self.console_input).hint_text("MDB command").desired_width(400.0).font(egui::TextStyle::Monospace));
            if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                self.console_command();
                r.request_focus();
            }
            ui.checkbox(&mut self.show_noise, "show JVM log lines");
            if ui.button("Clear").clicked() {
                self.console.clear();
            }
        });
        let show_noise = self.show_noise;
        let weak = ui.visuals().weak_text_color();
        let cmd = ui.visuals().hyperlink_color;
        let rows: Vec<&(String, LineKind)> = self.console.iter().filter(|(_, k)| show_noise || *k != LineKind::Noise).collect();
        let h = ui.text_style_height(&egui::TextStyle::Monospace);
        ScrollArea::both().auto_shrink(false).stick_to_bottom(true).show_rows(ui, h, rows.len(), |ui, range| {
            for (text, kind) in &rows[range] {
                let t = match kind {
                    LineKind::Command => RichText::new(format!("> {text}")).color(cmd),
                    LineKind::Reply => RichText::new(text),
                    LineKind::Noise => RichText::new(text).color(weak),
                };
                ui.add(egui::Label::new(t.monospace()).extend());
            }
        });
    }

    fn memory_pane(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            let r = ui.add(TextEdit::singleline(&mut self.memory.input).hint_text("0x1050, symbol or SFR").desired_width(180.0));
            let enter = r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            ui.label("count");
            ui.add(egui::DragValue::new(&mut self.memory.count).range(1..=4096));
            let program_space = self.cfg.family.is_none_or(|f| f.program_memory());
            ui.label(if self.memory.program && program_space { "words (24-bit)".to_string() } else { format!("words ({}-bit)", 8 * self.unit()) });
            if program_space {
                ui.checkbox(&mut self.memory.program, "program memory");
            }
            let can = self.mdb.is_some() && self.target == Target::Halted;
            if (ui.add_enabled(can, egui::Button::new("Read")).clicked() || (enter && can)) && !self.memory.input.is_empty() {
                self.read_memory();
            }
        });
        if let Some(e) = &self.memory.error {
            ui.colored_label(ORANGE, e);
        }
        let Some(base) = self.memory.base else {
            ui.weak("Re-read on every halt once read. Reading needs a halted target.");
            return;
        };
        let program = self.memory.program && self.cfg.family.is_none_or(|f| f.program_memory());
        let unit = self.unit() as usize;
        let per_row = 16 / unit;
        let step = if program { 2 } else { unit }; // program memory advances by 2 per 24-bit word
        let rows = self.memory.words.len().div_ceil(per_row);
        let h = ui.text_style_height(&egui::TextStyle::Monospace);
        ScrollArea::vertical().auto_shrink(false).show_rows(ui, h, rows, |ui, range| {
            for row in range {
                let words = &self.memory.words[row * per_row..((row + 1) * per_row).min(self.memory.words.len())];
                let addr = base + (row * per_row * step) as u32;
                let hex: Vec<String> = words.iter().map(|w| if program { format!("{w:06x}") } else { format!("{w:0n$x}", n = 2 * unit) }).collect();
                let ascii: String = if program {
                    String::new()
                } else {
                    words.iter().flat_map(|w| (0..unit).map(move |i| (*w >> (8 * i)) as u8)).map(|b| if (0x20..0x7f).contains(&b) { b as char } else { '.' }).collect()
                };
                ui.monospace(format!("{addr:08x}  {}  {ascii}", hex.join(" ")));
            }
        });
    }

    fn sfr_pane(&mut self, ui: &mut Ui) {
        if self.sfrs.is_empty() {
            ui.weak("No SFR list: the device header was not found (set the PIC, or paths.sfr_header, in Settings > Project).");
            return;
        }
        let shown = self.shown_sfrs().len();
        ui.horizontal(|ui| {
            ui.add(TextEdit::singleline(&mut self.sfr_view.filter).hint_text("filter, e.g. RCON or U1").desired_width(160.0));
            ui.weak(format!("{shown} of {}", self.sfrs.len()));
            let can = self.mdb.is_some() && self.target == Target::Halted;
            if ui.add_enabled(can, egui::Button::new("Read shown")).clicked() {
                self.read_sfrs();
            }
            ui.checkbox(&mut self.sfr_view.auto, "re-read on halt")
                .on_hover_text("Reads only the registers shown (max 256). Reading some SFRs has side effects, e.g. UxRXREG pops the receive FIFO.");
        });
        ui.separator();
        let mut select = None;
        let selected = self.sfr_view.selected.clone();
        ui.columns(2, |cols| {
            let rows: Vec<_> = self.shown_sfrs().into_iter().cloned().collect();
            let h = cols[0].text_style_height(&egui::TextStyle::Monospace);
            ScrollArea::vertical().id_salt("sfrs").auto_shrink(false).show_rows(&mut cols[0], h, rows.len(), |ui, range| {
                for r in &rows[range] {
                    let v = self.sfr_value(r).map_or("----".to_string(), |v| format!("{v:04x}"));
                    let text = format!("{:<12} {:04x}  {v}", r.name, r.address);
                    if ui.selectable_label(selected.as_deref() == Some(&r.name), RichText::new(text).monospace()).clicked() {
                        select = Some(r.name.clone());
                    }
                }
            });
            let ui = &mut cols[1];
            if let Some(r) = selected.and_then(|n| self.sfrs.iter().find(|r| r.name == n)) {
                let v = self.sfr_value(r);
                ui.monospace(format!("{} @ 0x{:x} = {}", r.name, r.address, v.map_or("not read".into(), |v| format!("0x{v:04x}"))));
                egui::Grid::new("bits").striped(true).show(ui, |ui| {
                    for f in r.fields.iter().rev() {
                        let bits = if f.width == 1 { format!("{}", f.bit) } else { format!("{}..{}", f.bit + f.width - 1, f.bit) };
                        ui.monospace(bits);
                        ui.monospace(&f.name);
                        if let Some(v) = v {
                            ui.monospace(format!("{}", (v >> f.bit) & ((1 << f.width) - 1)));
                        }
                        ui.end_row();
                    }
                });
            } else {
                ui.weak("Select a register to see its bits.");
            }
        });
        if select.is_some() {
            self.sfr_view.selected = select;
        }
    }

    fn log_pane(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            let can = self.mdb.is_some() && self.target == Target::Halted;
            if ui.add_enabled(can, egui::Button::new("Read log")).clicked() {
                self.read_log();
            }
            ui.weak("RAM log ring, oldest first. word = module << 10 | code");
        });
        if let Some(e) = &self.log.error {
            ui.colored_label(ORANGE, e);
        }
        egui::Grid::new("log").striped(true).show(ui, |ui| {
            for (i, e) in self.log.entries.iter().enumerate() {
                ui.monospace(format!("{i:2}"));
                ui.monospace(format!("0x{:04X}", e.word));
                ui.monospace(&e.module);
                ui.monospace(format!("code {}", e.code));
                ui.end_row();
            }
        });
    }

    fn build_pane(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.monospace(&self.cfg.build_command);
        });
        let lines = self.build.lines.lock().unwrap().clone();
        ScrollArea::both().auto_shrink(false).stick_to_bottom(true).show(ui, |ui| {
            for l in &lines {
                let t = RichText::new(l).monospace();
                let t = if l.contains("error") { t.color(RED) } else if l.contains("warning") { t.color(ORANGE) } else { t };
                ui.add(egui::Label::new(t).extend());
            }
        });
    }

    fn source_pane(&mut self, ui: &mut Ui) {
        let Some(path) = self.source.path.clone() else {
            ui.weak("Open a file from Files, or run until a breakpoint.");
            return;
        };
        ui.horizontal(|ui| {
            ui.monospace(path.strip_prefix(&self.cfg.source_root).unwrap_or(&path).to_string_lossy());
            if let (Some(src), Some(elf)) = (self.source.modified, self.elf_time())
                && src > elf {
                    ui.colored_label(ORANGE, "changed since the last build: lines may not match");
                }
            if let Some(e) = &self.source.cond_error {
                ui.label(RichText::new("#if branches not greyed").font(theme::ui(11.0)).color(theme::TX3)).on_hover_text(e);
            }
        });
        if let Some(e) = &self.source.error {
            ui.colored_label(ORANGE, e);
            return;
        }
        let font = FontId::monospace(12.0);
        let row_h = 18.0;
        let gutter = 26.0;
        let num_w = 52.0;
        let char_w = ui.painter().layout_no_wrap("0000000000".into(), font.clone(), Color32::WHITE).size().x / 10.0;
        let current = self.stop.as_ref().filter(|s| s.file.as_deref().map(Path::new) == Some(path.as_path())).and_then(|s| s.line);
        let code = self.lines.code_lines(&path).cloned().unwrap_or_default();
        let bps: Vec<(u32, bool, bool)> = self
            .breakpoints
            .iter()
            .filter_map(|b| match &b.at {
                Where::Line(f, l) if f == &path => Some((*l, b.enabled, matches!(b.state, BpState::Error(_)))),
                _ => None,
            })
            .collect();
        let longest = self.source.lines.iter().map(|l| l.len()).max().unwrap_or(0) as f32;
        let mut scroll = ScrollArea::both().auto_shrink(false).id_salt(path.to_string_lossy().into_owned());
        if let Some(l) = self.source.scroll_to.take() {
            let y = (l.saturating_sub(1)) as f32 * row_h - ui.available_height() / 3.0;
            scroll = scroll.vertical_scroll_offset(y.max(0.0));
        }
        let mut clicked_gutter = None;
        let mut clicked_line = None;
        let mut run_to = None;
        let mut add_watch = None;
        let mut menu_var = self.source.menu_var.take();
        ui.scope(|ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            scroll.show_rows(ui, row_h, self.source.lines.len(), |ui, range| {
                let width = ui.available_width().max(gutter + num_w + longest * char_w + 20.0);
                for i in range {
                    let n = i as u32 + 1;
                    let (rect, resp) = ui.allocate_exact_size(egui::vec2(width, row_h), Sense::click());
                    let p = ui.painter();
                    if current == Some(n) {
                        p.rect_filled(rect, 0.0, theme::CUR_BG);
                    } else if self.source.cursor == Some(n) {
                        p.rect_filled(rect, 0.0, theme::CURSOR_BG);
                    }
                    // gutter: breakpoint (9), code dot (22), line number, execution arrow
                    let dot = rect.left_center() + egui::vec2(9.0, 0.0);
                    if let Some((_, enabled, error)) = bps.iter().find(|b| b.0 == n) {
                        if *error {
                            // failed: a diamond in the warning color
                            let d = 4.5;
                            let pts = vec![dot + vec2(0.0, -d), dot + vec2(d, 0.0), dot + vec2(0.0, d), dot + vec2(-d, 0.0)];
                            p.add(egui::Shape::convex_polygon(pts, theme::BP_FAIL, Stroke::NONE));
                        } else if *enabled {
                            p.circle_filled(dot, 5.0, theme::BP);
                        } else {
                            p.circle_stroke(dot, 4.25, (1.5, theme::BP));
                        }
                    }
                    if code.contains_key(&n) {
                        p.circle_filled(rect.left_center() + vec2(22.0, 0.0), 2.0, theme::TX3);
                    }
                    if current == Some(n) {
                        let ar = Rect::from_center_size(rect.left_center() + vec2(gutter + num_w - 9.0, 0.0), vec2(16.0, 16.0));
                        icons::paint(p, ar, Icon::ExecArrow, theme::CUR);
                    }
                    let (num_font, num_color) = if current == Some(n) { (theme::mono_semibold(12.0), theme::CUR) } else { (font.clone(), theme::LN) };
                    p.text(rect.left_center() + egui::vec2(gutter + num_w - 20.0, 0.0), Align2::RIGHT_CENTER, n, num_font, num_color);
                    let text = &self.source.lines[i];
                    let spans = self.source.spans.get(i).map_or(&[][..], Vec::as_slice);
                    let text_x = rect.left() + gutter + num_w;
                    let off = self.source.inactive.get(i).copied().unwrap_or(false);
                    let galley = p.layout_job(line_job(text, spans, &font, off));
                    let pill_slot = p.add(egui::Shape::Noop);
                    p.galley(pos2(text_x, rect.center().y - galley.size().y / 2.0), galley, theme::SYN_IDENT);
                    // a variable under the mouse gets a pill; right-click it to watch it
                    let hover_var = resp
                        .hover_pos()
                        .filter(|h| h.x >= text_x)
                        .and_then(|h| syntax::expr_at(text, spans, ((h.x - text_x) / char_w) as usize))
                        .filter(|(_, _, e)| self.dwarf.is_variable(syntax::base_name(e)));
                    if resp.secondary_clicked() {
                        menu_var = hover_var.clone().map(|(a, b, e)| (n, a, b, e));
                    }
                    let menu_here = menu_var.as_ref().filter(|m| m.0 == n && resp.context_menu_opened());
                    let pill = hover_var.as_ref().map(|v| (v.0, v.1)).or(menu_here.map(|m| (m.1, m.2)));
                    if let Some((a, b)) = pill {
                        let r = Rect::from_min_max(pos2(text_x + a as f32 * char_w - 3.0, rect.top() + 1.0), pos2(text_x + b as f32 * char_w + 3.0, rect.bottom() - 1.0));
                        p.set(
                            pill_slot,
                            egui::Shape::Vec(vec![
                                egui::Shape::rect_filled(r.translate(vec2(0.0, 1.0)), 4.0, Color32::from_black_alpha(120)),
                                egui::Shape::rect_filled(r, 4.0, theme::PILL),
                                egui::Shape::rect_stroke(r, 4.0, Stroke::new(1.0, theme::PILL_EDGE), egui::StrokeKind::Inside),
                            ]),
                        );
                    }
                    let var_here = menu_var.as_ref().filter(|m| m.0 == n).map(|m| m.3.clone());
                    if resp.clicked() {
                        let x = resp.interact_pointer_pos().map_or(0.0, |p| p.x - rect.left());
                        if x < gutter + num_w { clicked_gutter = Some(n) } else { clicked_line = Some(n) }
                    }
                    resp.context_menu(|ui| {
                        if let Some(e) = &var_here {
                            ui.label(RichText::new(e).font(theme::mono(11.0)).color(theme::TX2));
                            if ui.button("Add watch").clicked() {
                                add_watch = Some((e.clone(), false));
                                ui.close();
                            }
                            if ui.button("Add live watch").on_hover_text("Read while the target runs, when Live is on in Watches").clicked() {
                                add_watch = Some((e.clone(), true));
                                ui.close();
                            }
                            ui.separator();
                        }
                        if ui.button("Toggle breakpoint").clicked() {
                            clicked_gutter = Some(n);
                            ui.close();
                        }
                        if ui.add_enabled(self.target == Target::Halted, egui::Button::new("Run to here")).clicked() {
                            run_to = Some(n);
                            ui.close();
                        }
                        if ui.button("Set cursor").clicked() {
                            clicked_line = Some(n);
                            ui.close();
                        }
                    });
                }
            });
        });
        self.source.menu_var = menu_var;
        if let Some((e, live)) = add_watch {
            self.add_watch_live(e, live);
            self.sample.on |= live;
            self.left_tab = LeftTab::Watches;
        }
        if let Some(n) = clicked_gutter {
            self.toggle_line_breakpoint(&path, n);
        }
        if let Some(n) = clicked_line {
            self.source.cursor = Some(n);
        }
        if let Some(n) = run_to {
            self.run_to(PathBuf::from(&path), n);
        }
    }
}

fn tree(ui: &mut Ui, dir: &Dir, depth: usize, current: Option<&Path>, reveal: bool, open: &mut Option<PathBuf>) {
    for d in &dir.dirs {
        let inside = current.is_some_and(|c| c.starts_with(&d.path));
        let id = Id::unique(("files-tree", &d.path));
        let mut is_open = ui.data(|m| m.get_temp::<bool>(id)).unwrap_or(inside);
        if reveal && inside {
            is_open = true;
        }
        let icon = if is_open { Icon::FolderOpen } else { Icon::Folder };
        let r = tree_row(ui, depth, Some(is_open), icon, theme::FOLDER, &d.name, theme::TX, false);
        if r.clicked() {
            is_open = !is_open;
        }
        ui.data_mut(|m| m.insert_temp(id, is_open));
        if is_open {
            tree(ui, d, depth + 1, current, reveal, open);
        }
    }
    for f in &dir.files {
        let name = f.file_name().map_or(String::new(), |n| n.to_string_lossy().into_owned());
        let color = theme::file_color(f);
        let icon = if files::is_code(f) { Icon::FileCode } else { Icon::File };
        let selected = current == Some(f.as_path());
        let r = tree_row(ui, depth, None, icon, color, &name, color, selected);
        if reveal && selected {
            r.scroll_to_me(Some(egui::Align::Center));
        }
        if r.clicked() {
            *open = Some(f.clone());
        }
    }
}

// A mod's header (title, Live switch, Reveal, Pop out or Dock, Hide), its error if any, and its
// widgets. Returns where the mod should go when a header button moved it.
fn mod_body(ui: &mut Ui, m: &mods::Mod, live_on: &mut bool, actions: &mut Vec<mods::Action>) -> Option<mods::Place> {
    let mut place = None;
    // fixed-height rows: a right-to-left layout inside `horizontal` would take the whole height
    let row = vec2(ui.available_width(), 22.0);
    ui.allocate_ui_with_layout(row, egui::Layout::left_to_right(egui::Align::Center), |ui| {
        ui.label(RichText::new(m.title()).font(theme::semibold(12.0)));
        if !m.manifest.description.is_empty() {
            ui.label(RichText::new(&m.manifest.description).font(theme::ui(11.0)).color(theme::TX2));
        }
        let rest = vec2(ui.available_width(), 22.0);
        ui.allocate_ui_with_layout(rest, egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if !m.place.window && ui.small_button("Hide").on_hover_text("Hide this mod (Mods menu shows it again)").clicked() {
                place = Some(mods::Place { shown: false, window: false });
            }
            let (text, tip) = if m.place.window { ("Dock", "Move into the bottom panel as a tab") } else { ("Pop out", "Move into its own window") };
            if ui.small_button(text).on_hover_text(tip).clicked() {
                place = Some(mods::Place { shown: true, window: !m.place.window });
            }
            if ui.small_button("Reveal").on_hover_text(m.dir.to_string_lossy()).clicked() {
                crate::files::open_external(m.dir.as_os_str(), false);
            }
            if m.manifest.live {
                widgets::tag(ui, "INTRUSIVE", theme::WARN, theme::WARN_BG).on_hover_text("Each live read halts the CPU for a moment");
                ui.label(RichText::new("Live").font(theme::medium(12.0)));
                widgets::toggle(ui, live_on, "Live").on_hover_text("Read this mod's values every 500 ms while the target runs");
            }
        });
    });
    if let Some(e) = &m.error {
        ui.label(RichText::new(e).font(theme::mono(11.0)).color(theme::ERR));
    }
    ScrollArea::vertical().auto_shrink(false).id_salt(("mod", &m.id)).show(ui, |ui| mods::draw(ui, &m.widgets, actions));
    place
}

// One source line as colored text; a line the compiler leaves out (inactive #if branch) is all grey.
fn line_job(text: &str, spans: &[Span], font: &FontId, inactive: bool) -> egui::text::LayoutJob {
    use syntax::Kind;
    let mut job = egui::text::LayoutJob::default();
    if inactive {
        job.append(text, 0.0, egui::TextFormat::simple(font.clone(), theme::SYN_INACTIVE));
        return job;
    }
    let bold = theme::mono_semibold(font.size);
    let fmt = |f: &FontId, c: Color32| egui::TextFormat::simple(f.clone(), c);
    let byte: Vec<usize> = text.char_indices().map(|(b, _)| b).chain([text.len()]).collect();
    let chars = byte.len() - 1;
    let mut last = 0;
    for s in spans.iter().filter(|s| s.end <= chars) {
        if s.start > last {
            job.append(&text[byte[last]..byte[s.start]], 0.0, fmt(font, theme::SYN_PUNCT));
        }
        let f = match s.kind {
            Kind::Keyword => fmt(&bold, theme::SYN_KEYWORD),
            Kind::Type => fmt(&bold, theme::SYN_TYPE),
            Kind::Func => fmt(&bold, theme::SYN_FUNC),
            Kind::Preproc => fmt(font, theme::SYN_PREPROC),
            Kind::Comment => fmt(font, theme::SYN_COMMENT),
            Kind::Str => fmt(font, theme::SYN_STRING),
            Kind::Number => fmt(font, theme::SYN_NUMBER),
            Kind::Macro => fmt(font, theme::SYN_MACRO),
            Kind::Ident => fmt(font, theme::SYN_IDENT),
            Kind::Plain => fmt(font, theme::SYN_PUNCT),
        };
        job.append(&text[byte[s.start]..byte[s.end]], 0.0, f);
        last = s.end;
    }
    if last < chars {
        job.append(&text[byte[last]..], 0.0, fmt(font, theme::SYN_PUNCT));
    }
    job
}

// One row of the Files tree: guide lines, a chevron for folders, the icon and the name.
#[allow(clippy::too_many_arguments)]
fn tree_row(ui: &mut Ui, depth: usize, folder_open: Option<bool>, icon: Icon, icon_color: Color32, name: &str, color: Color32, selected: bool) -> egui::Response {
    let (row, r) = ui.allocate_exact_size(vec2(ui.available_width(), theme::TREE_ROW_H), Sense::click());
    let p = ui.painter();
    if selected {
        p.rect_filled(row, 4.0, theme::SEL);
    } else if r.hovered() {
        p.rect_filled(row, 4.0, theme::HOVER);
    }
    let step = 14.0;
    for d in 0..depth {
        let x = row.left() + 10.0 + d as f32 * step;
        p.vline(x, row.y_range(), Stroke::new(1.0, theme::LINE));
    }
    let x = row.left() + 4.0 + depth as f32 * step;
    if let Some(o) = folder_open {
        let chev = Rect::from_center_size(pos2(x + 6.0, row.center().y), vec2(12.0, 12.0));
        icons::paint(p, chev, if o { Icon::ChevronDown } else { Icon::ChevronRight }, theme::TX2);
    }
    let ic = Rect::from_center_size(pos2(x + 22.0, row.center().y), vec2(14.0, 14.0));
    icons::paint(p, ic, icon, icon_color);
    let font = if folder_open.is_some() { theme::medium(12.0) } else { theme::ui(12.0) };
    let tr = Rect::from_min_max(pos2(ic.right() + 6.0, row.top()), row.right_bottom());
    p.with_clip_rect(tr).text(tr.left_center(), Align2::LEFT_CENTER, name, font, color);
    r.on_hover_cursor(egui::CursorIcon::PointingHand)
}

// State shared by the rows of a value tree for one frame of drawing.
struct TreeCx {
    formats: HashMap<String, Fmt>,
    can_edit: bool,
    changed: HashSet<String>,
    value_x: f32,
    editing: Option<(String, String)>,
    commit: Option<(Edit, String)>,
    watch: Option<String>,
}

impl TreeCx {
    fn new(ui: &Ui, can_edit: bool, changed: HashSet<String>, editing: Option<(String, String)>) -> TreeCx {
        let r = ui.max_rect();
        TreeCx { formats: HashMap::new(), can_edit, changed, value_x: r.left() + (r.width() * 0.45).clamp(140.0, 300.0), editing, commit: None, watch: None }
    }
}

fn pad_to(ui: &mut Ui, x: f32) {
    let gap = x - ui.cursor().min.x;
    ui.add_space(gap.max(8.0));
}

fn child_expr(parent: &str, name: &str) -> String {
    if name.starts_with('[') { format!("{parent}{name}") } else { format!("{parent}.{name}") }
}

fn summary(n: &Node) -> String {
    match &n.val {
        Val::Text(t) => format!("{t}   {}", n.ty),
        _ => n.ty.clone(),
    }
}

// One value: a folding row for a struct or array, a plain row for anything else.
fn node(ui: &mut Ui, n: &Node, prefix: &str, expr: &str, depth: usize, cx: &mut TreeCx) {
    let path = format!("{prefix}/{}", n.name);
    if n.children.is_empty() {
        ui.horizontal(|ui| {
            ui.add_space(ui.spacing().icon_width + ui.spacing().icon_spacing);
            name_label(ui, n, expr, cx);
            pad_to(ui, cx.value_x);
            value_cell(ui, n, &path, expr, cx);
        });
        return;
    }
    let id = ui.make_persistent_id(&path);
    egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, depth == 0)
        .show_header(ui, |ui| {
            name_label(ui, n, expr, cx);
            pad_to(ui, cx.value_x);
            ui.weak(summary(n));
        })
        .body(|ui| {
            for c in &n.children {
                node(ui, c, &path, &child_expr(expr, &c.name), depth + 1, cx);
            }
        });
}

fn name_label(ui: &mut Ui, n: &Node, expr: &str, cx: &mut TreeCx) {
    let r = ui.add(egui::Label::new(RichText::new(&n.name).monospace()).sense(Sense::click()));
    let r = if n.ty.is_empty() { r } else { r.on_hover_text(&n.ty) };
    r.context_menu(|ui| {
        if ui.button(format!("Watch {expr}")).clicked() {
            cx.watch = Some(expr.to_string());
            ui.close();
        }
        if n.children.is_empty() && ui.button("Copy value").clicked() {
            ui.ctx().copy_text(n.val.show_as(cx.formats.get(expr).copied()));
            ui.close();
        }
    });
}

fn value_cell(ui: &mut Ui, n: &Node, path: &str, expr: &str, cx: &mut TreeCx) {
    if let Some((p, text)) = &mut cx.editing
        && p == path
    {
        let r = ui.add(TextEdit::singleline(text).id(Id::unique(("edit", path))).desired_width(140.0).font(egui::TextStyle::Monospace));
        match edit_outcome(ui, &r) {
            Some(true) => {
                if let Some(e) = &n.edit {
                    cx.commit = Some((e.clone(), text.clone()));
                }
                cx.editing = None;
            }
            Some(false) => cx.editing = None,
            None => {}
        }
        return;
    }
    let shown = n.val.show_as(cx.formats.get(expr).copied());
    let mut t = RichText::new(&shown).monospace();
    if cx.changed.contains(path) {
        t = t.color(RED);
    }
    let editable = cx.can_edit && n.edit.is_some();
    let r = ui.add(egui::Label::new(t).sense(Sense::click()));
    if editable {
        let r = r.on_hover_text(format!("{expr}: double-click to change"));
        if r.double_clicked() {
            let start = match &n.val {
                Val::Enum(_, Some(name)) => name.clone(),
                v => v.show(false),
            };
            cx.editing = Some((path.to_string(), start));
        }
    }
}

// ---- watches: one row per value, laid out in fixed columns

// x positions of a watch row's parts.
struct WatchCols {
    live: Rect,
    left: f32,
    value: Rect,
    fmt: Rect,
}

impl WatchCols {
    fn new(row: Rect) -> WatchCols {
        let fmt = Rect::from_center_size(pos2(row.right() - 8.0 - 23.0, row.center().y), vec2(46.0, 20.0));
        let value_w = ((row.width() - 200.0) * 0.4).clamp(62.0, 220.0);
        let value = Rect::from_min_max(pos2(fmt.left() - 4.0 - value_w, row.top()), pos2(fmt.left() - 4.0, row.bottom()));
        let live = Rect::from_min_size(pos2(row.left() + 8.0, row.center().y - 8.0), vec2(32.0, 16.0));
        WatchCols { live, left: row.left() + 8.0 + 34.0 + 4.0, value, fmt }
    }
    // where the chevron of a row at `depth` starts; the name follows 16 later
    fn name_x(&self, depth: usize) -> f32 {
        self.left + depth as f32 * 14.0
    }
}

enum WatchAct {
    ToggleLive(u64),
    Remove(u64),
    Format(String, Fmt),
    NaturalFormat(String),
    Watch(String),
    Commit(Edit, String),
}

struct WatchCx<'a> {
    formats: &'a HashMap<String, Fmt>,
    editing: &'a mut Option<(String, String)>,
    changed: &'a HashSet<String>,
    can_edit: bool,
    running: bool,
    acts: Vec<WatchAct>,
}

// Allocate one row; paint its background and, for a top-level watch, the LIVE button.
fn row_start(ui: &mut Ui, path: &str, top: Option<&Watch>, highlight: Option<Color32>, cx: &mut WatchCx) -> (Rect, WatchCols, Id) {
    let (row, resp) = ui.allocate_exact_size(vec2(ui.available_width(), theme::WATCH_ROW_H), Sense::hover());
    let id = Id::unique(("watch-row", path));
    if let Some(c) = highlight {
        ui.painter().rect_filled(row, 0.0, c);
    } else if resp.hovered() {
        ui.painter().rect_filled(row, 0.0, theme::STRIPE);
    }
    let cols = WatchCols::new(row);
    if let Some(w) = top {
        let r = widgets::live_chip(ui, cols.live, id.with("live"), w.live);
        let tip = if w.live { "Live: read while the target runs. Click to read only when it stops." } else { "Read only when the target stops. Click to read it live while running." };
        if r.on_hover_text(tip).clicked() {
            cx.acts.push(WatchAct::ToggleLive(w.id));
        }
    }
    (row, cols, id)
}

// A top-level watch with no value: not read yet, or an error such as "Symbol does not exist".
fn message_row(ui: &mut Ui, w: &Watch, text: &str, color: Color32, cx: &mut WatchCx) {
    let path = format!("/{}", w.expr);
    let (row, cols, id) = row_start(ui, &path, Some(w), None, cx);
    let p = ui.painter();
    let msg_left = cols.value.left() - 50.0;
    let name = Rect::from_min_max(pos2(cols.name_x(0) + 16.0, row.top()), pos2(msg_left - 6.0, row.bottom()));
    p.with_clip_rect(name).text(name.left_center(), Align2::LEFT_CENTER, &w.expr, theme::mono(11.0), theme::TX);
    let msg = Rect::from_min_max(pos2(msg_left, row.top()), pos2(cols.fmt.right(), row.bottom()));
    p.with_clip_rect(msg).text(msg.right_center(), Align2::RIGHT_CENTER, text, theme::mono(11.0), color);
    let r = ui.interact(name, id.with("name"), Sense::click()).on_hover_text(text);
    r.context_menu(|ui| {
        if ui.button("Remove watch").clicked() {
            cx.acts.push(WatchAct::Remove(w.id));
        }
    });
}

// One value and, when it is an open struct or array, its fields below it.
fn watch_rows(ui: &mut Ui, n: &Node, path: &str, expr: &str, depth: usize, top: Option<&Watch>, cx: &mut WatchCx) {
    let kids = !n.children.is_empty();
    let editing = cx.editing.as_ref().is_some_and(|(p, _)| p == path);
    let fmt_popup = Id::unique(("watch-fmt", path));
    let menu_open = egui::Popup::is_id_open(ui.ctx(), fmt_popup);
    let highlight = if editing { Some(theme::SEL) } else if menu_open { Some(theme::HOVER) } else { None };
    let (row, cols, id) = row_start(ui, path, top, highlight, cx);
    let p = ui.painter().clone();
    // a guide line for every level above this one
    for d in 0..depth {
        let x = cols.name_x(d) + 6.0;
        p.vline(x, row.y_range(), Stroke::new(1.0, theme::LINE2));
    }
    let chev = Rect::from_min_size(pos2(cols.name_x(depth), row.center().y - 6.0), vec2(12.0, 12.0));
    let open_id = id.with("open");
    let mut open = ui.data(|d| d.get_temp::<bool>(open_id)).unwrap_or(depth == 0);
    if kids {
        let r = ui.interact(chev.expand(4.0), id.with("chev"), Sense::click());
        if r.clicked() {
            open = !open;
            ui.data_mut(|d| d.insert_temp(open_id, open));
        }
        icons::paint(&p, chev, if open { Icon::ChevronDown } else { Icon::ChevronRight }, theme::TX2);
    }
    let changed = cx.changed.contains(path);
    let name_right = if kids { cols.value.left() - 50.0 } else { cols.value.left() - if changed { 14.0 } else { 6.0 } };
    let name = Rect::from_min_max(pos2(chev.right() + 4.0, row.top()), pos2(name_right, row.bottom()));
    let name_font = if kids && depth == 0 { theme::mono_semibold(11.0) } else { theme::mono(11.0) };
    p.with_clip_rect(name).text(name.left_center(), Align2::LEFT_CENTER, &n.name, name_font, theme::TX);
    let nr = ui.interact(name, id.with("name"), Sense::click());
    let nr = if n.ty.is_empty() { nr } else { nr.on_hover_text(format!("{expr}: {}", n.ty)) };
    let fmt = cx.formats.get(expr).copied();
    nr.context_menu(|ui| {
        if top.is_none() && ui.button(format!("Watch {expr}")).clicked() {
            cx.acts.push(WatchAct::Watch(expr.to_string()));
        }
        if !kids && ui.button("Copy value").clicked() {
            ui.ctx().copy_text(n.val.show_as(fmt));
        }
        if let Some(w) = top
            && ui.button("Remove watch").clicked()
        {
            cx.acts.push(WatchAct::Remove(w.id));
        }
    });

    if kids {
        // a struct or array: its type where the value would be
        let tr = Rect::from_min_max(pos2(cols.value.left() - 46.0, row.top()), pos2(cols.fmt.right(), row.bottom()));
        p.with_clip_rect(tr).text(tr.right_center(), Align2::RIGHT_CENTER, &n.ty, theme::mono(11.0), theme::TX2);
    } else {
        value_part(ui, n, path, expr, &row, &cols, id, top, changed, fmt, cx);
        if n.val.formattable() {
            let current = fmt.or(n.val.natural());
            let label = current.map_or("enum", Fmt::label);
            let r = widgets::fmt_chip(ui, cols.fmt, id.with("fmt-chip"), label, menu_open).on_hover_text("Format");
            egui::Popup::menu(&r).id(fmt_popup).width(170.0).show(|ui| {
                if n.val.natural().is_none() {
                    let pick = ui.add(egui::Button::new(RichText::new("enum").font(theme::mono(11.0))).right_text(RichText::new(n.val.show(false)).font(theme::mono(11.0)).color(theme::TX2)).selected(fmt.is_none()));
                    if pick.clicked() {
                        cx.acts.push(WatchAct::NaturalFormat(expr.to_string()));
                    }
                }
                for f in Fmt::ALL {
                    let preview = RichText::new(n.val.show_as(Some(f))).font(theme::mono(11.0)).color(theme::TX2);
                    let pick = ui.add(egui::Button::new(RichText::new(f.label()).font(theme::mono(11.0))).right_text(preview).selected(current == Some(f)));
                    if pick.clicked() {
                        cx.acts.push(WatchAct::Format(expr.to_string(), f));
                    }
                }
            });
        }
    }
    if editing {
        // the hint under the value being edited
        let text = cx.editing.as_ref().map_or(String::new(), |(_, t)| t.clone());
        let (hint, _) = ui.allocate_exact_size(vec2(ui.available_width(), 22.0), Sense::hover());
        let p = ui.painter();
        p.rect_filled(hint, 0.0, theme::SEL);
        let msg = format!("Enter writes {text} to the target, Esc cancels");
        p.text(pos2(cols.name_x(depth) + 16.0, hint.center().y), Align2::LEFT_CENTER, msg, theme::ui(11.0), theme::TX2);
    }
    if kids && open {
        for c in &n.children {
            watch_rows(ui, c, &format!("{path}/{}", c.name), &child_expr(expr, &c.name), depth + 1, None, cx);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn value_part(ui: &mut Ui, n: &Node, path: &str, expr: &str, row: &Rect, cols: &WatchCols, id: Id, top: Option<&Watch>, changed: bool, fmt: Option<Fmt>, cx: &mut WatchCx) {
    // editing this value: a field in place of the text
    if let Some((p, text)) = cx.editing.as_mut()
        && p == path
    {
        let field = TextEdit::singleline(text).id(id.with("edit")).font(theme::mono(11.0)).align(Align2::RIGHT_CENTER).margin(Margin::symmetric(5, 2));
        let r = ui.put(cols.value.shrink2(vec2(0.0, 2.0)), field);
        match edit_outcome(ui, &r) {
            Some(true) => {
                if let Some(e) = &n.edit {
                    cx.acts.push(WatchAct::Commit(e.clone(), text.clone()));
                }
                *cx.editing = None;
            }
            Some(false) => *cx.editing = None,
            None => {}
        }
        return;
    }
    let p = ui.painter();
    // a value that is not live keeps its last-stop reading while the target runs: grey
    let live = top.is_some_and(|w| w.live) || (top.is_none() && cx.running && cx.changed.contains(path));
    let stale = cx.running && !live && top.is_some();
    let shown = n.val.show_as(fmt);
    let (font, color) = if stale {
        (theme::mono(11.0), theme::TX2)
    } else if changed {
        (theme::mono_semibold(11.0), theme::CHANGED)
    } else {
        (theme::mono(11.0), theme::TX)
    };
    let g = p.layout_no_wrap(shown.clone(), font.clone(), color);
    p.with_clip_rect(cols.value).text(cols.value.right_center(), Align2::RIGHT_CENTER, &shown, font, color);
    if changed && !stale {
        let x = (cols.value.right() - g.size().x).max(cols.value.left()) - 7.0;
        p.circle_filled(pos2(x, row.center().y), 3.0, theme::CHANGED);
    }
    let r = ui.interact(cols.value, id.with("value"), Sense::click());
    if cx.can_edit && n.edit.is_some() {
        if r.on_hover_text(format!("{expr}: double-click to change")).double_clicked() {
            let start = match (&n.val, fmt) {
                (Val::Enum(_, Some(name)), None) => name.clone(),
                (v, f) => v.show_as(f),
            };
            *cx.editing = Some((path.to_string(), start));
        }
    } else if cx.running && n.edit.is_some() {
        r.on_hover_text("Halt the target to change a value");
    }
}

// The end of an in-place value edit: Some(true) to write it (Enter), Some(false) to drop it
// (Esc, or a click anywhere outside the field), None while still editing.
fn edit_outcome(ui: &Ui, r: &egui::Response) -> Option<bool> {
    let started = r.id.with("started");
    let first = !ui.data(|d| d.get_temp::<bool>(started).unwrap_or(false));
    if first {
        r.request_focus();
        ui.data_mut(|d| d.insert_temp(started, true));
    }
    let (enter, esc, clicked) = ui.input(|i| (i.key_pressed(Key::Enter), i.key_pressed(Key::Escape), i.pointer.any_pressed()));
    let outcome = if esc {
        Some(false)
    } else if enter && (r.has_focus() || r.lost_focus()) {
        Some(true)
    } else if r.lost_focus() || (!first && clicked && !r.hovered()) {
        Some(false)
    } else {
        None
    };
    if outcome.is_some() {
        ui.data_mut(|d| d.remove::<bool>(started));
        r.surrender_focus();
    }
    outcome
}
