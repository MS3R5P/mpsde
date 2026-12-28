// The start page's list of remote projects, opening one, and what has to be asked about them: a
// certificate nobody vouches for, commands that are new, a folder to upload.

use crate::app::{App, Message};
use crate::dialog;
use crate::egui::{self, Frame, Margin, RichText, Ui, vec2};
use crate::gui::{Gui, start_note, start_row};
use crate::icons::Icon;
use crate::remote::api::{Me, Project, Role};
use crate::lock_page::Carry;
use crate::remote::branches::Branch;
use crate::remote::client::{Client, Trouble};
use crate::remote::look::Job;
use crate::remote::names::is_invisible;
use crate::remote::servers::{Commands, Fingerprint, Server};
use crate::remote::session::{Asked, Session, approvals};
use crate::remote::store::{Goal, Opened, Remote};
use crate::remote::upload::{self, Plan};
use crate::remote::work::Work;
use crate::theme;
use crate::widgets::{self, Btn};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};

// A project on its way from a server, or a folder on its way to one.
pub struct Opening {
    pub goal: Goal,
    // from the folder that was open until now
    carry: Option<Carry>,
    step: Step,
    said: Arc<Mutex<String>>,
    // ends what is still being read or sent
    stop: Arc<AtomicBool>,
}

enum Step {
    Open(Job<(Work, Opened)>),
    // it has no files: an admin may fill it
    Empty,
    // a folder is looked through
    Look(Receiver<Plan>),
    Ask(Box<Plan>),
    Send(Job<()>),
}

impl Opening {
    pub fn said(&self) -> String {
        self.said.lock().unwrap().clone()
    }
}

impl Drop for Opening {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn fill_id() -> egui::Id {
    egui::Id::unique("fill-project")
}

// What was pressed in the list.
enum Act {
    Settings,
    Again(Server),
    Certificate(Server, Fingerprint),
    Open(Server, Project),
    Cancel,
    // choose a folder for the empty project
    Fill,
}

impl Gui {
    pub fn remote_list(&mut self, ui: &mut Ui) {
        self.servers.refresh();
        self.looks.follow(&self.ctx, &self.servers.list);
        if let Some(e) = &self.servers.error {
            start_note(ui, e);
        } else if self.servers.list.is_empty() {
            start_note(ui, "Projects on a server your team runs. No server is added yet.");
        }
        let mut act = None;
        for (i, s) in self.servers.list.iter().enumerate() {
            let look = self.looks.of(s);
            let (mut show, mut again) = (false, false);
            ui.push_id(i, |ui| {
                widgets::bar(
                    ui,
                    34.0,
                    (12.0, 12.0),
                    |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        let r = ui.add(egui::Label::new(RichText::new(s.address.to_string()).font(theme::mono(12.0)).color(theme::c().tx2)).truncate().sense(egui::Sense::click()));
                        show = r.on_hover_text("Show it in Settings").on_hover_cursor(egui::CursorIcon::PointingHand).clicked();
                        if let Some(Ok(me)) = look.and_then(|l| l.said.as_ref()) {
                            ui.add(egui::Label::new(widgets::faint(&me.person.display_name)).truncate()).on_hover_text(format!("Signed in as {}", me.person.username));
                        }
                    },
                    |ui| {
                        let busy = look.is_some_and(|l| l.busy());
                        again = Btn::icon_only(Icon::Rescan, "Ask the server again").quiet().busy(busy).enabled(!busy).show(ui).on_hover_text("Ask the server again").clicked();
                    },
                );
                match look.and_then(|l| l.said.as_ref()) {
                    None => start_note(ui, "Asking the server…"),
                    Some(Err(e)) => {
                        start_note(ui, &e.to_string());
                        if let Trouble::NewCertificate(f) = e {
                            confirm_button(ui, s, f, &mut act);
                        }
                    }
                    Some(Ok(me)) if me.projects.is_empty() => start_note(ui, "You have no role in a project there yet. Ask who runs the server."),
                    Some(Ok(me)) => {
                        for p in &me.projects {
                            let opening = self.opening.as_ref().filter(|o| o.goal.server == *s && o.goal.project.id == p.id);
                            if start_row(ui, &p.name, p.role.name(), "").clicked() && opening.is_none() {
                                act = Some(Act::Open(s.clone(), p.clone()));
                            }
                            if let Some(o) = opening {
                                opening_row(ui, o, &mut act);
                            }
                        }
                    }
                }
                ui.add_space(8.0);
            });
            if show {
                act = Some(Act::Settings);
            } else if again {
                act = Some(Act::Again(s.clone()));
            }
        }
        self.remote_act(act);
    }

    fn remote_act(&mut self, act: Option<Act>) {
        match act {
            None => {}
            Some(Act::Settings) => {
                self.page.open = true;
                self.page.tab = crate::settings_page::Tab::Servers;
            }
            Some(Act::Again(s)) => self.looks.ask(&self.ctx, &s),
            Some(Act::Certificate(s, f)) => self.certificate = Some((s, f)),
            Some(Act::Open(server, project)) => {
                let me = self.looks.of(&server).and_then(|l| l.said.as_ref()?.as_ref().ok()).map(|m| m.person.username.clone()).unwrap_or_default();
                let branch = Branch::main(&project.main);
                self.fetch_project(Goal { server, project, branch, me });
            }
            Some(Act::Cancel) => self.opening = None,
            Some(Act::Fill) => dialog::open(&self.ctx, fill_id(), dialog::Kind::Folder, rfd::AsyncFileDialog::new().set_title("Folder of the MPSDE project to upload")),
        }
    }

    // Read a project of a server; `poll_opening` shows it when it is here.
    pub fn fetch_project(&mut self, goal: Goal) {
        self.fetch_with(goal, None);
    }

    pub fn fetch_with(&mut self, goal: Goal, carry: Option<Carry>) {
        self.error = None;
        let (client, said) = (Client::new(&goal.server), Arc::new(Mutex::new("asking the server".to_string())));
        let stop = client.stop.clone();
        let (g, text, ctx) = (goal.clone(), said.clone(), self.ctx.clone());
        let tmp = self.build_in.clone();
        let job = Job::start(&self.ctx, move || {
            let mut g = g;
            if g.me.is_empty() {
                g.me = client.me()?.person.username;
            }
            let work = Work::open(&tmp, &format!("{}-{}", g.server.address.host, g.project.slug)).map_err(Trouble::Here)?;
            let wake = ctx.clone();
            let opened = Remote::open(client, g, work.dir.clone(), ctx, |t| {
                *text.lock().unwrap() = t;
                wake.request_repaint();
            })?;
            Ok((work, opened))
        });
        self.opening = Some(Opening { goal, carry, step: Step::Open(job), said, stop });
    }

    pub fn poll_opening(&mut self) {
        let picked = dialog::picked(&self.ctx, fill_id());
        let Some(o) = &mut self.opening else { return };
        let failed = |o: &Opening, e: &dyn std::fmt::Display| format!("{}: {e}", o.goal.project.name);
        match &mut o.step {
            Step::Open(job) => match job.take() {
                None => {}
                Some(Ok((_, Opened::Empty))) => o.step = Step::Empty,
                Some(Ok((work, Opened::Project(store)))) => {
                    // from now on the project itself says when to stop
                    o.stop = Arc::default();
                    let carry = o.carry.take();
                    self.opening = None;
                    self.show_remote(*store, work, carry);
                }
                Some(Err(e)) => {
                    let text = failed(o, &e);
                    self.opening = None;
                    match &mut self.app {
                        // what is open stays
                        Some(app) => app.message = Some(Message { title: "The branch was not opened".into(), text: format!("{text}."), offer: None }),
                        None => self.error = Some(text),
                    }
                }
            },
            Step::Empty => {
                if let Some(dir) = picked {
                    let (tx, rx) = std::sync::mpsc::channel();
                    let ctx = self.ctx.clone();
                    std::thread::spawn(move || {
                        let _ = tx.send(upload::look(&dir));
                        ctx.request_repaint();
                    });
                    *o.said.lock().unwrap() = "looking through the folder".into();
                    o.step = Step::Look(rx);
                }
            }
            Step::Look(rx) => match rx.try_recv() {
                Ok(p) => o.step = Step::Ask(Box::new(p)),
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                Err(_) => o.step = Step::Empty,
            },
            Step::Ask(_) => {}
            Step::Send(job) => match job.take() {
                None => {}
                Some(Ok(())) => {
                    let goal = o.goal.clone();
                    self.fetch_project(goal);
                }
                Some(Err(e)) => {
                    self.error = Some(failed(o, &e));
                    o.step = Step::Empty;
                }
            },
        }
    }

    // A project of a server takes the place of what this window shows.
    fn show_remote(&mut self, store: Remote, work: Work, carry: Option<Carry>) {
        let name = store.name();
        let mut session = Session::new(store, work, &self.ctx);
        // another window may have approved commands since the list was read
        self.servers.refresh();
        if let Some(s) = self.servers.list.iter().find(|s| s.address == session.server.address && s.pat == session.server.pat) {
            session.server = s.clone();
        }
        match App::open_remote(session, self.ctx.clone()) {
            Ok(mut app) => {
                self.leave_project();
                if let Some(dir) = &self.keep_in {
                    app.restore_kept(dir);
                }
                if let Some(c) = carry {
                    c.put(&mut app);
                }
                self.app = Some(app);
                self.shortcuts_changed();
                self.set_title();
            }
            Err(e) => {
                let text = format!("{name}: {e}");
                match &mut self.app {
                    Some(app) => app.message = Some(Message { title: "The branch was not opened".into(), text, offer: None }),
                    None => self.error = Some(text),
                }
            }
        }
    }

    // What is going to be uploaded, before it is.
    fn upload_window(&mut self, ui: &mut Ui) {
        let Some(o) = &mut self.opening else { return };
        let Step::Ask(plan) = &o.step else { return };
        let c = theme::c();
        let (mut yes, mut no) = (false, false);
        let ok = plan.problems.is_empty();
        window(ui, "upload", |ui| {
            ui.label(RichText::new(format!("Upload {} to {}?", crate::files::name_of(&plan.dir), o.goal.project.name)).font(theme::semibold(15.0)));
            ui.add_space(10.0);
            let text = if ok {
                let size = if plan.size < 1_000_000 { format!("{} KB", plan.size.div_ceil(1000)) } else { format!("{:.1} MB", plan.size as f64 / 1e6) };
                format!("{} files, {size}. Everyone in the project gets them. The paths of MDB, the compiler and the device pack stay on this PC.", plan.files.len())
            } else {
                "Some things have to be put right first. Nothing was sent.".into()
            };
            ui.add(egui::Label::new(RichText::new(text).color(c.tx2)).wrap());
            egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                for p in plan.problems.iter().take(200) {
                    ui.add_space(8.0);
                    ui.add(egui::Label::new(RichText::new(p).color(c.err)).wrap());
                }
                ui.add_space(14.0);
                if plan.left_out.is_empty() {
                    ui.label(widgets::small("Nothing is left out."));
                } else {
                    ui.label(RichText::new(format!("Left out, {} in all:", plan.left_out.len())).font(theme::semibold(13.0)));
                    for (p, why) in plan.left_out.iter().take(1000) {
                        ui.add_space(4.0);
                        ui.add(egui::Label::new(RichText::new(format!("{p}   {why}")).font(theme::mono(12.0)).color(c.tx2)).wrap());
                    }
                }
            });
            ui.add_space(18.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing = vec2(8.0, 0.0);
                yes = Btn::new("Upload").ink().enabled(ok).show(ui).clicked();
                no = Btn::new("Cancel").line().show(ui).clicked();
            });
        });
        if no || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            o.step = Step::Empty;
        } else if yes && let Step::Ask(plan) = std::mem::replace(&mut o.step, Step::Empty) {
            // the tools of this PC, for when the project opens. The rest works without them
            if plan.paths != Default::default() {
                let (slug, paths) = (o.goal.project.slug.clone(), plan.paths.clone());
                match self.servers.keep(&o.goal.server, |s| {
                    s.projects.insert(slug, paths);
                }) {
                    Ok(s) => o.goal.server = s,
                    Err(e) => self.error = Some(e),
                }
            }
            let client = Client::new(&o.goal.server);
            o.stop = client.stop.clone();
            let (p, said, ctx) = (o.goal.project.clone(), o.said.clone(), self.ctx.clone());
            o.step = Step::Send(Job::start(&self.ctx, move || {
                plan.send(&client, &p, |t| {
                    *said.lock().unwrap() = t;
                    ctx.request_repaint();
                })
            }));
        }
    }

    // The commands of a remote project run on this PC, so the user sees them first.
    fn commands_window(&mut self, ui: &mut Ui) {
        let Some(app) = &mut self.app else { return };
        let Some(Asked { commands, before, place, about }) = app.commands_asked() else { return };
        let c = theme::c();
        let (mut yes, mut no) = (false, false);
        window(ui, "commands", |ui| {
            let title = if before.is_some() { "The project's commands have changed" } else { "Run this project's commands?" };
            ui.label(RichText::new(title).font(theme::semibold(15.0)));
            ui.add_space(10.0);
            let text = format!("They come from {place} and run on this PC with your rights, together with the files they use, such as a Makefile. Let them run only if you trust the people who may change this project.{about}");
            ui.add(egui::Label::new(RichText::new(text).color(c.tx2)).wrap());
            egui::ScrollArea::vertical().max_height(360.0).show(ui, |ui| {
                let old = before.unwrap_or_default();
                for (name, now, then) in [("Build", Some(commands.build.clone()), Some(old.build)), ("Clean, before a clean build", commands.clean.clone(), old.clean)] {
                    let mut show = |name: &str, text: &str, color| {
                        ui.add_space(12.0);
                        ui.label(RichText::new(name).font(theme::semibold(13.0)));
                        ui.add_space(4.0);
                        Frame::new().fill(c.code).corner_radius(6.0).inner_margin(Margin::same(10)).show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.add(egui::Label::new(RichText::new(visible(text)).font(theme::mono(12.0)).color(color)).wrap());
                        });
                    };
                    show(name, now.as_deref().unwrap_or("none"), c.tx);
                    if let Some(t) = then.filter(|t| !t.is_empty() && Some(t) != now.as_ref()) {
                        show(&format!("{name}: what you let run until now"), &t, c.tx2);
                    }
                }
            });
            ui.add_space(18.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing = vec2(8.0, 0.0);
                yes = Btn::new("Let them run").ink().show(ui).clicked();
                no = Btn::new("Cancel").line().show(ui).clicked();
            });
        });
        if yes {
            self.let_run(commands);
        } else if no || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            app.commands_seen(None);
        }
    }

    // Exactly what was shown is remembered.
    pub fn let_run(&mut self, commands: Commands) {
        let Some(app) = &mut self.app else { return };
        if let Some(h) = &app.locked {
            let (server, ids) = (h.server.clone(), approvals(&h.note.project.id, &h.note.coders));
            let kept = self.servers.keep(&server, |s| s.approved.extend(ids.into_iter().map(|k| (k, commands.clone()))));
            app.commands_seen(kept.as_ref().ok().cloned());
            if let Err(e) = kept {
                app.status = e;
            }
            return;
        }
        let Some(r) = &app.remote else { return };
        let Some((_, coders)) = &r.ask else { return };
        let ids = approvals(&r.store.goal.project.id, coders);
        // those for branches that are gone are of no use any more
        let (others, there) = (format!("{} ", r.store.goal.project.id), r.branches.iter().map(|b| b.id.to_string()).collect::<Vec<_>>());
        match self.servers.keep(&r.server, |s| {
            s.approved.retain(|k, _| there.is_empty() || k.strip_prefix(&others).is_none_or(|k| there.iter().any(|b| k.starts_with(b))));
            s.approved.extend(ids.into_iter().map(|k| (k, commands.clone())));
        }) {
            Ok(s) => app.commands_seen(Some(s)),
            Err(e) => {
                app.commands_seen(None);
                app.status = e;
            }
        }
    }

    pub fn remote_windows(&mut self, ui: &mut Ui) {
        self.certificate_window(ui);
        self.upload_window(ui);
        self.commands_window(ui);
        self.offer_window(ui);
        self.leaving_window(ui);
    }

    // In Settings, below a server: did it answer, and as whom?
    pub fn server_state(&mut self, ui: &mut Ui, s: &Server) {
        let mut act = None;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let look = self.looks.of(s);
            let busy = look.is_some_and(|l| l.busy());
            if Btn::new("Check").small().line().busy(busy).enabled(!busy).show(ui).on_hover_text("Connect, and ask which projects this PAT opens").clicked() {
                act = Some(Act::Again(s.clone()));
            }
            match look.and_then(|l| l.said.as_ref()) {
                None => {
                    ui.label(widgets::small("Asking the server…"));
                }
                Some(Ok(me)) => {
                    ui.add(egui::Label::new(widgets::small(works(me))).wrap());
                }
                Some(Err(e)) => {
                    if let Trouble::NewCertificate(f) = e {
                        confirm_button(ui, s, f, &mut act);
                    }
                    ui.add(egui::Label::new(RichText::new(e.to_string()).font(theme::ui(12.0)).color(theme::c().err)).wrap());
                }
            }
        });
        self.remote_act(act);
    }

    // Shown once for a certificate the server made itself. From then on only this one is accepted.
    fn certificate_window(&mut self, ui: &mut Ui) {
        let Some((s, f)) = self.certificate.clone() else { return };
        let c = theme::c();
        let (mut yes, mut no) = (false, false);
        window(ui, "certificate", |ui| {
            ui.label(RichText::new(format!("Is this the certificate of {}?", s.address)).font(theme::semibold(15.0)));
            ui.add_space(10.0);
            ui.add(egui::Label::new(RichText::new("The server made its certificate itself, so nobody else vouches for it. Compare this SHA-256 fingerprint with the one that who runs the server gives you. Your PAT has not been sent yet.").color(c.tx2)).wrap());
            ui.add_space(14.0);
            // in two lines, so that it can be compared
            let text = f.to_string();
            for half in [&text[..47], &text[48..]] {
                ui.label(RichText::new(half).font(theme::mono(14.0)).color(c.tx));
                ui.add_space(4.0);
            }
            ui.add_space(12.0);
            ui.add(egui::Label::new(RichText::new("MPSDE remembers it. If the server shows another one later, MPSDE does not connect.").color(c.tx2)).wrap());
            ui.add_space(18.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing = vec2(8.0, 0.0);
                yes = Btn::new("It is the same").ink().show(ui).clicked();
                no = Btn::new("Cancel").line().show(ui).clicked();
            });
        });
        if yes {
            // what the list has now: its other fields may have changed meanwhile
            let new = Server { fingerprint: Some(f), ..s.clone() };
            if let Err(e) = self.servers.put(Some(&s), new) {
                self.error = Some(e);
            }
        }
        if yes || no || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.certificate = None;
        }
    }
}

// In front of everything until it is answered.
pub(crate) fn window(ui: &Ui, id: &str, add: impl FnOnce(&mut Ui)) {
    wide(ui, id, 560.0, add);
}

pub(crate) fn wide(ui: &Ui, id: &str, width: f32, add: impl FnOnce(&mut Ui)) {
    let c = theme::c();
    egui::Modal::new(egui::Id::unique(id)).frame(Frame::new().fill(c.panel).stroke(egui::Stroke::new(1.0, c.line2)).corner_radius(10.0).shadow(ui.visuals().window_shadow).inner_margin(Margin::same(24))).show(ui.ctx(), |ui| {
        ui.set_width(width.min(ui.ctx().content_rect().width() - 80.0));
        ui.spacing_mut().item_spacing.y = 0.0;
        add(ui);
    });
}

// Characters that show nothing or turn the text around are written out: what is read is what runs.
fn visible(command: &str) -> String {
    let mut out = String::new();
    for c in command.chars() {
        if is_invisible(c) && c != '\n' {
            out += &format!("<U+{:04X}>", c as u32);
        } else {
            out.push(c);
        }
    }
    out
}

// Below the project that is being opened.
fn opening_row(ui: &mut Ui, o: &Opening, act: &mut Option<Act>) {
    Frame::new().inner_margin(Margin { left: 12, right: 12, top: 0, bottom: 10 }).show(ui, |ui| {
        let empty = matches!(o.step, Step::Empty | Step::Ask(_));
        let admin = o.goal.project.role == Role::Admin;
        let text = match (empty, admin) {
            (false, _) => o.said.lock().unwrap().clone(),
            (true, true) => "This project has no files yet. You can fill it with the folder of a project on this PC.".into(),
            (true, false) => "This project has no files yet. An admin of the project has to fill it first.".into(),
        };
        ui.add(egui::Label::new(widgets::small(text)).wrap());
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            if empty && admin && Btn::new("Choose a folder…").small().line().show(ui).clicked() {
                *act = Some(Act::Fill);
            }
            if Btn::new(if empty { "Close" } else { "Cancel" }).small().line().show(ui).clicked() {
                *act = Some(Act::Cancel);
            }
        });
    });
}

fn confirm_button(ui: &mut Ui, s: &Server, f: &Fingerprint, act: &mut Option<Act>) {
    ui.horizontal(|ui| {
        ui.add_space(12.0);
        if Btn::new("Look at the certificate…").small().line().show(ui).clicked() {
            *act = Some(Act::Certificate(s.clone(), f.clone()));
        }
    });
}

fn works(me: &Me) -> String {
    let n = me.projects.len();
    format!("It works. Signed in as {}, with {n} project{}.", me.person.display_name, if n == 1 { "" } else { "s" })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::app::Chain;
    use crate::gui::tests::{click, draw};
    use crate::project::{Config, Paths};
    use crate::remote::servers::tests::sample;
    use crate::remote::team::Team;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    // Only commands that do no harm, should one run without a yes.
    pub const PROJECT: &str = "name = \"Motor\"\npic = \"\"\n[build]\ncommand = \"mkdir -p build && cat main.c src/*.c > build/app.elf\"\nclean = \"echo clean\"\nelf = \"build/app.elf\"\n";
    const FILES: [(&str, &str); 3] = [("motor.mpsde", PROJECT), ("main.c", "one\n"), ("src/a.c", "two\n")];

    pub struct Window {
        pub g: Gui,
        pub dir: PathBuf,
    }

    impl Drop for Window {
        fn drop(&mut self) {
            self.g.app = None;
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    impl Window {
        // The start page with this server in the list.
        fn new(name: &str, t: &Team) -> Window {
            Window::of(name, t.server())
        }

        pub fn of(name: &str, server: Server) -> Window {
            let (dir, mut servers) = sample(name);
            servers.put(None, server).unwrap();
            let ctx = egui::Context::default();
            theme::install(&ctx);
            theme::sync(&ctx);
            let mut g = Gui::bare(ctx.clone(), App::new(Config::resolve(Default::default(), &dir.join("none.mpsde")), ctx));
            g.app = None;
            (g.servers, g.looks.on, g.build_in, g.keep_in) = (servers, true, dir.clone(), Some(dir.join("unsaved")));
            Window { g, dir }
        }

        pub fn turn(&mut self) -> Vec<String> {
            if let Some(a) = &mut self.g.app {
                a.poll();
            }
            self.g.watch_closing();
            draw(&mut self.g, vec![]).into_iter().map(|t| t.0).collect()
        }

        pub fn until(&mut self, what: &str, f: impl Fn(&Gui) -> bool) {
            let t = Instant::now();
            while !f(&self.g) {
                assert!(t.elapsed() < Duration::from_secs(20), "not yet: {what}; {:?} {:?}", self.g.error, self.g.app.as_ref().map(|a| (&a.status, a.message.as_ref().map(|m| (&m.title, &m.text)), a.build.lines.lock().unwrap().clone())));
                self.turn();
                std::thread::sleep(Duration::from_millis(5));
            }
        }

        pub fn wait_for(&mut self, text: &str) {
            let t = Instant::now();
            loop {
                let all = self.turn();
                if all.iter().any(|s| s.contains(text)) {
                    return;
                }
                assert!(t.elapsed() < Duration::from_secs(20), "no `{text}`: {all:?}");
                std::thread::sleep(Duration::from_millis(5));
            }
        }

        pub fn open(&mut self) {
            self.wait_for("Motor control");
            click(&mut self.g, "Motor control");
            self.until("open", |g| g.app.is_some() || g.error.is_some());
            assert_eq!(self.g.error, None);
        }

        pub fn app(&mut self) -> &mut App {
            self.g.app.as_mut().unwrap()
        }

        pub fn built(&mut self) -> bool {
            self.until("built", |g| !g.app.as_ref().unwrap().build.running);
            self.app().build_result().unwrap()
        }

        pub fn build_with_a_yes(&mut self) {
            self.app().start_build();
            self.wait_for("Run this project's commands?");
            click(&mut self.g, "Let them run");
            assert!(self.built(), "{}", self.app().status);
        }

        fn shown(&mut self, p: &str) -> Vec<u8> {
            let a = self.app();
            a.files.read(&a.cfg.dir.join(p)).unwrap()
        }

        pub fn on_disk(&mut self, p: &str) -> Option<String> {
            std::fs::read_to_string(self.app().cfg.dir.join(p)).ok()
        }

        // The last text that is this: a window's button comes after its title.
        pub fn click_last(&mut self, text: &str) {
            let r = draw(&mut self.g, vec![]).into_iter().rfind(|(t, _)| t == text).unwrap().1;
            for pressed in [true, false] {
                draw(&mut self.g, vec![egui::Event::PointerMoved(r.center()), egui::Event::PointerButton { pos: r.center(), button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE }]);
            }
        }
    }

    #[test]
    fn a_remote_project_opens_builds_after_a_yes_and_leaves_nothing() {
        let t = Team::new("maintainer", &FILES);
        let mut w = Window::new("page-build", &t);
        w.open();
        let dir = w.app().cfg.dir.clone();
        assert!(dir.starts_with(&w.dir) && dir.ends_with("localhost-motor"), "{}", dir.display());
        // nothing of it is on the disk, and git finds no repository
        assert_eq!((w.app().sources.len(), std::fs::read_dir(&dir).unwrap().count(), w.app().git.repo.is_none()), (2, 0, true));
        // asked first; without a yes nothing is written and nothing runs
        w.app().start_build();
        w.wait_for("Run this project's commands?");
        let all = w.turn();
        assert!(all.iter().any(|s| s.contains("cat main.c")) && all.iter().any(|s| s == "echo clean"));
        click(&mut w.g, "Cancel");
        assert!(!w.built() && w.app().status.contains("not built") && std::fs::read_dir(&dir).unwrap().count() == 0);
        w.build_with_a_yes();
        assert_eq!(w.on_disk("build/app.elf").unwrap(), "one\ntwo\n");
        // the next one does not ask, and takes what others changed
        t.state().put("src/b.c", b"three\n");
        t.state().files.retain(|f| f.path != "src/a.c");
        w.app().start_build();
        assert!(w.built());
        assert_eq!((w.on_disk("build/app.elf").unwrap(), w.on_disk("src/a.c")), ("one\nthree\n".into(), None));
        assert_eq!(w.shown("src/b.c"), b"three\n");
        // another command: asked again, with the old one beside it
        t.state().put("motor.mpsde", PROJECT.replace("echo clean", "echo other").as_bytes());
        w.app().start_build_with(true);
        w.wait_for("The project's commands have changed");
        let all = w.turn();
        assert!(all.iter().any(|s| s == "echo other") && all.iter().any(|s| s == "echo clean"));
        click(&mut w.g, "Cancel");
        assert!(!w.built() && !w.app().build.lines.lock().unwrap().iter().any(|l| l.starts_with("$ ")));
        // the answers are kept for this server and project
        let kept = w.g.servers.list[0].approved.clone();
        assert_eq!((kept.len(), kept.values().next().unwrap().clean.as_deref()), (1, Some("echo clean")));
        // closed: the folder is gone
        w.app().request = Some(crate::app::Request::Close);
        w.turn();
        assert!(w.g.app.is_none() && !dir.exists());
    }

    #[test]
    fn a_project_file_that_reaches_out_of_the_project_is_not_used() {
        for (bad, why) in [
            (format!("{PROJECT}[paths]\ntoolchain_bin = \"/no/such/bin\"\n"), "[paths]"),
            (PROJECT.replace("\"build/app.elf\"\n", "\"../../../../no/such.elf\"\n"), "build.elf"),
            (format!("mods = \"/no/such\"\n{PROJECT}"), "mods"),
            (format!("{PROJECT}[mdb_options]\nx = \"1\\nquit\"\n"), "mdb_options"),
        ] {
            let t = Team::new("maintainer", &[("motor.mpsde", &bad), ("main.c", "")]);
            let mut w = Window::new("page-bad", &t);
            w.wait_for("Motor control");
            click(&mut w.g, "Motor control");
            w.until("refused", |g| g.error.is_some());
            assert!(w.g.app.is_none() && w.g.error.as_ref().unwrap().contains(why), "{:?}", w.g.error);
        }
        // one that comes later stops the next build, and what is open stays
        let t = Team::new("maintainer", &FILES);
        let mut w = Window::new("page-later", &t);
        w.open();
        t.state().put("motor.mpsde", format!("{PROJECT}[paths]\nmdb = \"/no/such/mdb\"\n").as_bytes());
        w.app().start_build();
        assert!(!w.built() && w.app().status.contains("[paths]") && w.app().cfg.name == "Motor");
        // the server is gone: said, and nothing hangs
        t.state().put("motor.mpsde", PROJECT.as_bytes());
        t.state().instead.push(("snapshot".into(), Vec::new()));
        w.app().start_build();
        assert!(!w.built() && w.app().status.starts_with("not built: The connection to the server broke"), "{}", w.app().status);
    }

    #[test]
    fn the_files_stay_as_they_were_built_during_a_session() {
        let t = Team::new("maintainer", &FILES);
        let mut w = Window::new("page-held", &t);
        w.open();
        w.build_with_a_yes();
        let main = w.app().cfg.dir.join("main.c");
        w.app().source.open(&main);
        w.app().chain = Some(Chain::Program);
        w.turn();
        t.state().put("main.c", b"newer\n");
        t.state().put("motor.mpsde", PROJECT.replace("Motor", "Other").as_bytes());
        w.app().rescan();
        w.until("read", |g| g.app.as_ref().unwrap().status.contains("when debugging is stopped"));
        let seen = |w: &mut Window| (w.shown("main.c"), w.app().source.buf.text.clone(), w.app().cfg.name.clone());
        assert_eq!(seen(&mut w), (b"one\n".to_vec(), "one\n".into(), "Motor".into()));
        w.app().chain = None;
        w.turn();
        assert_eq!(seen(&mut w), (b"newer\n".to_vec(), "newer\n".into(), "Other".into()));
    }

    #[test]
    fn roles_decide_what_can_be_changed() {
        let t = Team::new("contributor", &FILES);
        let mut w = Window::new("page-roles", &t);
        w.open();
        let main = w.app().cfg.dir.join("main.c");
        w.app().source.open(&main);
        assert!(!w.app().may_edit_source());
        assert!(w.app().message.take().is_some_and(|m| m.text.contains("You are a contributor")));
        w.app().ask_delete(&main);
        w.app().rename_path(&main, "x.c");
        assert!(w.app().message.take().is_some_and(|m| matches!(m.offer, Some(crate::app::Offer::Lock)) && m.text.contains("contributor")));
        // software breakpoints: for this session, and nothing goes to the server
        w.app().enable_software_breakpoints();
        assert!(w.app().cfg.software_breakpoints && !w.app().cfg.file.tool.software_breakpoints);
        w.build_with_a_yes();
        assert!(w.app().cfg.software_breakpoints);
        assert_eq!(t.state().text("motor.mpsde").unwrap(), PROJECT);
        // Settings: the project is grey, the paths of this PC are not
        w.g.page.open = true;
        w.g.page.tab = crate::settings_page::Tab::Project;
        w.wait_for("Only admins of the project change its .mpsde file");
        w.g.page.draft.as_mut().unwrap().paths = Paths { mdb: Some("mdb.sh".into()), ..Default::default() };
        w.turn();
        click(&mut w.g, "Save");
        w.wait_for("have to be full ones");
        w.g.page.draft.as_mut().unwrap().paths.mdb = Some("/no/such/mdb.sh".into());
        w.turn();
        click(&mut w.g, "Save");
        w.turn();
        assert_eq!(w.g.servers.list[0].projects["motor"].mdb.as_deref(), Some("/no/such/mdb.sh"));
        assert_eq!(w.app().cfg.mdb.as_deref(), Some(Path::new("/no/such/mdb.sh")));
        assert_eq!(t.state().text("motor.mpsde").unwrap(), PROJECT);
    }

    #[test]
    fn an_admin_saves_the_project_and_another_admin_is_not_overwritten() {
        let t = Team::new("admin", &FILES);
        let mut w = Window::new("page-save", &t);
        w.open();
        w.g.page.open = true;
        w.g.page.tab = crate::settings_page::Tab::Project;
        w.turn();
        w.g.page.draft.as_mut().unwrap().name = "Mine".into();
        w.turn();
        click(&mut w.g, "Save");
        w.wait_for("Saved.");
        assert!(w.app().cfg.name == "Mine" && t.state().text("motor.mpsde").unwrap().contains("Mine"));
        // somebody saves while a draft with changes is open here, and it is read
        w.g.page.draft.as_mut().unwrap().name = "Mine again".into();
        w.turn();
        t.state().put("motor.mpsde", PROJECT.replace("Motor", "Theirs").as_bytes());
        w.app().rescan();
        w.until("read", |g| g.app.as_ref().unwrap().cfg.name == "Theirs");
        w.turn();
        click(&mut w.g, "Save");
        w.wait_for("another admin saved the project meanwhile");
        assert!(t.state().text("motor.mpsde").unwrap().contains("Theirs"));
        click(&mut w.g, "Revert");
        w.turn();
        assert_eq!(w.g.page.draft.as_ref().unwrap().name, "Theirs");
        // software breakpoints go into the project here
        w.app().enable_software_breakpoints();
        w.until("saved", |g| !g.app.as_ref().unwrap().remote.as_ref().unwrap().is_saving());
        assert!(t.state().text("motor.mpsde").unwrap().contains("software_breakpoints = true"));
    }

    #[test]
    fn an_empty_project_is_filled_by_an_admin() {
        let t = Team::new("contributor", &[]);
        let mut w = Window::new("page-none", &t);
        w.wait_for("Motor control");
        click(&mut w.g, "Motor control");
        w.wait_for("An admin of the project has to fill it first");
        assert!(!w.turn().iter().any(|s| s == "Choose a folder…"));

        let t = Team::new("admin", &[]);
        let mut w = Window::new("page-fill", &t);
        let from = w.dir.join("mine");
        for d in ["src", "Build/x", ".git", "docs", "src/build-x"] {
            std::fs::create_dir_all(from.join(d)).unwrap();
        }
        for (p, text) in [("motor.mpsde", format!("{PROJECT}[paths]\nmdb = \"/no/such/mdb.sh\"\n").as_str()), ("main.c", "one\n"), ("src/a.c", "two\n"), ("Build/x/app.elf", "x"), (".git/config", "x"), (".env", "x"), ("src/build-x/y", "x"), ("src/e\u{301}.c", "x\n")] {
            std::fs::write(from.join(p), text).unwrap();
        }
        std::os::unix::fs::symlink("main.c", from.join("other.c")).unwrap();
        std::fs::set_permissions(from.join("main.c"), std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        w.wait_for("Motor control");
        click(&mut w.g, "Motor control");
        w.wait_for("You can fill it with the folder");
        // a folder with problems: said, and nothing can be sent
        let other = w.dir.join("other");
        std::fs::create_dir_all(other.join("lib")).unwrap();
        std::fs::write(other.join("lib/x.mpsde"), "").unwrap();
        w.g.ctx.data_mut(|d| d.insert_temp(fill_id(), other));
        w.wait_for("The folder has no .mpsde file");
        assert!(w.turn().iter().any(|s| s.starts_with("lib/x.mpsde: the one .mpsde file")));
        w.click_last("Upload");
        w.click_last("Cancel");
        w.g.ctx.data_mut(|d| d.insert_temp(fill_id(), from));
        w.wait_for("Left out, 5 in all:");
        let all = w.turn();
        for want in [".env   hidden", ".git/   hidden", "Build/   a build folder", "other.c   a link", "src/build-x/   a build folder"] {
            assert!(all.iter().any(|s| s == want), "{want}: {all:?}");
        }
        assert!(t.state().files.is_empty() && t.state().contents.is_empty());
        // the answer is lost, though it was done
        t.state().lose.push("upload".into());
        w.click_last("Upload");
        w.until("open", |g| g.app.is_some() || g.error.is_some());
        assert_eq!(w.g.error, None);
        assert_eq!(t.state().paths(), ["main.c", "motor.mpsde", "src/a.c", "src/\u{e9}.c"]);
        assert_eq!(t.state().folders, ["docs"]);
        assert!(t.state().files.iter().all(|f| f.executable == (f.path == "main.c")));
        // where this PC has its tools stays on it
        assert!(!t.state().text("motor.mpsde").unwrap().contains("mdb.sh"));
        assert_eq!(w.app().cfg.mdb.as_deref(), Some(Path::new("/no/such/mdb.sh")));
    }

    #[test]
    fn an_elf_that_is_not_built_here_comes_from_the_server_too() {
        let project = "name = \"Motor\"\n[build]\nelf = \"fw/app.elf\"\n";
        let t = Team::new("maintainer", &[("motor.mpsde", project), ("fw/app.elf", "\0one")]);
        let mut w = Window::new("page-elf", &t);
        w.open();
        for (i, new) in ["\0one", "\0two"].into_iter().enumerate() {
            t.state().put("fw/app.elf", new.as_bytes());
            if i == 0 { w.app().program() } else { w.app().debug() }
            assert!(w.app().chain.is_some());
            w.until("ready", |g| g.app.as_ref().unwrap().chain.is_none());
            // as far as it gets without a chip
            assert!(w.app().status.contains("set the PIC"), "{}", w.app().status);
            assert_eq!(w.on_disk("fw/app.elf").as_deref(), Some(new));
        }
        assert!(w.app().remote.as_ref().unwrap().ask.is_none());
    }

    // By hand, with MDB and the compiler: MPSDE_TRY_DIR is a project that is debugged on MDB's
    // simulator, never on a chip, and whose main.c somebody changes meanwhile.
    #[test]
    #[ignore = "needs MDB"]
    fn a_session_on_the_simulator() {
        let dir = PathBuf::from(std::env::var("MPSDE_TRY_DIR").unwrap());
        let t = Team::new("maintainer", &[]);
        for e in std::fs::read_dir(&dir).unwrap().flatten().filter(|e| e.path().is_file()) {
            let mut bytes = std::fs::read(e.path()).unwrap();
            let name = e.file_name().into_string().unwrap();
            if name.ends_with(".mpsde") {
                let mut f: crate::project::ProjectFile = toml::from_str(std::str::from_utf8(&bytes).unwrap()).unwrap();
                (f.tool.hwtool, f.tool.power_target) = ("sim".into(), false);
                bytes = f.to_text().unwrap().into_bytes();
            }
            t.state().put(&name, &bytes);
            t.state().files.last_mut().unwrap().executable = name.ends_with(".sh");
        }
        let mut w = Window::new("page-sim", &t);
        w.open();
        assert_eq!(w.app().cfg.tool, "sim");
        w.app().debug();
        w.wait_for("Run this project's commands?");
        click(&mut w.g, "Let them run");
        let at = |w: &mut Window, target| {
            let start = Instant::now();
            while w.app().target != target {
                assert!(start.elapsed() < Duration::from_secs(90), "{} {:?}", w.g.app.as_ref().unwrap().status, w.g.app.as_ref().unwrap().console.iter().rev().take(5).map(|l| &l.0).collect::<Vec<_>>());
                w.turn();
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        at(&mut w, crate::app::Target::Running);
        w.app().halt();
        at(&mut w, crate::app::Target::Halted);
        let was = w.shown("main.c");
        t.state().put("main.c", b"void main(void) {}\n");
        w.app().rescan();
        w.until("read", |g| g.app.as_ref().unwrap().status.contains("when debugging is stopped"));
        println!("stopped at {:?}", w.app().stop.as_ref().map(|s| (&s.file, s.line)));
        assert_eq!(w.shown("main.c"), was);
        w.app().disconnect();
        w.turn();
        assert_eq!(w.shown("main.c"), b"void main(void) {}\n");
    }

    // By hand against a server that runs: `cargo test -- --ignored a_running_server --nocapture`, with
    // MPSDE_TRY the servers.toml to use (it is copied) and MPSDE_TRY_AS the one who opens MPSDE_TRY_OPEN.
    // Builds the project, prints where its ELF is copied to, and as a maintainer changes a file.
    #[test]
    #[ignore = "needs a server"]
    fn a_running_server() {
        let var = |v: &str| std::env::var(v).unwrap();
        let t = Team::new("admin", &[]);
        let mut w = Window::new("page-try", &t);
        w.g.build_in = "/tmp".into();
        let file = w.g.servers.file.clone().unwrap();
        // another time and size, so it is read again
        std::fs::copy(var("MPSDE_TRY"), &file).unwrap();
        w.g.servers.refresh();
        let who = var("MPSDE_TRY_AS");
        w.until("all answered", |g| g.looks.list.len() == g.servers.list.len() && g.looks.list.iter().all(|l| l.said.is_some()));
        println!("start page: {:?}", w.turn());
        let look = w.g.looks.list.iter().find(|l| matches!(&l.said, Some(Ok(me)) if me.person.username == who)).unwrap_or_else(|| panic!("no {who}"));
        let Some(Ok(me)) = &look.said else { unreachable!() };
        let (s, p) = (look.server.clone(), me.projects.iter().find(|p| p.name == var("MPSDE_TRY_OPEN")).unwrap().clone());
        let start = Instant::now();
        let branch = Branch::main(&p.main);
        w.g.fetch_project(Goal { server: s, project: p, branch, me: who });
        if let Ok(from) = std::env::var("MPSDE_TRY_FILL") {
            w.until("empty", |g| matches!(&g.opening, Some(o) if matches!(o.step, Step::Empty)));
            w.g.ctx.data_mut(|d| d.insert_temp(fill_id(), PathBuf::from(from)));
            w.wait_for("Upload");
            println!("upload: {:?}", w.turn());
            w.click_last("Upload");
        }
        w.until("open", |g| g.app.is_some() || g.error.is_some());
        assert_eq!(w.g.error, None);
        let a = w.app();
        println!("open after {:?}: {:?} {:?}", start.elapsed(), a.cfg.path, a.sources);
        w.app().start_build();
        w.wait_for("Run this project's commands?");
        println!("asked: {:?}", w.turn().into_iter().rev().take(12).collect::<Vec<_>>());
        w.g.page.open = false;
        click(&mut w.g, "Let them run");
        let ok = w.built();
        let a = w.app();
        println!("built: {ok}, {}, {:?}", a.status, a.build.lines.lock().unwrap().iter().rev().take(6).collect::<Vec<_>>());
        assert!(ok);
        let elf = w.app().cfg.elf.clone();
        std::fs::copy(&elf, var("MPSDE_TRY_ELF")).unwrap();
        println!("main() {:?}, lines of {:?}", w.app().symbols.get("main").map(|s| s.address), w.app().source.path);
        if w.app().no_changes().is_none() {
            let dir = w.app().cfg.dir.join("try-mpsde");
            for (r, what) in [(w.app().files.create(&dir, true), "folder"), (w.app().files.write(&dir.join("x.bin"), b"\0one"), "file"), (w.app().files.write(&dir.join("x.bin"), b"\0two"), "replaced"), (w.app().files.rename(&dir.join("x.bin"), &dir.join("Y.bin")), "renamed")] {
                println!("{what}: {r:?}");
            }
            let sent = |g: &Gui| !g.app.as_ref().unwrap().remote.as_ref().unwrap().store.has_unsent();
            w.until("sent", sent);
            w.app().rescan();
            w.until("read again", |g| g.app.as_ref().unwrap().status.starts_with("read again"));
            let a = w.app();
            println!("{}; {:?}, {:?}", a.status, a.files.read(&dir.join("Y.bin")), a.message.as_ref().map(|m| (&m.title, &m.text)));
            w.app().files.trash(&dir).unwrap();
            w.until("sent", sent);
            println!("deleted again: {:?}", w.app().message.as_ref().map(|m| (&m.title, &m.text)));
        } else {
            println!("no changes: {:?}", w.app().no_changes());
        }
        if w.app().no_settings().is_none() {
            let (f, rev) = (w.app().cfg.file.clone(), w.app().remote.as_ref().unwrap().rev);
            w.app().save_remote_project(f, rev);
            w.until("saved", |g| !g.app.as_ref().unwrap().remote.as_ref().unwrap().is_saving());
            let a = w.app();
            println!("saved: {:?}, revision {rev} -> {}", a.remote.as_ref().unwrap().saved, a.remote.as_ref().unwrap().rev);
        }
        let dir = w.app().cfg.dir.clone();
        w.g.leave_project();
        assert!(!dir.exists());
    }

    #[test]
    fn a_command_shows_what_the_eye_would_miss() {
        assert_eq!(visible("make \u{202e}x\u{200b}\n\tall"), "make <U+202E>x<U+200B>\n<U+0009>all");
    }
}
