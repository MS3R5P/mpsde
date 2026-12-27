// An open project of a server: what the window does with it that a local project has no need for.
// Changes go to the server through store.rs; a build first gets one state of all files, asks about
// new commands and writes the files into the folder of work.rs. Then it is a build like any other.

use crate::app::{App, BottomTab, Chain, Message, Where};
use crate::egui;
use crate::files::{self, name_of};
use crate::project::{Config, Paths, ProjectFile};
use crate::remote::api::{Person, Project, Uuid};
use crate::remote::branches::{Branch, Pull};
use crate::remote::client::Trouble;
use crate::remote::names;
use crate::remote::servers::{Commands, Server};
use crate::remote::store::{Event, Goal, Remote, Tree};
use crate::remote::typing::{Later, Typing};
use crate::remote::work::Work;
use crate::workspace::Workspace;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;
use std::sync::mpsc::{Receiver, TryRecvError, channel};

// The question before the first build.
pub struct Asked {
    pub commands: Commands,
    // what was allowed until now
    pub before: Option<Commands>,
    pub place: String,
    // whose code it is, when it is somebody else's
    pub about: String,
}

pub struct Session {
    pub store: Arc<Remote>,
    // the texts that are open for typing, and the connection for that
    pub typing: Typing,
    // the server's entry in servers.toml, with the paths and the commands kept for its projects
    pub server: Server,
    // the folder is deleted with the last of these: a build that still runs has one
    pub work: Arc<Work>,
    // the .mpsde file in use: its text and the server's revision of it
    text: String,
    pub rev: u64,
    // a newer one cannot be used: why. Nothing is built then.
    pub wrong: Option<String>,
    // turned on by somebody who may not change the .mpsde file: until the project is closed
    software: bool,
    ready: Option<Ready>,
    // what the window has to ask about before the build goes on
    pub ask: Option<(Commands, Vec<Coder>)>,
    // the state that is being built
    building: Option<Arc<Tree>>,
    saving: Option<Receiver<Result<(), Trouble>>>,
    // how saving the .mpsde file went, for the Settings page
    pub saved: Option<Result<(), String>>,
    // a file to choose in a dialog goes to this folder, or in the place of this file
    pub putting: Option<PathBuf>,
    // versions and deleted files that wait for what was typed
    pub later: Vec<Later>,
    pub version: Option<Receiver<Result<(u64, bool), Trouble>>>,
    // of the project: main first, then the newest
    pub branches: Vec<Branch>,
    // the open ones
    pub pulls: Vec<Pull>,
}

// A build, or a Program or Debug without one, on its way to having its files in the folder.
struct Ready {
    clean: bool,
    then: Then,
    step: Step,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Then {
    Build,
    Debug,
    Program,
}

enum Step {
    // the server gets what was typed up to this mark first
    Typed(u64, Instant),
    Read(Receiver<Result<Arc<Tree>, Trouble>>),
    Ask(Arc<Tree>),
    Write(Arc<Tree>, Receiver<Result<usize, String>>),
}

pub fn arrived<T>(rx: &Receiver<T>) -> Option<Result<T, String>> {
    match rx.try_recv() {
        Ok(r) => Some(Ok(r)),
        Err(TryRecvError::Empty) => None,
        Err(TryRecvError::Disconnected) => Some(Err("it was broken off".into())),
    }
}

// The tools of this PC, as servers.toml has them. A path that is not a full one would lead into the
// project's folder, whose files come from the server.
fn full(p: &Paths) -> Paths {
    let full = |p: &Option<String>| p.clone().filter(|p| Path::new(p.trim()).is_absolute());
    Paths {
        mdb: full(&p.mdb),
        toolchain_bin: full(&p.toolchain_bin),
        toolchain_prefix: p.toolchain_prefix.clone().filter(|p| !p.contains('/')),
        pack: full(&p.pack),
        sfr_header: full(&p.sfr_header),
        sfr_linker_script: full(&p.sfr_linker_script),
        device_edc: full(&p.device_edc),
    }
}

pub fn has_relative(p: &Paths) -> bool {
    let trimmed = |p: &Option<String>| p.clone().filter(|p| !p.trim().is_empty());
    let given = Paths { mdb: trimmed(&p.mdb), toolchain_bin: trimmed(&p.toolchain_bin), toolchain_prefix: trimmed(&p.toolchain_prefix), pack: trimmed(&p.pack), sfr_header: trimmed(&p.sfr_header), sfr_linker_script: trimmed(&p.sfr_linker_script), device_edc: trimmed(&p.device_edc) };
    full(&given) != given
}

// A .mpsde file of a server, with the tools of this PC.
pub fn config(server: &Server, slug: &str, path: &Path, text: &str) -> Result<Config, String> {
    let mut file = names::check_project(text)?;
    file.paths = server.projects.get(slug).map(full).unwrap_or_default();
    Ok(Config::resolve(file, path))
}

// Somebody else whose code runs when a branch is built.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct Coder {
    pub branch: Uuid,
    pub name: String,
    pub person: Person,
}

// Those of a branch. `people`: who has changed it. In main nobody is asked about.
pub fn coders(branch: &Branch, me: &str, people: &[Person]) -> Vec<Coder> {
    let mut out: Vec<Coder> = Vec::new();
    for p in branch.created_by.iter().chain(people).filter(|p| !branch.main && p.username != me) {
        if !out.iter().any(|c| c.person.username == p.username) {
            out.push(Coder { branch: branch.id.clone(), name: branch.name.clone(), person: p.clone() });
        }
    }
    out
}

impl Coder {
    fn approval(&self, project: &Uuid) -> String {
        format!("{project} {} {}", self.branch, self.person.username)
    }
}

// What a yes to the project's commands counts for: the project, and where others have changed a
// branch, each of them in this branch. So somebody new in it is a new question.
pub fn approvals(project: &Uuid, coders: &[Coder]) -> Vec<String> {
    if coders.is_empty() { vec![project.to_string()] } else { coders.iter().map(|c| c.approval(project)).collect() }
}

// The user has seen these on this PC, and let them run with the code of these people.
pub fn approved(server: &Server, project: &Uuid, coders: &[Coder], c: &Commands) -> bool {
    approvals(project, coders).iter().all(|k| server.approved.get(k) == Some(c))
}

impl Asked {
    pub fn new(server: &Server, project: &Project, commands: Commands, coders: &[Coder]) -> Asked {
        let old = |k: &String| server.approved.get(k);
        let before = approvals(&project.id, coders).iter().filter_map(old).find(|b| **b != commands).cloned();
        let known = |c: &&Coder| old(&c.approval(&project.id)).is_some();
        let mut about = String::new();
        let mut branches: Vec<&Coder> = Vec::new();
        for c in coders {
            if !branches.iter().any(|b| b.branch == c.branch) {
                branches.push(c);
            }
        }
        for b in branches {
            let all: Vec<&Coder> = coders.iter().filter(|c| c.branch == b.branch).collect();
            // when the commands are the old ones, only the new people are a question
            let new: Vec<&str> = all.iter().filter(|c| before.is_some() || !known(c)).map(|c| c.person.display_name.as_str()).collect();
            let list = match &new[..] {
                [] => continue,
                [one] => one.to_string(),
                [most @ .., last] => format!("{} and {last}", most.join(", ")),
            };
            about += &if new.len() < all.len() { format!(" The branch {} was changed by {list} since you let it run: it is their code that runs then.", b.name) } else { format!(" The branch {} was written by {list}: it is their code that runs then.", b.name) };
        }
        if !about.is_empty() {
            about += " A yes counts for this branch and these people only: MPSDE asks again when somebody else has changed it.";
        }
        Asked { commands, before, place: format!("{} on {}", project.name, server.address), about }
    }
}

impl Session {
    pub fn new(store: Remote, work: Work, ctx: &egui::Context) -> Session {
        let server = store.goal.server.clone();
        let typing = Typing::new(&store, ctx);
        Session { store: Arc::new(store), typing, server, work: Arc::new(work), text: String::new(), rev: 0, wrong: None, software: false, ready: None, ask: None, building: None, saving: None, saved: None, putting: None, later: Vec::new(), version: None, branches: Vec::new(), pulls: Vec::new() }
    }

    // The .mpsde file the server has, for this PC.
    fn config(&self, path: &Path, text: &str) -> Result<Config, String> {
        let mut cfg = config(&self.server, &self.store.goal.project.slug, path, text)?;
        cfg.software_breakpoints |= self.software;
        Ok(cfg)
    }

    // Whose code this state of the branch has.
    fn coders(&self, t: &Tree) -> Vec<Coder> {
        coders(&self.store.branch(), &self.store.goal.me, &t.people)
    }

    pub fn is_saving(&self) -> bool {
        self.saving.is_some()
    }

    // What is open, with what was changed about it since.
    pub fn goal_now(&self) -> Goal {
        let mut goal = self.store.goal.clone();
        (goal.server, goal.project.role, goal.branch) = (self.server.clone(), self.store.role(), self.store.branch());
        goal
    }

    // "Reading 12 files", or None.
    pub fn doing(&self) -> Option<String> {
        self.store.doing()
    }
}

pub fn commands(cfg: &Config) -> Commands {
    Commands { build: cfg.build.command.clone(), clean: cfg.build.clean_command() }
}

impl App {
    pub fn open_remote(mut s: Session, ctx: egui::Context) -> Result<App, String> {
        let (path, text, rev) = s.store.project_file().ok_or("the project has no .mpsde file")?;
        let cfg = s.config(&path, &text).map_err(|e| format!("MPSDE does not open this project because of its .mpsde file: {e}"))?;
        (s.text, s.rev) = (text, rev);
        let mut app = App::new_in(Workspace(s.store.clone()), cfg, ctx);
        app.remote = Some(s);
        Ok(app)
    }

    // Why this person may not change files, for what is grey.
    pub fn no_changes(&self) -> Option<&'static str> {
        self.remote.as_ref().and_then(|r| r.store.no_changes())
    }

    // Why the .mpsde file cannot be changed.
    pub fn no_settings(&self) -> Option<&'static str> {
        self.locked.as_ref().and_then(|h| h.no_settings()).or_else(|| self.remote.as_ref()?.store.no_settings())
    }

    // Take the .mpsde file as it is on the server now.
    fn take_config(&mut self) -> Result<(), String> {
        let Some(r) = &mut self.remote else { return Ok(()) };
        let Some((path, text, rev)) = r.store.project_file() else {
            let e = "the project has no .mpsde file on the server any more";
            r.wrong = Some(e.into());
            return Err(e.into());
        };
        if text == r.text && path == self.cfg.path {
            r.rev = rev;
            return r.wrong.clone().map_or(Ok(()), Err);
        }
        let made = r.config(&path, &text);
        (r.text, r.rev) = (text, rev);
        match made {
            Ok(cfg) => {
                r.wrong = None;
                self.set_config(cfg);
                self.ctx.send_viewport_cmd(egui::ViewportCommand::Title(format!("MPSDE - {}", self.cfg.name)));
                Ok(())
            }
            Err(e) => {
                let e = format!("the .mpsde file on the server cannot be used: {e}");
                r.wrong = Some(e.clone());
                Err(e)
            }
        }
    }

    // The tools of this PC or the approved commands were changed in servers.toml.
    pub fn server_changed(&mut self, server: Server) {
        if self.locked.is_some() {
            return self.locked_server_changed(server);
        }
        let Some(r) = &mut self.remote else { return };
        r.server = server;
        if let Ok(cfg) = r.config(&self.cfg.path, &r.text)
            && (cfg.file != self.cfg.file || cfg.software_breakpoints != self.cfg.software_breakpoints)
        {
            self.set_config(cfg);
        }
    }

    // `base`: the revision `file` was made from. The outcome comes in `saved`.
    pub fn save_remote_project(&mut self, mut file: ProjectFile, base: u64) {
        file.paths = Paths::default();
        let Some(r) = &mut self.remote else { return };
        let text = file.to_text().and_then(|t| names::check_project(&t).map(|_| t));
        match text {
            Ok(t) => r.saving = Some(r.store.save_project(t, base)),
            Err(e) => r.saved = Some(Err(e)),
        }
    }

    // For the session only, unless the person may change the project.
    pub(crate) fn enable_remote_software_breakpoints(&mut self) {
        let Some(r) = &mut self.remote else { return };
        r.software = true;
        let admin = r.store.no_settings().is_none();
        let base = r.rev;
        let mut cfg = self.cfg.clone();
        cfg.software_breakpoints = true;
        self.set_config(cfg);
        if admin {
            let mut file = self.cfg.file.clone();
            file.tool.software_breakpoints = true;
            self.save_remote_project(file, base);
        } else {
            self.status = "software breakpoints are on until you close the project: only admins change its .mpsde file".into();
        }
    }

    pub(crate) fn poll_remote(&mut self) {
        let Some(r) = &mut self.remote else { return };
        for e in r.store.events() {
            self.remote_event(e);
        }
        let Some(r) = &mut self.remote else { return };
        if let Some(said) = r.saving.as_ref().and_then(arrived) {
            r.saving = None;
            let said = match said {
                Ok(Ok(())) => Ok(()),
                Ok(Err(t)) if t.code() == "changed" => Err("Not saved: another admin saved the project meanwhile. Revert shows theirs.".into()),
                Ok(Err(t)) => Err(format!("Not saved: {t}")),
                Err(e) => Err(format!("Not saved: {e}")),
            };
            r.saved = Some(said.clone());
            match said {
                Ok(()) => {
                    let _ = self.take_config();
                }
                Err(e) => self.status = e,
            }
        }
        let Some(r) = &mut self.remote else { return };
        // the code on the chip is what the last build was made from
        let session = self.mdb.is_some() && !self.chain.is_some_and(Chain::flashing);
        let held = session || matches!(self.chain, Some(Chain::Connect | Chain::Program));
        let changed = r.store.hold(held);
        if changed {
            self.show_files();
        }
        if !held && !self.build.running && self.chain.is_none() {
            // what is wrong is said when something is built, and in Settings
            let _ = self.take_config();
        }
        self.poll_live();
        self.get_ready();
    }

    fn show_files(&mut self) {
        self.source.refresh();
        self.scan_files();
    }

    fn remote_event(&mut self, e: Event) {
        match e {
            Event::Refused { title, text, back } => {
                // what went along with a rename that is taken back
                if let Some((from, to)) = back {
                    self.source.relocate(|p| files::moved(p, &from, &to));
                    self.tree_file = self.tree_file.take().map(|p| files::moved(&p, &from, &to));
                    for b in &mut self.breakpoints {
                        if let Where::Line(f, _) = &mut b.at {
                            *f = files::moved(f, &from, &to);
                        }
                    }
                }
                self.message = Some(Message { title, text, offer: None });
                self.show_files();
            }
            Event::Followed { moved } => {
                self.files_moved(moved);
                self.show_files();
            }
            Event::Refreshed(n) => {
                self.show_files();
                self.status = match n {
                    0 => "read again: nothing is new on the server".into(),
                    n => {
                        let later = if self.remote.as_ref().is_some_and(|r| r.store.is_held()) { ". They are shown when debugging is stopped" } else { "" };
                        format!("read again: {n} file{} changed on the server{later}", if n == 1 { "" } else { "s" })
                    }
                };
            }
        }
    }

    // ---- building

    // Get the files first. `run_build`, `debug_next` or `flash` goes on from there.
    pub(crate) fn build_remote(&mut self, clean: bool, then: Then) {
        // only the button Build, while the chip runs: the code it has is built again
        let same = self.mdb.is_some() && self.chain.is_none();
        self.push_typing();
        let Some(r) = &mut self.remote else { return };
        let step = match r.store.built().filter(|_| same) {
            Some(t) => Step::Ask(t),
            None => Step::Typed(r.typing.live.marks().0, Instant::now()),
        };
        r.ready = Some(Ready { clean, then, step });
        r.ask = None;
        r.building = None;
        self.build.running = true;
        *self.build.result.lock().unwrap() = None;
        *self.build.lines.lock().unwrap() = vec!["Getting the project's files from the server".into()];
        if then == Then::Build {
            self.bottom_tab = BottomTab::Build;
        }
    }

    fn not_ready(&mut self, why: String) {
        if let Some(r) = &mut self.remote {
            (r.ready, r.ask, r.building) = (None, None, None);
        }
        self.build.running = false;
        self.build.lines.lock().unwrap().push(why.clone());
        *self.build.result.lock().unwrap() = Some(false);
        self.status = if self.chain.take().is_some_and(Chain::programs) { format!("nothing programmed: {why}") } else { format!("not built: {why}") };
    }

    fn get_ready(&mut self) {
        let Some(Ready { clean, then, step }) = self.remote.as_mut().and_then(|r| r.ready.take()) else { return };
        let tree = match step {
            Step::Typed(mark, since) => {
                let Some(r) = &self.remote else { return };
                if r.typing.live.marks().1 >= mark {
                    let step = Step::Read(r.store.snapshot());
                    return self.wait(clean, then, step);
                }
                return match r.typing.late(since) {
                    Some(why) => self.not_ready(why),
                    None => self.wait(clean, then, Step::Typed(mark, since)),
                };
            }
            Step::Read(rx) => match arrived(&rx) {
                None => return self.wait(clean, then, Step::Read(rx)),
                Some(Ok(Ok(tree))) => {
                    // the commands are those of the same state as the files
                    if let Err(e) = self.take_config() {
                        return self.not_ready(e);
                    }
                    tree
                }
                Some(Ok(Err(e))) => return self.not_ready(e.to_string()),
                Some(Err(e)) => return self.not_ready(e),
            },
            Step::Ask(tree) => tree,
            Step::Write(tree, rx) => {
                return match arrived(&rx) {
                    None => self.wait(clean, then, Step::Write(tree, rx)),
                    Some(Ok(Ok(_))) => self.files_are_there(clean, then, tree),
                    Some(Ok(Err(e)) | Err(e)) => self.not_ready(e),
                };
            }
        };
        let commands = commands(&self.cfg);
        let Some(r) = &mut self.remote else { return };
        if then == Then::Build && commands.build.trim().is_empty() {
            let why = self.cfg.no_build().unwrap_or_else(|| "there is no build command".into());
            return self.not_ready(why);
        }
        let coders = r.coders(&tree);
        if then == Then::Build && !approved(&r.server, &r.store.goal.project.id, &coders, &commands) {
            let ask = Some((commands, coders));
            if r.ask != ask {
                r.ask = ask;
                self.build.lines.lock().unwrap().push("The project's commands, or the people who changed this branch, are new here: MPSDE asks before it runs them".into());
            }
            return self.wait(clean, then, Step::Ask(tree));
        }
        r.ask = None;
        let (tx, rx) = channel();
        let (work, t, ctx) = (r.work.clone(), tree.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            let _ = tx.send(work.sync(&t));
            ctx.request_repaint();
        });
        self.wait(clean, then, Step::Write(tree, rx));
    }

    fn wait(&mut self, clean: bool, then: Then, step: Step) {
        if let Some(r) = &mut self.remote {
            r.ready = Some(Ready { clean, then, step });
        }
    }

    fn files_are_there(&mut self, clean: bool, then: Then, tree: Arc<Tree>) {
        let Some(r) = &mut self.remote else { return };
        self.build.running = false;
        if then == Then::Build {
            r.building = Some(tree);
            return self.run_build(clean);
        }
        // the ELF is one of the files, or the one of the last build here
        r.store.set_built(&tree);
        self.build.lines.lock().unwrap().clear();
        self.reload_elf();
        match then {
            Then::Debug => self.debug_next(),
            _ => self.flash(),
        }
    }

    // The build is over.
    pub(crate) fn remote_built(&mut self, ok: bool) {
        if let Some(r) = &mut self.remote
            && let Some(t) = r.building.take()
            && ok
        {
            r.store.set_built(&t);
        }
    }

    // The user's answer to `ask`. None: the commands do not run.
    pub fn commands_seen(&mut self, server: Option<Server>) {
        if self.locked.is_some() {
            return self.locked_answer(server);
        }
        match server {
            Some(s) => {
                if let Some(r) = &mut self.remote {
                    r.server = s;
                    r.ask = None;
                }
            }
            None => self.not_ready("you did not let the project's commands run".into()),
        }
    }

    // The file chosen in the dialog, as a new one or in the place of a binary one.
    pub fn put_file(&mut self, from: &Path) {
        let Some(to) = self.remote.as_mut().and_then(|r| r.putting.take()) else { return };
        if !self.may_change(&format!("Cannot add {}", name_of(from))) {
            return;
        }
        let Some(r) = &self.remote else { return };
        let to = match from.file_name() {
            Some(n) if self.files.is_folder(&to) => to.join(names::nfc(&n.to_string_lossy())),
            _ => to,
        };
        // not a file of 10 GB only to be told that it is too big
        let read = || -> Result<(Vec<u8>, bool), String> {
            let m = std::fs::metadata(from).map_err(|e| e.to_string())?;
            if !m.is_file() || m.len() > crate::remote::api::FILE_SIZE {
                return Err("only files up to 20 MB".into());
            }
            Ok((std::fs::read(from).map_err(|e| e.to_string())?, std::os::unix::fs::PermissionsExt::mode(&m.permissions()) & 0o100 != 0))
        };
        match read().and_then(|(bytes, executable)| r.store.put(&to, bytes, executable)) {
            Ok(()) => {
                self.show_files();
                self.status = format!("{} is on its way to the server", name_of(&to));
            }
            Err(e) => self.status = format!("{} not added: {e}", name_of(from)),
        }
    }
}
