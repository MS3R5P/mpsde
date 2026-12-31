// Branches of a remote project in the window: the menu in the toolbar, and the windows and requests
// behind it. A request runs on a thread of its own while a small window says what is going on.

use crate::app::{App, Message, Request};
use crate::egui::{self, RichText, ScrollArea, Ui};
use crate::gui::{Gui, Leave};
use crate::icons::Icon;
use crate::panes::{git_item, section};
use crate::lock_page::{Carry, Shown, Unlock};
use crate::remote::api::{Place, Role, Uuid};
use crate::merge_page::{Look, NewPull, Pulls};
use crate::remote::branches::{Branch, Lock};
use crate::remote::client::{Client, Trouble};
use crate::remote::lock::{Found, Held, Sent};
use crate::remote::look::Job;
use crate::remote::servers::Server;
use crate::remote::store::Goal;
use crate::remote_page::window;
use crate::theme;
use crate::widgets::{self, Btn};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

// What was asked for in the toolbar, a menu or a message.
#[derive(Clone, Debug)]
pub enum Ask {
    // open a branch; None: main
    Open(Option<Box<Branch>>),
    Delete(Box<Branch>),
    // work alone on a copy of the branch that is open
    Lock,
    Unlock,
    // go on with a lock that is on this PC, or delete it
    Continue(Uuid),
    Forget(Uuid),
    // look at merging the first into the second
    Merge(Box<Branch>, Box<Branch>),
    NewPull(Box<Branch>),
    // the list; true: only the open ones
    Pulls(bool),
    Pull(u32),
    Locks,
    Conflicts,
}

#[derive(Default)]
pub struct Branches {
    pub(crate) win: Option<Win>,
    doing: Option<Doing>,
    // what went wrong last, shown in the window it was asked in
    pub(crate) wrong: Option<String>,
    // to be done as soon as the server has all that was typed
    pub(crate) first: Option<(Instant, First)>,
    pub locks: Shown,
    pub(crate) published: Option<Branch>,
    // or it was finished in its own branch: said when that one is open
    pub(crate) merged: Option<String>,
}

pub enum Win {
    Delete(Box<Branch>),
    Unlock(Box<Unlock>),
    Forget(Box<Found>),
    Merge(Box<Look>),
    Published(Box<Branch>),
    NewPull(Box<NewPull>),
    Pulls(Box<Pulls>),
    Locks(Vec<Lock>),
    Conflicts,
}

pub enum First {
    Lock,
    Merge(Box<Branch>, Box<Branch>),
    Pull(u32),
}

// A request on its way.
struct Doing {
    said: Arc<Mutex<String>>,
    // what could not be done, if it fails
    not: &'static str,
    job: Job<Done>,
}

pub enum Done {
    Deleted(Box<Branch>),
    Locked(Box<Held>),
    Sent(Sent),
    Unlocked(Box<Branch>),
    Forgotten,
    Look(Box<Look>),
    // the one into the other, and whether the first one has newer edits
    Merged(Box<Branch>, Box<Branch>, bool),
    // what was looked at, and why
    NotMerged(Box<Look>, String),
    Pulls(Box<Pulls>),
    Locks(Vec<Lock>),
}

// May this person delete the branch? `main` never, one's own, and an admin any.
fn may_delete(b: &Branch, me: &str, role: Role) -> bool {
    !b.main && (role == Role::Admin || b.is_of(me))
}

pub fn title(ui: &mut Ui, text: &str) {
    ui.add(egui::Label::new(RichText::new(text).font(theme::semibold(15.0))).wrap());
    ui.add_space(10.0);
}

pub fn text(ui: &mut Ui, text: &str) {
    ui.add(egui::Label::new(RichText::new(text).color(theme::c().tx2)).wrap());
}

impl App {
    // Which branch is open, and the others. `room`: how wide it may be.
    pub fn branch_menu(&mut self, ui: &mut Ui, room: f32) {
        const MENU: f32 = 400.0;
        let Some(r) = &self.remote else { return };
        let (here, me, role) = (r.store.branch(), &r.store.goal.me, r.store.role());
        let width = widgets::dropdown_w(ui, &here.name).min(room).min(320.0);
        if width < 46.0 {
            return;
        }
        let mut ask = None;
        let tip = match &here.created_by {
            Some(p) => format!("Branch {}, published by {}", here.name, p.display_name),
            None => "The branch everybody works in".into(),
        };
        let b = widgets::dropdown(ui, Icon::Branch, &here.name, width.floor(), false).on_hover_text(tip);
        egui::Popup::menu(&b).width(MENU).show(|ui| {
            ui.set_width(MENU);
            section(ui, "Branches");
            ScrollArea::vertical().max_height(440.0).show(ui, |ui| {
                for b in &r.branches {
                    let who = b.created_by.as_ref().map_or(String::new(), |p| p.display_name.clone());
                    let more = if b.main { "the branch everybody works in".into() } else { format!("changed {}{}", b.changed_at.since(), b.open_pull.map_or(String::new(), |n| format!(", pull request {n}"))) };
                    let del = may_delete(b, me, role);
                    ui.push_id(&b.id, |ui| {
                        let row = git_item(ui, b.id == here.id, true, &b.name, &who, &more, if del { 34.0 } else { 0.0 });
                        if del {
                            let at = egui::Rect::from_min_max(egui::pos2(row.rect.right() - 34.0, row.rect.top()), row.rect.max);
                            let mut ui = ui.new_child(egui::UiBuilder::new().max_rect(at).layout(egui::Layout::right_to_left(egui::Align::Center)));
                            if Btn::icon_only(Icon::Trash, "Delete the branch").small().quiet().show(&mut ui).on_hover_text("Delete it, after a question").clicked() {
                                ask = Some(Ask::Delete(Box::new(b.clone())));
                                return ui.close();
                            }
                        }
                        if row.clicked() && b.id != here.id {
                            ask = Some(Ask::Open(Some(Box::new(b.clone()))));
                            ui.close();
                        }
                    });
                }
            });
            self.merge_items(ui, &mut ask);
        });
        if let Some(a) = ask {
            self.request = Some(Request::Branch(a));
        }
    }
}

impl Gui {
    pub fn branch_asked(&mut self, a: Ask) {
        self.branches.wrong = None;
        match a {
            Ask::Open(b) => self.open_branch(b),
            Ask::Delete(b) => self.branches.win = Some(Win::Delete(b)),
            Ask::Lock => self.ask_lock(),
            Ask::Unlock => self.ask_unlock(),
            Ask::Conflicts => self.branches.win = Some(Win::Conflicts),
            Ask::Merge(..) | Ask::NewPull(_) | Ask::Pulls(_) | Ask::Pull(_) | Ask::Locks => self.merge_asked(a),
            Ask::Continue(id) => self.go_on_with(id),
            Ask::Forget(id) => {
                let f = self.branches.locks.list.iter().find(|f| f.note.lock.id == id).cloned();
                self.branches.win = f.map(|f| Win::Forget(Box::new(f)));
            }
        }
    }

    // What is open here, with another branch.
    pub fn open_branch(&mut self, b: Option<Box<Branch>>) {
        if !self.may_leave(Leave::Branch(b.clone())) {
            return;
        }
        let Some(r) = self.app.as_ref().and_then(|a| a.remote.as_ref()) else { return };
        // the paths and the approved commands may be others by now
        let mut goal = r.goal_now();
        goal.branch = b.map_or_else(|| Branch::main(&goal.project.main), |b| *b);
        self.fetch_with(goal, self.app.as_ref().map(Carry::of));
    }

    fn goal(&self) -> Option<Goal> {
        self.app.as_ref()?.remote.as_ref().map(|r| r.store.goal.clone())
    }

    // On a thread of its own; `poll_branches` goes on when it is done.
    pub(crate) fn begin(&mut self, server: &Server, what: &str, not: &'static str, f: impl FnOnce(&Client, &dyn Fn(String)) -> Result<Done, Trouble> + Send + 'static) {
        let said = Arc::new(Mutex::new(what.to_string()));
        let (client, text, ctx) = (Client::new(server), said.clone(), self.ctx.clone());
        let job = Job::start(&self.ctx, move || {
            f(&client, &|t| {
                *text.lock().unwrap() = t;
                ctx.request_repaint();
            })
        });
        self.branches.wrong = None;
        self.branches.doing = Some(Doing { said, not, job });
    }

    pub(crate) fn say(&mut self, title: &str, text: String) {
        match &mut self.app {
            Some(app) => app.message = Some(Message { title: title.into(), text, offer: None }),
            // the start page has a line for it
            None => self.error = Some(format!("{title}. {text}")),
        }
    }

    // What waits until everything that was typed is at the server.
    fn poll_first(&mut self) {
        let Some((since, _)) = &self.branches.first else { return };
        let since = *since;
        let Some(app) = &mut self.app else { return self.branches.first = None };
        let typed = app.has_unsent();
        let Some(r) = &app.remote else { return self.branches.first = None };
        if typed || r.store.has_unsent() {
            if let Some(why) = r.typing.late(since) {
                self.branches.first = None;
                self.say("Not done", format!("Not done: {why}."));
            }
            return self.ctx.request_repaint_after(Duration::from_millis(50));
        }
        match self.branches.first.take() {
            Some((_, First::Lock)) => self.lock_now(),
            Some((_, First::Merge(from, into))) => self.look_at_merge(*from, *into, false),
            Some((_, First::Pull(n))) => self.look_at_pull(n, false),
            None => {}
        }
    }

    fn poll_branches(&mut self) {
        let Some(d) = &self.branches.doing else { return };
        let Some(done) = d.job.take() else { return };
        let not = d.not;
        self.branches.doing = None;
        match done {
            Ok(Done::Deleted(b)) => {
                self.branches.win = None;
                if let Some(app) = &mut self.app {
                    app.status = format!("{} is deleted", b.name);
                }
            }
            Ok(Done::Locked(h)) => self.show_locked(*h),
            Ok(Done::Sent(s)) => self.sent(s),
            Ok(Done::Unlocked(b)) => self.unlocked(*b),
            Ok(Done::Forgotten) => self.forgotten(),
            Ok(Done::Look(l)) => self.branches.win = Some(Win::Merge(l)),
            Ok(Done::Merged(from, into, newer)) => self.merged(*from, *into, newer),
            Ok(Done::NotMerged(l, why)) => self.not_merged(l, why),
            Ok(Done::Pulls(p)) => self.branches.win = Some(Win::Pulls(p)),
            Ok(Done::Locks(l)) => self.branches.win = Some(Win::Locks(l)),
            Err(e) if self.branches.win.is_some() => self.branches.wrong = Some(format!("{not}. {e}.")),
            Err(e) => self.say(not, format!("{e}.")),
        }
    }

    pub fn branch_windows(&mut self, ui: &mut Ui) {
        self.poll_branches();
        self.poll_first();
        // another branch on its way: nobody types into the old one meanwhile
        if let Some(o) = self.opening.as_ref().filter(|_| self.app.is_some()) {
            let mut stop = false;
            window(ui, "opening", |ui| {
                title(ui, &format!("Opening {}", o.goal.branch.name));
                text(ui, &o.said());
                ui.add_space(18.0);
                stop = Btn::new("Cancel").line().show(ui).clicked();
            });
            if stop {
                self.opening = None;
            }
            return;
        }
        let said = self.branches.doing.as_ref().map(|d| d.said.lock().unwrap().clone());
        if let Some(said) = said.or_else(|| self.branches.first.as_ref().map(|_| "sending what you typed".into())) {
            window(ui, "doing", |ui| {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.add_space(8.0);
                    text(ui, &said);
                });
            });
            return;
        }
        if let Some(t) = self.branches.merged.take_if(|_| self.opening.is_none())
            && let Some(app) = &mut self.app
        {
            app.status = t;
        }
        // the branch that was just published is open now, or could not be opened
        if let Some(b) = self.branches.published.take_if(|_| self.opening.is_none())
            && self.app.as_ref().and_then(|a| a.remote.as_ref()).is_some_and(|r| r.store.goal.branch.id == b.id)
        {
            self.branches.win = Some(Win::Published(Box::new(b)));
        }
        match &self.branches.win {
            None => {}
            Some(Win::Delete(b)) => {
                let b = b.clone();
                self.delete_window(ui, b);
            }
            Some(Win::Unlock(_)) => self.unlock_window(ui),
            Some(Win::Merge(_)) => self.merge_window(ui),
            Some(Win::Published(b)) => {
                let b = b.clone();
                self.published_window(ui, &b);
            }
            Some(Win::NewPull(_)) => self.new_pull_window(ui),
            Some(Win::Pulls(_)) => self.pulls_window(ui),
            Some(Win::Locks(_)) => self.locks_window(ui),
            Some(Win::Conflicts) => self.conflicts_window(ui),
            Some(Win::Forget(f)) => {
                let f = f.clone();
                self.forget_window(ui, &f);
            }
        }
    }

    // What went wrong, above the buttons.
    fn wrong(&self, ui: &mut Ui) {
        if let Some(e) = &self.branches.wrong {
            ui.add_space(12.0);
            ui.add(egui::Label::new(RichText::new(e).color(theme::c().err)).wrap());
        }
    }

    fn delete_window(&mut self, ui: &mut Ui, b: Box<Branch>) {
        let (mut yes, mut no) = (false, false);
        window(ui, "delete-branch", |ui| {
            title(ui, &format!("Delete the branch {}?", b.name));
            let pull = b.open_pull.map_or(String::new(), |n| format!(" Its pull request {n} is closed."));
            text(ui, &format!("Nobody can open it any more, and whoever is in it now is sent out.{pull} What was merged from it stays."));
            self.wrong(ui);
            ui.add_space(18.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                no = Btn::new("Keep it").ink().show(ui).clicked();
                yes = Btn::new("Delete the branch").line().show(ui).clicked();
            });
        });
        if no || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.branches.win = None;
        } else if yes && let Some(goal) = self.goal() {
            let at = Place { project: goal.project.id.clone(), branch: b.id.clone() };
            self.begin(&goal.server, "Deleting the branch", "The branch was not deleted", move |c, _| {
                match c.delete_branch(&at) {
                    // the answer was lost: is it still there?
                    Err(e) if e.is_lost() && c.branches(&at.project).is_ok_and(|all| all.iter().all(|x| x.id != at.branch)) => {}
                    r => r?,
                }
                Ok(Done::Deleted(b))
            });
        }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::gui::tests::click;
    use crate::remote::team::{MAIN, Team};
    use crate::remote_page::tests::{PROJECT, Window};

    const FILES: [(&str, &str); 3] = [("motor.mpsde", PROJECT), ("main.c", "one\n"), ("src/a.c", "two\n")];

    impl Window {
        // The project as this person sees it.
        pub fn person(name: &str, t: &Team, who: &str) -> Window {
            let mut w = Window::of(name, t.server_of(who));
            w.open();
            w.until("joined", |g| g.app.as_ref().unwrap().remote.as_ref().is_some_and(|r| !r.branches.is_empty()));
            w
        }

        pub fn ask(&mut self, a: Ask) {
            self.app().request = Some(Request::Branch(a));
            self.turn();
        }

        pub fn here(&mut self) -> String {
            self.app().remote.as_ref().map_or(String::new(), |r| r.store.branch().name)
        }

        pub fn branch(&mut self, id: u32) -> Box<Branch> {
            let id = crate::remote::team::uuid(id);
            Box::new(self.app().remote.as_ref().unwrap().branches.iter().find(|b| b.id.to_string() == id).unwrap().clone())
        }

        // The branch with this number, or main.
        pub fn go(&mut self, id: u32) {
            let b = self.branch(id);
            let name = b.name.clone();
            self.ask(Ask::Open((!b.main).then_some(b)));
            self.until("the branch", |g| g.opening.is_none() && g.app.as_ref().unwrap().remote.as_ref().is_some_and(|r| r.store.branch().name == name && !r.branches.is_empty()));
        }

        pub fn file(&mut self, p: &str) {
            let p = self.app().cfg.dir.join(p);
            self.app().source.open(&p);
            self.until("live", |g| g.app.as_ref().unwrap().source.buf.live);
        }

        // As if it was typed.
        pub fn write(&mut self, text: &str) {
            self.app().source.buf.text = text.into();
            self.app().source.typed = Some(true);
        }
    }

    #[test]
    fn a_published_branch_opens_live_and_its_author_is_asked_about_before_the_first_build() {
        let t = Team::new("contributor", &FILES);
        let mut w = Window::person("twig-open", &t, "bob");
        w.build_with_a_yes();
        // it is published while the window is open
        let one = t.state().publish_as("eva", &[("main.c", "evas\n")]);
        w.until("heard of", |g| g.app.as_ref().unwrap().remote.as_ref().unwrap().branches.len() == 2);
        w.go(one);
        assert!(w.here().ends_with("_eva"));
        w.file("main.c");
        assert_eq!(w.app().source.buf.text, "evas\n");
        // a contributor types here, and main stays as it is
        assert!(w.app().may_edit_source());
        w.write("evas and bobs\n");
        w.until("stored", |_| t.state().with(one, |s| s.text("main.c")).unwrap().unwrap() == "evas and bobs\n");
        assert_eq!(t.state().text("main.c").unwrap(), "one\n");
        // the same commands, but somebody else's code: asked
        w.app().start_build();
        w.wait_for("written by eva K.");
        click(&mut w.g, "Let them run");
        assert!(w.built());
        assert_eq!(w.on_disk("build/app.elf").unwrap(), "evas and bobs\ntwo\n");
        w.app().start_build();
        assert!(w.built(), "asked once");
        // another branch of hers counts anew, one's own and main do not
        let two = t.state().publish_as("eva", &[("main.c", "more\n")]);
        let own = t.state().publish_as("bob", &[("main.c", "own\n")]);
        w.until("heard of", |g| g.app.as_ref().unwrap().remote.as_ref().unwrap().branches.len() == 4);
        w.go(two);
        w.app().start_build();
        w.wait_for("written by eva K.");
        click(&mut w.g, "Cancel");
        assert!(!w.built());
        for b in [own, MAIN] {
            w.go(b);
            w.app().start_build();
            assert!(w.built());
        }
        assert!(!w.app().may_edit_source());
    }

    #[test]
    fn somebody_new_in_a_branch_is_asked_about_and_nobody_in_main() {
        let t = Team::new("maintainer", &FILES);
        let (hers, own) = {
            let mut s = t.state();
            (s.publish_as("eva", &[("main.c", "evas\n")]), s.publish_as("bob", &[("main.c", "own\n")]))
        };
        let wrote = |id: u32, who: &str| assert!(t.state().with(id, |s| s.host.wrote.insert(who.into())).unwrap());
        let mut w = Window::person("twig-people", &t, "bob");
        w.build_with_a_yes();
        wrote(MAIN, "cora");
        w.app().start_build();
        assert!(w.built(), "main is everybody's");
        w.go(hers);
        w.app().start_build();
        w.wait_for("written by eva K.");
        click(&mut w.g, "Let them run");
        assert!(w.built());
        // while it is open: only the new ones are named, and a no is no yes
        wrote(hers, "cora");
        wrote(hers, "dan");
        for answer in ["Cancel", "Let them run"] {
            w.app().start_build();
            w.wait_for("was changed by cora K. and dan K. since you let it run");
            assert!(w.turn().iter().any(|s| s == "Run this project's commands?"));
            click(&mut w.g, answer);
            assert_eq!(w.built(), answer == "Let them run");
        }
        w.app().start_build();
        assert!(w.built(), "asked once");
        // one's own is asked about once others have changed it, also in a locked copy
        w.go(own);
        w.app().start_build();
        assert!(w.built());
        wrote(own, "eva");
        w.lock();
        w.app().start_build();
        w.wait_for("written by eva K.");
        click(&mut w.g, "Let them run");
        assert!(w.built());
        click(&mut w.g, "Unlock…");
        w.wait_for("no file is changed");
        click(&mut w.g, "Delete branch");
        w.until("live", |g| g.opening.is_none() && g.app.as_ref().is_some_and(|a| a.remote.as_ref().is_some_and(|r| !r.branches.is_empty())));
        w.app().start_build();
        assert!(w.built(), "the yes counts for the branch too");
    }

    #[test]
    fn text_for_a_branch_that_was_deleted_is_offered_in_main() {
        let t = Team::new("contributor", &FILES);
        let one = t.state().publish_as("eva", &[("main.c", "evas\n")]);
        let mut w = Window::person("twig-gone", &t, "bob");
        w.go(one);
        w.file("main.c");
        t.state().down = true;
        w.until("away", |g| g.app.as_ref().unwrap().remote.as_ref().unwrap().typing.live.away.is_some());
        w.write("evas and not sent\n");
        w.turn();
        t.state().delete_twig(one);
        t.state().down = false;
        w.wait_for("This branch is gone");
        assert_eq!(w.app().source.buf.text, "evas and not sent\n", "what is open stays");
        // whoever types on still reads that, with the way to main
        assert!(!w.app().may_edit_source());
        assert!(matches!(w.app().message.as_ref().unwrap().offer, Some(crate::app::Offer::OpenMain)));
        assert_eq!(w.app().remote.as_ref().unwrap().typing.offers.len(), 1);
        w.ask(Ask::Open(None));
        w.until("main", |g| g.app.as_ref().unwrap().remote.as_ref().is_some_and(|r| r.store.branch().main && !r.typing.offers.is_empty()));
        let o = w.app().remote.as_ref().unwrap().typing.offers[0].clone();
        assert!(o.mine == "evas and not sent\n" && o.why.contains("a branch that was deleted"), "{o:?}");
        // and it is in this window's file, not in the branch's any more
        let left: Vec<String> = std::fs::read_dir(w.dir.join("unsaved")).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| n.ends_with(".json")).collect();
        assert!(left.len() == 1 && !left[0].contains(&crate::remote::team::uuid(one)), "{left:?}");
    }

    #[test]
    fn a_branch_is_deleted_by_its_author_or_an_admin_and_main_never() {
        let t = Team::new("contributor", &FILES);
        let (evas, bobs) = { let mut s = t.state(); (s.publish_as("eva", &[]), s.publish_as("bob", &[])) };
        let mut w = Window::person("twig-delete", &t, "bob");
        let (hers, his, main) = (w.branch(evas), w.branch(bobs), w.branch(MAIN));
        assert!(!may_delete(&hers, "bob", Role::Maintainer) && may_delete(&his, "bob", Role::Contributor) && may_delete(&hers, "bob", Role::Admin) && !may_delete(&main, "bob", Role::Admin));
        // the server has the last word
        w.ask(Ask::Delete(hers));
        w.wait_for("Delete the branch mpsde-lock/");
        w.click_last("Delete the branch");
        w.wait_for("The branch was not deleted");
        click(&mut w.g, "Keep it");
        // an answer that is lost
        t.state().lose.push(crate::remote::team::uuid(bobs));
        w.ask(Ask::Delete(his));
        w.wait_for("Delete the branch mpsde-lock/");
        w.click_last("Delete the branch");
        w.until("deleted", |g| g.app.as_ref().unwrap().status.ends_with("is deleted"));
        w.until("heard of", |g| g.app.as_ref().unwrap().remote.as_ref().unwrap().branches.len() == 2);
        assert_eq!(t.state().twigs.len(), 1);
    }
}
