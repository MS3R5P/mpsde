// A locked project in the window: how it is opened, what is different from a local one, the question
// that unlocks it, and the list of locks on the start page. What a lock is, is in remote/lock.rs.

use crate::app::{App, Request, Where};
use crate::branch_page::{Ask, Done, First, Win, text, title};
use crate::egui::{self, RichText, ScrollArea, Ui, pos2, vec2};
use crate::gui::{Gui, Leave, start_row};
use crate::icons::Icon;
use crate::project::{Config, ProjectFile};
use crate::remote::api::Uuid;
use crate::remote::branches::Branch;
use crate::remote::client::{Client, Trouble};
use crate::remote::lock::{self, Changes, Found, Held, Look, Note, Sent, without_paths};
use crate::remote::names;
use crate::remote::servers::{Commands, Server};
use crate::remote::session;
use crate::remote::store::Goal;
use crate::merge_page::admins_only;
use crate::remote_page::window;
use crate::theme;
use crate::widgets::{self, Btn};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

// How often the start page looks for locks: another window may have made one.
const LOOK: Duration = Duration::from_secs(2);

// What the start page shows of the locks on this PC.
#[derive(Default)]
pub struct Shown {
    at: Option<Instant>,
    pub list: Vec<Found>,
}

pub struct Asked {
    pub commands: Commands,
    // what was allowed until now
    pub before: Option<Commands>,
    pub place: String,
    // the branch and its author, when it is somebody else's code
    pub author: Option<(String, String)>,
}

// The question that unlocks.
pub struct Unlock {
    rx: Receiver<Result<Look, String>>,
    look: Option<Result<Look, String>>,
    // new files that are published or not, where that is another way than usual
    ticks: HashMap<String, bool>,
    // it is to be deleted, and there are changes
    sure: bool,
}

// What goes along from one folder of a project to the next: the open file and the breakpoints.
pub struct Carry {
    dir: PathBuf,
    file: Option<PathBuf>,
    breakpoints: Vec<(PathBuf, u32, bool)>,
}

impl Carry {
    pub fn of(app: &App) -> Carry {
        let line = |b: &crate::app::Breakpoint| match &b.at {
            Where::Line(f, l) if !b.temporary => Some((f.clone(), *l, b.enabled)),
            _ => None,
        };
        Carry { dir: app.cfg.dir.clone(), file: app.source.path.clone(), breakpoints: app.breakpoints.iter().filter_map(line).collect() }
    }

    pub fn put(self, app: &mut App) {
        let to = app.cfg.dir.clone();
        let there = |p: &PathBuf| Some(to.join(p.strip_prefix(&self.dir).ok()?)).filter(|p| app.files.kind(p) == Some(crate::workspace::Kind::File));
        let file = self.file.as_ref().and_then(there).filter(|_| app.source.path.is_none());
        let breakpoints: Vec<_> = self.breakpoints.iter().filter_map(|(f, l, on)| Some((there(f)?, *l, *on))).collect();
        for (f, l, on) in breakpoints {
            let id = app.add_breakpoint(Where::Line(f, l));
            if !on {
                app.set_enabled(id, false);
            }
        }
        if let Some(f) = file {
            app.source.open(&f);
        }
    }
}

impl App {
    pub fn open_locked(h: Held, ctx: egui::Context) -> Result<App, String> {
        let cfg = h.config().map_err(|e| format!("MPSDE cannot open the locked project because of its .mpsde file: {e}. It is in {}", h.work.dir.display()))?;
        let mut app = App::new(cfg, ctx);
        app.locked = Some(h);
        Ok(app)
    }

    // The commands of the project that the user has to see first.
    pub fn commands_asked(&self) -> Option<Asked> {
        if let Some(h) = &self.locked {
            let place = format!("{} on {}", h.note.project.name, h.server.address);
            let of = h.note.merges.as_ref().unwrap_or(&h.note.lock.branch);
            return Some(Asked { commands: h.ask.clone()?.0, before: h.server.approved.get(h.approval()).cloned(), place, author: h.note.author.clone().map(|a| (of.clone(), a)) });
        }
        let r = self.remote.as_ref()?;
        let author = r.store.goal.branch.created_by.as_ref().filter(|p| p.username != r.store.goal.me).map(|p| (r.store.branch().name, p.display_name.clone()));
        Some(Asked { commands: r.ask.clone()?, before: r.server.approved.get(&r.store.goal.approval()).cloned(), place: format!("{} on {}", r.store.name(), r.server.address), author })
    }

    // True: the build waits for the person's answer.
    pub(crate) fn locked_asks(&mut self, clean: bool) -> bool {
        let commands = session::commands(&self.cfg);
        let Some(h) = self.locked.as_mut().filter(|h| !h.approved(&commands)) else { return false };
        h.ask = Some((commands, clean));
        true
    }

    pub(crate) fn locked_answer(&mut self, server: Option<Server>) {
        let Some(h) = &mut self.locked else { return };
        let Some((_, clean)) = h.ask.take() else { return };
        match server {
            Some(s) => {
                h.server = s;
                self.run_build(clean);
            }
            None => {
                self.chain = None;
                self.status = "not built: you did not let the project's commands run".into();
            }
        }
    }

    // The .mpsde file of a locked project, without the paths of this PC.
    pub fn save_locked_project(&mut self, file: ProjectFile) -> Result<(), String> {
        let Some(h) = &self.locked else { return Ok(()) };
        if let Some(why) = h.no_settings() {
            return Err(format!("Not saved: {why}."));
        }
        let file = without_paths(file);
        let text = file.to_text()?;
        names::check_project(&text)?;
        file.save_to(&self.files, &self.cfg.path)?;
        let cfg = h.config_of(&self.cfg.path, &text)?;
        self.set_config(cfg);
        Ok(())
    }

    pub(crate) fn locked_server_changed(&mut self, server: Server) {
        let Some(h) = &mut self.locked else { return };
        h.server = server;
        if let Ok(cfg) = without_paths(self.cfg.file.clone()).to_text().and_then(|t| h.config_of(&self.cfg.path, &t)) {
            self.set_config(cfg);
        }
    }

    pub(crate) fn enable_locked_software_breakpoints(&mut self) {
        let Some(h) = &mut self.locked else { return };
        h.software = true;
        if h.no_settings().is_some() {
            self.set_config(Config { software_breakpoints: true, ..self.cfg.clone() });
            self.status = "software breakpoints are on until you close the project: only admins change its .mpsde file".into();
            return;
        }
        let mut file = self.cfg.file.clone();
        file.tool.software_breakpoints = true;
        if let Err(e) = self.save_locked_project(file) {
            self.status = e;
        }
    }

    // In the toolbar, where others have their branches.
    pub fn locked_menu(&mut self, ui: &mut Ui, room: f32) {
        let Some(h) = &self.locked else { return };
        let (name, from) = (h.note.lock.name.clone(), h.note.lock.branch.clone());
        let button = 92.0;
        let font = theme::ui(12.0);
        if room > button + 60.0 {
            let c = theme::c();
            let (r, _) = ui.allocate_exact_size(vec2(16.0, 16.0), egui::Sense::hover());
            crate::icons::paint(ui.painter(), r, Icon::Lock, c.tx2);
            let shown = widgets::elided(ui, &name, &font, (room - button - if h.note.conflicts.is_empty() { 40.0 } else { 170.0 }).min(300.0));
            ui.label(RichText::new(shown).font(font).color(c.tx)).on_hover_text(format!("{name}\nYour own copy of {from}. Nobody else sees what you change until you publish it."));
            ui.add_space(8.0);
        }
        if room > button + 180.0 {
            self.conflicts_button(ui);
        }
        if Btn::new("Unlock…").line().show(ui).on_hover_text("Publish what you changed as a branch, or delete it").clicked() {
            self.request = Some(Request::Branch(Ask::Unlock));
        }
    }
}

impl Unlock {
    #[cfg(test)]
    pub fn is_ready(&self) -> bool {
        self.look.is_some()
    }

    fn is_on(&self, path: &str, usual: bool) -> bool {
        self.ticks.get(path).copied().unwrap_or(usual)
    }

    // What is published: all of it, but new files only when they are ticked.
    fn chosen(&self, l: &Look, note: &Note) -> Changes {
        let mut out = l.changes.clone();
        out.files.retain(|p, _| note.had(p) || self.is_on(p, true));
        out.files.extend(l.products.iter().filter(|(p, _)| self.is_on(p, false)).map(|(p, f)| (p.clone(), f.clone())));
        out
    }
}

impl Gui {
    // In the settings folder, beside the copies of unsaved texts.
    pub fn locks(&self) -> Option<PathBuf> {
        self.keep_in.as_ref()?.parent().map(|d| d.join("locks"))
    }

    // Whoever is signed in there as this person, or else who is first in the list.
    fn server_for(&self, n: &Note) -> Option<Server> {
        let there = || self.servers.list.iter().filter(|s| s.address == n.address);
        let is_me = |s: &&Server| self.looks.of(s).and_then(|l| l.said.as_ref()?.as_ref().ok()).is_some_and(|m| m.person.username == n.me);
        there().find(is_me).or_else(|| there().next()).cloned()
    }

    pub fn ask_lock(&mut self) {
        if self.app.as_mut().is_some_and(|a| a.remote.is_some() && !a.is_debugged("The project was not locked")) {
            // what was typed belongs to the copy too
            self.branches.first = Some((Instant::now(), First::Lock));
        }
    }

    // Everything typed is at the server.
    pub(crate) fn lock_now(&mut self) {
        let Some(r) = self.app.as_ref().and_then(|a| a.remote.as_ref()) else { return };
        let mut goal = r.goal_now();
        goal.server = r.server.clone();
        let known = r.store.contents();
        self.make_lock(goal, None, known);
    }

    pub(crate) fn make_lock(&mut self, goal: Goal, merge: Option<(Uuid, Branch)>, known: lock::Known) {
        let Some(locks) = self.locks() else { return self.say("The project was not locked", "MPSDE has no settings folder to keep your changes in.".into()) };
        let (tmp, g) = (self.build_in.clone(), goal.clone());
        self.begin(&goal.server, "locking", "The project was not locked", move |c, say| match Held::make(c, &g, merge.as_ref().map(|(v, b)| (v, b)), &tmp, &locks, &known, say) {
            // an admin changed the .mpsde file since this person looked
            Err(e) if e.code() == "mpsde_admin_only" && let Some((_, from)) = &merge => Err(Trouble::Here(admins_only(from, &g.branch, g.project.role))),
            r => r.map(|h| Done::Locked(Box::new(h))),
        });
    }

    pub fn go_on_with(&mut self, id: Uuid) {
        if !self.may_leave(Leave::Lock(id.clone())) {
            return;
        }
        let Some(locks) = self.locks() else { return };
        let Some(f) = lock::all(&locks).into_iter().find(|f| f.note.lock.id == id) else { return };
        let Some(server) = self.server_for(&f.note) else {
            return self.say("The lock was not opened", format!("The server {} is not in your list any more: add it in Settings, Servers.", f.note.address));
        };
        let (tmp, s) = (self.build_in.clone(), server.clone());
        self.begin(&server, "opening the locked project", "The lock was not opened", move |c, say| Held::go_on(c, s, &id, &tmp, &locks, say).map(|h| Done::Locked(Box::new(h))));
    }

    pub(crate) fn show_locked(&mut self, h: Held) {
        match App::open_locked(h, self.ctx.clone()) {
            Ok(mut app) => {
                let carry = self.app.as_ref().map(Carry::of);
                self.leave_project();
                if let Some(dir) = &self.keep_in {
                    app.restore_unsaved_in(dir);
                }
                if let Some(c) = carry {
                    c.put(&mut app);
                }
                if app.status.is_empty() {
                    app.status = "locked: this is your own copy now".into();
                }
                let solve = app.locked.as_ref().is_some_and(|h| h.undecided(&h.marked()) > 0);
                self.app = Some(app);
                self.branches.win = solve.then_some(Win::Conflicts);
                self.shortcuts_changed();
                self.set_title();
            }
            Err(e) => self.say("The locked project was not opened", format!("{e}.")),
        }
    }

    pub fn ask_unlock(&mut self) {
        let Some(app) = &mut self.app else { return };
        if app.locked.is_none() || app.is_debugged("The project stays locked") {
            return;
        }
        // what the editor shows is what is published
        if !app.save_all() {
            let e = std::mem::take(&mut app.status);
            return self.say("The project stays locked", format!("Not everything could be saved: {e}."));
        }
        let Some(h) = &app.locked else { return };
        self.branches.win = Some(Win::Unlock(Box::new(Unlock { rx: h.look(), look: None, ticks: HashMap::new(), sure: false })));
    }

    pub(crate) fn unlock_window(&mut self, ui: &mut Ui) {
        let wrong = self.branches.wrong.clone();
        let Some(Win::Unlock(u)) = &mut self.branches.win else { return };
        let Some(h) = self.app.as_mut().and_then(|a| a.locked.as_mut()) else { return };
        if u.look.is_none() {
            u.look = session::arrived(&u.rx).map(|r| r.and_then(|r| r));
        }
        let c = theme::c();
        let (mut merge, mut publish, mut delete, mut stay) = (false, false, false, false);
        let what = u.look.as_ref().and_then(|l| l.as_ref().ok()).map(|l| u.chosen(l, &h.note));
        let changed = u.look.as_ref().map(|l| l.as_ref().map_or(1, |l| l.changes.count()));
        if u.sure {
            window(ui, "unlock-delete", |ui| {
                title(ui, "Delete what you changed?");
                let n = changed.unwrap_or(1);
                text(ui, &format!("{} deleted, on this PC and on the server. Nobody can bring {} back.", if n == 1 { "The file you changed is".into() } else { format!("The {n} files you changed are") }, if n == 1 { "it" } else { "them" }));
                error(ui, &wrong);
                ui.add_space(18.0);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    stay = Btn::new("Keep them").ink().show(ui).clicked();
                    delete = Btn::new("Delete them").line().show(ui).clicked();
                });
            });
            if stay || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                (u.sure, self.branches.wrong) = (false, None);
            } else if delete {
                self.delete_lock();
            }
            return;
        }
        let why = match &u.look {
            None => Some(String::new()),
            Some(Err(e)) => Some(format!("{e}.")),
            Some(Ok(l)) if !l.problems.is_empty() => Some("Put these right first, then it can be published.".into()),
            Some(Ok(_)) if h.note.gone => Some(format!("{} was published, and somebody has deleted it since. What you changed is only here now: copy it from {} if you need it.", h.note.lock.name, h.work.dir.display())),
            Some(Ok(_)) if h.note.published.is_some() => Some(format!("{} is published already. What you changed after that is only here: copy it from {} if you need it.", h.note.published.as_deref().unwrap_or_default(), h.work.dir.display())),
            Some(Ok(l)) if h.undecided(&l.marked) > 0 => Some("Some conflicts are not solved yet.".into()),
            Some(Ok(_)) if h.note.merges.is_none() && what.as_ref().is_some_and(|w| w.count() == 0) => Some("Nothing to publish: no file is changed.".into()),
            Some(Ok(_)) => None,
        };
        let may_merge = what.as_ref().is_some_and(|w| h.may_merge(w));
        window(ui, "unlock", |ui| {
            title(ui, &format!("Unlock {}?", h.note.project.name));
            let from = &h.note.lock.branch;
            let what = match &h.note.merges {
                Some(m) => format!("that has both {from} and {m} in it. {from} stays as it is until you merge the new branch into it"),
                None => "with what you changed".into(),
            };
            if let Some(m) = h.note.merges.as_ref().filter(|_| may_merge) {
                text(ui, &format!("Merge puts {m} into {from}, as it is here: everybody gets it at once."));
                ui.add_space(6.0);
            }
            text(ui, &format!("Publish makes the branch {} for everyone in the project, {what}. Delete throws your copy away and shows {from} as it is now.", h.note.lock.name));
            ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                match &u.look {
                    None => {
                        ui.add_space(12.0);
                        ui.spinner();
                    }
                    Some(Err(_)) => {}
                    Some(Ok(l)) => {
                        for p in l.problems.iter().take(100) {
                            ui.add_space(8.0);
                            ui.add(egui::Label::new(RichText::new(p).color(c.err)).wrap());
                        }
                        for p in l.notes.iter().chain(&l.marked.iter().map(|p| format!("{p} still has the marks of a merge in it: <<<<<<< and >>>>>>>.")).collect::<Vec<_>>()).take(100) {
                            ui.add_space(8.0);
                            ui.add(egui::Label::new(RichText::new(p).color(c.warn)).wrap());
                        }
                        if l.changes.count() + l.products.len() > 0 {
                            ui.add_space(12.0);
                        }
                        // the new ones can be left out
                        let rows = l.changes.files.keys().map(|p| (p, if h.note.had(p) { ("changed", None) } else { ("new", Some(true)) }));
                        let rows = rows.chain(l.changes.deleted.iter().map(|p| (p, ("deleted", None)))).chain(l.products.keys().map(|p| (p, ("new, made by a build", Some(false)))));
                        let rows = rows.chain(l.changes.folders.iter().map(|p| (p, ("new empty folder", None)))).chain(l.changes.deleted_folders.iter().map(|p| (p, ("deleted folder", None))));
                        for (p, (how, tick)) in rows.take(1000) {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 8.0;
                                let mut on = tick.is_none_or(|usual| u.ticks.get(p).copied().unwrap_or(usual));
                                let r = ui.add_enabled(tick.is_some(), egui::Checkbox::new(&mut on, RichText::new(p).font(theme::mono(12.0)).color(c.tx)));
                                if r.changed() {
                                    u.ticks.insert(p.clone(), on);
                                }
                                ui.label(widgets::small(how));
                            });
                        }
                    }
                }
            });
            if let Some(w) = why.as_ref().filter(|w| !w.is_empty()) {
                ui.add_space(12.0);
                text(ui, w);
            }
            error(ui, &wrong);
            ui.add_space(18.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                if may_merge {
                    let into = if h.note.lock.branch_id == h.note.project.main { "Merge into main" } else { "Merge into the branch" };
                    merge = Btn::new(into).ink().enabled(why.is_none()).show(ui).on_hover_text(&h.note.lock.branch).clicked();
                }
                let b = Btn::new("Publish branch");
                publish = if may_merge { b.line() } else { b.ink() }.enabled(why.is_none()).show(ui).clicked();
                delete = Btn::new("Delete branch").line().enabled(changed.is_some()).show(ui).clicked();
                stay = Btn::new("Stay locked").line().show(ui).clicked();
            });
        });
        if stay || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.branches.win = None;
        } else if delete && changed != Some(0) {
            (u.sure, self.branches.wrong) = (true, None);
        } else if delete {
            self.delete_lock();
        } else if (merge || publish) && let (Some(what), Some(Ok(l))) = (what, &u.look) {
            match h.publishing(&what, &l.changes, merge) {
                Ok(s) => {
                    let server = h.server.clone();
                    self.begin(&server, if merge { "merging" } else { "publishing" }, "The branch was not published", move |c, say| Ok(Done::Sent(s.send(c, say))));
                }
                Err(e) => self.branches.wrong = Some(format!("The branch was not published. {e}.")),
            }
        }
    }

    pub(crate) fn sent(&mut self, s: Sent) {
        let Some(h) = self.app.as_mut().and_then(|a| a.locked.as_mut()) else { return };
        let (b, there) = match s {
            Sent::Yes(b) => (b, None),
            Sent::Before(b, there) => (b, Some(there)),
            Sent::Gone => return h.branch_gone(),
            Sent::No(e) => {
                let from = &h.note.lock.branch;
                let why = match e.code() {
                    "moved_on" => format!("It was not merged: {from} was changed after you locked it. Publish it as a branch, and merge that one."),
                    "conflict" => format!("It was not merged: {from} is deleted. Publish it as a branch of its own."),
                    _ => format!("Nothing was published. {e}."),
                };
                h.not_published();
                return self.branches.wrong = Some(why);
            }
            Sent::Perhaps(e) => return self.branches.wrong = Some(format!("{e}.")),
        };
        // another program may have written into the folder meanwhile: that is not lost either
        let now = h.look().recv_timeout(Duration::from_secs(10)).map_err(|e| e.to_string()).and_then(|r| r);
        self.branches.win = None;
        // the merge went into the locked branch itself
        let merged = h.note.merges.clone().filter(|_| b.id == h.note.lock.branch_id);
        if !h.published(&b.name, &now, there.as_ref()) {
            let text = format!("{} is {} now, but files in {} were changed after that. They are kept until you unlock the project again.", if merged.is_some() { &h.note.lock.name } else { &b.name }, if merged.is_some() { "merged" } else { "published" }, h.work.dir.display());
            return self.say("Some changes are not in the branch", text);
        }
        let mut goal = h.goal();
        goal.branch = *b;
        match merged {
            Some(m) => self.branches.merged = Some(format!("{m} is merged into {}", goal.branch.name)),
            None => self.branches.published = Some(goal.branch.clone()),
        }
        self.open_after_lock(goal);
    }

    // The locked copy is of no use any more.
    fn open_after_lock(&mut self, goal: Goal) {
        let carry = self.app.as_ref().map(Carry::of);
        self.leave_project();
        self.set_title();
        self.fetch_with(goal, carry);
    }

    fn delete_lock(&mut self) {
        let Some(h) = self.app.as_ref().and_then(|a| a.locked.as_ref()) else { return };
        let (lock, project, main) = (h.note.lock.clone(), h.note.project.id.clone(), h.note.project.main.clone());
        self.begin(&h.server.clone(), "deleting the lock", "The lock was not deleted", move |c, _| {
            forget(c, &project, &lock.id)?;
            // perhaps the branch it was made from is gone
            let there = c.branches(&project).ok().and_then(|all| all.into_iter().find(|b| b.id == lock.branch_id));
            Ok(Done::Unlocked(Box::new(there.unwrap_or_else(|| Branch::main(&main)))))
        });
    }

    pub(crate) fn unlocked(&mut self, b: Branch) {
        self.branches.win = None;
        let Some(h) = self.app.as_ref().and_then(|a| a.locked.as_ref()) else { return };
        h.finish();
        let goal = Goal { branch: b, ..h.goal() };
        self.open_after_lock(goal);
    }

    // The window is closed, or something else opened: the lock stays.
    pub(crate) fn locked_leaving(&mut self, ui: &mut Ui, to: Leave, about: &str) {
        let (mut yes, mut no, mut unlock) = (false, false, false);
        window(ui, "locked-leaving", |ui| {
            title(ui, "The project stays locked");
            text(ui, about);
            ui.add_space(18.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                yes = Btn::new(if matches!(to, Leave::Quit) { "Quit" } else { "Close the project" }).ink().show(ui).clicked();
                unlock = Btn::new("Unlock…").line().show(ui).clicked();
                no = Btn::new("Cancel").line().show(ui).clicked();
            });
        });
        if no || unlock || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.leaving = None;
            if unlock {
                self.ask_unlock();
            }
        } else if yes || ui.input(|i| i.key_pressed(egui::Key::Enter)) {
            if let Some(l) = &mut self.leaving {
                l.now = true;
            }
            self.leave(to);
        }
    }

    // ---- locks on this PC

    pub fn has_locks(&mut self) -> bool {
        let old = self.branches.locks.at.is_none_or(|t| t.elapsed() > LOOK);
        if old && let Some(dir) = self.locks() {
            self.branches.locks = Shown { at: Some(Instant::now()), list: lock::all(&dir) };
        }
        !self.branches.locks.list.is_empty()
    }

    // On the start page, above the projects.
    pub fn lock_list(&mut self, ui: &mut Ui) {
        let mut ask = None;
        for f in &self.branches.locks.list {
            let (area, _) = ui.allocate_exact_size(vec2(ui.available_width(), 56.0), egui::Sense::hover());
            let cut = area.right() - 44.0;
            let n = &f.note;
            let files = match f.changed {
                0 => "nothing changed".into(),
                1 => "1 changed file".into(),
                n => format!("{n} changed files"),
            };
            let about = format!("{} on {}, locked {}, {files}", n.lock.branch, n.address, n.lock.created_at.since());
            ui.push_id(&n.lock.id, |ui| {
                let mut row = ui.new_child(egui::UiBuilder::new().max_rect(egui::Rect::from_min_max(area.min, pos2(cut, area.max.y))));
                if start_row(&mut row, &n.project.name, &about, if f.free { "Continue" } else { "Open in another window" }).on_hover_text(&n.lock.name).clicked() && f.free {
                    ask = Some(Ask::Continue(n.lock.id.clone()));
                }
                let mut end = ui.new_child(egui::UiBuilder::new().max_rect(egui::Rect::from_min_max(pos2(cut, area.min.y), area.max)).layout(egui::Layout::left_to_right(egui::Align::Center)));
                if f.free && Btn::icon_only(Icon::Trash, "Delete the lock").quiet().show(&mut end).on_hover_text("Delete it, after a question").clicked() {
                    ask = Some(Ask::Forget(n.lock.id.clone()));
                }
            });
        }
        if let Some(a) = ask {
            self.branch_asked(a);
        }
    }

    pub(crate) fn forget_window(&mut self, ui: &mut Ui, f: &Found) {
        let (mut yes, mut no) = (false, false);
        let wrong = self.branches.wrong.clone();
        let server = self.server_for(&f.note);
        window(ui, "forget-lock", |ui| {
            title(ui, &format!("Delete your lock of {}?", f.note.project.name));
            let what = match f.changed {
                0 => "You changed nothing in it.".into(),
                1 => "The file you changed in it is deleted, and nobody can bring it back.".into(),
                n => format!("The {n} files you changed in it are deleted, and nobody can bring them back."),
            };
            let more = if server.is_none() { format!(" The server {} is not in your list any more, so only the files on this PC go.", f.note.address) } else { String::new() };
            text(ui, &format!("{} is your own copy of {}. {what}{more}", f.note.lock.name, f.note.lock.branch));
            error(ui, &wrong);
            ui.add_space(18.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                no = Btn::new("Keep it").ink().show(ui).clicked();
                yes = Btn::new("Delete it").line().show(ui).clicked();
            });
        });
        if no || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.branches.win = None;
        } else if yes && let Some(locks) = self.locks() {
            let (tmp, note) = (self.build_in.clone(), f.note.clone());
            let Some(server) = server else {
                match lock::delete(&note, &tmp, &locks) {
                    Ok(()) => self.forgotten(),
                    Err(e) => self.branches.wrong = Some(format!("The lock was not deleted. {e}.")),
                }
                return;
            };
            self.begin(&server, "deleting the lock", "The lock was not deleted", move |c, _| {
                forget(c, &note.project.id, &note.lock.id)?;
                lock::delete(&note, &tmp, &locks).map_err(Trouble::Here)?;
                Ok(Done::Forgotten)
            });
        }
    }

    pub(crate) fn forgotten(&mut self) {
        (self.branches.win, self.branches.locks.at) = (None, None);
    }
}

// Also when it is gone already, or the answer is lost.
pub fn forget(c: &Client, project: &Uuid, lock: &Uuid) -> Result<(), Trouble> {
    match c.forget_lock(project, lock) {
        Err(e) if e.code() == "not_found" => Ok(()),
        Err(e) if e.is_lost() && c.locks(project).is_ok_and(|all| all.iter().all(|l| l.id != *lock)) => Ok(()),
        r => r,
    }
}

pub fn error(ui: &mut Ui, e: &Option<String>) {
    if let Some(e) = e {
        ui.add_space(12.0);
        ui.add(egui::Label::new(RichText::new(e).color(theme::c().err)).wrap());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gui::tests::click;
    use crate::remote::team::{MAIN, Team};
    use crate::remote_page::tests::{PROJECT, Window};

    const FILES: [(&str, &str); 3] = [("motor.mpsde", PROJECT), ("main.c", "one\n"), ("src/a.c", "two\n")];

    impl Window {
        pub fn lock(&mut self) {
            click(&mut self.g, "Lock");
            self.until("locked", |g| g.app.as_ref().unwrap().locked.is_some());
        }

        // Typed and saved, as in a local project.
        pub fn change(&mut self, p: &str, text: &str) {
            let p = self.app().cfg.dir.join(p);
            self.app().source.open(&p);
            assert!(self.app().may_edit_source());
            self.app().source.buf.text = text.into();
            assert!(self.app().save_file(&p, false), "{}", self.app().status);
        }

        pub fn close(&mut self) {
            self.app().request = Some(Request::Close);
            self.wait_for("The project stays locked");
            click(&mut self.g, "Close the project");
            self.until("closed", |g| g.app.is_none());
        }

        // Closed and opened again: only the settings folder and /tmp are the same.
        fn again(&mut self) {
            self.g.branches = Default::default();
        }

        fn live(&mut self) {
            self.until("live", |g| g.opening.is_none() && g.app.as_ref().is_some_and(|a| a.remote.as_ref().is_some_and(|r| !r.branches.is_empty())));
        }
    }

    #[test]
    fn a_contributor_locks_main_builds_and_publishes() {
        let t = Team::new("contributor", &FILES);
        let mut w = Window::person("lock-publish", &t, "bob");
        w.build_with_a_yes();
        w.file("main.c");
        let f = w.app().cfg.dir.join("src/a.c");
        w.app().add_breakpoint(Where::Line(f, 1));
        // typing in main is refused, with the offer to lock it
        assert!(!w.app().may_edit_source());
        assert!(matches!(w.app().message.as_ref().unwrap().offer, Some(crate::app::Offer::Lock)));
        w.lock();
        let dir = w.app().cfg.dir.clone();
        // it is a local project now, with the same file and breakpoint
        assert!(w.app().remote.is_none() && dir.starts_with(&w.dir));
        assert_eq!(w.app().source.path, Some(dir.join("main.c")));
        assert!(matches!(&w.app().breakpoints[..], [b] if b.at == Where::Line(dir.join("src/a.c"), 1)));
        assert!(w.turn().iter().any(|s| s.starts_with("mpsde-lock/")));
        w.change("main.c", "bobs\n");
        w.app().create(&crate::app::Creating { dir: dir.clone(), folder: false, name: "new.c".into() });
        w.app().rename_path(&dir.join("main.c"), "start.c");
        assert!(w.app().status.contains("renamed main.c to start.c;"), "{}", w.app().status);
        w.app().rename_path(&dir.join("start.c"), "main.c");
        // others change main meanwhile
        t.state().put("src/a.c", b"others\n");
        // the yes for main counts here
        w.app().start_build();
        assert!(w.built());
        assert_eq!(w.on_disk("build/app.elf").unwrap(), "bobs\ntwo\n");
        // the .mpsde file stays
        let p = w.app().cfg.path.clone();
        w.app().source.open(&p);
        assert!(!w.app().may_edit_source() && w.app().no_settings().is_some());
        w.app().message = None;
        click(&mut w.g, "Unlock…");
        w.wait_for("Unlock Motor control?");
        w.wait_for("new.c");
        click(&mut w.g, "Stay locked");
        assert!(w.app().locked.is_some());
        click(&mut w.g, "Unlock…");
        w.wait_for("new.c");
        t.state().lose.push("publish".into());
        click(&mut w.g, "Publish branch");
        w.live();
        assert!(w.here().ends_with("_bob") && !dir.exists());
        let id = t.state().twigs[0].id;
        assert_eq!(t.state().twigs.len(), 1);
        assert_eq!(t.state().with(id, |s| s.text("main.c")).unwrap().unwrap(), "bobs\n");
        assert!(!w.g.has_locks());
        assert_eq!(w.app().breakpoints.len(), 1);
        assert_eq!(t.state().text("main.c").unwrap(), "one\n");
    }

    #[test]
    fn a_lock_stays_when_the_project_is_closed_and_goes_on_from_the_start_page() {
        let t = Team::new("contributor", &FILES);
        let mut w = Window::person("lock-stays", &t, "bob");
        w.lock();
        w.change("main.c", "bobs\n");
        // typed and not saved
        w.app().source.buf.text = "bobs and more\n".into();
        w.app().source.typed = Some(true);
        w.app().request = Some(Request::Close);
        w.wait_for("The project stays locked");
        click(&mut w.g, "Cancel");
        w.turn();
        assert!(w.g.app.is_some());
        w.close();
        w.again();
        // /tmp was emptied
        for e in std::fs::read_dir(&w.dir).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().starts_with("mpsde-")) {
            std::fs::remove_dir_all(e.path()).unwrap();
        }
        w.wait_for("1 changed file");
        click(&mut w.g, "Motor control");
        w.until("locked", |g| g.app.as_ref().is_some_and(|a| a.locked.is_some()));
        assert_eq!(w.on_disk("main.c").unwrap(), "bobs\n");
        let p = w.app().cfg.dir.join("main.c");
        w.app().source.open(&p);
        assert_eq!(w.app().source.buf.text, "bobs and more\n");
    }

    #[test]
    fn deleting_a_lock_asks_only_when_something_was_changed_and_shows_the_newest_state() {
        let t = Team::new("maintainer", &FILES);
        let mut w = Window::person("lock-delete", &t, "bob");
        for changed in [false, true] {
            w.lock();
            let dir = w.app().cfg.dir.clone();
            if changed {
                w.change("main.c", "bobs\n");
            }
            t.state().put("src/a.c", if changed { b"newest\n" } else { b"newer\n" });
            click(&mut w.g, "Unlock…");
            w.wait_for(if changed { "changed" } else { "no file is changed" });
            click(&mut w.g, "Delete branch");
            if changed {
                w.wait_for("Delete what you changed?");
                click(&mut w.g, "Keep them");
                w.wait_for("Unlock Motor control?");
                click(&mut w.g, "Delete branch");
                w.wait_for("Delete what you changed?");
                click(&mut w.g, "Delete them");
            }
            w.live();
            assert!(w.here() == "main" && !dir.exists() && t.state().locks.is_empty());
            w.file("src/a.c");
            assert_eq!(w.app().source.buf.text, if changed { "newest\n" } else { "newer\n" });
        }
    }

    #[test]
    fn a_lock_whose_branch_is_gone_ends_in_main() {
        let t = Team::new("contributor", &FILES);
        let one = t.state().publish_as("bob", &[("main.c", "bobs\n")]);
        let mut w = Window::person("lock-gone", &t, "bob");
        w.go(one);
        w.lock();
        t.state().delete_twig(one);
        click(&mut w.g, "Unlock…");
        w.wait_for("no file is changed");
        click(&mut w.g, "Delete branch");
        w.live();
        assert_eq!(w.here(), "main");
        assert!(w.branch(MAIN).main);
    }

    #[test]
    fn a_lock_can_be_deleted_from_the_start_page_and_without_its_server() {
        let t = Team::new("contributor", &FILES);
        let mut w = Window::person("lock-forget", &t, "bob");
        for known in [true, false] {
            w.lock();
            w.change("main.c", "bobs\n");
            let dir = w.app().cfg.dir.clone();
            w.close();
            w.again();
            w.wait_for("1 changed file");
            if !known {
                w.g.servers.list.clear();
                w.g.servers.file = None;
            }
            let id = w.g.branches.locks.list[0].note.lock.id.clone();
            w.g.branch_asked(Ask::Forget(id));
            w.wait_for("Delete your lock of Motor control?");
            click(&mut w.g, "Delete it");
            w.until("deleted", |g| g.branches.locks.at.is_none() || g.branches.locks.list.is_empty());
            assert!(!w.g.has_locks() && !dir.exists());
            assert_eq!(t.state().locks.len(), if known { 0 } else { 1 });
            if known {
                w.open();
                w.live();
            }
        }
    }

    #[test]
    fn what_was_typed_is_in_the_lock_and_somebody_elses_branch_is_asked_about_there_too() {
        let t = Team::new("contributor", &FILES);
        let one = t.state().publish_as("eva", &[("main.c", "evas\n")]);
        let mut w = Window::person("lock-typed", &t, "bob");
        w.build_with_a_yes();
        w.go(one);
        w.file("main.c");
        w.write("evas and bobs\n");
        w.lock();
        assert_eq!(w.on_disk("main.c").unwrap(), "evas and bobs\n");
        w.app().start_build();
        w.wait_for("written by eva K.");
        click(&mut w.g, "Cancel");
        w.turn();
        assert!(w.app().status.contains("not built") && w.on_disk("build/app.elf").is_none());
        w.build_with_a_yes();
        assert_eq!(w.on_disk("build/app.elf").unwrap(), "evas and bobs\ntwo\n");
    }

    #[test]
    fn an_admin_changes_the_project_file_of_a_lock_without_the_paths_of_this_pc() {
        let t = Team::new("admin", &FILES);
        let mut w = Window::person("lock-admin", &t, "ana");
        w.lock();
        let mut file = w.app().cfg.file.clone();
        file.name = "Other motor".into();
        file.paths.toolchain_prefix = Some("mine-".into());
        w.app().save_locked_project(file).unwrap();
        assert_eq!(w.app().cfg.name, "Other motor");
        let text = w.on_disk("motor.mpsde").unwrap();
        assert!(text.contains("Other motor") && !text.contains("mine-"), "{text}");
        w.app().enable_software_breakpoints();
        assert!(w.app().cfg.software_breakpoints && w.on_disk("motor.mpsde").unwrap().contains("software_breakpoints = true"));
    }
}
