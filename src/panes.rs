// Drawing. Each pane is one method; actions go back through App methods.
// Left: files and breakpoints (where). Right: call stack, locals and watches (what).
// Middle: the source, with the tools below it.

use crate::branch_page::Ask;
use crate::app::{App, BottomTab, BpState, Chain, Creating, Notice, Offer, Request, Target, Watch, Where};
use crate::files::{self, Dir};
use crate::git::{self, Change, Kind, Repo, Staged};
use crate::mods;
use crate::source;
use crate::dwarf::{self, Edit, EditKind, Fmt, Node, Val};
use crate::icons::{self, Icon};
use crate::syntax::{self, Span};
use crate::theme;
use crate::widgets::{self, Btn, State, Tab};
use crate::settings::Action;
use std::collections::{HashMap, HashSet};
use crate::mdb::LineKind;
use crate::egui::{self, Align2, Color32, FontId, Frame, Id, Key, Margin, Rect, RichText, ScrollArea, Sense, Stroke, Ui, pos2, vec2};
use std::path::{Path, PathBuf};

impl App {
    pub fn draw(&mut self, ui: &mut Ui) {
        let c = theme::c();
        self.notice(ui);
        egui::Panel::top("toolbar")
            .exact_size(theme::TOOLBAR_H)
            .resizable(false)
            .frame(Frame::new().fill(c.win).inner_margin(Margin { left: theme::TRAFFIC_LIGHTS_W as i8, right: 10, top: 0, bottom: 0 }))
            .show(ui, |ui| self.toolbar(ui));
        egui::Panel::bottom("status")
            .exact_size(theme::STATUS_H)
            .resizable(false)
            .frame(Frame::new().fill(c.win))
            .show(ui, |ui| self.status_bar(ui));
        egui::Panel::left("where")
            .default_size(theme::LEFT_W)
            .min_size(200.0)
            .max_size(600.0)
            .resizable(true)
            .frame(Frame::new().fill(c.panel))
            .show(ui, |ui| {
                fill(ui);
                self.where_panel(ui)
            });
        egui::Panel::right("what")
            .default_size(theme::RIGHT_W)
            .min_size(280.0)
            .max_size(700.0)
            .resizable(true)
            .frame(Frame::new().fill(c.panel))
            .show(ui, |ui| {
                fill(ui);
                self.what_panel(ui)
            });
        egui::Panel::bottom("tools")
            .default_size(theme::BOTTOM_H)
            .min_size(120.0)
            .resizable(true)
            .frame(Frame::new().fill(c.panel))
            .show(ui, |ui| {
                fill(ui);
                self.tools_panel(ui)
            });
        egui::CentralPanel::no_frame().frame(Frame::new().fill(c.code)).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            self.source_pane(ui)
        });
        self.mod_windows(ui);
        self.send_typing();
    }

    // The target's state as the user sees it: the short stops of live sampling still count as running.
    fn shown_target(&self) -> Target {
        if self.mdb.is_none() {
            Target::Off
        } else if self.target == Target::Halted && self.sample.active.is_some() {
            Target::Running
        } else {
            self.target
        }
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
        let c = theme::c();
        let target = self.shown_target();
        let halted = target == Target::Halted;
        let running = target == Target::Running;
        ui.horizontal_centered(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            let own = || self.locked.as_ref().map_or(self.cfg.path.to_string_lossy().into_owned(), |h| format!("Your own copy of {} on {}, in {}", h.note.project.name, h.server.address, h.work.dir.display()));
            let place = self.remote.as_ref().map_or_else(own, |r| format!("{} on {}, you are {}", r.store.name(), r.server.address, r.store.role().name().to_lowercase()));
            let r = Btn::new(&self.cfg.name).bold().chevron().max_width(180.0).show(ui).on_hover_text(place);
            egui::Popup::menu(&r).show(|ui| {
                if ui.button("New project…").clicked() {
                    self.request = Some(Request::New);
                }
                if ui.add(egui::Button::new("Open project…").shortcut_text(self.hints.get(&Action::OpenProject).cloned().unwrap_or_default())).clicked() {
                    self.request = Some(Request::Open);
                }
                if ui.button("New window").on_hover_text("Starts another MPSDE beside this one").clicked()
                    && let Err(e) = crate::gui::new_window(None)
                {
                    self.status = format!("no new window: {e}");
                }
                ui.separator();
                if self.remote.is_some() {
                    if ui.button("Close project").on_hover_text("Back to the start page. The folder it was built in is deleted").clicked() {
                        self.request = Some(Request::Close);
                    }
                } else if self.locked.is_some() && ui.button("Close project").on_hover_text("Back to the start page. It stays locked").clicked() {
                    self.request = Some(Request::Close);
                } else if ui.button(if cfg!(target_os = "macos") { "Reveal project file in Finder" } else { "Show project folder" }).clicked() {
                    crate::files::open_external(self.cfg.path.as_os_str(), true);
                }
            });
            widgets::vsep(ui, 20.0);
            let flashing = self.chain.is_some_and(Chain::programs);
            let can_build = !self.build.running && !flashing && !self.cfg.build.command.is_empty();
            let tip = self.cfg.no_build().unwrap_or_else(|| format!("Build{}", self.hint(Action::Build)));
            let can_clean = self.can_clean();
            let (b, more) = Btn::new("Build").icon(Icon::Build).busy(self.build.running && self.chain.is_none()).enabled(can_build).split(ui, can_build, "More ways to build");
            if b.on_hover_text(tip).clicked() {
                self.start_build();
            }
            if self.clean_menu(&more, "Clean and build", can_clean) {
                self.start_build_with(true);
            }
            let tip = if self.cfg.tool == "sim" {
                "The simulator has no chip to program: use Debug".to_string()
            } else {
                let first = if self.cfg.build.builds_first() { "Build, then write" } else { "Write" };
                format!("{first} the firmware to the chip to stay: it runs without the probe. No halting or stepping; for that use Debug{}", self.hint(Action::Program))
            };
            let can = self.can_program();
            let (b, more) = Btn::new("Program").icon(Icon::Program).busy(flashing).enabled(can).split(ui, can, "More ways to program");
            if b.on_hover_text(tip).clicked() {
                self.program();
            }
            if self.clean_menu(&more, "Clean, build and program", can_clean) {
                self.program_with(true);
            }
            ui.add_space(4.0);
            let can_debug = self.chain.is_none() && !self.build.running && target != Target::Connecting;
            let tip = format!("Build, connect, program for debugging and run, with Halt, stepping and breakpoints. The chip needs the probe: use Program for firmware that stays{}", self.hint(Action::Debug));
            let (b, more) = Btn::new("Debug").icon(Icon::Debug).ink().busy(self.chain.is_some() && !flashing).enabled(can_debug).split(ui, can_debug, "More ways to debug");
            if b.on_hover_text(tip).clicked() {
                self.debug();
            }
            if self.clean_menu(&more, "Clean, build and debug", can_clean) {
                self.debug_with(true);
            }
            ui.add_space(14.0);
            Frame::new().fill(c.panel).stroke(Stroke::new(1.0, c.line2)).corner_radius(8.0).inner_margin(Margin::symmetric(2, 1)).show(ui, |ui| self.run_controls(ui, halted, running));

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                if Btn::icon_only(Icon::Settings, "Settings").quiet().show(ui).on_hover_text(format!("Settings{}", self.hint(Action::Settings))).clicked() {
                    self.request = Some(Request::Settings);
                }
                if Btn::icon_only(Icon::Search, "Quick menu").quiet().show(ui).on_hover_text(format!("Quick menu: every command, files, branches{}", self.hint(Action::QuickMenu))).clicked() {
                    self.request = Some(Request::Menu(crate::palette::Mode::Commands));
                }
                self.target_button(ui, target);
                // what is left between the run controls and Connect
                if let Some(repo) = self.git.repo.clone() {
                    let room = ui.available_width() - 28.0;
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        ui.add_space(14.0);
                        self.git_menus(ui, &repo, room);
                    });
                } else if self.remote.is_some() {
                    let room = ui.available_width() - 28.0;
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        ui.add_space(14.0);
                        self.branch_menu(ui, room - 78.0);
                        if room > 74.0 && Btn::new("Lock").icon(Icon::Lock).line().show(ui).on_hover_text("Work alone on a copy of this branch. Nobody else sees what you change until you publish it").clicked() {
                            self.request = Some(Request::Branch(Ask::Lock));
                        }
                    });
                } else if self.locked.is_some() {
                    let room = ui.available_width() - 28.0;
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        ui.add_space(14.0);
                        self.locked_menu(ui, room);
                    });
                }
            });
        });
    }

    // The menu of Build, Program or Debug: the same after a clean. True when it was picked.
    fn clean_menu(&mut self, r: &egui::Response, name: &str, can: bool) -> bool {
        let mut go = false;
        egui::Popup::menu(r).show(|ui| {
            let clean = self.cfg.build.clean_command().unwrap_or_default();
            go = ui.add_enabled(can, egui::Button::new(name)).on_hover_text(format!("Runs {clean} first")).clicked();
            if !can && ui.button("Set the clean command…").on_hover_text("MPSDE knows it by itself only for make, cmake and its own automatic command").clicked() {
                self.request = Some(Request::ProjectSettings);
            }
        });
        go
    }

    // The message in the corner, until it is closed or no longer true.
    fn notice(&mut self, ui: &Ui) {
        if !self.debugging() {
            self.message.take_if(|m| matches!(m.offer, Some(Offer::StopDebugging)));
        }
        if let Some(m) = &self.message {
            let action = m.offer.as_ref().map(|o| match o {
                Offer::CopyProject(_) => "Copy it and open",
                Offer::OpenWorktree(_) => "Open it",
                Offer::DropStash(_) => "Delete it",
                Offer::Delete(_) if self.remote.is_some() => "Delete",
                Offer::Delete(_) => "Move to Trash",
                Offer::StopDebugging => "Stop debugging",
                Offer::OpenMain => "Open main",
                Offer::Lock => "Lock",
            });
            let (act, close) = corner(ui, &m.title, &m.text, action, true);
            if let Some(o) = self.message.take_if(|_| act || close).and_then(|m| m.offer).filter(|_| act) {
                self.accept(o);
            }
            return;
        }
        let Some(n) = self.notice else { return };
        if !self.too_many() {
            self.notice = None;
            return;
        }
        let count = self.hw_bps.unwrap_or(0);
        let chip = format!("This chip has {count} hardware breakpoint{}", if count == 1 { "" } else { "s" });
        let (title, text, action) = match n {
            Notice::TooMany if self.sw_support == Some(false) => ("Breakpoint limit exceeded", format!("{chip}, and {} cannot use software breakpoints on it. The extra ones wait until you turn another one off.", self.cfg.tool), None),
            Notice::TooMany => ("Breakpoint limit exceeded", format!("{chip}. Enable software breakpoints to use more; until then the extra ones wait."), Some("Enable software breakpoints")),
            Notice::NewSession => ("Software breakpoints are on", "They start with a new debug session: press Debug. That programs the chip again and restarts the firmware.".to_string(), Some("Debug")),
        };
        let can_debug = self.chain.is_none() && !self.build.running && self.target != Target::Connecting;
        let (act, close) = corner(ui, title, &text, action, n == Notice::TooMany || can_debug);
        if close {
            self.notice = None;
        } else if act {
            match n {
                Notice::TooMany => self.enable_software_breakpoints(),
                Notice::NewSession => self.debug(),
            }
        }
    }

    // Run and Halt share one place: only one of them can be used at a time.
    fn run_controls(&mut self, ui: &mut Ui, halted: bool, running: bool) {
        let c = theme::c();
        let cursor = self.source.path.clone().zip(self.source.cursor);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            if running {
                if Btn::new("Halt").icon(Icon::Halt).bold().color(c.stop).width(78.0).height(26.0).show(ui).on_hover_text(format!("Halt{}", self.hint(Action::Halt))).clicked() {
                    self.halt();
                }
            } else if Btn::new("Run").icon(Icon::Run).bold().color(c.run).width(78.0).height(26.0).enabled(halted).show(ui).on_hover_text(format!("Run{}", self.hint(Action::Run))).clicked() {
                self.run();
            }
            widgets::vsep(ui, 16.0);
            let controls = [
                (Icon::StepOver, "Step over", Action::StepOver, halted),
                (Icon::StepInto, "Step into", Action::Step, halted),
                (Icon::RunToCursor, "Run to cursor", Action::RunToCursor, halted && cursor.is_some()),
                (Icon::Reset, "Reset", Action::Reset, halted || running),
            ];
            for (icon, name, action, enabled) in controls {
                if action == Action::Reset {
                    widgets::vsep(ui, 16.0);
                }
                let r = Btn::icon_only(icon, name).width(28.0).height(26.0).enabled(enabled).show(ui).on_hover_text(format!("{name}{}", self.hint(action)));
                if r.clicked() {
                    match action {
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
        });
    }

    // The target at the right of the toolbar: Connect, or its state with Disconnect and Kill MDB in a menu.
    fn target_button(&mut self, ui: &mut Ui, target: Target) {
        let pc = self.stop.as_ref().map(|s| format!("PC 0x{:X}", s.address));
        let r = match target {
            Target::Off => {
                if Btn::new("Connect").icon(Icon::Connect).line().show(ui).on_hover_text(format!("Connect to {}", self.cfg.tool)).clicked() {
                    self.connect();
                }
                return;
            }
            Target::Connecting if self.chain == Some(Chain::Flash) => widgets::state(ui, State::Busy, "Programming", None),
            Target::Connecting => widgets::state(ui, State::Busy, "Connecting", None),
            Target::Halted if self.chain == Some(Chain::Program) => widgets::state(ui, State::Busy, "Programming", None),
            Target::Halted => widgets::state(ui, State::Halted, "Halted", pc.as_deref()),
            Target::Running => widgets::state(ui, State::Running, "Running", None),
        };
        egui::Popup::menu(&r).show(|ui| {
            if ui.button("Disconnect").clicked() {
                self.disconnect();
            }
            let (kill, tip) = match self.is_icsp() {
                true => ("Stop OPEN-ICSP at once", "End the session in the middle of what it does (if it hangs). A chip that is being written is then only partly written."),
                false => ("Kill MDB", "Stop the MDB process at once (if it hangs)"),
            };
            if ui.button(kill).on_hover_text(tip).clicked() {
                self.kill_mdb();
            }
        });
    }

    fn status_bar(&mut self, ui: &mut Ui) {
        let c = theme::c();
        let target = self.shown_target();
        widgets::bar(
            ui,
            theme::STATUS_H,
            (16.0, 16.0),
            |ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                let main = |t: String| RichText::new(t).font(theme::ui(12.0)).color(c.tx);
                if let Some(chain) = self.chain {
                    let now = match chain {
                        Chain::Build => 0,
                        Chain::Connect => 1,
                        Chain::Program => 2,
                        Chain::FlashBuild => 0,
                        Chain::FlashConnect => self.built_first as usize,
                        Chain::Flash => 1 + self.built_first as usize,
                    };
                    let steps: &[&str] = match (chain.programs(), self.built_first) {
                        (false, _) => &["Build", "Connect", "Program", "Run"],
                        (true, true) => &["Build", "Connect", "Program"],
                        (true, false) => &["Connect", "Program"],
                    };
                    for (i, step) in steps.iter().enumerate() {
                        let (rect, _) = ui.allocate_exact_size(vec2(12.0, 12.0), Sense::hover());
                        if i == now {
                            widgets::spinner(ui, ui.painter(), rect.center(), 4.5, c.tx);
                        } else {
                            icons::paint(ui.painter(), rect, if i < now { Icon::Check } else { Icon::Ring }, if i < now { c.run } else { c.off });
                        }
                        let font = if i == now { theme::semibold(12.0) } else { theme::ui(12.0) };
                        ui.label(RichText::new(*step).font(font).color(if i > now { c.tx3 } else { c.tx }));
                        ui.add_space(6.0);
                    }
                } else if let Some(b) = self.busy.as_ref().filter(|_| target != Target::Running) {
                    let (rect, _) = ui.allocate_exact_size(vec2(12.0, 12.0), Sense::hover());
                    widgets::spinner(ui, ui.painter(), rect.center(), 4.5, c.tx);
                    ui.label(RichText::new(b.chars().take(70).collect::<String>()).font(theme::mono(12.0)).color(c.tx));
                } else {
                    ui.label(main(match target {
                        Target::Off => "Not connected".into(),
                        Target::Connecting => "Connecting".into(),
                        Target::Running => "Target running".into(),
                        Target::Halted => match self.stop.as_ref().and_then(|s| s.file.as_deref().zip(s.line)) {
                            Some((f, l)) => format!("Stopped at {}:{l}", file_name(Path::new(f))),
                            None => "Stopped".into(),
                        },
                    }));
                }
                if !self.status.is_empty() {
                    ui.add_space(10.0);
                    ui.add(egui::Label::new(widgets::small(&self.status)).truncate()).on_hover_text(&self.status);
                }
            },
            |ui| {
                ui.spacing_mut().item_spacing.x = 18.0;
                if let Some(e) = self.locked.as_ref().and_then(|h| h.not_kept()) {
                    ui.label(RichText::new("Changes are not kept").font(theme::semibold(12.0)).color(c.warn)).on_hover_text(format!("What you change is also copied to the settings folder, in case /tmp is emptied. That does not work now: {e}"));
                }
                if let Some(r) = &mut self.remote {
                    let (bad, short, more) = r.typing.state();
                    let text = RichText::new(short).font(theme::ui(12.0)).color(if bad { c.warn } else { c.tx2 });
                    let l = ui.add(egui::Label::new(text).sense(if bad { Sense::click() } else { Sense::hover() })).on_hover_text(more);
                    if l.clicked() {
                        r.typing.live.try_again(std::time::Instant::now());
                    }
                    if !r.typing.offers.is_empty() {
                        let n = r.typing.offers.len();
                        let text = RichText::new(format!("{n} text{} of yours not on the server", if n == 1 { "" } else { "s" })).font(theme::semibold(12.0)).color(c.warn);
                        if ui.add(egui::Label::new(text).sense(Sense::click())).on_hover_text("Click to look at what you typed").on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                            r.typing.asked = true;
                        }
                    }
                }
                if let Some(d) = self.remote.as_ref().and_then(|r| r.doing()) {
                    ui.label(widgets::small(format!("Server: {d}"))).on_hover_text("What MPSDE and the server are doing now");
                }
                if self.cfg.power_target {
                    ui.label(RichText::new(format!("Probe power, {} V", self.cfg.voltage)).font(theme::semibold(12.0)).color(c.err));
                } else {
                    ui.label(widgets::small("External power")).on_hover_text("The probe does not power the board");
                }
                ui.label(widgets::small(&self.cfg.tool));
                ui.label(RichText::new(&self.cfg.device).font(theme::mono(12.0)).color(c.tx2));
            },
        );
    }

    // ---- left: files and breakpoints

    fn where_panel(&mut self, ui: &mut Ui) {
        ui.spacing_mut().item_spacing.y = 0.0;
        egui::Panel::bottom("breakpoints").default_size(theme::BREAKPOINTS_H).min_size(110.0).resizable(true).frame(Frame::new()).show(ui, |ui| {
            fill(ui);
            self.lower_left(ui)
        });
        egui::CentralPanel::no_frame().show(ui, |ui| self.files_pane(ui));
    }

    fn files_pane(&mut self, ui: &mut Ui) {
        ui.spacing_mut().item_spacing.y = 0.0;
        let mut rescan = false;
        ui.add_space(2.0);
        let repo = self.git.repo.clone();
        let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 42.0), Sense::hover());
        let mut top = ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_min_max(row.min + vec2(12.0, 0.0), row.max - vec2(8.0, 0.0))).layout(egui::Layout::right_to_left(egui::Align::Center)));
        top.spacing_mut().item_spacing.x = 4.0;
        if Btn::icon_only(Icon::Rescan, "Rescan").quiet().show(&mut top).on_hover_text(if self.remote.is_some() { "Get what others changed on the server" } else { "Read the folder, the open file and the ELF again (also done on its own every second, less often for a huge folder)" }).clicked() {
            rescan = true;
        }
        let w = top.available_width();
        top.add(widgets::field(&mut self.file_filter, "Filter files", w));
        if rescan {
            self.rescan();
        }
        if let Some(p) = crate::dialog::picked(ui.ctx(), put_id()) {
            self.put_file(&p);
        }
        // open the folders down to a file that was just shown (a stop, a breakpoint, ...)
        let reveal = self.source.path != self.tree_file;
        self.tree_file = self.source.path.clone();
        let current = self.source.path.clone();
        let f = self.file_filter.to_lowercase();
        let root = self.cfg.source_root.clone();
        let dirty = self.source.dirty_files();
        let mut acts = Vec::new();
        let store = self.remote.as_ref().map(|r| r.store.clone());
        let mut renaming = self.renaming.take();
        // a filter shows no folders to make something in
        let mut creating = self.creating.take().filter(|_| f.is_empty());
        ScrollArea::vertical().id_salt("files").auto_shrink(false).show(ui, |ui| {
            let mut cx = TreeCx { remote: store.as_deref(), no: self.no_changes(), current: current.as_deref(), reveal, dirty: &dirty, repo: repo.as_deref(), can_git: !self.git.busy, renaming: &mut renaming, creating: &mut creating, acts: &mut acts };
            if f.is_empty() {
                let name = TreeName { text: &self.tree.name, icon: Icon::FolderOpen, color: theme::c().folder };
                let r = tree_row(ui, 0, Some(true), name, false, false, cx.mark(&self.tree.path, true));
                folder_actions(ui, &r, &self.tree, true, &mut cx);
                tree(ui, &self.tree, 1, &mut cx);
                if self.scanning() {
                    note(ui, "Reading the folder…");
                }
            } else {
                // looked up once, not in every frame
                if !self.filtered.as_ref().is_some_and(|(q, t, _)| *q == f && std::sync::Arc::ptr_eq(t, &self.tree)) {
                    let rel = |p: &PathBuf| p.strip_prefix(&root).unwrap_or(p).to_string_lossy().into_owned();
                    let hits = self.tree.all_files().into_iter().map(|p| (p.clone(), rel(p))).filter(|(_, r)| r.to_lowercase().contains(&f)).collect();
                    self.filtered = Some((f.clone(), self.tree.clone(), hits));
                }
                for (p, rel) in self.filtered.iter().flat_map(|(_, _, hits)| hits) {
                    file_row(ui, 0, p, rel, &mut cx);
                }
                for (p, _) in repo.iter().flat_map(|r| r.deleted.values()).flatten() {
                    let rel = p.strip_prefix(&root).unwrap_or(p).to_string_lossy();
                    if rel.to_lowercase().contains(&f) {
                        file_row(ui, 0, p, &rel, &mut cx);
                    }
                }
            }
        });
        // the name of what is being dragged, at the mouse
        if let (Some(d), Some(at)) = (egui::DragAndDrop::payload::<Dragged>(ui.ctx()), ui.ctx().pointer_latest_pos()) {
            let c = theme::c();
            let p = ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Tooltip, Id::unique("files-dragged")));
            let g = p.layout_no_wrap(file_name(&d.0), theme::ui(12.0), c.tx);
            let r = Rect::from_min_size(at + vec2(12.0, 4.0), g.size() + vec2(16.0, 8.0));
            p.rect(r, 5.0, c.panel, Stroke::new(1.0, c.line2), egui::StrokeKind::Inside);
            p.galley(r.min + vec2(8.0, 4.0), g, c.tx);
        }
        self.renaming = renaming;
        self.creating = creating;
        for a in acts {
            match a {
                TreeAct::Open(p) => {
                    self.source.open(&p);
                    self.tree_file = Some(p);
                }
                TreeAct::Rename(p) => {
                    if self.may_change(&format!("Cannot rename {}", file_name(&p))) {
                        self.renaming = Some((p.clone(), file_name(&p)));
                    }
                }
                TreeAct::Delete(p) => self.ask_delete(&p),
                TreeAct::New(dir, folder) => {
                    if !self.may_change(if folder { "Cannot make a new folder" } else { "Cannot make a new file" }) {
                        continue;
                    }
                    // the name is typed in the folder, so it opens
                    ui.data_mut(|m| m.insert_temp(Id::unique(("files-tree", &dir)), true));
                    self.creating = Some(Creating { dir, folder, name: String::new() });
                }
                TreeAct::Created(new) => self.create(&new),
                TreeAct::Renamed(p, name) => self.rename_path(&p, &name),
                TreeAct::Move(p, dir) => {
                    self.move_into(&p, &dir);
                    // show where it went
                    ui.data_mut(|m| m.insert_temp(Id::unique(("files-tree", &dir)), true));
                }
                TreeAct::Save(p) => {
                    self.save_file(&p, false);
                }
                TreeAct::Rescan => self.rescan(),
                TreeAct::Put(p) => {
                    if self.may_change(&format!("Cannot change {}", file_name(&p)))
                        && let Some(r) = &mut self.remote
                    {
                        crate::dialog::open(ui.ctx(), put_id(), crate::dialog::Kind::File, rfd::AsyncFileDialog::new());
                        r.putting = Some(p);
                    }
                }
                TreeAct::Reload(p) => self.reload_file(&p),
                TreeAct::ReloadFolder(p) => self.reload_folder(&p),
                TreeAct::Reveal(p) => files::open_external(p.as_os_str(), true),
                TreeAct::Stage(p) => self.stage(vec![p], vec![]),
                TreeAct::Unstage(p) => self.stage(vec![], vec![p]),
                TreeAct::Gone(p) => self.status = format!("{} was deleted; the last commit still has it", file_name(&p)),
            }
        }
    }

    // In the toolbar: the worktree, the branch and, when there are any, the stashes, each with a menu.
    // They take at most `room`; with little of it the names are cut, with none they go.
    fn git_menus(&mut self, ui: &mut Ui, repo: &Repo, room: f32) {
        use crate::palette::Mode;
        const LEAST: f32 = 46.0;
        const MENU: f32 = 400.0;
        let c = theme::c();
        let (tree_name, head) = (repo.worktree_name(), repo.head());
        let stashes = repo.stashes.len().to_string();
        let stash_w = if repo.stashes.is_empty() { 0.0 } else { widgets::dropdown_w(ui, &stashes) + 6.0 };
        let room = room - 6.0 - stash_w;
        let want = [widgets::dropdown_w(ui, &tree_name), widgets::dropdown_w(ui, &head)].map(|w| w.min(230.0));
        if room < LEAST * 2.0 {
            return;
        }
        // the shorter name keeps its width as long as the other one has half
        let [tree_w, branch_w] = if want[0] + want[1] <= room {
            want
        } else if want[0] <= room / 2.0 {
            [want[0], room - want[0]]
        } else if want[1] <= room / 2.0 {
            [room - want[1], want[1]]
        } else {
            [room / 2.0; 2]
        }.map(f32::floor);
        ui.spacing_mut().item_spacing.x = 6.0;
        let mut go = None;
        let free = !self.git.busy;

        let r = widgets::dropdown(ui, Icon::Worktree, &tree_name, tree_w, false).on_hover_text(format!("Worktree {}", repo.root.display()));
        egui::Popup::menu(&r).width(MENU).show(|ui| {
            ui.set_width(MENU);
            if widgets::new_row(ui, "New worktree…", free) {
                go = Some(Mode::NewWorktree);
            }
            section(ui, "Worktrees");
            ScrollArea::vertical().max_height(360.0).show(ui, |ui| {
                for w in &repo.worktrees {
                    let tip = w.branch.as_ref().and_then(|b| repo.branches.iter().find(|x| !x.remote && x.name == *b)).map(|b| b.tip.clone());
                    let on = w.branch.clone().unwrap_or_else(|| format!("at {}", w.commit.chars().take(8).collect::<String>()));
                    let second = tip.as_ref().map_or(String::new(), |t| format!("{}  {}", t.short, t.subject));
                    let r = git_item(ui, w.current, true, &w.name(), &on, &second, 0.0);
                    if r.on_hover_text(w.path.to_string_lossy()).clicked() {
                        self.open_worktree(&w.path);
                        ui.close();
                    }
                }
            });
        });

        let r = widgets::dropdown(ui, Icon::Branch, &head, branch_w, self.git.busy).on_hover_text(repo.head_tip());
        egui::Popup::menu(&r).width(MENU).show(|ui| {
            ui.set_width(MENU);
            if widgets::new_row(ui, "New branch…", free) {
                go = Some(Mode::NewBranch);
            }
            if repo.stashes.is_empty() && !repo.changes.is_empty() && widgets::new_row(ui, "Stash the changes…", free) {
                go = Some(Mode::NewStash);
            }
            const MOST: usize = 60;
            ScrollArea::vertical().max_height(440.0).show(ui, |ui| {
                for (title, remote) in [("Local", false), ("Remote", true)] {
                    let all: Vec<_> = repo.branches.iter().filter(|b| b.remote == remote).collect();
                    if all.is_empty() {
                        continue;
                    }
                    section(ui, title);
                    for b in all.iter().take(MOST) {
                        let t = &b.tip;
                        let who = if t.id.is_empty() { String::new() } else { format!("{}, {}", t.author, git::ago(t.time)) };
                        let r = git_item(ui, b.current, b.elsewhere.is_none(), &b.name, &who, &format!("{}  {}", t.short, t.subject), 0.0);
                        let r = r.on_hover_ui(|ui| branch_tip(ui, b));
                        if r.clicked() {
                            self.switch_branch(b);
                            ui.close();
                        }
                    }
                    if all.len() > MOST && ui.button(RichText::new(format!("Find one of {} more…", all.len() - MOST)).color(c.tx2)).clicked() {
                        go = Some(Mode::Branch);
                    }
                }
            });
        });

        if !repo.stashes.is_empty() {
            let n = if repo.stashes.len() == 1 { "One stash".to_string() } else { format!("{stashes} stashes") };
            let r = widgets::dropdown(ui, Icon::Stash, &stashes, stash_w - 6.0, false).on_hover_text(format!("{n}: changes put away for later"));
            egui::Popup::menu(&r).width(MENU).show(|ui| {
                ui.set_width(MENU);
                if widgets::new_row(ui, "New stash…", free && !repo.changes.is_empty()) {
                    go = Some(Mode::NewStash);
                }
                section(ui, "Stashes");
                ScrollArea::vertical().max_height(400.0).show(ui, |ui| {
                    for s in &repo.stashes {
                        self.stash_item(ui, s, free);
                    }
                });
            });
        }
        if let Some(m) = go {
            self.branch_from = None;
            self.request = Some(Request::Menu(m));
        }
    }

    // A stash, and at its right what can be done with it.
    fn stash_item(&mut self, ui: &mut Ui, s: &git::Stash, free: bool) {
        let (text, branch) = s.parts();
        let r = git_item(ui, false, true, &text, "", &format!("on {branch}, {}", git::since(s.time)), 150.0);
        let row = r.rect;
        r.on_hover_text(&s.text);
        let mut ui = ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_min_max(pos2(row.right() - 160.0, row.top()), row.max - vec2(6.0, 0.0))).layout(egui::Layout::right_to_left(egui::Align::Center)));
        ui.spacing_mut().item_spacing.x = 4.0;
        if Btn::icon_only(Icon::Trash, "Delete the stash").small().quiet().enabled(free).show(&mut ui).on_hover_text("Delete it, after a question").clicked() {
            self.drop_stash(s);
            ui.close();
        }
        if Btn::new("Apply").small().line().enabled(free).show(&mut ui).on_hover_text("Put the changes back and keep the stash (git stash apply)").clicked() {
            self.unstash(s, false);
            ui.close();
        }
        if Btn::new("Pop").small().line().enabled(free).show(&mut ui).on_hover_text("Put the changes back and delete the stash (git stash pop)").clicked() {
            self.unstash(s, true);
            ui.close();
        }
    }

    // The lower left panel: the breakpoints, or the commits.
    fn lower_left(&mut self, ui: &mut Ui) {
        ui.spacing_mut().item_spacing.y = 0.0;
        if self.git.repo.is_none() || !self.git_tab {
            return self.breakpoints_pane(ui);
        }
        self.git.want_log();
        let mut commit = false;
        widgets::bar(ui, theme::TAB_H, (2.0, 8.0), |ui| lower_tabs(ui, &mut self.git_tab), |ui| {
            let r = Btn::new("Commit").small().quiet().show(ui).on_hover_text("Add files and write a commit");
            commit = r.clicked();
        });
        widgets::hline(ui);
        if commit {
            let added = self.git.repo.as_ref().is_some_and(|r| r.changes.values().any(|c| c.staged != Staged::No));
            self.request = Some(Request::Menu(if added { crate::palette::Mode::Commit } else { crate::palette::Mode::GitAdd }));
        }
        self.graph(ui);
    }

    // Every commit in a row: its dot on the line of its branch, the branches at it, and its message.
    fn graph(&mut self, ui: &mut Ui) {
        const ROW: f32 = 24.0;
        const STEP: f32 = 11.0;
        const LANES: usize = 9;
        let c = theme::c();
        let Some(repo) = self.git.repo.clone() else { return };
        let log = repo.log.clone();
        if log.commits.is_empty() {
            let text = match &log.error {
                Some(e) => e.clone(),
                None if self.git.reading_log() => "Reading the commits…".into(),
                None => "No commits yet.".into(),
            };
            return note(ui, &text);
        }
        let colors = theme::lanes();
        let color = |n: usize| colors[n % colors.len()];
        let mut act = None;
        let more = log.commits.len() >= git::LOG_MOST;
        ScrollArea::vertical().id_salt("git-graph").auto_shrink(false).show_rows(ui, ROW, log.commits.len() + more as usize, |ui, range| {
            for n in range {
                let (row, r) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::click());
                let p = ui.painter().with_clip_rect(row.intersect(ui.clip_rect()));
                let Some(x) = log.commits.get(n) else {
                    p.text(row.left_center() + vec2(12.0, 0.0), Align2::LEFT_CENTER, format!("Only the last {} commits are listed", git::LOG_MOST), theme::ui(11.0), c.tx3);
                    continue;
                };
                let text = format!("{} {}", x.short(), x.subject());
                r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &text));
                if r.hovered() || r.context_menu_opened() {
                    p.rect_filled(row, 0.0, c.hover);
                }
                let y = row.center().y;
                // columns that are too many lie on the last one
                let at = |lane: usize| row.left() + 14.0 + lane.min(LANES - 1) as f32 * STEP;
                let line = |from: egui::Pos2, to: egui::Pos2, k: usize| {
                    let stroke = Stroke::new(1.75, color(k));
                    if from.x == to.x {
                        p.line_segment([from, to], stroke);
                    } else {
                        let bend = vec2(0.0, (to.y - from.y) * 0.55);
                        p.add(egui::epaint::CubicBezierShape::from_points_stroke([from, from + bend, to - bend, to], false, Color32::TRANSPARENT, stroke));
                    }
                };
                for (a, b, k) in n.checked_sub(1).and_then(|m| log.commits.get(m)).map_or(&[][..], |u| &u.down[..]) {
                    line(pos2(at(*a), y - ROW), pos2(at(*b), y), *k);
                }
                for (a, b, k) in &x.down {
                    line(pos2(at(*a), y), pos2(at(*b), y + ROW), *k);
                }
                let dot = pos2(at(x.lane), y);
                let own = color(x.color);
                p.circle_filled(dot, 6.0, if r.hovered() { c.hover } else { c.panel });
                if x.head {
                    // where we are
                    p.circle_filled(dot, 5.5, own);
                    p.circle_filled(dot, 3.0, c.panel);
                    p.circle_filled(dot, 1.5, own);
                } else if x.parents.len() > 1 {
                    p.circle_stroke(dot, 3.25, Stroke::new(1.75, own));
                } else {
                    p.circle_filled(dot, 4.0, own);
                }
                let mut left = row.left() + 14.0 + log.lanes.min(LANES) as f32 * STEP + 2.0;
                // who and when, when there is room for it
                let mut right = row.right() - 12.0;
                if row.width() > 460.0 {
                    p.text(pos2(right, y), Align2::RIGHT_CENTER, git::ago(x.time), theme::ui(11.0), c.tx3);
                    p.text(pos2(right - 64.0, y), Align2::RIGHT_CENTER, widgets::elided(ui, &x.author, &theme::ui(11.0), 110.0), theme::ui(11.0), c.tx3);
                    right -= 186.0;
                }
                let font = theme::medium(10.5);
                // in a narrow panel one name and how many more: the message needs the room
                let wide = row.width() > 400.0;
                let names = x.names(repo.branch.as_deref());
                let shown_names = if wide { names.len() } else { 1 };
                for name in names.iter().copied().take(shown_names) {
                    let room = right - left - 40.0;
                    if room < 30.0 {
                        break;
                    }
                    let tag = name.strip_prefix("tag: ");
                    let shown = widgets::elided(ui, tag.unwrap_or(name), &font, room.min(if wide { 170.0 } else { 100.0 }));
                    let chip = Rect::from_min_size(pos2(left, y - 8.0), vec2(widgets::text_w(ui, &shown, &font) + 10.0, 16.0));
                    let here = x.head && repo.branch.as_deref() == Some(name);
                    if here {
                        p.rect_filled(chip, 4.0, own);
                    } else {
                        p.rect(chip, 4.0, c.raised, Stroke::new(1.0, if tag.is_some() { c.line2 } else { own }), egui::StrokeKind::Inside);
                    }
                    p.text(chip.center(), Align2::CENTER_CENTER, shown, font.clone(), if here { c.panel } else { c.tx });
                    left = chip.right() + 4.0;
                }
                if names.len() > shown_names {
                    left = p.text(pos2(left, y), Align2::LEFT_CENTER, format!("+{}", names.len() - shown_names), theme::ui(10.5), c.tx3).right() + 3.0;
                }
                let font = theme::ui(12.0);
                p.text(pos2(left + 2.0, y), Align2::LEFT_CENTER, widgets::elided(ui, x.subject(), &font, right - left - 2.0), font, if x.head { c.tx } else { c.tx2 });
                r.context_menu(|ui| self.commit_menu(ui, &repo, x, &mut act));
                r.on_hover_ui(|ui| commit_tip(ui, x));
            }
        });
        match act {
            Some(GraphAct::Switch(b)) => self.switch_branch(&b),
            Some(GraphAct::Checkout(x)) => self.checkout(&x),
            Some(GraphAct::Branch(x)) => {
                self.branch_from = Some(x);
                self.request = Some(Request::Menu(crate::palette::Mode::NewBranch));
            }
            None => {}
        }
    }

    fn commit_menu(&self, ui: &mut Ui, repo: &Repo, x: &git::Commit, act: &mut Option<GraphAct>) {
        let free = !self.git.busy;
        for b in repo.branches.iter().filter(|b| b.tip.id == x.id && !b.current) {
            let r = ui.add_enabled(free && b.elsewhere.is_none(), egui::Button::new(format!("Load the branch {}", b.name)));
            if r.on_disabled_hover_text("It is checked out in another worktree").clicked() {
                *act = Some(GraphAct::Switch(b.clone()));
            }
        }
        let r = ui.add_enabled(free && !x.head, egui::Button::new("Load this commit"));
        if r.on_hover_text("Its files are put on disk (git switch --detach). You are on no branch then: switch to one to go back, or make a new one here.").clicked() {
            *act = Some(GraphAct::Checkout(x.clone()));
        }
        if ui.add_enabled(free, egui::Button::new("New branch here…")).clicked() {
            *act = Some(GraphAct::Branch(x.clone()));
        }
        ui.separator();
        if ui.button("Copy the hash").clicked() {
            ui.ctx().copy_text(x.id.clone());
        }
        if ui.button("Copy the message").clicked() {
            ui.ctx().copy_text(x.message.clone());
        }
    }

    fn breakpoints_pane(&mut self, ui: &mut Ui) {
        let c = theme::c();
        ui.spacing_mut().item_spacing.y = 0.0;
        let mut add = None;
        let mut delete_all = false;
        let git = self.git.repo.is_some();
        let mut tab = self.git_tab;
        let (height, left) = if git { (theme::TAB_H, 2.0) } else { (theme::HEAD_H, 12.0) };
        let title = |ui: &mut Ui| {
            if git {
                lower_tabs(ui, &mut tab);
            } else {
                ui.label(RichText::new("Breakpoints").font(theme::semibold(13.0)).color(c.tx));
            }
        };
        widgets::bar(ui, height, (left, 8.0), title, |ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            let n = self.breakpoints.len();
            let r = Btn::icon_only(Icon::Trash, "Delete all breakpoints").small().quiet().enabled(n > 0).show(ui).on_hover_text("Delete all");
            egui::Popup::menu(&r).show(|ui| {
                if ui.button(if n == 1 { "Delete the breakpoint".to_string() } else { format!("Delete all {n} breakpoints") }).clicked() {
                    delete_all = true;
                }
            });
            let r = Btn::icon_only(Icon::Plus, "Add a function breakpoint").small().quiet().show(ui).on_hover_text("Break at a function");
            egui::Popup::menu(&r).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| {
                ui.horizontal(|ui| {
                    let r = ui.add(widgets::mono_field(&mut self.new_bp, "Function name", 170.0));
                    let enter = r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                    if !enter && ui.memory(|m| m.focused().is_none()) {
                        r.request_focus();
                    }
                    if (Btn::new("Add").line().show(ui).clicked() || enter) && !self.new_bp.trim().is_empty() {
                        add = Some(std::mem::take(&mut self.new_bp).trim().to_string());
                        ui.close();
                    }
                });
            });
        });
        self.git_tab = tab;
        if git {
            widgets::hline(ui);
            ui.add_space(8.0);
        }
        if let Some(name) = add {
            self.add_breakpoint(Where::Function(name));
        }
        if delete_all {
            self.delete_all_breakpoints();
        }
        Frame::new().inner_margin(Margin { left: 12, right: 12, top: 0, bottom: 8 }).show(ui, |ui| {
            // Turned off, but the session still has them: show the chip's own breakpoints already.
            let leaving_sw = self.software_bps() && !self.cfg.software_breakpoints;
            let wanted = self.breakpoints.iter().filter(|b| b.enabled).count();
            let used = if leaving_sw { self.hw_bps.map_or(wanted, |n| wanted.min(n as usize)) } else { self.hw_in_use() };
            const MDB_SKID: &str = "The chip halts after the breakpoint's instruction has run: on a function call you stop at the first line of that function.";
            let icsp = self.cfg.debugger == crate::project::DebugWith::OpenIcsp;
            let skid = if icsp { "The program stops before the breakpoint's instruction runs." } else { MDB_SKID };
            let (text, tip) = if self.software_bps() && !leaving_sw && icsp {
                (format!("{used} breakpoints, no limit"), format!("One is in the chip, the others in flash. Flash is written only when the program runs on and one of those has changed. {skid}"))
            } else if self.software_bps() && !leaving_sw {
                (format!("{used} software breakpoints, no limit"), format!("Each set or clear rewrites a flash page: slower, and it wears the flash. {skid}"))
            } else {
                if let Some(n) = self.hw_bps.filter(|n| (1..=32).contains(n)) {
                    widgets::meter(ui, used, n as usize);
                    ui.add_space(6.0);
                }
                let split = self.hw.filter(|b| b.simple > 0).map_or(String::new(), |b| format!("{}. ", b.text()));
                let more = if self.sw_support == Some(false) { "" } else { "Software breakpoints (Settings > Project) have no limit. " };
                let text = match self.hw_bps {
                    Some(n) => format!("{used} of {n} hardware breakpoints used"),
                    None if self.cfg.tool == "sim" => format!("{used} breakpoints, no limit in the simulator"),
                    None => format!("{used} of ? hardware breakpoints used"),
                };
                (text, format!("{split}{more}{skid}"))
            };
            ui.label(widgets::small(text)).on_hover_text(tip);
            let note = if leaving_sw {
                let waiting = wanted - used;
                let wait = if waiting > 0 { format!(" ({waiting} will wait)") } else { String::new() };
                format!("Press Debug to switch{wait}. Until then this session keeps software breakpoints.")
            } else if self.software_bps() != self.cfg.software_breakpoints {
                "Press Debug to switch to software breakpoints.".into()
            } else {
                String::new()
            };
            if !note.is_empty() {
                ui.add(egui::Label::new(widgets::small(note)).wrap());
            }
        });
        let mut toggle = None;
        let mut delete = None;
        let mut goto = None;
        ScrollArea::vertical().id_salt("breakpoints").auto_shrink(false).show(ui, |ui| {
            if self.breakpoints.is_empty() {
                Frame::new().inner_margin(Margin::symmetric(12, 4)).show(ui, |ui| ui.add(egui::Label::new(widgets::faint("Click beside a line number to add one.")).wrap()));
            }
            for b in &self.breakpoints {
                let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), theme::ROW_H), Sense::hover());
                let id = Id::unique(("breakpoint", b.id));
                let over = ui.rect_contains_pointer(row);
                let p = ui.painter();
                if over {
                    p.rect_filled(row, 0.0, c.hover);
                }
                let y = row.center().y;
                // the dot turns it on and off
                let dot = Rect::from_center_size(pos2(row.left() + 18.0, y), vec2(20.0, 20.0));
                let r = ui.interact(dot, id.with("on"), Sense::click());
                r.widget_info(|| egui::WidgetInfo::selected(egui::Role::CheckBox, true, b.enabled, "Breakpoint enabled"));
                match &b.state {
                    BpState::Pending => widgets::spinner(ui, p, dot.center(), 5.0, c.bp),
                    BpState::Error(_) | BpState::Waiting => diamond(p, dot.center(), c.warn),
                    _ if b.enabled => {
                        p.circle_filled(dot.center(), 5.0, c.bp);
                    }
                    _ => {
                        p.circle_stroke(dot.center(), 4.25, Stroke::new(1.5, c.bp));
                    }
                }
                let tip = match &b.state {
                    BpState::Error(e) => e.clone(),
                    BpState::Waiting => {
                        let n = self.hw_bps.unwrap_or(0);
                        format!("Not active: this chip has {n} hardware breakpoint{}, in use now. Turn another one off and this one is set{}.", if n == 1 { "" } else { "s" }, if self.cfg.software_breakpoints { ", or press Debug to start using software breakpoints" } else if self.sw_support == Some(false) { "" } else { ", or turn on software breakpoints in Settings > Project" })
                    }
                    _ if b.enabled => "Turn off".into(),
                    _ => "Turn on".into(),
                };
                if r.on_hover_text(tip).clicked() {
                    toggle = Some((b.id, !b.enabled));
                }
                let right = Rect::from_min_max(pos2(row.right() - 76.0, row.top()), pos2(row.right() - 12.0, row.bottom()));
                let label = Rect::from_min_max(pos2(row.left() + 32.0, row.top()), pos2(right.left() - 4.0, row.bottom()));
                p.with_clip_rect(label.intersect(p.clip_rect())).text(label.left_center(), Align2::LEFT_CENTER, self.label_of(b), theme::mono(12.0), if b.enabled { c.tx } else { c.tx2 });
                let r = ui.interact(label, id.with("label"), Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
                if r.clicked() {
                    goto = Some(b.at.clone());
                }
                r.context_menu(|ui| {
                    if ui.button(if b.enabled { "Turn off" } else { "Turn on" }).clicked() {
                        toggle = Some((b.id, !b.enabled));
                    }
                    if ui.button("Delete").clicked() {
                        delete = Some(b.id);
                    }
                });
                if over {
                    let x = Rect::from_center_size(pos2(row.right() - 20.0, y), vec2(20.0, 20.0));
                    let r = ui.interact(x, id.with("delete"), Sense::click());
                    r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "Delete breakpoint"));
                    if r.hovered() {
                        p.rect_filled(x, 4.0, c.press);
                    }
                    icons::paint(p, Rect::from_center_size(x.center(), vec2(12.0, 12.0)), Icon::Close, c.tx2);
                    if r.on_hover_text("Delete").clicked() {
                        delete = Some(b.id);
                    }
                } else {
                    let (text, color) = match (&b.state, b.address) {
                        (BpState::Error(_), _) => ("not set".to_string(), c.warn),
                        (BpState::Waiting, _) => ("waiting".to_string(), c.warn),
                        _ if b.temporary => ("cursor".to_string(), c.tx3),
                        _ if !b.enabled => ("off".to_string(), c.tx3),
                        (_, Some(a)) => (format!("0x{a:X}"), c.tx3),
                        _ => (String::new(), c.tx3),
                    };
                    p.text(right.right_center(), Align2::RIGHT_CENTER, text, theme::mono(12.0), color);
                }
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

    // ---- right: call stack, locals and watches

    fn what_panel(&mut self, ui: &mut Ui) {
        ui.spacing_mut().item_spacing.y = 0.0;
        let room = ui.available_height();
        self.stack_pane(ui);
        ui.add_space(8.0);
        widgets::hline(ui);
        self.locals_pane(ui, (room * 0.34).max(96.0));
        ui.add_space(8.0);
        widgets::hline(ui);
        self.watches_pane(ui);
    }

    fn stack_pane(&mut self, ui: &mut Ui) {
        let c = theme::c();
        let old = self.shown_target() != Target::Halted;
        widgets::head(ui, "Call stack", |ui| {
            if old && !self.frames.is_empty() {
                ui.add_space(4.0);
                ui.label(widgets::faint("at the last stop"));
            }
        });
        if self.frames.is_empty() {
            note(ui, "Shown when the target stops.");
            return;
        }
        self.frame = self.frame.min(self.frames.len() - 1);
        let mut pick = None;
        ScrollArea::vertical().id_salt("stack").max_height(theme::ROW_H * 6.0).auto_shrink([false, true]).show(ui, |ui| {
            for (i, f) in self.frames.iter().enumerate() {
                let (row, r) = ui.allocate_exact_size(vec2(ui.available_width(), theme::ROW_H), Sense::click());
                let on = i == self.frame;
                // amber is only for the frame where the target stopped
                let (bg, name, at) = match (old, on, i) {
                    (true, _, _) => (None, c.tx3, c.tx3),
                    (false, true, 0) => (Some(c.stop_bg), c.stop, c.stop),
                    (false, true, _) => (Some(c.sel), c.tx, c.tx2),
                    _ => (None, c.tx, c.tx3),
                };
                let p = ui.painter();
                if let Some(bg) = bg.or(r.hovered().then_some(c.hover)) {
                    p.rect_filled(row, 0.0, bg);
                }
                let func = f.text.split(" (").next().unwrap_or(&f.text);
                let place = match (&f.file, f.line) {
                    (Some(file), Some(l)) => format!("{}:{l}", file_name(Path::new(file))),
                    _ => String::new(),
                };
                let font = if on && !old { theme::mono_semibold(12.0) } else { theme::mono(12.0) };
                let right = row.right() - 12.0;
                let w = widgets::text_w(ui, &place, &theme::mono(12.0));
                p.text(pos2(right, row.center().y), Align2::RIGHT_CENTER, place, theme::mono(12.0), at);
                let left = Rect::from_min_max(pos2(row.left() + 12.0, row.top()), pos2(right - w - 8.0, row.bottom()));
                p.with_clip_rect(left.intersect(p.clip_rect())).text(left.left_center(), Align2::LEFT_CENTER, func, font, name);
                r.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, on, func));
                if r.on_hover_text(&f.text).clicked() {
                    pick = Some(i);
                }
            }
        });
        if let Some(i) = pick {
            self.frame = i;
            if let Some((f, l)) = self.frames[i].file.clone().zip(self.frames[i].line) {
                self.source.show_line(Path::new(&f), l);
            }
        }
    }

    // The locals of the frame picked in the call stack.
    fn locals_pane(&mut self, ui: &mut Ui, max: f32) {
        let old = self.shown_target() != Target::Halted;
        widgets::head(ui, "Locals", |ui| {
            if old && !self.frames.is_empty() {
                ui.add_space(4.0);
                ui.label(widgets::faint("at the last stop"));
            }
        });
        let i = self.frame;
        let empty = self.locals.get(i).is_none_or(Vec::is_empty);
        if self.frames.is_empty() || empty {
            note(ui, if self.frames.is_empty() { "Shown when the target stops." } else { "This function has none." });
            return;
        }
        let fixed = self.fixed_reason();
        let mut cx = WatchCx {
            formats: &self.formats,
            editing: &mut self.editing,
            changed: &self.locals_changed,
            can_edit: !old,
            fixed,
            old,
            live: false,
            dots: false,
            acts: Vec::new(),
        };
        ScrollArea::vertical().id_salt(("locals", i)).max_height(max).auto_shrink([false, true]).show(ui, |ui| {
            for n in self.locals.get(i).into_iter().flatten() {
                watch_rows(ui, n, &format!("#{i}/{}", n.name), &n.name, 0, None, &mut cx);
            }
        });
        let acts = std::mem::take(&mut cx.acts);
        self.watch_acts(acts);
    }

    fn watches_pane(&mut self, ui: &mut Ui) {
        let target = self.shown_target();
        let old = target != Target::Halted;
        widgets::head(ui, "Watches", |ui| {
            ui.add_space(4.0);
            ui.label(RichText::new("Live").font(theme::medium(12.0)));
            widgets::toggle(ui, &mut self.sample.on, "Live").on_hover_text("Live sampling: read the watches marked with a green dot while the target runs. Marking a watch turns this on; turn it off to pause all of them.");
        });
        Frame::new().inner_margin(Margin { left: 12, right: 12, top: 0, bottom: 8 }).show(ui, |ui| {
            let r = ui.add(widgets::mono_field(&mut self.new_watch, "Add a variable, struct or expression", ui.available_width()));
            if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) && !self.new_watch.trim().is_empty() {
                let e = std::mem::take(&mut self.new_watch);
                self.add_watch(e);
                r.request_focus();
            }
        });
        let (live, all) = (self.user_watches().filter(|w| w.live).count(), self.user_watches().count());
        let foot = if live > 0 { 38.0 } else { 0.0 };
        let changed: HashSet<String> = self.user_watches().flat_map(|w| w.changed.iter().cloned()).collect();
        let mut cx = WatchCx {
            formats: &self.formats,
            editing: &mut self.editing,
            changed: &changed,
            can_edit: !old,
            fixed: "This is an expression MDB works out, not a variable with an address, so it cannot be changed",
            old,
            live: false,
            dots: true,
            acts: Vec::new(),
        };
        let height = (ui.available_height() - foot).max(theme::ROW_H);
        ScrollArea::vertical().id_salt("watches").max_height(height).min_scrolled_height(0.0).auto_shrink(false).show(ui, |ui| {
            for w in self.watches.iter().filter(|w| w.owner.is_none()) {
                cx.live = w.live && target == Target::Running;
                match &w.value {
                    Some(Ok(n)) => watch_rows(ui, n, &format!("/{}", n.name), &w.expr, 0, Some(w), &mut cx),
                    Some(Err(e)) => message_row(ui, w, e, theme::c().err, &mut cx),
                    None => message_row(ui, w, "not read yet", theme::c().tx3, &mut cx),
                }
            }
            if all == 0 {
                note(ui, "None yet. Type one above, or right-click a variable in the source or in Locals.");
            }
        });
        let acts = std::mem::take(&mut cx.acts);
        self.watch_acts(acts);
        if live > 0 {
            widgets::hline(ui);
            Frame::new().inner_margin(Margin::symmetric(12, 5)).show(ui, |ui| {
                widgets::warning(ui, &format!("{live} of {all} live. Each read halts the CPU briefly.")).on_hover_text("Timers and peripherals keep running during a read.");
            });
        }
    }

    fn watch_acts(&mut self, acts: Vec<WatchAct>) {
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
                WatchAct::Say(why) => self.status = why.into(),
            }
        }
    }

    // ---- the tools below the source

    fn tools_panel(&mut self, ui: &mut Ui) {
        ui.spacing_mut().item_spacing.y = 0.0;
        let c = theme::c();
        let before = self.bottom_tab;
        self.select_all_keys(ui);
        let mut items = vec![Tab::new(BottomTab::Console, "Console"), Tab::new(BottomTab::Memory, "Memory"), Tab::new(BottomTab::Sfr, "SFRs")];
        if self.cfg.syslog.is_some() {
            items.push(Tab::new(BottomTab::Log, "Log"));
        }
        let mut build = Tab::new(BottomTab::Build, "Build");
        if self.build_result() == Some(false) {
            build.badge = Some((Icon::Error, c.err, "The build failed".into()));
        } else if self.build_result() == Some(true) && self.build.lines.lock().unwrap().iter().any(|l| line_level(l) == Level::Warning) {
            build.badge = Some((Icon::Warning, c.warn, "The build has warnings".into()));
        }
        items.push(build);
        let mut first = true;
        for (i, m) in self.mods.list.iter().enumerate().filter(|(_, m)| m.as_tab()) {
            let badge = m.error.as_ref().map(|e| (Icon::Error, c.err, e.clone()));
            items.push(Tab { value: BottomTab::Mod(i), label: m.title(), badge, split: std::mem::take(&mut first) });
        }
        let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width(), theme::TAB_H), Sense::hover());
        let mut tab = self.bottom_tab;
        {
            // many mods: the tabs scroll, Mods stays at the right
            let left = Rect::from_min_max(bar.min + vec2(6.0, 0.0), bar.max - vec2(84.0, 0.0));
            let mut ui = ui.new_child(egui::UiBuilder::new().max_rect(left).layout(egui::Layout::left_to_right(egui::Align::Center)));
            ScrollArea::horizontal().id_salt("tool-tabs").scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden).show(&mut ui, |ui| widgets::tabs(ui, "bottom-tabs", &mut tab, &items, theme::TAB_H));
        }
        drop(items);
        self.bottom_tab = tab;
        self.text_all &= tab == before;
        {
            let right = Rect::from_min_max(pos2(bar.right() - 84.0, bar.top()), bar.max - vec2(8.0, 0.0));
            let mut ui = ui.new_child(egui::UiBuilder::new().max_rect(right).layout(egui::Layout::right_to_left(egui::Align::Center)));
            self.mods_menu(&mut ui);
        }
        if self.bottom_tab != before && self.target == Target::Halted {
            match self.bottom_tab {
                BottomTab::Log => self.read_log(),
                BottomTab::Sfr if self.sfr_view.auto => self.read_sfrs(),
                _ => {}
            }
        }
        widgets::hline(ui);
        match self.bottom_tab {
            BottomTab::Console => self.console_pane(ui),
            BottomTab::Memory => self.memory_pane(ui),
            BottomTab::Sfr => self.sfr_pane(ui),
            BottomTab::Log => self.log_pane(ui),
            BottomTab::Build => self.build_pane(ui),
            BottomTab::Mod(i) => {
                let mut actions = Vec::new();
                let mut place = None;
                if let Some(m) = self.mods.list.get(i) {
                    Frame::new().inner_margin(Margin::symmetric(12, 6)).show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 4.0;
                        place = mod_body(ui, m, self.remote.is_some(), &mut self.sample.on, &mut actions);
                    });
                }
                for a in actions {
                    self.mod_action(a);
                }
                if let Some(p) = place {
                    self.place_mod(i, p);
                }
            }
        }
    }

    // Every line of the Console and Build tabs is a label of its own, and only those on screen
    // exist, so the labels cannot select or copy the whole text. Cmd+A does it here.
    fn select_all_keys(&mut self, ui: &Ui) {
        if ui.input(|i| i.pointer.primary_pressed()) {
            self.text_active = ui.input(|i| i.pointer.interact_pos()).is_some_and(|p| ui.max_rect().contains(p));
            self.text_all = false;
        }
        if !matches!(self.bottom_tab, BottomTab::Console | BottomTab::Build) || ui.ctx().egui_wants_keyboard_input() {
            self.text_all = false;
            return;
        }
        if self.text_active && ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, Key::A)) {
            self.text_all = true;
            ui.ctx().plugin::<egui::text_selection::LabelSelectionState>().lock().clear_selection();
        }
        if self.text_all && ui.input(|i| i.key_pressed(Key::Escape)) {
            self.text_all = false;
        }
        if self.text_all && ui.input(|i| i.events.contains(&egui::Event::Copy)) {
            ui.ctx().copy_text(self.all_text());
        }
    }

    // everything in the Console or the Build tab
    fn all_text(&self) -> String {
        match self.bottom_tab {
            BottomTab::Build => self.build.lines.lock().unwrap().join("\n"),
            _ => self.console_rows().map(|(text, kind)| console_text(text, *kind)).collect::<Vec<_>>().join("\n"),
        }
    }

    // A right click anywhere in the Console or Build text. Its lines are labels that take the click
    // for themselves, so the place counts here and not what is under the mouse.
    fn text_menu(&mut self, ui: &Ui) {
        let area = ui.available_rect_before_wrap();
        let id = Id::unique(("text-menu", self.bottom_tab == BottomTab::Build));
        let over = ui.input(|i| i.pointer.secondary_clicked() && i.pointer.interact_pos().is_some_and(|p| area.contains(p)));
        let here = over && ui.input(|i| i.pointer.interact_pos()).and_then(|p| ui.ctx().layer_id_at(p)).is_none_or(|l| l == ui.layer_id());
        egui::Popup::new(id, ui.ctx().clone(), egui::PopupAnchor::PointerFixed, ui.layer_id()).kind(egui::PopupKind::Menu).layout(egui::Layout::top_down_justified(egui::Align::Min)).style(egui::containers::menu::menu_style).open_memory(here.then_some(egui::SetOpenCommand::Bool(true))).show(|ui| {
            ui.set_min_width(150.0);
            let keys = |k: &str| crate::settings::parse(k).map(|s| crate::settings::symbols(&s)).unwrap_or_default();
            if ui.add(egui::Button::new("Select all").shortcut_text(keys("Cmd+A"))).clicked() {
                (self.text_all, self.text_active) = (true, true);
                ui.close();
            }
            if ui.button("Copy all").clicked() {
                ui.ctx().copy_text(self.all_text());
                ui.close();
            }
            ui.separator();
            if ui.button("Clear").clicked() {
                self.text_all = false;
                if self.bottom_tab == BottomTab::Build { self.clear_build() } else { self.clear_console() }
                ui.close();
            }
        });
    }

    // the console lines on show
    fn console_rows(&self) -> impl Iterator<Item = &(String, LineKind)> {
        self.console.iter().filter(|(_, k)| self.show_noise || *k != LineKind::Noise)
    }

    fn mods_menu(&mut self, ui: &mut Ui) {
        let r = Btn::new("Mods").small().quiet().chevron().show(ui).on_hover_text("This project's custom screens");
        let mut reload = false;
        let mut new_mod = false;
        let mut placed = None;
        egui::Popup::menu(&r).show(|ui| {
            if self.mods.list.is_empty() {
                ui.label(widgets::small("No mods yet"));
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
            let no = self.no_changes();
            if ui.add_enabled(no.is_none(), egui::Button::new("New mod")).on_disabled_hover_text(no.unwrap_or("")).clicked() {
                new_mod = true;
                ui.close();
            }
            if self.remote.is_none() && ui.button(if cfg!(target_os = "macos") { "Reveal mods folder in Finder" } else { "Show mods folder" }).on_hover_text(self.mods.dir.to_string_lossy()).clicked() {
                let _ = self.files.create_folders(&self.mods.dir);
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
            let n = (1..).find(|n| self.files.kind(&self.mods.dir.join(format!("mod-{n}"))).is_none()).unwrap_or(1);
            let id = format!("mod-{n}");
            match mods::create(&self.files, &self.mods.dir, &id) {
                Ok(folder) => {
                    self.status = format!("new mod in {}", folder.display());
                    reload = true;
                    if self.remote.is_none() {
                        crate::files::open_external(folder.as_os_str(), false);
                    }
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
                .default_pos([theme::LEFT_W + 40.0 + 24.0 * i as f32, theme::TOOLBAR_H + 60.0 + 24.0 * i as f32])
                .show(&ctx, |ui| mod_body(ui, m, self.remote.is_some(), &mut self.sample.on, &mut actions));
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
        let c = theme::c();
        egui::Panel::bottom("console-input").exact_size(42.0).resizable(false).frame(Frame::new()).show(ui, |ui| {
            let mut clear = false;
            let (row, _) = ui.allocate_exact_size(ui.available_size(), Sense::hover());
            let mut ui = ui.new_child(egui::UiBuilder::new().max_rect(row.shrink2(vec2(12.0, 0.0))).layout(egui::Layout::right_to_left(egui::Align::Center)));
            if Btn::new("Clear").small().quiet().show(&mut ui).clicked() {
                clear = true;
            }
            let icsp = self.cfg.debugger == crate::project::DebugWith::OpenIcsp;
            if !icsp {
                ui.checkbox(&mut self.show_noise, widgets::small("JVM log lines"));
            }
            let w = ui.available_width();
            let r = ui.add(widgets::mono_field(&mut self.console_input, if icsp { "OPEN-ICSP command" } else { "MDB command" }, w));
            if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                self.console_command();
                r.request_focus();
            }
            if clear {
                self.clear_console();
            }
        });
        self.text_menu(ui);
        let rows: Vec<&(String, LineKind)> = self.console_rows().collect();
        Frame::new().inner_margin(Margin { left: 14, right: 4, top: 6, bottom: 2 }).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            ScrollArea::both().id_salt("console").auto_shrink(false).stick_to_bottom(true).show_rows(ui, theme::LINE_H, rows.len(), |ui, range| {
                for (text, kind) in &rows[range] {
                    if self.text_all {
                        selected_row(ui);
                    }
                    let (font, color) = match kind {
                        LineKind::Command => (theme::mono_semibold(12.0), c.blue),
                        LineKind::Reply => (theme::mono(12.0), c.tx),
                        LineKind::Noise => (theme::mono(12.0), c.tx3),
                    };
                    mono_line(ui, RichText::new(console_text(text, *kind)).font(font).color(color));
                }
            });
        });
    }

    fn memory_pane(&mut self, ui: &mut Ui) {
        let c = theme::c();
        let can = self.shown_target() == Target::Halted;
        Frame::new().inner_margin(Margin { left: 12, right: 12, top: 8, bottom: 6 }).show(ui, |ui| {
            ui.horizontal(|ui| {
                let r = ui.add(widgets::mono_field(&mut self.memory.input, "0x1050, symbol or SFR", 190.0));
                let enter = r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                ui.label(widgets::small("Words"));
                ui.add(egui::DragValue::new(&mut self.memory.count).range(1..=4096));
                let program_space = self.cfg.family.is_none_or(|f| f.program_memory());
                ui.label(widgets::small(if self.memory.program && program_space { "24-bit".to_string() } else { format!("{}-bit", 8 * self.unit()) }));
                if program_space {
                    ui.checkbox(&mut self.memory.program, widgets::small("Program memory"));
                }
                if (Btn::new("Read").small().line().enabled(can).show(ui).clicked() || (enter && can)) && !self.memory.input.is_empty() {
                    self.read_memory();
                }
            });
            if let Some(e) = &self.memory.error {
                widgets::warning(ui, e);
            }
        });
        let Some(base) = self.memory.base else {
            note(ui, "Reading needs a stopped target. What you read is read again at every stop.");
            return;
        };
        let program = self.memory.program && self.cfg.family.is_none_or(|f| f.program_memory());
        let unit = self.unit() as usize;
        let per_row = 16 / unit;
        let step = if program { 2 } else { unit }; // program memory advances by 2 per 24-bit word
        let rows = self.memory.words.len().div_ceil(per_row);
        Frame::new().inner_margin(Margin { left: 12, right: 4, top: 0, bottom: 4 }).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            ScrollArea::both().id_salt("memory").auto_shrink(false).show_rows(ui, theme::LINE_H, rows, |ui, range| {
                for row in range {
                    let words = &self.memory.words[row * per_row..((row + 1) * per_row).min(self.memory.words.len())];
                    let addr = base + (row * per_row * step) as u32;
                    let width = if program { 6 } else { 2 * unit };
                    let mut hex: Vec<String> = words.iter().map(|w| format!("{w:0width$x}")).collect();
                    // a short last row keeps the text column in place
                    hex.resize(per_row, " ".repeat(width));
                    let ascii: String = if program {
                        String::new()
                    } else {
                        words.iter().flat_map(|w| (0..unit).map(move |i| (*w >> (8 * i)) as u8)).map(|b| if (0x20..0x7f).contains(&b) { b as char } else { '.' }).collect()
                    };
                    let mut job = egui::text::LayoutJob::default();
                    let font = theme::mono(12.0);
                    for (t, color) in [(format!("{addr:08x}   "), c.tx3), (format!("{}   ", hex.join(" ")), c.tx), (ascii, c.tx2)] {
                        job.append(&t, 0.0, egui::TextFormat::simple(font.clone(), color));
                    }
                    mono_line(ui, job);
                }
            });
        });
    }

    fn sfr_pane(&mut self, ui: &mut Ui) {
        if self.sfrs.is_empty() {
            ui.add_space(8.0);
            note(ui, "No SFR list: the device header was not found (set the chip, or paths.sfr_header, in Settings > Project).");
            return;
        }
        let c = theme::c();
        let can = self.shown_target() == Target::Halted;
        let shown = self.shown_sfrs().len();
        Frame::new().inner_margin(Margin { left: 12, right: 12, top: 8, bottom: 6 }).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.add(widgets::mono_field(&mut self.sfr_view.filter, "Filter: RCON, U1", 150.0));
                if Btn::new("Read shown").small().line().enabled(can).show(ui).on_hover_text("Reads only the registers in the list (max 256). Reading some SFRs has side effects, e.g. UxRXREG pops the receive FIFO.").clicked() {
                    self.read_sfrs();
                }
                ui.checkbox(&mut self.sfr_view.auto, widgets::small("At every stop"))
                    .on_hover_text("Read the registers in the list again at every stop (max 256). Reading some SFRs has side effects, e.g. UxRXREG pops the receive FIFO.");
                ui.label(widgets::faint(format!("{shown} of {}", self.sfrs.len())));
            });
        });
        let mut select = None;
        let selected = self.sfr_view.selected.clone();
        let area = ui.available_rect_before_wrap();
        let split = area.left() + (area.width() * 0.36).clamp(210.0, 300.0);
        let mut left = ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_min_max(area.min, pos2(split, area.bottom()))).id_salt("sfr-list"));
        ui.painter().vline(split, area.y_range(), Stroke::new(1.0, c.line));
        {
            let ui = &mut left;
            ui.spacing_mut().item_spacing.y = 0.0;
            let x = |row: Rect| (row.left() + 12.0, row.left() + row.width() * 0.52, row.right() - 14.0);
            let (head, _) = ui.allocate_exact_size(vec2(ui.available_width(), 20.0), Sense::hover());
            let (x0, x1, x2) = x(head);
            for (x, t, align) in [(x0, "Register", Align2::LEFT_CENTER), (x1, "Address", Align2::LEFT_CENTER), (x2, "Value", Align2::RIGHT_CENTER)] {
                ui.painter().text(pos2(x, head.center().y), align, t, theme::medium(11.0), c.tx3);
            }
            let rows: Vec<_> = self.shown_sfrs().into_iter().cloned().collect();
            ScrollArea::vertical().id_salt("sfrs").auto_shrink(false).show_rows(ui, theme::ROW_H, rows.len(), |ui, range| {
                for r in &rows[range] {
                    let (row, resp) = ui.allocate_exact_size(vec2(ui.available_width(), theme::ROW_H), Sense::click());
                    let on = selected.as_deref() == Some(&r.name);
                    resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, on, &r.name));
                    let p = ui.painter();
                    if on || resp.hovered() {
                        p.rect_filled(row, 0.0, if on { c.sel } else { c.hover });
                    }
                    let font = if on { theme::mono_semibold(12.0) } else { theme::mono(12.0) };
                    let (x0, x1, x2) = x(row);
                    let y = row.center().y;
                    let name = Rect::from_min_max(pos2(x0, row.top()), pos2(x1 - 4.0, row.bottom()));
                    p.with_clip_rect(name.intersect(p.clip_rect())).text(pos2(x0, y), Align2::LEFT_CENTER, &r.name, font.clone(), c.tx);
                    p.text(pos2(x1, y), Align2::LEFT_CENTER, format!("{:04X}", r.address), theme::mono(12.0), if on { c.tx2 } else { c.tx3 });
                    let v = self.sfr_value(r);
                    let text = v.map_or("–".to_string(), |v| format!("{v:0w$X}", w = 2 * r.bytes as usize));
                    p.text(pos2(x2, y), Align2::RIGHT_CENTER, text, font, if v.is_some() { c.tx } else { c.tx3 });
                    if resp.clicked() {
                        select = Some(r.name.clone());
                    }
                }
            });
        }
        let mut right = ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_min_max(pos2(split + 14.0, area.top()), area.max - vec2(6.0, 0.0))).id_salt("sfr-bits"));
        ScrollArea::vertical().id_salt("sfr-register").auto_shrink(false).show(&mut right, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            ui.set_max_width(ui.available_width() - 8.0);
            let Some(r) = selected.and_then(|n| self.sfrs.iter().find(|r| r.name == n)) else {
                ui.label(widgets::faint("Select a register to see its bits."));
                return;
            };
            let v = self.sfr_value(r);
            widgets::bar(
                ui,
                22.0,
                (0.0, 0.0),
                |ui| {
                    ui.label(RichText::new(&r.name).font(theme::mono_semibold(14.0)).color(c.tx));
                    ui.label(RichText::new(format!("0x{:04X}", r.address)).font(theme::mono(12.0)).color(c.tx3));
                },
                |ui| {
                    ui.label(match v {
                        Some(v) => RichText::new(format!("0x{v:0w$X}", w = 2 * r.bytes as usize)).font(theme::mono(12.0)).color(c.tx),
                        None => widgets::faint("not read"),
                    });
                },
            );
            ui.add_space(4.0);
            widgets::register(ui, r, v);
        });
        if select.is_some() {
            self.sfr_view.selected = select;
        }
    }

    fn log_pane(&mut self, ui: &mut Ui) {
        let c = theme::c();
        let can = self.shown_target() == Target::Halted;
        Frame::new().inner_margin(Margin { left: 12, right: 12, top: 8, bottom: 4 }).show(ui, |ui| {
            ui.horizontal(|ui| {
                if Btn::new("Read log").small().line().enabled(can).show(ui).clicked() {
                    self.read_log();
                }
                ui.label(widgets::faint("Oldest first")).on_hover_text("RAM log ring. word = module << 10 | code");
            });
            if let Some(e) = &self.log.error {
                widgets::warning(ui, e);
            }
        });
        if self.log.entries.is_empty() {
            return;
        }
        ui.spacing_mut().item_spacing.y = 0.0;
        let row = |ui: &mut Ui, cells: [(String, Color32); 4], font: FontId| {
            let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), theme::ROW_H), Sense::hover());
            if resp.hovered() {
                ui.painter().rect_filled(r, 0.0, c.hover);
            }
            for (x, (text, color)) in [20.0, 64.0, 150.0, 330.0].into_iter().zip(cells) {
                ui.painter().text(pos2(r.left() + x, r.center().y), Align2::LEFT_CENTER, text, font.clone(), color);
            }
        };
        row(ui, ["#", "Word", "Module", "Code"].map(|t| (t.to_string(), c.tx3)), theme::medium(11.0));
        ScrollArea::vertical().id_salt("log").auto_shrink(false).show_rows(ui, theme::ROW_H, self.log.entries.len(), |ui, range| {
            for i in range {
                let e = &self.log.entries[i];
                row(ui, [(i.to_string(), c.tx3), (format!("0x{:04X}", e.word), c.tx), (e.module.to_string(), c.tx), (e.code.to_string(), c.tx)], theme::mono(12.0));
            }
        });
    }

    fn build_pane(&mut self, ui: &mut Ui) {
        let c = theme::c();
        let lines = self.build.lines.lock().unwrap().clone();
        if lines.is_empty() {
            ui.add_space(8.0);
            let text = self.cfg.no_build().unwrap_or_else(|| format!("Not built yet. Build runs: {}", self.cfg.build.command));
            note(ui, &text);
            return;
        }
        self.text_menu(ui);
        Frame::new().inner_margin(Margin { left: 14, right: 4, top: 6, bottom: 4 }).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            ScrollArea::both().id_salt("build").auto_shrink(false).stick_to_bottom(true).show_rows(ui, theme::LINE_H, lines.len(), |ui, range| {
                for i in range {
                    let l = &lines[i];
                    if self.text_all {
                        selected_row(ui);
                    }
                    let (color, icon) = match line_level(l) {
                        _ if l.starts_with("$ ") => (c.blue, None),
                        Level::Error => (c.err, Some(Icon::Error)),
                        Level::Warning => (c.warn, Some(Icon::Warning)),
                        Level::Plain => (c.tx2, None),
                    };
                    let text = RichText::new(l).font(theme::mono(12.0)).color(color);
                    match icon {
                        Some(icon) => {
                            ui.allocate_ui_with_layout(vec2(ui.available_width(), theme::LINE_H), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                                let (r, _) = ui.allocate_exact_size(vec2(12.0, 12.0), Sense::hover());
                                icons::paint(ui.painter(), r, icon, color);
                                ui.add(egui::Label::new(text).extend());
                            });
                        }
                        None => mono_line(ui, text),
                    }
                }
            });
        });
    }

    fn source_pane(&mut self, ui: &mut Ui) {
        let Some(path) = self.source.path.clone() else {
            empty(ui, "No file open", "Open one from the list on the left, or run until a breakpoint.");
            return;
        };
        let c = theme::c();
        let dirty = self.source.buf.dirty();
        let conflict = dirty && self.source.buf.conflict;
        let (mut save, mut reload) = (None, false);
        let save_tip = format!("Save{}", self.hint(Action::Save));
        // of a live text it is known what was built
        let built = self.remote.as_ref().filter(|_| self.source.buf.live).map(|r| r.is_newer(&self.source.buf.text) == Some(true));
        let newer = built.unwrap_or_else(|| dirty || matches!((self.source.modified, self.elf_time()), (Some(src), Some(elf)) if src > elf));
        let others = self.others_here();
        let read_only = self.no_typing().filter(|_| self.source.buf.live);
        let mut go_to = None;
        let rel = path.strip_prefix(&self.cfg.source_root).unwrap_or(&path).to_path_buf();
        widgets::bar(
            ui,
            theme::TAB_H,
            (16.0, 12.0),
            |ui| {
                let mut job = egui::text::LayoutJob::default();
                let parts: Vec<_> = rel.components().map(|p| p.as_os_str().to_string_lossy()).filter(|p| p != "/").collect();
                for (i, p) in parts.iter().enumerate() {
                    if i + 1 < parts.len() {
                        job.append(&format!("{p} / "), 0.0, egui::TextFormat::simple(theme::mono(12.0), c.tx3));
                    } else {
                        job.append(p, 0.0, egui::TextFormat::simple(theme::mono_semibold(12.0), c.tx));
                    }
                }
                ui.add(egui::Label::new(job).truncate()).on_hover_text(path.to_string_lossy());
            },
            |ui| {
                if conflict {
                    if Btn::new("Overwrite").line().small().show(ui).on_hover_text("Write your version over the one on disk").clicked() {
                        save = Some(true);
                    }
                    if Btn::new("Reload").line().small().show(ui).on_hover_text("Take the version on disk and discard your changes").clicked() {
                        reload = true;
                    }
                    ui.label(widgets::small("Changed on disk too"));
                    let (r, _) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
                    icons::paint(ui.painter(), r, Icon::Warning, c.warn);
                    return;
                }
                if dirty && Btn::new("Save").line().small().show(ui).on_hover_text(&save_tip).clicked() {
                    save = Some(false);
                }
                if newer {
                    ui.label(widgets::small("Changed since the last build, lines may not match"));
                    let (r, _) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
                    icons::paint(ui.painter(), r, Icon::Warning, c.warn);
                }
                if let Some(e) = &self.source.cond_error {
                    ui.label(widgets::faint("#if branches not greyed")).on_hover_text(e);
                }
                if let Some(why) = &read_only {
                    ui.label(widgets::faint("Read only")).on_hover_text(why);
                }
                // who else is in this text
                for o in others.iter().take(4) {
                    let line = 1 + self.source.buf.text.chars().take(o.head).filter(|c| *c == '\n').count() as u32;
                    if ui.add(egui::Label::new(RichText::new(&o.name).font(theme::semibold(12.0)).color(theme::c().people[o.color])).sense(Sense::click())).on_hover_text(format!("{} is in line {line}. Click to go there", o.username)).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                        go_to = Some(line);
                    }
                }
                if others.len() > 4 {
                    ui.label(widgets::small(format!("{} others here:", others.len())));
                }
            },
        );
        widgets::hline(ui);
        self.source.scroll_to = go_to.or(self.source.scroll_to);
        if let Some(overwrite) = save {
            self.save_open(overwrite);
        }
        if reload {
            self.reload_file(&path);
        }
        if let Some(e) = &self.source.error {
            Frame::new().inner_margin(Margin::same(16)).show(ui, |ui| widgets::warning(ui, e));
            return;
        }
        self.find_bar(ui);
        let font = FontId::monospace(13.0);
        let row_h = theme::LINE_H;
        // left to right: breakpoint, line number, then the code dot or the execution arrow
        let digits = self.source.code.lines.len().max(100).ilog10() + 1;
        let num_right = 26.0 + (digits as f32 * 7.3).max(32.0);
        let text_left = num_right + 26.0;
        let halted = self.shown_target() == Target::Halted;
        let current = self.stop.as_ref().filter(|s| halted && s.file.as_deref().map(Path::new) == Some(path.as_path())).and_then(|s| s.line);
        let code = self.lines.code_lines(&path).cloned().unwrap_or_default();
        let bps: Vec<(u32, bool, bool)> = self
            .breakpoints
            .iter()
            .filter_map(|b| match &b.at {
                Where::Line(f, l) if f == &path => Some((*l, b.enabled, matches!(b.state, BpState::Error(_) | BpState::Waiting))),
                _ => None,
            })
            .collect();
        let mut scroll = ScrollArea::both().auto_shrink(false).id_salt(path.to_string_lossy().into_owned());
        if let Some(l) = self.source.scroll_to.take() {
            let y = (l.saturating_sub(1)) as f32 * row_h - ui.available_height() / 3.0;
            scroll = scroll.vertical_scroll_offset(y.max(0.0));
            self.source.shift = 0.0;
        }
        let shift = std::mem::take(&mut self.source.shift);
        if let Some((y, _)) = self.source.scrolled.filter(|_| shift != 0.0) {
            scroll = scroll.vertical_scroll_offset((y + shift).max(0.0));
        }
        let mut clicked_gutter = None;
        let mut run_to = None;
        let mut add_watch = None;
        let id = source_id(&path);
        let locked = self.debugging() || self.no_typing().is_some();
        if ui.memory(|m| m.has_focus(id)) {
            if self.source.buf.live && !locked {
                self.live_keys(ui);
            }
            if !locked {
                type_help(ui, id, &mut self.source);
            } else if take_edits(ui) {
                self.may_edit_source();
            }
        }
        ui.add_space(6.0);
        let drawn = scroll.show(ui, |ui| {
            let room = ui.available_size();
            // under the text: the current line, the cursor's line and the pill
            let under = ui.painter().add(egui::Shape::Noop);
            let source::SourceView { buf, job, inactive, .. } = &mut self.source;
            let mut layouter = |ui: &Ui, text: &dyn egui::TextBuffer, _wrap: f32| source_galley(ui, text.as_str(), job, inactive, &font);
            let mut fixed;
            let text: &mut dyn egui::TextBuffer = if locked {
                fixed = buf.text.as_str();
                &mut fixed
            } else {
                &mut buf.text
            };
            let out = egui::TextEdit::multiline(text)
                .id(id)
                .frame(Frame::NONE.inner_margin(Margin { left: text_left as i8, right: 20, top: 0, bottom: 0 }))
                .font(font.clone())
                .lock_focus(true)
                .desired_width(f32::INFINITY)
                .clip_text(false)
                .min_size(room)
                .layouter(&mut layouter)
                .show(ui);
            let resp = out.response.response;
            if resp.changed() {
                self.source.on_edit();
            }
            let (galley, at) = (out.galley, out.galley_pos);
            let left = resp.rect.left();
            if let Some(r) = out.cursor_range.filter(|_| resp.has_focus()) {
                self.source.cursor = Some(line_at(&galley, r.primary) + 1);
            }
            if std::mem::take(&mut self.source.follow)
                && let Some(r) = out.cursor_range.and_then(|r| galley.rows.get(line_at(&galley, r.primary) as usize)).map(|r| r.rect().translate(at.to_vec2()))
            {
                ui.scroll_to_rect(Rect::from_x_y_ranges(ui.clip_rect().x_range(), r.y_range()).expand2(vec2(0.0, row_h)), None);
            }
            let line_rect = |i: usize| galley.rows.get(i).map(|r| r.rect().translate(at.to_vec2()));
            let line_under = |p: egui::Pos2| line_at(&galley, galley.cursor_from_pos(vec2(0.0, p.y - at.y))) + 1;
            // the margin is on top of the text field's left edge: a click there sets a breakpoint
            let margin = Rect::from_min_max(resp.rect.min, pos2(left + text_left - 4.0, resp.rect.bottom()));
            let gutter = ui.interact(margin, id.with("margin"), Sense::click()).on_hover_cursor(egui::CursorIcon::Default);
            if gutter.clicked() {
                clicked_gutter = gutter.interact_pointer_pos().map(line_under);
            }
            let view = ui.clip_rect();
            let p = ui.painter();
            let mut below = Vec::new();
            let band = |r: Rect, color: Color32| egui::Shape::rect_filled(Rect::from_x_y_ranges(view.x_range(), r.y_range()), 0.0, color);
            if let Some(r) = self.source.cursor.filter(|l| current != Some(*l)).and_then(|l| line_rect(l as usize - 1)) {
                below.push(band(r, c.cursor));
            }
            if let Some(r) = current.and_then(|l| line_rect(l as usize - 1)) {
                below.push(band(r, c.stop_line));
            }
            if self.find.open {
                // what was found, and the part it is looked for in
                let f = &self.find;
                let spot = |i: usize| {
                    let line = f.lines.partition_point(|l| *l <= i).saturating_sub(1);
                    (line, i - f.lines.get(line).copied().unwrap_or(0))
                };
                let x = |(line, col): (usize, usize)| galley.rows.get(line).map_or(0.0, |r| r.pos.x + r.x_offset(col.into())) + at.x;
                if let Some((a, b)) = f.scope {
                    for l in spot(a).0..=spot(b.saturating_sub(1).max(a)).0 {
                        if let Some(r) = line_rect(l).filter(|r| r.intersects(view)) {
                            below.push(band(r, c.cursor));
                            below.push(egui::Shape::rect_filled(Rect::from_min_max(pos2(left + text_left - 6.0, r.top()), pos2(left + text_left - 4.0, r.bottom())), 0.0, c.blue));
                        }
                    }
                }
                let top = ((view.top() - at.y) / row_h).max(0.0) as usize;
                let end = ((view.bottom() - at.y) / row_h).max(0.0) as usize + 1;
                let first = f.lines.get(top).map_or(f.hits.len(), |s| f.hits.partition_point(|h| h.1 <= *s));
                for (n, (a, b)) in f.hits.iter().enumerate().skip(first) {
                    let (from, to) = (spot(*a), spot(*b));
                    if from.0 > end {
                        break;
                    }
                    if let Some(r) = line_rect(from.0) {
                        let right = if to.0 == from.0 { x(to) } else { r.right() };
                        let r = Rect::from_min_max(pos2(x(from) - 1.0, r.top() + 1.0), pos2(right + 1.0, r.bottom() - 1.0));
                        below.push(egui::Shape::rect_filled(r, 3.0, c.sel));
                        if n == f.at {
                            below.push(egui::Shape::rect_stroke(r.expand(1.0), 3.0, Stroke::new(1.5, c.blue), egui::StrokeKind::Inside));
                        }
                    }
                }
                if std::mem::take(&mut self.find.reveal)
                    && let Some(h) = self.find.hits.get(self.find.at)
                {
                    let (line, col) = (self.find.lines.partition_point(|l| *l <= h.0).saturating_sub(1), h.0);
                    let col = col - self.find.lines.get(line).copied().unwrap_or(0);
                    if let Some(r) = line_rect(line) {
                        let x = galley.rows.get(line).map_or(0.0, |r| r.pos.x + r.x_offset(col.into())) + at.x;
                        ui.scroll_to_rect(Rect::from_min_max(pos2(x - text_left - 20.0, r.top() - 3.0 * row_h), pos2(x + 120.0, r.bottom() + 3.0 * row_h)), None);
                    }
                }
            }
            for i in 0..galley.rows.len() {
                let Some(r) = line_rect(i) else { break };
                if r.bottom() < view.top() {
                    continue;
                }
                if r.top() > view.bottom() {
                    break;
                }
                let n = i as u32 + 1;
                let mid = pos2(left, r.center().y);
                let dot = mid + vec2(13.0, 0.0);
                if let Some((_, enabled, error)) = bps.iter().find(|b| b.0 == n) {
                    if *error {
                        diamond(p, dot, c.warn);
                    } else if *enabled {
                        p.circle_filled(dot, 5.0, c.bp);
                    } else {
                        p.circle_stroke(dot, 4.25, (1.5, c.bp));
                    }
                }
                let mark = mid + vec2(num_right + 13.0, 0.0);
                if current == Some(n) {
                    icons::paint(p, Rect::from_center_size(mark, vec2(16.0, 16.0)), Icon::ExecArrow, c.stop_shape);
                } else if code.contains_key(&n) {
                    p.circle_filled(mark, 1.5, c.off);
                }
                let (num_font, num_color) = if current == Some(n) { (theme::mono_semibold(12.0), c.stop) } else { (theme::mono(12.0), c.tx3) };
                p.text(mid + vec2(num_right, 0.0), Align2::RIGHT_CENTER, n, num_font, num_color);
            }
            // a variable under the mouse gets a pill; right-click it to watch it
            let var_at = |h: egui::Pos2| -> Option<(u32, (usize, usize, String))> {
                let (line, col) = char_under(&galley, h - at)?;
                let (text, spans) = (self.source.code.lines.get(line)?, self.source.code.spans.get(line)?);
                let v = syntax::expr_at(text, spans, col).filter(|(_, _, e)| self.dwarf.is_variable(syntax::base_name(e)))?;
                Some((line as u32 + 1, v))
            };
            let all = resp.union(gutter.clone());
            let hover = resp.hover_pos().filter(|h| !margin.contains(*h) && !resp.dragged()).and_then(var_at);
            if all.secondary_clicked()
                && let Some(h) = all.interact_pointer_pos()
            {
                let var = if margin.contains(h) { None } else { var_at(h).map(|v| v.1) };
                self.source.menu_line = line_under(h);
                self.source.menu_var = var;
            }
            let menu = self.source.menu_var.clone().filter(|_| all.context_menu_opened()).map(|v| (self.source.menu_line, v));
            if let Some((n, (a, b, _))) = menu.or(hover) {
                let row = n as usize - 1;
                let x = |col: usize| galley.rows.get(row).map_or(0.0, |r| r.pos.x + r.x_offset(col.into())) + at.x;
                if let Some(r) = line_rect(row) {
                    let r = Rect::from_min_max(pos2(x(a) - 3.0, r.top() + 1.0), pos2(x(b) + 3.0, r.bottom() - 1.0));
                    below.push(egui::Shape::rect_filled(r, 4.0, c.pill));
                    below.push(egui::Shape::rect_stroke(r, 4.0, Stroke::new(1.0, c.pill_edge), egui::StrokeKind::Inside));
                }
            }
            draw_others(ui, &galley, at, &others, &mut below);
            p.set(under, egui::Shape::Vec(below));
            let (line, var) = (self.source.menu_line, self.source.menu_var.as_ref().map(|v| v.2.clone()));
            all.context_menu(|ui| {
                if let Some(e) = &var {
                    ui.label(RichText::new(e).font(theme::mono(12.0)).color(theme::c().tx2));
                    if ui.button("Add watch").clicked() {
                        add_watch = Some((e.clone(), false));
                    }
                    if ui.button("Add live watch").on_hover_text("Read while the target runs, when Live is on in Watches").clicked() {
                        add_watch = Some((e.clone(), true));
                    }
                    ui.separator();
                }
                if ui.button("Toggle breakpoint").clicked() {
                    clicked_gutter = Some(line);
                }
                if ui.add_enabled(halted, egui::Button::new("Run to here")).clicked() {
                    run_to = Some(line);
                }
                ui.separator();
                if ui.add_enabled(dirty, egui::Button::new("Save")).clicked() {
                    save = Some(false);
                }
                if ui.button(if dirty { "Reload file (discards unsaved changes)" } else { "Reload file" }).clicked() {
                    reload = true;
                }
            });
        });
        self.source.scrolled = Some((drawn.state.clamped_offset().y, drawn.inner_rect.height()));
        // the menu is drawn after the header's buttons were handled
        if let Some(overwrite) = save.filter(|_| dirty && self.source.buf.dirty() && !conflict) {
            self.save_open(overwrite);
        } else if reload && self.source.path.as_ref() == Some(&path) {
            self.reload_file(&path);
        }
        if let Some((e, live)) = add_watch {
            self.add_watch_live(e, live);
            self.sample.on |= live;
        }
        if let Some(n) = clicked_gutter {
            self.toggle_line_breakpoint(&path, n);
        }
        if let Some(n) = run_to {
            self.run_to(PathBuf::from(&path), n);
        }
    }
}

enum GraphAct {
    Switch(git::Branch),
    Checkout(git::Commit),
    Branch(git::Commit),
}

fn lower_tabs(ui: &mut Ui, tab: &mut bool) {
    widgets::tabs(ui, "lower-left", tab, &[Tab::new(false, "Breakpoints"), Tab::new(true, "Git")], theme::TAB_H);
}

pub(crate) fn section(ui: &mut Ui, title: &str) {
    ui.add_space(4.0);
    ui.label(RichText::new(title).font(theme::semibold(10.5)).color(theme::c().tx3));
}

// A row of a git menu: the name, who and when at the right, and below it the last commit as far as
// it fits. It is small, so that names and messages have room. `taken`: what is at the right already.
pub(crate) fn git_item(ui: &mut Ui, on: bool, enabled: bool, name: &str, right: &str, second: &str, taken: f32) -> egui::Response {
    let c = theme::c();
    let (row, r) = ui.allocate_exact_size(vec2(ui.available_width(), 36.0), if enabled { Sense::click() } else { Sense::hover() });
    r.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, enabled, on, name));
    if on || r.hovered() && enabled {
        ui.painter().rect_filled(row, 5.0, if on { c.sel } else { c.hover });
    }
    let (big, small) = (theme::medium(12.0), theme::ui(10.5));
    let right_w = widgets::text_w(ui, right, &small).min(row.width() * 0.5);
    let name = widgets::elided(ui, name, &big, row.width() - right_w - 28.0 - taken);
    let right = widgets::elided(ui, right, &small, right_w + 1.0);
    let second = widgets::elided(ui, second.trim(), &small, row.width() - 20.0 - taken);
    let p = ui.painter();
    p.text(pos2(row.left() + 10.0, row.top() + 12.0), Align2::LEFT_CENTER, name, big, if enabled { c.tx } else { c.tx3 });
    p.text(pos2(row.right() - 10.0, row.top() + 12.0), Align2::RIGHT_CENTER, right, small.clone(), c.tx3);
    p.text(pos2(row.left() + 10.0, row.top() + 26.0), Align2::LEFT_CENTER, second, small, if enabled { c.tx2 } else { c.tx3 });
    if enabled { r.on_hover_cursor(egui::CursorIcon::PointingHand) } else { r }
}

// Label and value, for the details of a commit.
fn detail(ui: &mut Ui, name: &str, value: &str) {
    if !value.is_empty() {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let (r, _) = ui.allocate_exact_size(vec2(52.0, 15.0), Sense::hover());
            ui.painter().text(r.left_center(), Align2::LEFT_CENTER, name, theme::ui(11.0), theme::c().tx3);
            ui.label(RichText::new(value).font(theme::ui(12.0)).color(theme::c().tx));
        });
    }
}

fn branch_tip(ui: &mut Ui, b: &git::Branch) {
    let c = theme::c();
    ui.set_max_width(420.0);
    ui.label(RichText::new(&b.name).font(theme::semibold(12.0)).color(c.tx));
    if !b.tip.id.is_empty() {
        ui.label(RichText::new(&b.tip.subject).font(theme::ui(12.0)).color(c.tx));
        ui.add_space(4.0);
        detail(ui, "Author", &b.tip.author);
        detail(ui, "When", &git::since(b.tip.time));
        detail(ui, "Commit", &b.tip.id);
    }
    let note = match &b.elsewhere {
        Some(w) => format!("Checked out in the worktree {}: open that one instead", w.display()),
        None if b.current => "Checked out here".into(),
        None if b.remote => "Click to make a branch here that follows it".into(),
        None => return,
    };
    ui.add_space(4.0);
    ui.label(RichText::new(note).font(theme::ui(11.0)).color(c.tx2));
}

fn commit_tip(ui: &mut Ui, x: &git::Commit) {
    let c = theme::c();
    ui.set_max_width(460.0);
    let lines: Vec<&str> = x.message.lines().collect();
    ui.label(RichText::new(x.subject()).font(theme::semibold(12.0)).color(c.tx));
    const MOST: usize = 16;
    let body = lines.iter().skip(1).take(MOST).copied().collect::<Vec<_>>().join("\n");
    if !body.trim().is_empty() {
        let more = if lines.len() > MOST + 1 { "\n…" } else { "" };
        ui.label(RichText::new(format!("{}{more}", body.trim())).font(theme::ui(12.0)).color(c.tx2));
    }
    ui.add_space(6.0);
    detail(ui, "Branch", x.on.as_deref().unwrap_or(""));
    if x.refs.len() > 1 || x.refs.first() != x.on.as_ref() {
        detail(ui, "At it", &x.refs.join(", "));
    }
    detail(ui, "Author", &format!("{} <{}>", x.author, x.email));
    detail(ui, "Date", &format!("{}, {}", x.date, git::since(x.time)));
    detail(ui, "Hash", &x.id);
    if x.parents.len() > 1 {
        detail(ui, "Merges", &x.parents.iter().map(|p| &p[..p.len().min(8)]).collect::<Vec<_>>().join(" and "));
    }
}

// A message at the bottom right: was its button pressed, was it closed.
fn corner(ui: &Ui, title: &str, text: &str, action: Option<&str>, enabled: bool) -> (bool, bool) {
    let c = theme::c();
    let (mut act, mut close) = (false, false);
    egui::Area::new(Id::unique("mpsde-notice")).order(egui::Order::Foreground).anchor(Align2::RIGHT_BOTTOM, [-12.0, -(theme::STATUS_H + 12.0)]).show(ui.ctx(), |ui| {
        Frame::popup(ui.style()).fill(c.win).stroke(Stroke::new(1.0, c.line2)).corner_radius(10.0).inner_margin(Margin::same(14)).show(ui, |ui| {
            ui.set_width(330.0);
            ui.label(RichText::new(title).color(c.tx).strong());
            ui.add_space(2.0);
            ScrollArea::vertical().max_height(260.0).show(ui, |ui| ui.add(egui::Label::new(RichText::new(text).color(c.tx2)).wrap()));
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                if let Some(a) = action {
                    act = Btn::new(a).ink().enabled(enabled).show(ui).clicked();
                }
                close = Btn::new("Close").line().show(ui).clicked();
            });
        });
    });
    (act, close)
}

pub fn source_id(path: &Path) -> Id {
    Id::unique(("source-text", path))
}

// During a debug session: takes out what would change the text. True when there was something. The
// cursor, selecting and copying go on.
fn take_edits(ui: &Ui) -> bool {
    use egui::{Event, ImeEvent};
    let mut found = false;
    ui.input_mut(|i| {
        i.events.retain_mut(|e| {
            let edit = match e {
                Event::Text(t) | Event::Paste(t) | Event::Ime(ImeEvent::Commit(t)) => !t.is_empty(),
                Event::Cut => true,
                Event::Key { key, pressed: true, modifiers: m, .. } => match key {
                    Key::Backspace | Key::Delete => true,
                    Key::Enter | Key::Tab => !(m.command || m.ctrl || m.alt),
                    Key::Z | Key::Y => m.command,
                    Key::H | Key::K | Key::U | Key::W => m.ctrl,
                    _ => false,
                },
                _ => false,
            };
            found |= edit;
            !edit
        });
    });
    found
}

// Enter keeps the indentation, Tab and Shift+Tab move the selected lines.
fn type_help(ui: &Ui, id: Id, source: &mut source::SourceView) {
    let Some(state) = egui::TextEdit::load_state(ui.ctx(), id) else { return };
    let Some(range) = state.cursor.char_range() else { return };
    let [a, b] = range.sorted_cursors().map(|c| c.index.0);
    let text = &source.buf.text;
    let lines = text.chars().skip(a).take(b - a).any(|c| c == '\n');
    let mut shift = None;
    ui.input_mut(|i| {
        i.events.retain_mut(|e| {
            let egui::Event::Key { key, pressed: true, modifiers, .. } = e else { return true };
            if modifiers.command || modifiers.ctrl || modifiers.alt {
                return true;
            }
            match key {
                Key::Enter if !modifiers.shift => *e = egui::Event::Text(source::new_line(text, a)),
                Key::Tab if modifiers.shift || lines => {
                    shift = Some(modifiers.shift);
                    return false;
                }
                Key::Tab => *e = egui::Event::Text(source::indent_unit(text).into()),
                _ => {}
            }
            // egui leaves a lone newline to its Enter key
            if matches!(e, egui::Event::Text(t) if t == "\n") {
                *e = egui::Event::Paste("\n".into());
            }
            true
        });
    });
    if let Some(out) = shift {
        let (text, a, b) = source::shift_lines(text, a, b, out);
        put_text(ui.ctx(), id, state, source, text, (a, b));
    }
}

// A command changed the text: put it in the editor, with this selection.
pub fn put_text(ctx: &egui::Context, id: Id, mut state: egui::text_edit::TextEditState, source: &mut source::SourceView, text: String, (a, b): (usize, usize)) {
    // a step of its own to undo, whatever was typed just before
    let mut undo = state.undoer();
    let new = egui::text::CCursorRange::two(egui::text::CCursor::new(a), egui::text::CCursor::new(b));
    let old = state.cursor.char_range().unwrap_or(new);
    undo.add_undo(&(old, std::mem::replace(&mut source.buf.text, text)));
    state.set_undoer(undo);
    source.on_edit();
    if source.buf.live {
        source.typed = Some(true);
    }
    state.cursor.set_char_range(Some(new));
    state.store(ctx, id);
}

// Where the others are: what they selected, their cursor, and their name behind the end of the line,
// where it covers no text. On a line that goes on past the edge the name shows at the mouse.
fn draw_others(ui: &Ui, galley: &egui::Galley, at: egui::Pos2, others: &[crate::remote::typing::Other], below: &mut Vec<egui::Shape>) {
    let (p, view, mouse) = (ui.painter(), ui.clip_rect(), ui.input(|i| i.pointer.hover_pos()));
    let mut tags: Vec<(usize, f32)> = Vec::new();
    for o in others {
        let color = theme::c().people[o.color];
        let spot = |i: usize| {
            let l = galley.layout_from_cursor(egui::text::CCursor::new(i));
            (l.row, galley.rows.get(l.row).map_or(0.0, |r| r.pos.x + r.x_offset(l.column)) + at.x)
        };
        let row = |i: usize| galley.rows.get(i).map(|r| r.rect().translate(at.to_vec2()));
        if o.head != o.anchor {
            let (from, to) = (spot(o.head.min(o.anchor)), spot(o.head.max(o.anchor)));
            for l in from.0..=to.0 {
                if let Some(r) = row(l).filter(|r| r.intersects(view)) {
                    // an empty line that is selected too is seen
                    let right = if l == to.0 { to.1 } else { r.right() + 5.0 };
                    let r = Rect::from_min_max(pos2(if l == from.0 { from.1 } else { r.left() }, r.top()), pos2(right, r.bottom()));
                    below.push(egui::Shape::rect_filled(r, 0.0, color.gamma_multiply(0.22)));
                }
            }
        }
        let (l, x) = spot(o.head);
        let Some(r) = row(l).filter(|r| r.intersects(view)) else { continue };
        p.rect_filled(Rect::from_min_max(pos2(x - 1.0, r.top()), pos2(x + 1.0, r.bottom())), 0.0, color);
        let text = p.layout_no_wrap(o.name.clone(), theme::semibold(10.5), theme::c().ink_tx);
        let size = vec2(text.size().x + 10.0, 15.0);
        let left = tags.iter().filter(|t| t.0 == l).map(|t| t.1).fold(r.right() + 14.0, f32::max);
        let min = if left + size.x < view.right() {
            tags.push((l, left + size.x + 4.0));
            pos2(left, r.center().y - size.y / 2.0)
        } else if mouse.is_some_and(|m| (m.x - x).abs() < 6.0 && r.y_range().contains(m.y)) {
            pos2(x.min(view.right() - size.x), if r.top() - size.y > view.top() { r.top() - size.y } else { r.bottom() })
        } else {
            continue;
        };
        p.rect_filled(Rect::from_min_size(min, size), 3.0, color);
        p.galley(min + vec2(5.0, (size.y - text.size().y) / 2.0), text, theme::c().ink_tx);
    }
}

impl App {
    // In a live text undo takes back only one's own typing, which egui's own cannot: its keys do not
    // get there. And text in the making is noticed.
    fn live_keys(&mut self, ui: &Ui) {
        let mut steps = Vec::new();
        let mut composing = self.remote.as_ref().and_then(|r| r.typing.composing);
        ui.input_mut(|i| {
            i.events.retain(|e| match e {
                egui::Event::Key { key: key @ (Key::Z | Key::Y), pressed: true, modifiers, .. } if modifiers.command && !modifiers.alt => {
                    if *key == Key::Z || !modifiers.shift {
                        steps.push(*key == Key::Y || modifiers.shift);
                    }
                    false
                }
                egui::Event::Ime(egui::ImeEvent::Preedit { text, .. }) => {
                    composing = (!text.is_empty()).then(std::time::Instant::now);
                    true
                }
                egui::Event::Ime(egui::ImeEvent::Commit(_)) => {
                    composing = None;
                    true
                }
                _ => true,
            });
        });
        if let Some(r) = &mut self.remote {
            r.typing.composing = composing;
        }
        steps.into_iter().for_each(|redo| self.undo_live(redo));
    }

    // May the open file's text change now? Says why not.
    pub fn may_edit_source(&mut self) -> bool {
        let name = self.source.path.as_deref().map_or(String::new(), file_name);
        if let Some(why) = self.no_typing() {
            // the next key does not take away what was just said, such as that the branch is gone
            if self.message.is_some() {
                return false;
            }
            // said with the offer to lock it
            if self.no_changes().is_some() {
                return self.may_change(&format!("Cannot edit {name}"));
            }
            self.message = Some(crate::app::Message { title: format!("Cannot edit {name}"), text: format!("{why}."), offer: None });
            return false;
        }
        if let Some(why) = self.locked.as_ref().and_then(|h| h.no_settings()).filter(|_| crate::remote::names::is_project_name(&name)) {
            self.cannot(&format!("Cannot edit {name}"), format!("{why}."));
            return false;
        }
        self.may_change(&format!("Cannot edit {name}"))
    }

    // The cursor's line, or the selected ones, once more above or below.
    pub fn duplicate_lines(&mut self, ctx: &egui::Context, up: bool) {
        let Some(id) = self.source.path.as_deref().filter(|_| self.source.error.is_none()).map(source_id) else { return };
        if !self.may_edit_source() {
            return;
        }
        let Some(state) = egui::TextEdit::load_state(ctx, id) else { return };
        let Some(range) = state.cursor.char_range() else { return };
        let [a, b] = range.sorted_cursors().map(|c| c.index.0);
        let n = self.source.buf.text.chars().count();
        let (text, a, b) = source::duplicate_lines(&self.source.buf.text, a.min(n), b.min(n), up);
        put_text(ctx, id, state, &mut self.source, text, (a, b));
        self.source.follow = true;
    }
}

// The whole file as one laid out text. The colors are only worked out again when something changed.
fn source_galley(ui: &Ui, text: &str, cache: &mut Option<source::Painted>, inactive: &[bool], font: &FontId) -> std::sync::Arc<egui::Galley> {
    use std::hash::{Hash, Hasher};
    let c = theme::c();
    let mut h = std::hash::DefaultHasher::new();
    (inactive, c.syn_ident, c.syn_comment, c.code).hash(&mut h);
    let key = h.finish();
    if !cache.as_ref().is_some_and(|(k, j, _)| *k == key && j.text == text) {
        let mut code = cache.take().map(|c| c.2).unwrap_or_default();
        code.set(text.split('\n'));
        let mut job = egui::text::LayoutJob::default();
        job.wrap.max_width = f32::INFINITY;
        for (i, l) in code.lines.iter().enumerate() {
            if i > 0 {
                job.append("\n", 0.0, code_format(font, c.syn_punct));
            }
            append_line(&mut job, l, &code.spans[i], font, inactive.get(i).copied().unwrap_or(false));
        }
        *cache = Some((key, job, code));
    }
    let job = cache.as_ref().map(|(_, j, _)| j.clone()).unwrap_or_default();
    ui.fonts_mut(|f| f.layout_job(job))
}

fn line_at(g: &egui::Galley, at: egui::text::CCursor) -> u32 {
    g.layout_from_cursor(at).row as u32
}

// The line and column of the character at a point (from the text's corner), if there is one.
fn char_under(g: &egui::Galley, p: egui::Vec2) -> Option<(usize, usize)> {
    let row = g.rows.iter().position(|r| (r.rect().top()..r.rect().bottom()).contains(&p.y))?;
    let r = &g.rows[row];
    let col = r.glyphs.iter().position(|ch| (ch.pos.x..ch.pos.x + ch.advance_width).contains(&(p.x - r.pos.x)))?;
    Some((row, col))
}

#[derive(PartialEq)]
enum Level {
    Plain,
    Warning,
    Error,
}

fn line_level(l: &str) -> Level {
    if l.contains("error") {
        Level::Error
    } else if l.contains("warning") {
        Level::Warning
    } else {
        Level::Plain
    }
}

fn file_name(p: &Path) -> String {
    p.file_name().map_or_else(|| p.to_string_lossy().into_owned(), |n| n.to_string_lossy().into_owned())
}

// A panel takes the size of what is in it: make that all of the room, so it keeps the size the
// user gave it.
fn fill(ui: &mut Ui) {
    ui.set_min_size(ui.available_size());
}

// One line of console, memory or build text in a list of fixed-height rows.
fn console_text(text: &str, kind: LineKind) -> String {
    if kind == LineKind::Command { format!("> {text}") } else { text.to_string() }
}

// Behind the next text line: it is part of the selection.
fn selected_row(ui: &Ui) {
    let r = Rect::from_min_size(ui.cursor().min, vec2(ui.available_width(), theme::LINE_H));
    ui.painter().rect_filled(r, 0.0, theme::c().sel);
}

fn mono_line(ui: &mut Ui, text: impl Into<egui::WidgetText>) {
    ui.allocate_ui_with_layout(vec2(ui.available_width(), theme::LINE_H), egui::Layout::left_to_right(egui::Align::Center), |ui| {
        ui.add(egui::Label::new(text).extend());
    });
}

// What an empty part of a panel is for.
fn note(ui: &mut Ui, text: &str) {
    Frame::new().inner_margin(Margin::symmetric(12, 2)).show(ui, |ui| ui.add(egui::Label::new(widgets::faint(text)).wrap()));
}

fn empty(ui: &mut Ui, title: &str, text: &str) {
    ui.add_space(ui.available_height() * 0.35);
    ui.vertical_centered(|ui| {
        ui.label(RichText::new(title).font(theme::semibold(13.0)));
        ui.add_space(4.0);
        ui.label(widgets::small(text));
    });
}

// A breakpoint that could not be set.
fn diamond(p: &egui::Painter, at: egui::Pos2, color: Color32) {
    let d = 5.0;
    let pts = vec![at + vec2(0.0, -d), at + vec2(d, 0.0), at + vec2(0.0, d), at + vec2(-d, 0.0)];
    p.add(egui::Shape::convex_polygon(pts, color, Stroke::NONE));
}

pub fn file_icon(p: &Path) -> Icon {
    if files::is_code(p) { Icon::FileCode } else { Icon::File }
}

// A file or folder being dragged in the Files tree.
struct Dragged(PathBuf);

enum TreeAct {
    Open(PathBuf),
    // a new file or (true) folder in this folder
    New(PathBuf, bool),
    Created(Creating),
    Rename(PathBuf),
    Delete(PathBuf),
    Renamed(PathBuf, String),
    Move(PathBuf, PathBuf),
    Save(PathBuf),
    Reload(PathBuf),
    ReloadFolder(PathBuf),
    Reveal(PathBuf),
    // git add, and out of the next commit again
    Stage(PathBuf),
    Unstage(PathBuf),
    // a click on a file that is only in the last commit
    Gone(PathBuf),
    // of a remote project: a file of this PC into this folder, or in the place of this file
    Put(PathBuf),
    // ask the server again
    Rescan,
}

struct TreeCx<'a> {
    // the project is on a server
    remote: Option<&'a crate::remote::store::Remote>,
    // why this person may not change files
    no: Option<&'static str>,
    current: Option<&'a Path>,
    reveal: bool,
    dirty: &'a [PathBuf],
    // None: not in a git repository, no status column
    repo: Option<&'a Repo>,
    can_git: bool,
    renaming: &'a mut Option<(PathBuf, String)>,
    creating: &'a mut Option<Creating>,
    acts: &'a mut Vec<TreeAct>,
}

// What the column at the left edge shows.
#[derive(Clone, Copy, PartialEq)]
pub enum Mark {
    // no repository: no column
    Off,
    // not git's: ignored
    Blank,
    Same,
    Changed(Change),
    // a folder with a change in it
    Inside,
}

// What the file dialog for a remote project's file returns.
fn put_id() -> Id {
    Id::unique("put-file")
}

impl TreeCx<'_> {
    // A menu item that changes files: grey with the reason when this person may not.
    fn change_item(&self, ui: &mut Ui, name: &str, no: Option<&'static str>) -> bool {
        let no = self.no.or(no);
        ui.add_enabled(no.is_none(), egui::Button::new(name)).on_disabled_hover_text(no.unwrap_or("")).clicked()
    }

    fn drag(&self, r: &egui::Response, p: &Path) {
        if self.no.is_none() {
            r.dnd_set_drag_payload(Dragged(p.to_path_buf()));
        }
    }
    fn mark(&self, p: &Path, folder: bool) -> Mark {
        match self.repo {
            None => Mark::Off,
            Some(r) if folder => if r.touched.contains(p) { Mark::Inside } else { Mark::Blank },
            Some(r) => match r.state(p) {
                None => Mark::Blank,
                Some(None) => Mark::Same,
                Some(Some(c)) => Mark::Changed(c),
            },
        }
    }
    // where the rows start: right of the column
    fn indent(&self) -> f32 {
        if self.repo.is_some() { STATUS_W } else { 0.0 }
    }
}

const STATUS_W: f32 = 20.0;

const REVEAL: &str = if cfg!(target_os = "macos") { "Reveal in Finder" } else { "Show in file manager" };

fn tree(ui: &mut Ui, dir: &Dir, depth: usize, cx: &mut TreeCx) {
    new_row(ui, depth, dir, cx);
    for d in &dir.dirs {
        let inside = cx.current.is_some_and(|c| c.starts_with(&d.path));
        let id = Id::unique(("files-tree", &d.path));
        let mut is_open = ui.data(|m| m.get_temp::<bool>(id)).unwrap_or(inside);
        if cx.reveal && inside {
            is_open = true;
        }
        if !rename_row(ui, depth, &d.path, cx) && !off_screen(ui) {
            let name = TreeName { text: &d.name, icon: if is_open { Icon::FolderOpen } else { Icon::Folder }, color: theme::c().folder };
            // closed: a dot when something in it is not saved
            let r = tree_row(ui, depth, Some(is_open), name, false, !is_open && cx.dirty.iter().any(|p| p.starts_with(&d.path)), cx.mark(&d.path, true));
            if r.clicked() {
                is_open = !is_open;
            }
            folder_actions(ui, &r, d, false, cx);
        }
        ui.data_mut(|m| m.insert_temp(id, is_open));
        if is_open {
            tree(ui, d, depth + 1, cx);
        }
    }
    let gone = cx.repo.and_then(|r| r.deleted.get(&dir.path)).map_or(&[][..], Vec::as_slice);
    if gone.is_empty() {
        for f in &dir.files {
            file_row(ui, depth, f, &file_name(f), cx);
        }
        return;
    }
    // deleted files keep their place between the others
    let mut all: Vec<(&PathBuf, String)> = dir.files.iter().map(|f| (f, file_name(f))).chain(gone.iter().filter(|(p, _)| !dir.files.contains(p)).map(|(p, n)| (p, n.clone()))).collect();
    all.sort_by_cached_key(|(_, n)| n.to_lowercase());
    for (f, name) in all {
        file_row(ui, depth, f, &name, cx);
    }
}

// A row scrolled out of sight only takes its place.
fn off_screen(ui: &mut Ui) -> bool {
    let row = Rect::from_min_size(ui.cursor().min, vec2(ui.available_width(), theme::ROW_H));
    let off = !ui.is_rect_visible(row);
    if off {
        ui.advance_cursor_after_rect(row);
    }
    off
}

fn file_row(ui: &mut Ui, depth: usize, f: &Path, text: &str, cx: &mut TreeCx) {
    if rename_row(ui, depth, f, cx) {
        return;
    }
    let selected = cx.current == Some(f);
    if !(cx.reveal && selected) && off_screen(ui) {
        return;
    }
    let dirty = cx.dirty.iter().any(|p| p == f);
    let mark = cx.mark(f, false);
    let r = tree_row(ui, depth, None, TreeName { text, icon: file_icon(f), color: theme::file_color(f) }, selected, dirty, mark);
    let change = if let Mark::Changed(c) = mark { Some(c) } else { None };
    let can_git = cx.can_git;
    let git_menu = |ui: &mut Ui, acts: &mut Vec<TreeAct>| {
        let Some(c) = change else { return };
        ui.separator();
        if ui.add_enabled(can_git && c.staged != Staged::Yes, egui::Button::new("Git add")).clicked() {
            acts.push(TreeAct::Stage(f.to_path_buf()));
        }
        if ui.add_enabled(can_git && c.staged != Staged::No, egui::Button::new("Git unstage")).on_hover_text("Take it out of the next commit again. The file itself stays as it is.").clicked() {
            acts.push(TreeAct::Unstage(f.to_path_buf()));
        }
    };
    if change.is_some_and(|c| c.kind == Kind::Deleted) && !f.exists() {
        if r.clicked() {
            cx.acts.push(TreeAct::Gone(f.to_path_buf()));
        }
        r.context_menu(|ui| git_menu(ui, cx.acts));
        return;
    }
    if cx.reveal && selected {
        r.scroll_to_me(Some(egui::Align::Center));
    }
    if r.clicked() {
        cx.acts.push(TreeAct::Open(f.to_path_buf()));
    }
    cx.drag(&r, f);
    let project = (cx.remote.is_some() && crate::remote::names::is_project_name(text)).then_some("The project file stays: change it in Settings, Project");
    r.context_menu(|ui| {
        if cx.change_item(ui, "Rename…", project) {
            cx.acts.push(TreeAct::Rename(f.to_path_buf()));
        }
        if cx.change_item(ui, "Delete…", project) {
            cx.acts.push(TreeAct::Delete(f.to_path_buf()));
        }
        if let Some(store) = cx.remote {
            let text = (!store.is_binary(f)).then_some("Only for files that are not text. Texts are changed in the editor, which comes with live editing");
            if cx.change_item(ui, "Replace with a file from this PC…", project.or(text)) {
                cx.acts.push(TreeAct::Put(f.to_path_buf()));
            }
            ui.separator();
            if ui.button("Get changes from the server").clicked() {
                cx.acts.push(TreeAct::Rescan);
            }
            return;
        }
        if ui.add_enabled(dirty, egui::Button::new("Save")).clicked() {
            cx.acts.push(TreeAct::Save(f.to_path_buf()));
        }
        let label = if dirty { "Reload file (discards unsaved changes)" } else { "Reload file" };
        if ui.button(label).on_hover_text("Read the file from disk again").clicked() {
            cx.acts.push(TreeAct::Reload(f.to_path_buf()));
        }
        git_menu(ui, cx.acts);
        ui.separator();
        if ui.button(REVEAL).clicked() {
            cx.acts.push(TreeAct::Reveal(f.to_path_buf()));
        }
    });
}

// A folder's menu, and dropping files and folders on it.
fn folder_actions(ui: &Ui, r: &egui::Response, d: &Dir, root: bool, cx: &mut TreeCx) {
    if !root {
        cx.drag(r, &d.path);
    }
    let fits = |x: &Dragged| !d.path.starts_with(&x.0) && x.0.parent() != Some(d.path.as_path());
    if r.dnd_hover_payload::<Dragged>().is_some_and(|x| fits(&x)) {
        let c = theme::c();
        ui.painter().rect_stroke(r.rect.shrink(1.0), 4.0, Stroke::new(1.5, c.blue), egui::StrokeKind::Inside);
    }
    if let Some(x) = r.dnd_release_payload::<Dragged>().filter(|x| fits(x)) {
        cx.acts.push(TreeAct::Move(x.0.clone(), d.path.clone()));
    }
    r.context_menu(|ui| {
        if cx.change_item(ui, "New file…", None) {
            cx.acts.push(TreeAct::New(d.path.clone(), false));
        }
        if cx.change_item(ui, "New folder…", None) {
            cx.acts.push(TreeAct::New(d.path.clone(), true));
        }
        if cx.remote.is_some() && cx.change_item(ui, "Add a file from this PC…", None) {
            cx.acts.push(TreeAct::Put(d.path.clone()));
        }
        ui.separator();
        if !root && cx.change_item(ui, "Rename…", None) {
            cx.acts.push(TreeAct::Rename(d.path.clone()));
        }
        if !root && cx.change_item(ui, "Delete…", None) {
            cx.acts.push(TreeAct::Delete(d.path.clone()));
        }
        if cx.remote.is_some() {
            if ui.button("Get changes from the server").clicked() {
                cx.acts.push(TreeAct::Rescan);
            }
            return;
        }
        let label = match cx.dirty.iter().filter(|p| p.starts_with(&d.path)).count() {
            0 => "Reload all children".to_string(),
            1 => "Reload all children (discards unsaved changes in 1 file)".into(),
            n => format!("Reload all children (discards unsaved changes in {n} files)"),
        };
        if ui.button(label).on_hover_text("Read everything in this folder from disk again").clicked() {
            cx.acts.push(TreeAct::ReloadFolder(d.path.clone()));
        }
        ui.separator();
        if ui.button(REVEAL).clicked() {
            cx.acts.push(TreeAct::Reveal(d.path.clone()));
        }
    });
}

// The row of what is being renamed is a text field: Enter renames, Esc or a click elsewhere does not.
fn rename_row(ui: &mut Ui, depth: usize, path: &Path, cx: &mut TreeCx) -> bool {
    let indent = cx.indent();
    let Some((_, text)) = cx.renaming.as_mut().filter(|(p, _)| p == path) else { return false };
    let rect = name_rect(ui, depth, indent).1;
    let r = ui.put(rect, widgets::field(text, "Name", rect.width()).id(Id::unique(("rename", path))));
    // the extension usually stays
    let stem = Path::new(text.as_str()).file_stem().map_or(0, |s| s.to_string_lossy().chars().count());
    if let Some(ok) = edit_outcome(ui, &r, stem) {
        if let Some((p, name)) = cx.renaming.take().filter(|_| ok) {
            cx.acts.push(TreeAct::Renamed(p, name));
        }
    }
    true
}

// The row of a name field: where its icon goes, and the field.
fn name_rect(ui: &mut Ui, depth: usize, indent: f32) -> (Rect, Rect) {
    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), theme::ROW_H), Sense::hover());
    let x = row.left() + indent + 8.0 + depth as f32 * 14.0;
    let icon = Rect::from_center_size(pos2(x + 26.0, row.center().y), vec2(15.0, 15.0));
    (icon, Rect::from_min_max(pos2(x + 34.0, row.top() + 1.0), pos2(row.right() - 6.0, row.bottom() - 1.0)))
}

// What is being made in this folder: first in it, a text field for the name. Enter makes it, Esc or
// a click elsewhere does not.
fn new_row(ui: &mut Ui, depth: usize, dir: &Dir, cx: &mut TreeCx) {
    let indent = cx.indent();
    let Some(new) = cx.creating.as_mut().filter(|n| n.dir == dir.path) else { return };
    let (icon, mut rect) = name_rect(ui, depth, indent);
    rect.min.x += 4.0;
    let (i, color) = if new.folder { (Icon::Folder, theme::c().folder) } else { (file_icon(Path::new(&new.name)), theme::file_color(Path::new(&new.name))) };
    icons::paint(ui.painter(), icon, i, color);
    let hint = if new.folder { "Folder name" } else { "File name, like main.c" };
    let r = ui.put(rect, widgets::field(&mut new.name, hint, rect.width()).id(Id::unique(("create", &dir.path, new.folder))));
    if let Some(ok) = edit_outcome(ui, &r, 0) {
        if let Some(new) = cx.creating.take().filter(|_| ok) {
            cx.acts.push(TreeAct::Created(new));
        }
    } else if r.gained_focus() {
        r.scroll_to_me(None);
    }
}

struct TreeName<'a> {
    text: &'a str,
    icon: Icon,
    color: Color32,
}

// One row of the Files tree: a chevron for folders, the icon (its color says the kind) and the name.
fn tree_row(ui: &mut Ui, depth: usize, folder_open: Option<bool>, name: TreeName, selected: bool, dirty: bool, mark: Mark) -> egui::Response {
    let c = theme::c();
    let (row, r) = ui.allocate_exact_size(vec2(ui.available_width(), theme::ROW_H), Sense::click_and_drag());
    r.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, selected, name.text));
    let p = ui.painter();
    if selected || r.hovered() {
        p.rect_filled(row, 0.0, if selected { c.sel } else { c.hover });
    }
    let y = row.center().y;
    if mark != Mark::Off {
        let at = Rect::from_min_size(row.min, vec2(STATUS_W + 4.0, row.height()));
        let tip = status_mark(p, at.center() + vec2(1.0, 0.0), mark);
        if !tip.is_empty() {
            ui.interact(at, r.id.with("git"), Sense::hover()).on_hover_text(tip);
        }
    }
    let x = row.left() + if mark == Mark::Off { 0.0 } else { STATUS_W } + 8.0 + depth as f32 * 14.0;
    if let Some(o) = folder_open {
        icons::paint(p, Rect::from_center_size(pos2(x + 6.0, y), vec2(12.0, 12.0)), if o { Icon::ChevronDown } else { Icon::ChevronRight }, c.tx3);
    }
    let ic = Rect::from_center_size(pos2(x + 26.0, y), vec2(15.0, 15.0));
    icons::paint(p, ic, name.icon, name.color);
    let font = if selected { theme::semibold(12.0) } else { theme::ui(12.0) };
    // not saved: a dot at the right
    if dirty {
        p.circle_filled(pos2(row.right() - 12.0, y), 3.5, c.tx2);
    }
    let tr = Rect::from_min_max(pos2(x + 40.0, row.top()), pos2(row.right() - if dirty { 20.0 } else { 0.0 }, row.bottom()));
    let gone = matches!(mark, Mark::Changed(Change { kind: Kind::Deleted, .. }));
    let tp = p.with_clip_rect(tr.intersect(p.clip_rect()));
    let drawn = tp.text(tr.left_center(), Align2::LEFT_CENTER, name.text, font, if gone { c.tx3 } else { c.tx });
    if gone {
        tp.hline(drawn.x_range(), y + 0.5, Stroke::new(1.0, c.tx3));
    }
    r.on_hover_cursor(egui::CursorIcon::PointingHand)
}

// The letter of a file's git status; in a filled box once it is added for the next commit. The
// colors stay grey: in this window green, amber and red are the target's. Returns what it means.
pub fn status_mark(p: &egui::Painter, at: egui::Pos2, mark: Mark) -> String {
    let c = theme::c();
    match mark {
        Mark::Off | Mark::Blank => String::new(),
        Mark::Same => {
            p.text(at, Align2::CENTER_CENTER, "U", theme::mono(11.0), c.off);
            "Unchanged since the last commit".into()
        }
        Mark::Inside => {
            p.circle_filled(at, 2.0, c.tx3);
            "Something in here changed since the last commit".into()
        }
        Mark::Changed(x) => {
            let r = Rect::from_center_size(at, vec2(15.0, 15.0));
            let color = match x.staged {
                _ if x.kind == Kind::Conflict => c.warn,
                Staged::Yes => {
                    p.rect_filled(r, 3.0, c.ink);
                    c.ink_tx
                }
                Staged::Partly => {
                    p.rect_stroke(r, 3.0, Stroke::new(1.25, c.tx2), egui::StrokeKind::Inside);
                    c.tx
                }
                Staged::No => c.tx,
            };
            p.text(at, Align2::CENTER_CENTER, x.letter(), theme::mono_semibold(11.0), color);
            x.text()
        }
    }
}

// A mod's header (title, Live switch, Reveal, Pop out or Dock, Hide), its error if any, and its
// widgets. Returns where the mod should go when a header button moved it.
fn mod_body(ui: &mut Ui, m: &mods::Mod, remote: bool, live_on: &mut bool, actions: &mut Vec<mods::Action>) -> Option<mods::Place> {
    let mut place = None;
    widgets::bar(
        ui,
        26.0,
        (0.0, 0.0),
        |ui| {
            // its own window already has the title
            if !m.place.window {
                ui.label(RichText::new(m.title()).font(theme::semibold(13.0)));
            }
            if !m.manifest.description.is_empty() {
                ui.add(egui::Label::new(widgets::small(&m.manifest.description)).truncate());
            }
        },
        |ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            if !m.place.window && Btn::new("Hide").small().quiet().show(ui).on_hover_text("Hide this mod (the Mods menu shows it again)").clicked() {
                place = Some(mods::Place { shown: false, window: false });
            }
            let (text, tip) = if m.place.window { ("Dock", "Move into the bottom panel as a tab") } else { ("Pop out", "Move into its own window") };
            if Btn::new(text).small().quiet().show(ui).on_hover_text(tip).clicked() {
                place = Some(mods::Place { shown: true, window: !m.place.window });
            }
            if !remote && Btn::new("Reveal").small().quiet().show(ui).on_hover_text(m.dir.to_string_lossy()).clicked() {
                crate::files::open_external(m.dir.as_os_str(), false);
            }
            if m.manifest.live {
                ui.add_space(4.0);
                ui.label(RichText::new("Live").font(theme::medium(12.0)));
                ui.add_space(2.0);
                widgets::toggle(ui, live_on, "Live").on_hover_text("Read this mod's values every 500 ms while the target runs. Each read halts the CPU briefly.");
            }
        },
    );
    if let Some(e) = &m.error {
        ui.label(RichText::new(e).font(theme::mono(12.0)).color(theme::c().err));
    }
    ScrollArea::vertical().auto_shrink(false).id_salt(("mod", &m.id)).show(ui, |ui| mods::draw(ui, &m.widgets, actions));
    place
}

fn code_format(font: &FontId, color: Color32) -> egui::TextFormat {
    egui::TextFormat { line_height: Some(theme::LINE_H), ..egui::TextFormat::simple(font.clone(), color) }
}

// One source line as colored text; a line the compiler leaves out (inactive #if branch) is all grey.
pub fn append_line(job: &mut egui::text::LayoutJob, text: &str, spans: &[Span], font: &FontId, inactive: bool) {
    use syntax::Kind;
    let c = theme::c();
    if inactive {
        job.append(text, 0.0, code_format(font, c.syn_inactive));
        return;
    }
    let bold = theme::mono_semibold(font.size);
    let fmt = code_format;
    let byte: Vec<usize> = text.char_indices().map(|(b, _)| b).chain([text.len()]).collect();
    let chars = byte.len() - 1;
    let mut last = 0;
    for s in spans.iter().filter(|s| s.end <= chars) {
        if s.start > last {
            job.append(&text[byte[last]..byte[s.start]], 0.0, fmt(font, c.syn_punct));
        }
        let f = match s.kind {
            Kind::Keyword => fmt(&bold, c.syn_keyword),
            Kind::Type => fmt(font, c.syn_type),
            Kind::Func => fmt(font, c.syn_func),
            Kind::Preproc => fmt(font, c.syn_preproc),
            Kind::Comment => fmt(font, c.syn_comment),
            Kind::Str => fmt(font, c.syn_string),
            Kind::Number => fmt(font, c.syn_number),
            Kind::Macro => fmt(font, c.syn_macro),
            Kind::Ident => fmt(font, c.syn_ident),
            Kind::Plain => fmt(font, c.syn_punct),
        };
        job.append(&text[byte[s.start]..byte[s.end]], 0.0, f);
        last = s.end;
    }
    if last < chars {
        job.append(&text[byte[last]..], 0.0, fmt(font, c.syn_punct));
    }
}

fn child_expr(parent: &str, name: &str) -> String {
    if name.starts_with('[') { format!("{parent}{name}") } else { format!("{parent}.{name}") }
}

// ---- values: one row each, laid out in columns

// x positions of a value row's parts.
struct WatchCols {
    dot: Rect,
    left: f32,
    value: Rect,
    fmt: Rect,
}

impl WatchCols {
    // `dots`: room for the live dot of watches; locals have none
    fn new(row: Rect, dots: bool) -> WatchCols {
        let y = row.center().y;
        let fmt = Rect::from_min_max(pos2(row.right() - 8.0 - 42.0, y - 9.0), pos2(row.right() - 8.0, y + 9.0));
        let value_w = (row.width() * 0.36).clamp(80.0, 260.0);
        let value = Rect::from_min_max(pos2(fmt.left() - value_w, row.top()), pos2(fmt.left(), row.bottom()));
        let dot = Rect::from_center_size(pos2(row.left() + 18.0, y), vec2(20.0, 20.0));
        WatchCols { dot, left: row.left() + if dots { 32.0 } else { 12.0 }, value, fmt }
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
    // for the status line
    Say(&'static str),
}

struct WatchCx<'a> {
    formats: &'a HashMap<String, Fmt>,
    editing: &'a mut Option<(String, String)>,
    changed: &'a HashSet<String>,
    can_edit: bool,
    // why a value without a known address cannot be changed
    fixed: &'static str,
    // the target is not stopped: values are from the last stop, unless they are read live
    old: bool,
    // the watch being drawn is read while the target runs
    live: bool,
    dots: bool,
    acts: Vec<WatchAct>,
}

// Allocate one row; paint its background and, for a top-level watch, the live dot.
fn row_start(ui: &mut Ui, path: &str, top: Option<&Watch>, highlight: Option<Color32>, cx: &mut WatchCx) -> (Rect, WatchCols, Id) {
    let (row, resp) = ui.allocate_exact_size(vec2(ui.available_width(), theme::ROW_H), Sense::hover());
    let id = Id::unique(("value-row", path));
    if let Some(c) = highlight {
        ui.painter().rect_filled(row, 0.0, c);
    } else if resp.contains_pointer() {
        ui.painter().rect_filled(row, 0.0, theme::c().hover);
    }
    let cols = WatchCols::new(row, cx.dots);
    if let Some(w) = top {
        let r = widgets::live_dot(ui, cols.dot, id.with("live"), w.live);
        let tip = if w.live { "Live: read while the target runs. Click to read it only when the target stops." } else { "Read only when the target stops. Click to read it live while running." };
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
    // the name gets what it needs, the message the rest
    let name_left = cols.name_x(0) + 16.0;
    let need = widgets::text_w(ui, &w.expr, &theme::mono(12.0)) + 14.0;
    let msg_left = (name_left + need).min(row.right() - 100.0);
    let name = Rect::from_min_max(pos2(name_left, row.top()), pos2(msg_left - 6.0, row.bottom()));
    p.with_clip_rect(name.intersect(p.clip_rect())).text(name.left_center(), Align2::LEFT_CENTER, &w.expr, theme::mono(12.0), theme::c().tx);
    let msg = Rect::from_min_max(pos2(msg_left, row.top()), pos2(row.right() - 12.0, row.bottom()));
    cut_text(ui, msg, text, theme::ui(12.0), color);
    let r = ui.interact(Rect::from_min_max(name.min, msg.max), id.with("name"), Sense::click()).on_hover_text(text);
    r.context_menu(|ui| {
        if ui.button("Remove watch").clicked() {
            cx.acts.push(WatchAct::Remove(w.id));
        }
    });
}

// Text at the right of `rect`; too long, it starts at the left and is cut at its end, so the
// first digits always show. True when it was cut.
fn cut_text(ui: &Ui, rect: Rect, text: &str, font: FontId, color: Color32) -> bool {
    let p = ui.painter();
    let p = p.with_clip_rect(rect.intersect(p.clip_rect()));
    let cut = widgets::text_w(ui, text, &font) > rect.width();
    if cut {
        p.text(rect.left_center(), Align2::LEFT_CENTER, text, font, color);
    } else {
        p.text(rect.right_center(), Align2::RIGHT_CENTER, text, font, color);
    }
    cut
}

// One value and, when it is an open struct or array, its fields below it.
fn watch_rows(ui: &mut Ui, n: &Node, path: &str, expr: &str, depth: usize, top: Option<&Watch>, cx: &mut WatchCx) {
    let c = theme::c();
    let kids = !n.children.is_empty();
    let editing = cx.editing.as_ref().is_some_and(|(p, _)| p == path);
    let fmt_popup = Id::unique(("watch-fmt", path));
    let menu_open = egui::Popup::is_id_open(ui.ctx(), fmt_popup);
    let highlight = if editing { Some(c.sel) } else if menu_open { Some(c.hover) } else { None };
    let (row, cols, id) = row_start(ui, path, top, highlight, cx);
    let p = ui.painter().clone();
    let chev = Rect::from_min_size(pos2(cols.name_x(depth), row.center().y - 6.0), vec2(12.0, 12.0));
    let open_id = id.with("open");
    // a watched struct starts open, a struct among the locals closed
    let mut open = ui.data(|d| d.get_temp::<bool>(open_id)).unwrap_or(top.is_some());
    if kids {
        let r = ui.interact(chev.expand(4.0), id.with("chev"), Sense::click());
        r.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, open, "Show fields"));
        if r.clicked() {
            open = !open;
            ui.data_mut(|d| d.insert_temp(open_id, open));
        }
        icons::paint(&p, chev, if open { Icon::ChevronDown } else { Icon::ChevronRight }, c.tx3);
    }
    let changed = cx.changed.contains(path);
    let name_left = chev.right() + 4.0;
    let name_font = if kids && depth == 0 { theme::mono_semibold(12.0) } else { theme::mono(12.0) };
    let name_w = widgets::text_w(ui, &n.name, &name_font);
    let fmt = cx.formats.get(expr).copied();
    // the value: a struct's type, or a pointer's address before it
    let shown = match (&n.val, kids) {
        (Val::Text(t), true) => format!("{t}  {}", n.ty),
        (_, true) => n.ty.clone(),
        _ => n.val.show_as(fmt),
    };
    let value_w = widgets::text_w(ui, &shown, &theme::mono_semibold(12.0)) + if changed { 12.0 } else { 0.0 };
    // both texts fit: each gets what it needs; else the value keeps its column
    let room = cols.value.right() - name_left;
    let split = if name_w + value_w + 14.0 <= room { cols.value.right() - value_w - 2.0 } else { cols.value.left().max(cols.value.right() - value_w - 2.0) };
    let name = Rect::from_min_max(pos2(name_left, row.top()), pos2(split - 10.0, row.bottom()));
    p.with_clip_rect(name.intersect(p.clip_rect())).text(name.left_center(), Align2::LEFT_CENTER, &n.name, name_font, c.tx);
    let nr = ui.interact(name, id.with("name"), Sense::click());
    let nr = if n.ty.is_empty() { nr } else { nr.on_hover_text(format!("{expr}: {}", n.ty)) };
    nr.context_menu(|ui| {
        if top.is_none() && ui.button(format!("Watch {expr}")).clicked() {
            cx.acts.push(WatchAct::Watch(expr.to_string()));
        }
        if !kids && ui.add_enabled(cx.can_edit && n.edit.is_some(), egui::Button::new("Change value…")).clicked() {
            *cx.editing = Some((path.to_string(), n.val.edit_text(fmt)));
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

    let value = Rect::from_min_max(pos2(split, row.top()), cols.value.max);
    if kids {
        cut_text(ui, value, &shown, theme::mono(12.0), c.tx3);
    } else {
        value_part(ui, n, path, expr, ValueText { shown: &shown, rect: value, field: cols.value, changed, fmt }, id, cx);
        if n.val.formattable() {
            let current = fmt.or(n.val.natural());
            let label = current.map_or("enum", Fmt::label);
            let r = widgets::format_chip(ui, cols.fmt, id.with("fmt-chip"), label, menu_open).on_hover_text("Format");
            egui::Popup::menu(&r).id(fmt_popup).width(180.0).show(|ui| {
                let preview = |t: String| RichText::new(t).font(theme::mono(12.0)).color(c.tx2);
                if n.val.natural().is_none() {
                    let pick = ui.add(egui::Button::new(RichText::new("enum").font(theme::mono(12.0))).right_text(preview(n.val.show(false))).selected(fmt.is_none()));
                    if pick.clicked() {
                        cx.acts.push(WatchAct::NaturalFormat(expr.to_string()));
                    }
                }
                for f in Fmt::ALL {
                    let pick = ui.add(egui::Button::new(RichText::new(f.label()).font(theme::mono(12.0))).right_text(preview(n.val.show_as(Some(f)))).selected(current == Some(f)));
                    if pick.clicked() {
                        cx.acts.push(WatchAct::Format(expr.to_string(), f));
                    }
                }
            });
        }
    }
    if editing {
        // the hint under the value being edited
        let text = cx.editing.as_ref().map_or(String::new(), |(_, t)| t.trim().to_string());
        let (hint, _) = ui.allocate_exact_size(vec2(ui.available_width(), 22.0), Sense::hover());
        let p = ui.painter();
        p.rect_filled(hint, 0.0, c.sel);
        let (msg, color) = match n.edit.as_ref().map(|e| dwarf::encode(e, &text)) {
            Some(Err(e)) => (e, c.err),
            _ => (format!("Enter writes {text} to the target, Esc cancels"), c.tx2),
        };
        let r = Rect::from_min_max(pos2(name_left, hint.top()), pos2(hint.right() - 12.0, hint.bottom()));
        p.with_clip_rect(r.intersect(p.clip_rect())).text(r.left_center(), Align2::LEFT_CENTER, msg, theme::ui(12.0), color);
    }
    if kids && open {
        for k in &n.children {
            watch_rows(ui, k, &format!("{path}/{}", k.name), &child_expr(expr, &k.name), depth + 1, None, cx);
        }
    }
}

struct ValueText<'a> {
    shown: &'a str,
    rect: Rect,
    // where the edit field goes
    field: Rect,
    changed: bool,
    fmt: Option<Fmt>,
}

fn value_part(ui: &mut Ui, n: &Node, path: &str, expr: &str, v: ValueText, id: Id, cx: &mut WatchCx) {
    // editing this value: a field in place of the text
    if let Some((p, text)) = cx.editing.as_mut()
        && p == path
    {
        let rect = v.field.shrink2(vec2(0.0, 2.0));
        let field = widgets::mono_field(text, "", rect.width()).id(id.with("edit")).min_size(vec2(0.0, 0.0)).align(Align2::RIGHT_CENTER).margin(Margin::symmetric(6, 0));
        let r = ui.scope(|ui| {
            ui.spacing_mut().interact_size.y = rect.height();
            ui.put(rect, field)
        });
        let r = r.inner;
        match edit_outcome(ui, &r, text.chars().count()) {
            Some(true) => match &n.edit {
                // not a value for this variable: stay, the line below says why
                Some(e) if dwarf::encode(e, text).is_err() => {
                    // with the cursor where it is: typing goes on, it does not start over
                    ui.data_mut(|d| d.insert_temp(r.id.with("started"), true));
                    r.request_focus();
                }
                e => {
                    if let Some(e) = e {
                        cx.acts.push(WatchAct::Commit(e.clone(), text.clone()));
                    }
                    *cx.editing = None;
                }
            },
            Some(false) => *cx.editing = None,
            None => {}
        }
        return;
    }
    let c = theme::c();
    let stale = cx.old && !cx.live;
    let changed = v.changed && !stale;
    let (font, color) = if stale {
        (theme::mono(12.0), c.tx3)
    } else if changed {
        (theme::mono_semibold(12.0), c.stop)
    } else {
        (theme::mono(12.0), c.tx)
    };
    let text = if changed { Rect::from_min_max(v.rect.min + vec2(10.0, 0.0), v.rect.max) } else { v.rect };
    let w = widgets::text_w(ui, v.shown, &font);
    let cut = cut_text(ui, text, v.shown, font, color);
    if changed {
        ui.painter().circle_filled(pos2((v.rect.right() - w).max(text.left()) - 8.0, v.rect.center().y), 3.0, c.stop_shape);
    }
    // the whole column is the target, not just the digits: a single 0 is hard to hit
    let hit = Rect::from_min_max(pos2(v.rect.left().min(v.rect.right() - 40.0), v.rect.top()), v.rect.max);
    let r = ui.interact(hit, id.with("value"), Sense::click());
    r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, cx.can_edit && n.edit.is_some(), format!("{expr}: {}", v.shown)));
    let r = if cut { r.on_hover_text(v.shown) } else { r };
    let Some(edit) = n.edit.as_ref().filter(|_| cx.can_edit) else {
        // nothing to write to: say why, also to a click
        let why = if cx.old { "Halt the target to change a value" } else { cx.fixed };
        if !matches!(n.val, Val::None | Val::Text(_)) && r.on_hover_text(why).clicked() {
            cx.acts.push(WatchAct::Say(why));
        }
        return;
    };
    let list = id.with("values");
    if r.hovered() || egui::Popup::is_id_open(ui.ctx(), list) {
        let left = (v.rect.right() - w.max(16.0) - 5.0).max(v.rect.left());
        let ring = Rect::from_min_max(pos2(left, v.rect.top() + 3.0), pos2(v.rect.right() + 4.0, v.rect.bottom() - 3.0));
        ui.painter().rect_stroke(ring, 4.0, Stroke::new(1.0, c.line2), egui::StrokeKind::Inside);
    }
    let start = || Some((path.to_string(), n.val.edit_text(v.fmt)));
    let names: Vec<(i64, &str)> = match &edit.kind {
        EditKind::Bool => vec![(1, "true"), (0, "false")],
        EditKind::Enum(values) => values.iter().map(|(v, n)| (*v, n.as_str())).collect(),
        _ => Vec::new(),
    };
    if names.is_empty() {
        if r.on_hover_text(format!("{expr}: click to change")).on_hover_cursor(egui::CursorIcon::Text).clicked() {
            *cx.editing = start();
        }
        return;
    }
    // named values are picked from a list
    let now = match &n.val {
        Val::Bool(b) => Some(*b as i64),
        Val::Enum(v, _) => Some(*v),
        _ => None,
    };
    let r = r.on_hover_text(format!("{expr}: click to change")).on_hover_cursor(egui::CursorIcon::PointingHand);
    egui::Popup::menu(&r).id(list).width(180.0).show(|ui| {
        ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
            for (v, name) in names {
                let mono = |t: &str| RichText::new(t.to_string()).font(theme::mono(12.0));
                if ui.add(egui::Button::new(mono(name)).right_text(mono(&v.to_string()).color(c.tx2)).selected(now == Some(v))).clicked() {
                    cx.acts.push(WatchAct::Commit(edit.clone(), name.to_string()));
                }
            }
        });
        if !matches!(edit.kind, EditKind::Bool) {
            ui.separator();
            if ui.button("Type a value…").clicked() {
                *cx.editing = start();
            }
        }
    });
}

// The end of an in-place value edit: Some(true) to write it (Enter), Some(false) to drop it
// (Esc, or a click anywhere outside the field), None while still editing.
// It opens with the first `select` characters selected, so that typing replaces them.
fn edit_outcome(ui: &Ui, r: &egui::Response, select: usize) -> Option<bool> {
    let started = r.id.with("started");
    let first = !ui.data(|d| d.get_temp::<bool>(started).unwrap_or(false));
    if first {
        r.request_focus();
        ui.data_mut(|d| d.insert_temp(started, true));
        let mut state = egui::TextEdit::load_state(ui.ctx(), r.id).unwrap_or_default();
        state.cursor.set_char_range(Some(egui::text::CCursorRange::two(egui::text::CCursor::new(0), egui::text::CCursor::new(select))));
        state.store(ui.ctx(), r.id);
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

// The window's own drawing code, driven with mouse and key events.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::egui::{Event, Modifiers, PointerButton, Pos2};
    use crate::project::Config;

    struct Bench {
        ctx: egui::Context,
        app: App,
        dir: PathBuf,
        time: f64,
        // every text on screen and where it is
        texts: Vec<(String, Rect)>,
        copied: Option<String>,
        // also from an earlier frame
        copied_last: Option<String>,
    }

    impl Bench {
        fn new(name: &str, files: &[(&str, &str)]) -> Bench {
            let dir = std::env::temp_dir().canonicalize().unwrap().join(format!("mpsde-window-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            for (f, text) in files {
                std::fs::create_dir_all(dir.join(f).parent().unwrap()).unwrap();
                std::fs::write(dir.join(f), text).unwrap();
            }
            std::fs::write(dir.join("t.mpsde"), "name = \"t\"\npic = \"\"\n[build]\nsource_root = \".\"\n").unwrap();
            let ctx = egui::Context::default();
            theme::install(&ctx);
            theme::sync(&ctx);
            let app = App::new(Config::load(&dir.join("t.mpsde")).unwrap(), ctx.clone());
            let mut b = Bench { ctx, app, dir, time: 0.0, texts: Vec::new(), copied: None, copied_last: None };
            b.frame(vec![]);
            b.frame(vec![]);
            b
        }

        fn frame(&mut self, events: Vec<Event>) {
            self.time += 0.1;
            let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1500.0, 950.0))), time: Some(self.time), events, focused: true, ..Default::default() };
            let app = &mut self.app;
            let out = self.ctx.run_ui(input, |ui| app.draw(ui));
            self.copied = out.platform_output.commands.iter().find_map(|c| if let egui::OutputCommand::CopyText(t) = c { Some(t.clone()) } else { None });
            self.copied_last = self.copied.clone().or(self.copied_last.take());
            self.texts.clear();
            fn walk(s: &egui::Shape, out: &mut Vec<(String, Rect)>) {
                match s {
                    egui::Shape::Vec(v) => v.iter().for_each(|s| walk(s, out)),
                    egui::Shape::Text(t) => out.push((t.galley.text().to_string(), t.visual_bounding_rect())),
                    _ => {}
                }
            }
            for s in &out.shapes {
                walk(&s.shape, &mut self.texts);
            }
            out.drop_without_applying_deltas();
        }

        fn at(&self, text: &str) -> Pos2 {
            self.texts.iter().find(|(t, _)| t == text).unwrap_or_else(|| panic!("no `{text}` on screen: {:?}", self.texts.iter().map(|t| &t.0).collect::<Vec<_>>())).1.center()
        }

        fn press(&mut self, pos: Pos2, button: PointerButton) {
            self.frame(vec![Event::PointerMoved(pos)]);
            self.frame(vec![Event::PointerButton { pos, button, pressed: true, modifiers: Modifiers::NONE }]);
            self.frame(vec![Event::PointerButton { pos, button, pressed: false, modifiers: Modifiers::NONE }]);
            self.frame(vec![]);
            self.time += 1.0;
        }

        fn click(&mut self, text: &str) {
            self.press(self.at(text), PointerButton::Primary);
        }

        fn menu(&mut self, on: &str, item: &str) {
            self.press(self.at(on), PointerButton::Secondary);
            self.click(item);
        }

        fn key(&mut self, key: Key, modifiers: Modifiers) {
            self.frame(vec![Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }]);
            self.frame(vec![Event::Key { key, physical_key: None, pressed: false, repeat: false, modifiers }]);
        }

        fn typed(&mut self, text: &str) {
            self.frame(vec![Event::Text(text.into())]);
        }

        fn drag(&mut self, from: &str, to: &str) {
            let (a, b) = (self.at(from), self.at(to));
            self.frame(vec![Event::PointerMoved(a)]);
            self.frame(vec![Event::PointerButton { pos: a, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE }]);
            for i in 1..=5 {
                self.frame(vec![Event::PointerMoved(a + (b - a) * i as f32 / 5.0)]);
            }
            self.frame(vec![Event::PointerButton { pos: b, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE }]);
            self.frame(vec![]);
        }

        // the text field's corner plus a line and column
        fn in_text(&self, line: usize, col: usize) -> Pos2 {
            let id = source_id(self.app.source.path.as_ref().unwrap());
            let r = self.ctx.read_response(id).unwrap().rect;
            r.min + vec2(84.0 + col as f32 * 7.8 + 1.0, line as f32 * theme::LINE_H + 10.0)
        }

        fn disk(&self, f: &str) -> String {
            std::fs::read_to_string(self.dir.join(f)).unwrap()
        }
    }

    impl Drop for Bench {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn typing_edits_the_file_and_the_margin_sets_breakpoints() {
        let mut b = Bench::new("type", &[("a.c", "int a;\nvoid f(void) {\n}\n"), ("b.c", "b\n")]);
        b.click("a.c");
        assert_eq!(b.app.source.path, Some(b.dir.join("a.c")));
        b.press(b.in_text(1, 30), PointerButton::Primary);
        assert_eq!(b.app.source.cursor, Some(2));
        b.key(Key::Enter, Modifiers::NONE);
        b.typed("a++;");
        b.key(Key::Enter, Modifiers::NONE);
        b.key(Key::Tab, Modifiers::NONE);
        b.typed("x");
        assert_eq!(b.app.source.buf.text, "int a;\nvoid f(void) {\n    a++;\n        x\n}\n");
        assert_eq!(b.disk("a.c"), "int a;\nvoid f(void) {\n}\n");
        // another file and back: still there
        b.click("b.c");
        assert_eq!(b.app.source.buf.text, "b\n");
        b.click("a.c");
        assert!(b.app.source.buf.text.contains("a++;"));
        b.click("Save");
        assert_eq!(b.disk("a.c"), "int a;\nvoid f(void) {\n    a++;\n        x\n}\n");
        assert!(b.app.source.dirty_files().is_empty());
        // the first line: Enter there adds a plain new line, undo takes it back
        b.press(b.in_text(0, 30), PointerButton::Primary);
        b.key(Key::Enter, Modifiers::NONE);
        assert!(b.app.source.buf.text.starts_with("int a;\n\nvoid"));
        b.time += 2.0;
        b.frame(vec![]);
        b.key(Key::Z, Modifiers::COMMAND);
        assert!(b.app.source.buf.text.starts_with("int a;\nvoid"), "{:?}", b.app.source.buf.text);
        // the code starts right of the line numbers, on the same lines
        let code = b.texts.iter().find(|(t, _)| t.starts_with("int a;\nvoid")).unwrap().1;
        let number = b.texts.iter().filter(|(t, r)| t == "1" && r.left() > 200.0).map(|t| t.1).next().unwrap();
        assert!(code.left() > number.right() + 10.0, "{code:?} {number:?}");
        assert!((number.center().y - code.top()).abs() < theme::LINE_H, "{code:?} {number:?}");
        // a click on a character puts the cursor there
        b.press(b.in_text(1, 4), PointerButton::Primary);
        b.typed("_");
        assert!(b.app.source.buf.text.contains("\nvoid_ f("), "{:?}", b.app.source.buf.text);
        // the margin
        let y = b.in_text(1, 0).y;
        let x = b.in_text(0, 0).x - 70.0;
        b.press(pos2(x, y), PointerButton::Primary);
        assert_eq!(b.app.breakpoints.iter().map(|b| b.at.clone()).collect::<Vec<_>>(), [Where::Line(b.dir.join("a.c"), 2)]);
    }

    #[test]
    fn a_click_on_a_value_edits_it() {
        let mut b = Bench::new("value", &[("a.c", "int a;\n")]);
        let edit = |addr, kind| Some(Edit { addr, size: 2, bits: None, kind });
        let mut speed = Node::new("speed", "int".into());
        (speed.val, speed.edit) = (Val::Int { v: 1200, size: 2, signed: true }, edit(0x1000, EditKind::Int { signed: true }));
        let mut mode = Node::new("mode", "mode_t".into());
        (mode.val, mode.edit) = (Val::Enum(0, Some("OFF".into())), edit(0x1002, EditKind::Enum(vec![(0, "OFF".into()), (2, "RUN".into())])));
        let mut sum = Node::new("sum", "int".into());
        sum.val = Val::Int { v: 77, size: 2, signed: true };
        for n in [speed, mode, sum] {
            b.app.add_watch(n.name.clone());
            b.app.watches.last_mut().unwrap().value = Some(Ok(n));
        }
        b.frame(vec![]);
        // not stopped: a click says why it does nothing
        b.click("1200");
        assert!(b.app.editing.is_none() && b.app.status.contains("Halt"), "{}", b.app.status);
        // stopped, with no MDB to answer: `shown_target` needs one, so the session is a `cat`
        b.app.mdb = Some(crate::probe::Probe::Mdb(crate::mdb::Session::start(Path::new("/bin/cat"), || {}).unwrap()));
        b.app.target = Target::Halted;
        b.click("1200");
        assert_eq!(b.app.editing, Some(("/speed".into(), "1200".into())));
        // typing replaces the old value; something that is not a number stays open and says so
        b.typed("9x");
        assert!(b.texts.iter().any(|(t, _)| t == "not a number: 9x"));
        b.key(Key::Enter, Modifiers::NONE);
        assert!(b.app.editing.is_some());
        // and goes on from there
        b.key(Key::Backspace, Modifiers::NONE);
        b.typed("00");
        assert_eq!(b.app.editing.as_ref().unwrap().1, "900");
        b.key(Key::Escape, Modifiers::NONE);
        assert!(b.app.editing.is_none());
        b.click("1200");
        b.typed("0x10");
        b.key(Key::Enter, Modifiers::NONE);
        assert!(b.app.editing.is_none());
        // the names of an enum are in a list
        b.click("OFF (0)");
        b.click("RUN");
        // no address: not editable, and the reason
        b.click("77");
        assert!(b.app.editing.is_none() && b.app.status.contains("no") && b.app.status.contains("cannot be changed"), "{}", b.app.status);
        let t = std::time::Instant::now();
        while t.elapsed().as_millis() < 300 {
            b.app.poll();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let sent: Vec<_> = b.app.console.iter().filter(|l| l.1 == LineKind::Command).map(|l| l.0.clone()).collect();
        assert_eq!(sent.first().map(String::as_str), Some("write /r 0x1000 0x0010"), "{sent:?}");
        b.app.kill_mdb();
    }

    fn git_bench(name: &str) -> Bench {
        let mut b = Bench::new(name, &[("main.c", "int main;\n"), ("src/a.c", "a\n"), ("src/b.c", "b\n"), (".gitignore", "*.mpsde\n")]);
        for args in [&["init", "-q", "-b", "main"][..], &["add", "-A"], &["commit", "-qm", "one"], &["branch", "feature"]] {
            crate::git::tests::run(&b.dir, args);
        }
        b.git(|a| a.git.repo.is_some());
        b
    }

    impl Bench {
        fn git(&mut self, done: impl Fn(&App) -> bool) {
            let t = std::time::Instant::now();
            while !done(&self.app) {
                assert!(t.elapsed().as_secs() < 10, "{:?}", self.app.git.repo);
                self.app.git.stale();
                self.app.poll();
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            self.frame(vec![]);
            self.frame(vec![]);
        }

        // the status letter in the row of this file
        fn letter(&self, file: &str) -> Option<String> {
            let row = self.at(file);
            self.texts.iter().find(|(_, r)| (r.center().y - row.y).abs() < 6.0 && r.right() < row.x - 20.0 && r.left() < 24.0).map(|t| t.0.clone())
        }
    }

    #[test]
    fn the_files_show_their_git_status() {
        let mut b = git_bench("git-files");
        assert_eq!((b.letter("main.c").as_deref(), b.letter("t.mpsde")), (Some("U"), None));
        b.click("src");
        std::fs::write(b.dir.join("main.c"), "int other;\n").unwrap();
        std::fs::write(b.dir.join("new.c"), "").unwrap();
        std::fs::remove_file(b.dir.join("src/b.c")).unwrap();
        b.git(|a| a.git.repo.as_ref().unwrap().changes.len() == 3 && a.tree.all_files().iter().any(|p| p.ends_with("new.c")) && !a.tree.all_files().iter().any(|p| p.ends_with("b.c")));
        let letters: Vec<_> = ["main.c", "new.c", "a.c", "b.c"].into_iter().map(|f| b.letter(f).unwrap()).collect();
        assert_eq!(letters, ["E", "N", "U", "D"]);
        // the deleted one keeps its place, and cannot be opened
        assert!(b.at("a.c").y < b.at("b.c").y && b.at("b.c").y < b.at("main.c").y);
        b.click("b.c");
        assert!(b.app.source.path.as_ref() != Some(&b.dir.join("src/b.c")) && b.app.status.contains("deleted"));
        b.menu("b.c", "Git add");
        let gone = b.dir.join("src/b.c");
        b.git(|a| a.git.repo.as_ref().unwrap().changes[&gone].staged == Staged::Yes);
        b.menu("b.c", "Git unstage");
        b.git(|a| a.git.repo.as_ref().unwrap().changes[&gone].staged == Staged::No);
        // the filter finds it too
        b.app.file_filter = "b.c".into();
        b.frame(vec![]);
        assert_eq!(b.letter("src/b.c").as_deref(), Some("D"));
    }

    #[test]
    fn branches_and_worktrees_are_switched_above_the_files() {
        let mut b = git_bench("git-menus");
        let other = b.dir.with_extension("side");
        let _ = std::fs::remove_dir_all(&other);
        crate::git::tests::run(&b.dir, &["worktree", "add", "-q", "-b", "side", other.to_str().unwrap()]);
        b.git(|a| a.git.repo.as_ref().unwrap().worktrees.len() == 2);
        // unsaved changes would end up on the other branch
        b.click("main.c");
        b.press(b.in_text(0, 30), PointerButton::Primary);
        b.typed("!");
        b.click("main");
        b.click("feature");
        assert!(b.app.message.as_ref().unwrap().text.contains("unsaved"));
        b.frame(vec![]);
        b.click("Close");
        assert!(b.app.message.is_none());
        b.app.save_open(false);
        crate::git::tests::run(&b.dir, &["commit", "-qam", "two"]);
        b.git(|a| a.git.repo.as_ref().unwrap().changes.is_empty());
        b.click("main");
        b.click("feature");
        b.git(|a| a.git.repo.as_ref().unwrap().branch.as_deref() == Some("feature"));
        assert_eq!(b.app.source.buf.text, "int main;\n", "the open file follows");
        // the other worktree has no project file (ignored by git): offered, and copied only then
        let tree = file_name(&b.dir);
        std::fs::write(b.dir.join("t.mpsde"), format!("name = \"t\"\n[build]\nelf = \"{}/a.elf\"\n", b.dir.display())).unwrap();
        let shown = b.texts.iter().map(|t| t.0.clone()).find(|t| t.ends_with('…') && tree.starts_with(t.trim_end_matches('…'))).unwrap_or(tree);
        b.click(&shown);
        b.click(&file_name(&other));
        assert!(!other.join("t.mpsde").exists() && b.app.request.is_none());
        b.frame(vec![]);
        b.click("Copy it and open");
        assert!(matches!(&b.app.request, Some(Request::OpenPath(p)) if *p == other.join("t.mpsde")));
        assert_eq!(std::fs::read_to_string(other.join("t.mpsde")).unwrap(), format!("name = \"t\"\n[build]\nelf = \"{}/a.elf\"\n", other.display()));
        std::fs::remove_dir_all(other).unwrap();
    }

    #[test]
    fn the_git_tab_shows_the_commits_and_loads_one() {
        let mut b = git_bench("git-graph");
        for (k, v) in [("user.name", "Ana"), ("user.email", "a@b")] {
            crate::git::tests::run(&b.dir, &["config", k, v]);
        }
        std::fs::write(b.dir.join("main.c"), "int two;\n").unwrap();
        crate::git::tests::run(&b.dir, &["commit", "-qam", "Second one"]);
        assert!(b.app.git.repo.as_ref().unwrap().log.commits.is_empty(), "not read before it is looked at");
        b.click("Git");
        b.git(|a| a.git.repo.as_ref().unwrap().log.commits.len() == 2);
        assert!(b.at("Second one").y < b.at("one").y);
        // load the first commit: on no branch, its files on disk
        b.app.source.open(&b.dir.join("main.c"));
        b.menu("one", "Load this commit");
        b.git(|a| a.git.repo.as_ref().unwrap().branch.is_none());
        assert_eq!((b.disk("main.c").as_str(), b.app.source.buf.text.as_str()), ("int main;\n", "int main;\n"));
        // and back, by the branch at the other one
        b.menu("Second one", "Load the branch main");
        b.git(|a| a.git.repo.as_ref().unwrap().branch.as_deref() == Some("main"));
        assert_eq!(b.disk("main.c"), "int two;\n");
        b.menu("one", "New branch here…");
        assert!(matches!(b.app.request, Some(Request::Menu(crate::palette::Mode::NewBranch))) && b.app.branch_from.as_ref().unwrap().subject() == "one");
        b.click("Breakpoints");
        b.at("0 of ? hardware breakpoints used");
    }

    #[test]
    fn select_all_takes_the_whole_console_and_build_output() {
        let mut b = Bench::new("select-all", &[("a.c", "int a;\n")]);
        // more lines than fit on screen
        b.app.console = (0..300).map(|i| (format!("line {i}"), LineKind::Reply)).collect();
        b.app.console[0].1 = LineKind::Command;
        b.app.console[1].1 = LineKind::Noise;
        b.app.build.lines.lock().unwrap().extend((0..300).map(|i| format!("built {i}")));
        let built = b.app.build.lines.lock().unwrap().join("\n");
        b.frame(vec![]);
        b.frame(vec![]);
        b.click("line 299");
        b.key(Key::A, Modifiers::COMMAND);
        b.frame(vec![Event::Copy]);
        let text = b.copied.clone().unwrap();
        assert!(text.starts_with("> line 0\nline 2\n") && text.ends_with("line 299") && text.lines().count() == 299, "{text}");
        // a click ends it: back to the clicked line
        b.click("line 298");
        b.frame(vec![Event::Copy]);
        assert_eq!(b.copied.as_deref(), Some("line 298"));
        b.app.bottom_tab = BottomTab::Build;
        b.frame(vec![]);
        b.click("built 5");
        b.key(Key::A, Modifiers::COMMAND);
        b.frame(vec![Event::Copy]);
        assert_eq!(b.copied.as_deref(), Some(built.as_str()));
        // the right click: Copy all without a selection, and Clear
        b.menu("built 299", "Copy all");
        assert_eq!(b.copied_last.as_deref(), Some(built.as_str()));
        b.menu("built 299", "Select all");
        b.frame(vec![Event::Copy]);
        assert_eq!(b.copied.as_deref(), Some(built.as_str()));
        b.menu("built 299", "Clear");
        assert!(b.app.build.lines.lock().unwrap().is_empty());
        b.app.bottom_tab = BottomTab::Console;
        b.frame(vec![]);
        b.frame(vec![]);
        b.menu("line 299", "Clear");
        assert!(b.app.console.is_empty() && b.app.console_dropped == 300);
        // in the command field and in the source, Cmd+A stays theirs
        b.app.bottom_tab = BottomTab::Console;
        b.frame(vec![]);
        b.app.console_input = "help".into();
        b.frame(vec![]);
        b.click("help");
        b.key(Key::A, Modifiers::COMMAND);
        b.frame(vec![Event::Copy]);
        assert_eq!(b.copied.as_deref(), Some("help"));
        b.click("a.c");
        b.press(b.in_text(0, 2), PointerButton::Primary);
        b.key(Key::A, Modifiers::COMMAND);
        b.frame(vec![Event::Copy]);
        assert_eq!(b.copied.as_deref(), Some("int a;\n"));
    }

    #[test]
    fn renaming_in_the_tree_takes_the_open_file_along() {
        let mut b = Bench::new("rename", &[("a.c", "one\n"), ("b.c", "two\n"), ("src/c.c", "three\n")]);
        b.click("a.c");
        b.press(b.in_text(0, 20), PointerButton::Primary);
        b.typed("!");
        b.app.add_breakpoint(Where::Line(b.dir.join("a.c"), 1));
        b.menu("a.c", "Rename…");
        b.key(Key::A, Modifiers::COMMAND);
        b.typed("b.c");
        b.key(Key::Enter, Modifiers::NONE);
        b.frame(vec![]);
        assert!(b.app.status.contains("already exists"), "{}", b.app.status);
        assert_eq!((b.disk("a.c"), b.disk("b.c")), ("one\n".into(), "two\n".into()));
        b.menu("b.c", "Rename…");
        b.typed("x");
        b.key(Key::Escape, Modifiers::NONE);
        assert!(b.dir.join("b.c").exists() && b.app.renaming.is_none());
        b.menu("a.c", "Rename…");
        b.key(Key::A, Modifiers::COMMAND);
        b.typed("main.c");
        b.key(Key::Enter, Modifiers::NONE);
        b.frame(vec![]);
        let new = b.dir.join("main.c");
        assert_eq!(b.app.source.path, Some(new.clone()), "{}", b.app.status);
        assert_eq!(b.app.source.buf.text, "one!\n");
        assert_eq!(b.app.breakpoints[0].at, Where::Line(new.clone(), 1));
        assert_eq!(b.disk("main.c"), "one\n");
        b.app.save_open(false);
        assert_eq!(b.disk("main.c"), "one!\n");
        // the open project's own file stays
        b.app.rename_path(&b.dir.join("t.mpsde"), "u.mpsde");
        assert!(b.dir.join("t.mpsde").exists());
    }

    #[test]
    fn new_files_and_folders_are_made_in_the_folder_clicked() {
        let mut b = Bench::new("create", &[("a.c", "one\n"), ("src/c.c", "three\n")]);
        let root = file_name(&b.dir);
        // the folder opens, the file is made in it and shown
        b.menu("src", "New file…");
        b.typed("new.c");
        assert!(!b.dir.join("src/new.c").exists());
        b.key(Key::Enter, Modifiers::NONE);
        b.frame(vec![]);
        let new = b.dir.join("src/new.c");
        assert_eq!((b.disk("src/new.c").as_str(), b.app.source.path.as_ref()), ("", Some(&new)), "{}", b.app.status);
        b.at("new.c");
        // it can be typed in at once
        b.press(b.in_text(0, 0), PointerButton::Primary);
        b.typed("int x;");
        b.app.save_open(false);
        assert_eq!(b.disk("src/new.c"), "int x;");
        // what is there stays
        b.menu("src", "New file…");
        b.typed("c.c");
        b.key(Key::Enter, Modifiers::NONE);
        assert!(b.app.status.contains("already exists"), "{}", b.app.status);
        assert_eq!(b.disk("src/c.c"), "three\n");
        // in the project's own folder; a folder with nothing in it shows too
        b.menu(&root, "New folder…");
        b.typed("lib");
        b.key(Key::Enter, Modifiers::NONE);
        b.frame(vec![]);
        assert!(b.dir.join("lib").is_dir() && b.app.source.path == Some(new));
        b.menu("lib", "New folder…");
        b.typed("deep");
        b.key(Key::Enter, Modifiers::NONE);
        b.frame(vec![]);
        assert!(b.dir.join("lib/deep").is_dir());
        b.at("deep");
        // Esc, a click elsewhere, and names that are none
        b.menu("lib", "New file…");
        b.typed("no.c");
        b.key(Key::Escape, Modifiers::NONE);
        assert!(b.app.creating.is_none());
        b.menu("lib", "New file…");
        b.typed("no.c");
        b.click("Breakpoints");
        assert!(b.app.creating.is_none() && !b.dir.join("lib/no.c").exists());
        b.menu("lib", "New file…");
        b.typed("../no.c");
        b.key(Key::Enter, Modifiers::NONE);
        assert!(b.app.status.starts_with("not created") && !b.dir.join("no.c").exists(), "{}", b.app.status);
    }

    #[test]
    fn deleting_asks_first_and_closes_what_was_open() {
        let mut b = Bench::new("delete", &[("a.c", "one\n"), ("b.c", "two\n"), ("src/c.c", "three\n"), ("src/deep/d.c", "four\n")]);
        let at = |b: &Bench, f: &str| b.dir.join(f);
        b.click("a.c");
        // nothing happens without the yes
        b.menu("a.c", "Delete…");
        b.frame(vec![]);
        assert!(at(&b, "a.c").exists() && b.app.message.as_ref().unwrap().title == "Delete a.c?");
        b.app.message = None;
        b.frame(vec![]);
        assert!(at(&b, "a.c").exists());
        // the open file, with unsaved changes and a breakpoint
        b.press(b.in_text(0, 20), PointerButton::Primary);
        b.typed("!");
        let (a, bc) = (at(&b, "a.c"), at(&b, "b.c"));
        b.app.add_breakpoint(Where::Line(a.clone(), 1));
        b.app.add_breakpoint(Where::Line(bc.clone(), 1));
        b.menu("a.c", "Delete…");
        b.frame(vec![]);
        assert!(b.app.message.as_ref().unwrap().text.contains("Unsaved changes in 1 file"));
        b.click("Move to Trash");
        b.frame(vec![]);
        assert!(!a.exists() && bc.exists(), "{}", b.app.status);
        assert!(b.app.source.path.is_none() && b.app.source.dirty_files().is_empty() && b.app.source.buf.text.is_empty());
        assert_eq!(b.app.breakpoints.iter().map(|x| x.at.clone()).collect::<Vec<_>>(), [Where::Line(bc.clone(), 1)]);
        assert!(!b.app.tree.files.contains(&a));
        // a folder with all in it; what is open elsewhere stays open
        b.click("b.c");
        b.menu("src", "Delete…");
        b.frame(vec![]);
        b.click("Move to Trash");
        b.frame(vec![]);
        assert!(!at(&b, "src").exists() && b.app.source.path == Some(bc), "{}", b.app.status);
        // the open project's own file and folder stay
        for p in [at(&b, "t.mpsde"), b.dir.clone()] {
            b.app.ask_delete(&p);
            assert!(b.app.message.is_none() && b.app.status.contains("stays") && p.exists());
        }
    }

    #[test]
    fn dragging_moves_files_and_folders() {
        let mut b = Bench::new("drag", &[("a.c", "one\n"), ("lib/x.c", "x\n"), ("src/c.c", "three\n")]);
        b.click("a.c");
        b.drag("a.c", "src");
        assert_eq!(b.disk("src/a.c"), "one\n", "{}", b.app.status);
        assert_eq!(b.app.source.path, Some(b.dir.join("src/a.c")));
        b.drag("src", "lib");
        assert_eq!(b.disk("lib/src/a.c"), "one\n", "{}", b.app.status);
        assert_eq!(b.app.source.path, Some(b.dir.join("lib/src/a.c")));
        // a drop outside a folder does nothing
        b.drag("lib", "Breakpoints");
        assert!(b.dir.join("lib/src/a.c").exists());
        // the top row is the project's folder
        let root = file_name(&b.dir);
        b.drag("src", &root);
        assert_eq!(b.disk("src/a.c"), "one\n", "{}", b.app.status);
    }

    #[test]
    fn reload_discards_unsaved_changes_of_a_file_or_a_folder() {
        let mut b = Bench::new("reload", &[("a.c", "one\n"), ("src/c.c", "three\n"), ("src/d.c", "four\n")]);
        for f in ["a.c", "src/c.c", "src/d.c"] {
            b.app.source.open(&b.dir.join(f));
            b.frame(vec![]);
            b.press(b.in_text(0, 20), PointerButton::Primary);
            b.typed("!");
        }
        assert_eq!(b.app.source.dirty_files().len(), 3);
        b.menu("src", "Reload all children (discards unsaved changes in 2 files)");
        assert_eq!(b.app.source.dirty_files(), [b.dir.join("a.c")]);
        assert_eq!(b.app.source.buf.text, "four\n");
        b.menu("a.c", "Reload file (discards unsaved changes)");
        assert!(b.app.source.dirty_files().is_empty());
        assert_eq!((b.disk("a.c"), b.disk("src/c.c")), ("one\n".into(), "three\n".into()));
    }

    #[test]
    fn typing_in_a_debug_session_changes_nothing_and_says_why() {
        let mut b = Bench::new("locked", &[("a.c", "one two\nthree\n")]);
        b.click("a.c");
        b.press(b.in_text(0, 1), PointerButton::Primary);
        b.app.chain = Some(Chain::Connect);
        let key = |k: Key, modifiers: Modifiers| Event::Key { key: k, physical_key: None, pressed: true, repeat: false, modifiers };
        for e in [
            Event::Text("x".into()),
            Event::Paste("x".into()),
            Event::Cut,
            key(Key::Enter, Modifiers::NONE),
            key(Key::Tab, Modifiers::NONE),
            key(Key::Tab, Modifiers::SHIFT),
            key(Key::Backspace, Modifiers::NONE),
            key(Key::Delete, Modifiers::NONE),
            key(Key::Z, Modifiers::COMMAND),
        ] {
            let what = format!("{e:?}");
            b.frame(vec![e]);
            b.frame(vec![]);
            assert_eq!((b.app.source.buf.text.as_str(), b.app.source.buf.dirty()), ("one two\nthree\n", false), "{what}");
            assert_eq!(b.app.message.take().map(|m| m.title).as_deref(), Some("Cannot edit a.c"), "{what}");
        }
        // moving, selecting and copying are no changes
        b.key(Key::ArrowDown, Modifiers::NONE);
        b.key(Key::A, Modifiers::COMMAND);
        b.frame(vec![Event::Copy]);
        assert_eq!(b.copied.as_deref(), Some("one two\nthree\n"));
        assert!(b.app.source.cursor.is_some() && b.app.message.is_none());
        let ctx = b.ctx.clone();
        b.app.duplicate_lines(&ctx, false);
        assert!(b.app.message.take().is_some() && !b.app.source.buf.dirty());
        // nor does a name field open in the Files list
        b.menu("a.c", "Rename…");
        assert!(b.app.renaming.is_none());
        b.frame(vec![]);
        b.at("Cannot rename a.c");
        // it ends: the message goes, and typing works again
        b.app.chain = None;
        b.frame(vec![]);
        assert!(b.app.message.is_none());
        b.press(b.in_text(0, 0), PointerButton::Primary);
        b.typed("x");
        assert!(b.app.source.buf.dirty() && b.app.message.is_none());
    }

    #[test]
    fn build_saves_first_and_not_over_a_changed_file() {
        let mut b = Bench::new("build", &[("a.c", "one\n")]);
        b.app.cfg.build.command = "cp a.c built.txt".into();
        b.click("a.c");
        b.press(b.in_text(0, 20), PointerButton::Primary);
        b.typed("!");
        let build = |b: &mut Bench| {
            b.app.start_build();
            let t = std::time::Instant::now();
            while b.app.build.running && t.elapsed().as_secs() < 5 {
                b.app.poll();
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        };
        build(&mut b);
        assert_eq!((b.disk("a.c"), b.disk("built.txt")), ("one!\n".into(), "one!\n".into()));
        b.typed("?");
        std::fs::write(b.dir.join("a.c"), "changed by git\n").unwrap();
        build(&mut b);
        assert_eq!((b.disk("a.c"), b.disk("built.txt")), ("changed by git\n".into(), "one!\n".into()), "{}", b.app.status);
        b.frame(vec![]);
        b.click("Overwrite");
        assert_eq!(b.disk("a.c"), "one!?\n");
    }

    // How the window feels on a real folder: MPSDE_BENCH_ROOT=~/Documents cargo test --release huge -- --ignored --nocapture
    #[test]
    #[ignore]
    fn a_huge_folder_stays_quick() {
        let root = std::env::var("MPSDE_BENCH_ROOT").expect("MPSDE_BENCH_ROOT");
        let mut b = Bench::new("huge", &[("a.c", "")]);
        let project = b.dir.join("t.mpsde");
        std::fs::write(&project, format!("name = \"t\"\n[build]\nsource_root = {root:?}\n")).unwrap();
        let t = std::time::Instant::now();
        b.app = App::new(Config::load(&project).unwrap(), b.ctx.clone());
        println!("open the project: {:?}", t.elapsed());
        let run = |b: &mut Bench, what: &str| {
            let (mut worst, mut sum, mut n) = (std::time::Duration::ZERO, std::time::Duration::ZERO, 0);
            let start = std::time::Instant::now();
            while start.elapsed().as_secs() < 8 {
                let t = std::time::Instant::now();
                b.app.poll();
                b.frame(vec![]);
                let e = t.elapsed();
                (worst, sum, n) = (worst.max(e), sum + e, n + 1);
                std::thread::sleep(std::time::Duration::from_millis(16));
            }
            println!("{what}: {n} frames, average {:?}, worst {worst:?}", sum / n);
        };
        run(&mut b, "file tree");
        b.app.file_filter = "main".into();
        run(&mut b, "filter `main`");
    }

    #[test]
    fn a_long_file_stays_quick() {
        let text = "    motor.speed = add(motor.speed, step); // a comment\n".repeat(10_000);
        let mut b = Bench::new("long", &[("a.c", &text)]);
        b.app.source.open(&b.dir.join("a.c"));
        b.frame(vec![]);
        b.press(b.in_text(3, 10), PointerButton::Primary);
        let t = std::time::Instant::now();
        for _ in 0..20 {
            b.frame(vec![]);
        }
        let still = t.elapsed() / 20;
        let t = std::time::Instant::now();
        for _ in 0..10 {
            b.typed("x");
        }
        println!("10000 lines: {still:?} a frame, {:?} a key", t.elapsed() / 10);
        assert!(b.app.source.buf.dirty());
    }
}
