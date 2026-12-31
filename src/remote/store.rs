// A project on a server, open here: all its files are in memory, under the path of the folder where
// it is built (work.rs), so breakpoints, the ELF's lines and the Files list see ordinary paths.
//
// Reading answers at once. A change (new file, rename, delete, another content) is shown at once too
// and sent on a thread of its own, one after the other. If the server refuses it, it is taken back
// and said. `confirmed` is what the server has, `shown` is that with the changes on their way.

use crate::egui;
use crate::remote::api::{Content, FileEntry, FileKind, Person, Place, Project, Role, Sha, Snapshot, Uuid};
use crate::remote::branches::Branch;
use crate::remote::client::{Client, Trouble};
use crate::remote::live::{Change, LiveFile};
use crate::remote::names::{self, Clashes};
use crate::remote::servers::Server;
use crate::workspace::{Entry, Kind, Stamp, Store, Workspace};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

#[derive(Clone, Debug)]
pub struct File {
    // None until the server has it
    entry: Option<(Uuid, u64)>,
    pub kind: FileKind,
    pub sha: Sha,
    pub executable: bool,
    pub content: Content,
    // when this window saw this content first
    since: SystemTime,
}

// The files at one moment, by their path on the server. It never changes: a change makes another one.
#[derive(Clone, Default, Debug)]
pub struct Tree {
    pub files: BTreeMap<String, File>,
    // the empty ones
    pub folders: BTreeSet<String>,
    // everybody who had changed the branch by then, as the server says
    pub people: Vec<Person>,
    // what the live connection said up to this number is in it
    seq: u64,
    // each folder with what is in it; "" is the project's own
    inside: BTreeMap<String, BTreeSet<String>>,
}

impl Tree {
    fn new(files: BTreeMap<String, File>, folders: BTreeSet<String>) -> Tree {
        let mut t = Tree { files, folders, people: Vec::new(), seq: 0, inside: BTreeMap::from([(String::new(), BTreeSet::new())]) };
        for p in t.files.keys().chain(&t.folders) {
            let mut p = p.as_str();
            while !p.is_empty() {
                let up = p.rsplit_once('/').map_or("", |(d, _)| d);
                if !t.inside.entry(up.into()).or_default().insert(p.into()) {
                    break;
                }
                p = up;
            }
        }
        for f in &t.folders {
            t.inside.entry(f.clone()).or_default();
        }
        t
    }

    // For the tests of the folder it is written to.
    #[cfg(test)]
    pub fn of(files: &[(&str, &str, bool)], folders: &[&str]) -> Tree {
        let file = |(p, t, executable): &(&str, &str, bool)| (p.to_string(), File { entry: None, kind: FileKind::Text, sha: Sha::of(t.as_bytes()), executable: *executable, content: t.as_bytes().into(), since: SystemTime::now() });
        Tree::new(files.iter().map(file).collect(), folders.iter().map(|f| f.to_string()).collect())
    }

    fn is_folder(&self, p: &str) -> bool {
        self.inside.contains_key(p)
    }

    pub fn project_file(&self) -> Option<(&String, &File)> {
        self.files.iter().find(|(p, _)| names::is_project_name(p))
    }

    // The tree after a change, or why it cannot be made.
    fn with(&self, op: &Op) -> Result<Tree, String> {
        let (mut files, mut folders) = (self.files.clone(), self.folders.clone());
        let inside = |p: &str, dir: &str| p == dir || p.strip_prefix(dir).is_some_and(|r| r.starts_with('/'));
        match op {
            Op::Create { path, content, executable } => {
                if self.files.contains_key(path) || self.is_folder(path) {
                    return Err("there is already something with this name".into());
                }
                files.insert(path.clone(), File { entry: None, kind: kind_of(path, content), sha: Sha::of(content), executable: *executable, content: content.clone(), since: SystemTime::now() });
            }
            Op::Folder { path } => {
                if self.files.contains_key(path) || self.is_folder(path) {
                    return Err("there is already something with this name".into());
                }
                folders.insert(path.clone());
            }
            Op::Replace { path, content, .. } => {
                let f = files.get_mut(path).ok_or("it is not there any more")?;
                *f = File { kind: kind_of(path, content), sha: Sha::of(content), content: content.clone(), since: SystemTime::now(), ..f.clone() };
            }
            Op::Rename { from, to } => {
                if !self.files.contains_key(from) && !self.is_folder(from) {
                    return Err("it is not there any more".into());
                }
                if inside(to, from) {
                    return Err("a folder cannot go into itself".into());
                }
                if self.files.contains_key(to) || self.is_folder(to) {
                    return Err("there is already something with this name".into());
                }
                let moved = |p: &String| if inside(p, from) { format!("{to}{}", &p[from.len()..]) } else { p.clone() };
                files = files.into_iter().map(|(p, f)| (moved(&p), f)).collect();
                folders = folders.iter().map(moved).collect();
            }
            Op::Delete { path } => {
                files.retain(|p, _| !inside(p, path));
                folders.retain(|p| !inside(p, path));
            }
        }
        // a folder with something in it is no empty one
        folders = folders.iter().filter(|d| !files.keys().chain(&folders).any(|p| p != *d && inside(p, d))).cloned().collect();
        let mut c = Clashes::default();
        for (p, folder) in files.keys().map(|p| (p, false)).chain(folders.iter().map(|p| (p, true))) {
            c.add(p, folder)?;
        }
        Ok(Tree { people: self.people.clone(), seq: self.seq, ..Tree::new(files, folders) })
    }

    // Is this already so? For a change whose answer never came.
    fn has(&self, op: &Op) -> bool {
        let there = |p: &String| self.files.contains_key(p) || self.is_folder(p);
        match op {
            Op::Create { path, .. } => self.files.contains_key(path),
            Op::Folder { path } => self.is_folder(path),
            Op::Replace { path, content, .. } => self.files.get(path).is_some_and(|f| f.sha == Sha::of(content)),
            Op::Rename { from, to } => !there(from) && there(to),
            Op::Delete { path } => !there(path),
        }
    }
}

// What the server will take it for (7.3).
fn kind_of(path: &str, content: &[u8]) -> FileKind {
    if names::is_project_name(path) {
        FileKind::Mpsde
    } else if content.len() as u64 <= crate::remote::api::TEXT_SIZE && !content.contains(&0) && std::str::from_utf8(content).is_ok() {
        FileKind::Text
    } else {
        FileKind::Binary
    }
}

// A change on its way.
#[derive(Clone, Debug)]
enum Op {
    Create { path: String, content: Content, executable: bool },
    Folder { path: String },
    // `base`: the revision it was made from
    Replace { path: String, content: Content, base: Option<u64> },
    Rename { from: String, to: String },
    Delete { path: String },
}

impl Op {
    fn doing(&self) -> String {
        let name = |p: &str| p.rsplit('/').next().unwrap_or(p).to_string();
        match self {
            Op::Create { path, .. } | Op::Folder { path } => format!("making {}", name(path)),
            Op::Replace { path, .. } => format!("replacing {}", name(path)),
            Op::Rename { from, .. } => format!("moving {}", name(from)),
            Op::Delete { path } => format!("deleting {}", name(path)),
        }
    }

    fn refused(&self) -> String {
        match self {
            Op::Create { path, .. } | Op::Folder { path } => format!("{path} was not made"),
            Op::Replace { path, .. } => format!("{path} was not replaced"),
            Op::Rename { from, to } => format!("{from} was not moved to {to}"),
            Op::Delete { path } => format!("{path} was not deleted"),
        }
    }
}

type Reply<T> = Sender<Result<T, Trouble>>;

enum Task {
    // the oldest change in `pending`
    Change,
    Refresh(Option<Reply<Arc<Tree>>>),
    // others changed something: get it without a word
    Follow,
    Version(Reply<(u64, bool)>),
    SaveProject { path: String, text: String, base: Option<u64>, reply: Reply<()> },
}

// What the window has to know.
#[derive(Debug, PartialEq)]
pub enum Event {
    // `back`: a rename that is taken back, from where to where
    Refused { title: String, text: String, back: Option<(PathBuf, PathBuf)> },
    // read again because the user asked: how many files are others now
    Refreshed(usize),
    // others changed files. `moved`: those that have another path now, from where to where
    Followed { moved: Vec<(PathBuf, PathBuf)> },
}

// Not more often than this: the server lets nobody read everything all the time (30 a minute), and
// builds need it too. Longer when only texts that are not open have others' typing in them.
// The tests do not wait that long, but for those against a server that runs, which counts.
fn follow_gap() -> Duration {
    if is_quick() { Duration::from_millis(200) } else { Duration::from_secs(3) }
}

fn typing_gap() -> Duration {
    if is_quick() { Duration::from_millis(400) } else { Duration::from_secs(30) }
}

fn is_quick() -> bool {
    cfg!(test) && std::env::var_os("MPSDE_TRY").is_none()
}

// What the live connection said about the list of files, until it is known whether it is new here.
#[derive(Default)]
struct News {
    // each with its number
    changes: Vec<(u64, Change)>,
    // when everything has to be read again at the latest
    due: Option<Instant>,
    last: Option<Instant>,
}

struct State {
    confirmed: Arc<Tree>,
    pending: VecDeque<Op>,
    shown: Arc<Tree>,
    // what the last good build was made from
    built: Option<Arc<Tree>>,
    // a debug session is open: the view stays on `built`
    held: bool,
    events: Vec<Event>,
    doing: Option<String>,
    // saves of the .mpsde file on their way
    saving: usize,
    name: String,
    role: Role,
    branch: Branch,
    news: News,
    // the texts that are open for typing, as they are here now: newer than any list of files
    live: HashMap<Uuid, (Sha, Content)>,
}

impl State {
    // The tree with the open texts as they are here.
    fn with_live(&self, t: Arc<Tree>, now: SystemTime) -> Arc<Tree> {
        let old = |f: &File| f.entry.as_ref().and_then(|e| self.live.get(&e.0)).is_some_and(|l| l.0 != f.sha);
        if self.live.is_empty() || !t.files.values().any(old) {
            return t;
        }
        let mut t = (*t).clone();
        for (p, f) in &mut t.files {
            if let Some((sha, content)) = f.entry.as_ref().and_then(|e| self.live.get(&e.0)).filter(|l| l.0 != f.sha) {
                let since = self.shown.files.get(p).filter(|o| o.sha == *sha).map_or(now, |o| o.since);
                (f.sha, f.content, f.since) = (sha.clone(), content.clone(), since);
            }
        }
        Arc::new(t)
    }
}

struct Inner {
    client: Client,
    place: Place,
    root: PathBuf,
    state: Mutex<State>,
    ctx: egui::Context,
}

// What is to be opened, and for whom.
#[derive(Clone)]
pub struct Goal {
    pub server: Server,
    pub project: Project,
    pub branch: Branch,
    // one's own username there
    pub me: String,
}

pub struct Remote {
    pub goal: Goal,
    inner: Arc<Inner>,
    tasks: Sender<Task>,
}

// What opening a project gives.
pub enum Opened {
    Project(Box<Remote>),
    // it has no files yet
    Empty,
}

impl Remote {
    // Waits for the server: not for the window's thread. `say` gets what is going on.
    pub fn open(client: Client, goal: Goal, root: PathBuf, ctx: egui::Context, say: impl Fn(String)) -> Result<Opened, Trouble> {
        let place = Place { project: goal.project.id.clone(), branch: goal.branch.id.clone() };
        let tree = read(&client, &place, &Tree::default(), &say)?;
        if tree.files.is_empty() && goal.branch.main {
            return Ok(Opened::Empty);
        }
        if tree.project_file().is_none() {
            return Err(Trouble::Here("The project has no .mpsde file".into()));
        }
        let tree = Arc::new(tree);
        let state = State { confirmed: tree.clone(), pending: VecDeque::new(), shown: tree, built: None, held: false, events: Vec::new(), doing: None, saving: 0, name: goal.project.name.clone(), role: goal.project.role, branch: goal.branch.clone(), news: News::default(), live: HashMap::new() };
        let inner = Arc::new(Inner { client, place, root, state: Mutex::new(state), ctx });
        let (tasks, rx) = channel();
        let mine = inner.clone();
        // it ends when the project is closed, after what was still on its way
        std::thread::spawn(move || mine.work(rx));
        Ok(Opened::Project(Box::new(Remote { goal, inner, tasks })))
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.inner.state.lock().unwrap()
    }

    fn task(&self, t: Task) {
        let _ = self.tasks.send(t);
    }

    pub fn role(&self) -> Role {
        self.state().role
    }

    pub fn name(&self) -> String {
        self.state().name.clone()
    }

    pub fn set_name(&self, name: String) {
        self.state().name = name;
    }

    // As the server described it last.
    pub fn branch(&self) -> Branch {
        self.state().branch.clone()
    }

    pub fn set_branch(&self, b: &Branch) {
        let mut s = self.state();
        if s.branch.id == b.id {
            s.branch = b.clone();
        }
    }

    // All contents that are here.
    pub fn contents(&self) -> HashMap<Sha, Content> {
        self.state().shown.files.values().map(|f| (f.sha.clone(), f.content.clone())).collect()
    }

    pub fn place(&self) -> Place {
        self.inner.place.clone()
    }

    // Was it another one?
    pub fn set_role(&self, role: Role) -> bool {
        std::mem::replace(&mut self.state().role, role) != role
    }

    pub fn client(&self) -> Client {
        // it is stopped on its own, not with what is read here
        Client { stop: Arc::default(), ..self.inner.client.clone() }
    }

    // ---- what this person may not do, and why

    pub fn no_changes(&self) -> Option<&'static str> {
        (self.role() == Role::Contributor && self.goal.branch.main).then_some("You are a contributor: only maintainers and admins change files in main")
    }

    pub fn no_settings(&self) -> Option<&'static str> {
        (self.role() != Role::Admin).then_some("Only admins of the project change its .mpsde file")
    }

    // Whether this person types in this branch at all. Whether a text can be typed in now: typing.rs.
    pub fn no_typing(&self) -> Option<&'static str> {
        self.no_changes()
    }

    // ---- for the window

    pub fn events(&self) -> Vec<Event> {
        std::mem::take(&mut self.state().events)
    }

    pub fn doing(&self) -> Option<String> {
        self.state().doing.clone()
    }

    // Changes that the server has not answered yet.
    pub fn has_unsent(&self) -> bool {
        let s = self.state();
        s.saving > 0 || !s.pending.is_empty()
    }

    // While debugging, the view stays on the code the chip has.
    // True when that shows other files.
    pub fn hold(&self, on: bool) -> bool {
        let mut s = self.state();
        let was = std::mem::replace(&mut s.held, on);
        was != on && s.built.as_ref().is_some_and(|b| !Arc::ptr_eq(b, &s.shown))
    }

    pub fn is_held(&self) -> bool {
        self.state().held
    }

    pub fn built(&self) -> Option<Arc<Tree>> {
        self.state().built.clone()
    }

    // The build from this state went well.
    pub fn set_built(&self, t: &Arc<Tree>) {
        self.state().built = Some(t.clone());
    }

    // Read everything again.
    pub fn refresh(&self) {
        self.task(Task::Refresh(None));
    }

    // ---- live editing

    // The text at this path that can be typed in.
    pub fn text(&self, p: &Path) -> Option<Uuid> {
        let r = self.inner.rel(p)?;
        let s = self.state();
        s.shown.files.get(&r).filter(|f| f.kind == FileKind::Text).and_then(|f| f.entry.as_ref()).map(|e| e.0.clone())
    }

    pub fn path_of(&self, file: &Uuid) -> Option<PathBuf> {
        let s = self.state();
        s.shown.files.iter().find(|(_, f)| f.entry.as_ref().is_some_and(|e| e.0 == *file)).map(|(p, _)| self.inner.root.join(p))
    }

    // Is this what the last build was made from? None: there was none, or the file is new.
    pub fn is_built(&self, file: &Uuid, text: &str) -> Option<bool> {
        let s = self.state();
        let b = s.built.as_ref()?;
        b.files.values().find(|f| f.entry.as_ref().is_some_and(|e| e.0 == *file)).map(|f| *f.content == *text.as_bytes() || f.content.contains(&b'\r') && f.content.iter().filter(|b| **b != b'\r').eq(text.as_bytes()))
    }

    // The open texts as they are here now, so that everything that reads a file sees them. `true`: the
    // file has \r\n.
    pub fn set_live<'a>(&self, texts: impl Iterator<Item = (&'a Uuid, &'a str, bool)>) {
        let mut s = self.state();
        let mut live = HashMap::new();
        for (id, t, crlf) in texts {
            let t: Cow<str> = if crlf { t.replace('\n', "\r\n").into() } else { t.into() };
            let new = match s.live.remove(id) {
                Some(l) if *l.1 == *t.as_bytes() => l,
                _ => (Sha::of(t.as_bytes()), t.as_bytes().into()),
            };
            live.insert(id.clone(), new);
        }
        s.live = live;
        let now = SystemTime::now();
        (s.confirmed, s.shown) = (s.with_live(s.confirmed.clone(), now), s.with_live(s.shown.clone(), now));
    }

    // Something in the list of files changed at the server; perhaps it is what was done here.
    pub fn heard(&self, seq: u64, changes: Vec<Change>) {
        self.state().news.changes.extend(changes.into_iter().map(|c| (seq, c)));
    }

    // The whole list, after something was missed.
    pub fn heard_all(&self, seq: u64, files: Vec<LiveFile>) {
        let mut s = self.state();
        if seq < s.confirmed.seq {
            // the server was set back, or this was on its way for a while: what is said next counts again
            Arc::make_mut(&mut s.confirmed).seq = 0;
        }
        let gone: Vec<Change> = s.confirmed.files.values().filter_map(|f| f.entry.as_ref()).filter(|e| !files.iter().any(|f| f.id == e.0)).map(|e| Change::Remove { id: e.0.clone() }).collect();
        s.news.changes = files.into_iter().map(|file| Change::New { file }).chain(gone).map(|c| (u64::MAX, c)).collect();
    }

    // Read again when there is something new. When to call it again at the latest.
    pub fn follow(&self) -> Option<Instant> {
        let mut s = self.state();
        let now = Instant::now();
        // one's own changes are known here only when they are answered
        if s.pending.is_empty() && s.saving == 0 && !s.news.changes.is_empty() {
            let last = s.news.last;
            let soon = |gap| last.map_or(now, |l| now.max(l + gap));
            for (seq, c) in std::mem::take(&mut s.news.changes) {
                let t = &s.confirmed;
                if seq <= t.seq {
                    continue;
                }
                let find = |id: &Uuid| t.files.iter().find(|(_, f)| f.entry.as_ref().is_some_and(|e| e.0 == *id));
                let due = match &c {
                    Change::Add { file } | Change::New { file } => match find(&file.id) {
                        Some((p, f)) if *p == file.path && f.kind == file.kind => {
                            let old = f.entry.as_ref().is_some_and(|e| e.1 < file.rev);
                            if !old || s.live.contains_key(&file.id) {
                                continue;
                            }
                            soon(if file.kind == FileKind::Text { typing_gap() } else { follow_gap() })
                        }
                        _ => soon(follow_gap()),
                    },
                    Change::Move { id, path } if find(id).is_some_and(|(p, _)| p == path) => continue,
                    Change::Remove { id } if find(id).is_none() => continue,
                    Change::FolderAdd { path } if t.is_folder(path) => continue,
                    Change::FolderRemove { path } if !t.folders.contains(path) => continue,
                    _ => soon(follow_gap()),
                };
                s.news.due = Some(s.news.due.map_or(due, |d| d.min(due)));
            }
        }
        let due = s.news.due?;
        if due > now {
            return Some(due);
        }
        (s.news.due, s.news.last) = (None, Some(now));
        drop(s);
        self.task(Task::Follow);
        None
    }

    // The branch as it is now becomes a version.
    pub fn make_version(&self) -> Receiver<Result<(u64, bool), Trouble>> {
        let (tx, rx) = channel();
        self.task(Task::Version(tx));
        rx
    }

    // One state of the whole project, with the changes made here so far.
    pub fn snapshot(&self) -> Receiver<Result<Arc<Tree>, Trouble>> {
        let (tx, rx) = channel();
        self.task(Task::Refresh(Some(tx)));
        rx
    }

    // The .mpsde file as the server has it: where, its text and its revision.
    pub fn project_file(&self) -> Option<(PathBuf, String, u64)> {
        let s = self.state();
        let (p, f) = s.confirmed.project_file()?;
        Some((self.inner.root.join(p), String::from_utf8_lossy(&f.content).into_owned(), f.entry.as_ref().map_or(0, |e| e.1)))
    }

    // `base`: the revision the changes were made to. Shown only when the server has taken it.
    pub fn save_project(&self, text: String, base: u64) -> Receiver<Result<(), Trouble>> {
        let (reply, rx) = channel();
        let path = self.state().confirmed.project_file().map(|(p, _)| p.clone()).unwrap_or_default();
        self.state().saving += 1;
        self.task(Task::SaveProject { path, text, base: Some(base), reply });
        rx
    }

    // Nobody waits for what is being read any more. Changes still go out.
    fn stop_reading(&self) {
        if !self.has_unsent() {
            self.inner.client.stop.store(true, Ordering::Relaxed);
        }
    }

    // A file from this PC, as a new one or in the place of one.
    pub fn put(&self, p: &Path, content: Vec<u8>, executable: bool) -> Result<(), String> {
        let path = self.mine(p)?;
        if content.len() as u64 > crate::remote::api::FILE_SIZE {
            return Err("it is bigger than 20 MB, the most a server takes".into());
        }
        let content: Content = content.into();
        let old = self.state().shown.files.get(&path).cloned();
        match old {
            None => self.change(Op::Create { path, content, executable }),
            Some(f) if f.kind == FileKind::Binary => self.change(Op::Replace { path, content, base: f.entry.map(|e| e.1) }),
            Some(f) if f.kind == FileKind::Text => Err(self.no_typing().unwrap_or("this is a text of the project: it is changed in the editor, by live editing").into()),
            Some(_) => Err("change it in Settings, Project".into()),
        }
    }

    pub fn is_project_file(&self, p: &Path) -> bool {
        self.inner.rel(p).is_some_and(|p| names::is_project_name(&p))
    }

    pub fn is_binary(&self, p: &Path) -> bool {
        self.inner.rel(p).is_some_and(|p| self.inner.view().files.get(&p).is_some_and(|f| f.kind == FileKind::Binary))
    }

    // The server's path of one here.
    fn mine(&self, p: &Path) -> Result<String, String> {
        self.inner.rel(p).filter(|p| !p.is_empty()).ok_or("it is not in the project's folder".into())
    }

    // Show it, and send it.
    fn change(&self, op: Op) -> Result<(), String> {
        if let Some(why) = self.no_changes() {
            return Err(why.into());
        }
        let (path, folder) = match &op {
            Op::Create { path, .. } | Op::Replace { path, .. } => (path, false),
            Op::Folder { path } => (path, true),
            Op::Rename { from, to } => (to, self.state().shown.is_folder(from)),
            Op::Delete { path } => (path, false),
        };
        if !matches!(op, Op::Delete { .. }) {
            names::check(path, folder)?;
        }
        let project = |p: &str| names::is_project_name(p);
        if match &op {
            Op::Rename { from, to } => project(from) || project(to),
            _ => project(path),
        } {
            return Err("a project on a server has one .mpsde file: change it in Settings, Project".into());
        }
        let mut s = self.state();
        s.shown = Arc::new(s.shown.with(&op)?);
        s.pending.push_back(op);
        drop(s);
        self.task(Task::Change);
        Ok(())
    }
}

impl Drop for Remote {
    fn drop(&mut self) {
        self.stop_reading();
    }
}

// C17 and C6: the whole branch, taking the contents that are here already from `known`.
fn read(client: &Client, place: &Place, known: &Tree, say: &impl Fn(String)) -> Result<Tree, Trouble> {
    let snapshot = client.snapshot(place)?;
    let mut contents: HashMap<Sha, Content> = known.files.values().map(|f| (f.sha.clone(), f.content.clone())).collect();
    let mut missing: BTreeMap<String, (Sha, u64)> = BTreeMap::new();
    for f in snapshot.files.iter().filter(|f| !contents.contains_key(&f.sha256)) {
        missing.insert(f.sha256.to_string(), (f.sha256.clone(), f.size));
    }
    if !missing.is_empty() {
        let all: u64 = missing.values().map(|m| m.1).sum();
        let mb = |n: u64| format!("{:.1}", n as f64 / 1e6);
        let text = |n: u64| if all < 1_000_000 { format!("reading {} files", missing.len()) } else { format!("reading {} files, {} of {} MB", missing.len(), mb(n), mb(all)) };
        say(text(0));
        let wanted: Vec<Sha> = missing.values().map(|m| m.0.clone()).collect();
        contents.extend(client.fetch(&place.project, &wanted, |n| say(text(n)))?);
    }
    tree_of(snapshot, &contents, known).map_err(Trouble::Answer)
}

fn tree_of(s: Snapshot, contents: &HashMap<Sha, Content>, known: &Tree) -> Result<Tree, String> {
    let now = SystemTime::now();
    let mut files = BTreeMap::new();
    for e in s.files {
        let content = contents.get(&e.sha256).ok_or("a content is missing")?;
        if content.len() as u64 != e.size {
            return Err(format!("{} has another size than the list says", e.path));
        }
        let f = file_of(&e, content.clone(), known.files.get(&e.path), now);
        files.insert(e.path, f);
    }
    Ok(Tree { people: s.people, seq: s.seq, ..Tree::new(files, s.folders.into_iter().collect()) })
}

// The time stays as long as the content does: else every reading would look like a change.
fn file_of(e: &FileEntry, content: Content, old: Option<&File>, now: SystemTime) -> File {
    let since = old.filter(|o| o.sha == e.sha256).map_or(now, |o| o.since);
    File { entry: Some((e.id.clone(), e.rev)), kind: e.kind, sha: e.sha256.clone(), executable: e.executable, content, since }
}

impl Inner {
    fn work(&self, tasks: Receiver<Task>) {
        for t in tasks {
            match t {
                Task::Change => self.send_change(),
                Task::Refresh(reply) => {
                    self.say(Some("reading the file list".into()));
                    let before = self.state.lock().unwrap().confirmed.clone();
                    let r = self.reload(reply.is_some());
                    match (reply, r) {
                        (Some(to), r) => {
                            let _ = to.send(r);
                        }
                        (None, Ok(t)) => {
                            let live = self.state.lock().unwrap().live.clone();
                            let same = |p: &String, f: &File| before.files.get(p).is_some_and(|o| o.sha == f.sha) || f.entry.as_ref().is_some_and(|e| live.contains_key(&e.0)) && before.files.contains_key(p);
                            let changed = t.files.iter().filter(|(p, f)| !same(p, f)).count() + before.files.keys().filter(|p| !t.files.contains_key(*p)).count();
                            self.tell(Event::Refreshed(changed));
                        }
                        (None, Err(e)) => self.tell(Event::Refused { title: "Not read again".into(), text: format!("{e}."), back: None }),
                    }
                }
                Task::Follow => {
                    if self.reload(true).is_err() {
                        // a little later once more
                        self.state.lock().unwrap().news.due = Some(Instant::now() + 5 * follow_gap());
                    }
                }
                Task::Version(reply) => {
                    self.say(Some("making a version".into()));
                    let _ = reply.send(self.client.version(&self.place).map(|(v, new)| (v.number, new)));
                }
                Task::SaveProject { path, text, base, reply } => {
                    self.say(Some("saving the project file".into()));
                    let mut r = self.client.save_project(&self.place, &path, &text, base).map(|_| ());
                    // read again: another text may be there now, also when it was refused
                    if let Err(e) = self.reload(false) {
                        r = r.and(Err(e));
                    } else if r.as_ref().is_err_and(Trouble::is_lost) && self.state.lock().unwrap().confirmed.project_file().is_some_and(|(_, f)| *f.content == *text.as_bytes()) {
                        r = Ok(());
                    }
                    self.state.lock().unwrap().saving -= 1;
                    let _ = reply.send(r);
                }
            }
            self.state.lock().unwrap().doing = None;
            self.ctx.request_repaint();
        }
    }

    fn say(&self, text: Option<String>) {
        self.state.lock().unwrap().doing = text;
        self.ctx.request_repaint();
    }

    fn tell(&self, e: Event) {
        self.state.lock().unwrap().events.push(e);
    }

    // What the server has now becomes `confirmed`; the changes on their way stay on top of it.
    // `tell`: the window hears of it when files are others now, and always of those with another path.
    fn reload(&self, tell: bool) -> Result<Arc<Tree>, Trouble> {
        let known = self.state.lock().unwrap().shown.clone();
        let t = Arc::new(read(&self.client, &self.place, &known, &|t| self.say(Some(t)))?);
        self.confirm(t.clone());
        // others may have renamed files, or changed some
        let mut s = self.state.lock().unwrap();
        let paths: HashMap<&Uuid, &String> = s.shown.files.iter().filter_map(|(p, f)| Some((&f.entry.as_ref()?.0, p))).collect();
        let moved = known.files.iter().filter_map(|(p, f)| paths.get(&f.entry.as_ref()?.0).filter(|n| **n != p).map(|n| (self.root.join(p), self.root.join(n)))).collect::<Vec<_>>();
        let same = || known.files.len() == s.shown.files.len() && known.folders == s.shown.folders && known.files.iter().zip(&s.shown.files).all(|(a, b)| a.0 == b.0 && a.1.sha == b.1.sha);
        if !moved.is_empty() || tell && !same() {
            s.events.push(Event::Followed { moved });
        }
        drop(s);
        Ok(t)
    }

    fn confirm(&self, t: Arc<Tree>) {
        let mut s = self.state.lock().unwrap();
        // the open texts are newer here
        let t = s.with_live(t, SystemTime::now());
        s.confirmed = t.clone();
        let mut shown = t;
        for op in &s.pending {
            // one that no longer fits: the server will say so
            if let Ok(t) = shown.with(op) {
                shown = Arc::new(t);
            }
        }
        s.shown = shown;
    }

    fn send_change(&self) {
        let (op, tree) = {
            let s = self.state.lock().unwrap();
            let Some(op) = s.pending.front() else { return };
            (op.clone(), s.confirmed.clone())
        };
        self.say(Some(op.doing()));
        let r = self.carry_out(&op, &tree);
        self.state.lock().unwrap().pending.pop_front();
        let e = match r {
            Ok(t) => return self.confirm(Arc::new(t)),
            Err(e) => e,
        };
        // the list here is old, or nobody knows whether it happened: look
        let look = e.is_lost() || matches!(e.code(), "path_taken" | "changed" | "conflict" | "not_found" | "contents_missing");
        let mut text = format!("{e}.");
        if look {
            match self.reload(false) {
                Ok(t) if e.is_lost() && t.has(&op) => return,
                Ok(_) => {}
                Err(_) if e.is_lost() => text += " Nobody knows whether the server has done it: look again when it can be reached.",
                Err(_) => {}
            }
        }
        // without it
        let t = self.state.lock().unwrap().confirmed.clone();
        self.confirm(t);
        let back = if let Op::Rename { from, to } = &op { Some((self.root.join(to), self.root.join(from))) } else { None };
        self.tell(Event::Refused { title: op.refused(), text, back });
    }

    // The tree the server has then.
    fn carry_out(&self, op: &Op, tree: &Tree) -> Result<Tree, Trouble> {
        let (c, at) = (&self.client, &self.place);
        // a content on its own changes nothing: it can be sent again
        let store = |sha: &Sha, content: &Content| {
            c.store(&at.project, &[(sha.clone(), content.clone())], |_| ()).map_err(|e| if let Trouble::Connection { text, .. } = e { Trouble::Connection { text, sent: false } } else { e })
        };
        let entry = match op {
            Op::Create { path, content, executable } if content.is_empty() => Some(c.create_file(at, path, None, *executable)?),
            Op::Create { path, content, executable } => {
                let sha = Sha::of(content);
                store(&sha, content)?;
                Some(c.create_file(at, path, Some(&sha), *executable)?)
            }
            Op::Replace { path, content, base } => {
                let sha = Sha::of(content);
                let (id, rev) = tree.files.get(path).and_then(|f| f.entry.clone()).ok_or(Trouble::Here("the file is not there any more".into()))?;
                store(&sha, content)?;
                Some(c.replace(at, &id, &sha, base.unwrap_or(rev))?)
            }
            Op::Folder { path } => c.create_folder(at, path).map(|_| None)?,
            Op::Rename { from, to } => c.rename(at, from, to).map(|_| None)?,
            Op::Delete { path } => c.delete(at, path).map(|_| None)?,
        };
        let mut t = match tree.with(op) {
            Ok(t) => t,
            // it did what this program thought it could not
            Err(_) => return read(c, at, tree, &|t| self.say(Some(t))),
        };
        if let Some(e) = entry {
            match t.files.get(&e.path).cloned() {
                Some(f) if f.sha == e.sha256 => {
                    t.files.insert(e.path.clone(), file_of(&e, f.content.clone(), Some(&f), f.since));
                }
                // the server changed the content, such as its line ends
                _ => return read(c, at, &t, &|t| self.say(Some(t))),
            }
        }
        Ok(t)
    }

    // What the window shows.
    fn view(&self) -> Arc<Tree> {
        let s = self.state.lock().unwrap();
        match &s.built {
            Some(b) if s.held => b.clone(),
            _ => s.shown.clone(),
        }
    }

    // None: outside the project's folder.
    fn rel(&self, p: &Path) -> Option<String> {
        let r = p.strip_prefix(&self.root).ok()?;
        let mut out = String::new();
        for c in r.components() {
            let std::path::Component::Normal(n) = c else { return None };
            if !out.is_empty() {
                out.push('/');
            }
            out += n.to_str()?;
        }
        Some(out)
    }

    // The compiler's own files are on this PC, and so is what the build made: those can be looked at.
    fn on_disk(&self, p: &Path) -> bool {
        match self.rel(p) {
            None => !p.starts_with(&self.root),
            Some(r) => r.split_once('/').is_some_and(|(top, _)| names::is_build_folder(top)),
        }
    }

    fn content(&self, p: &Path) -> Result<Content, String> {
        self.rel(p).and_then(|r| self.view().files.get(&r).map(|f| f.content.clone())).ok_or("it is not in the project any more".into())
    }
}

const READ_ONLY: &str = "it is not a file of the project on the server";

impl Store for Remote {
    fn read(&self, p: &Path) -> Result<Vec<u8>, String> {
        if self.inner.on_disk(p) {
            return Workspace::default().read(p);
        }
        Ok(self.inner.content(p)?.to_vec())
    }

    fn read_start(&self, p: &Path, max: u64) -> Result<Vec<u8>, String> {
        if self.inner.on_disk(p) {
            return Workspace::default().read_start(p, max);
        }
        let c = self.inner.content(p)?;
        Ok(c[..c.len().min(max as usize)].to_vec())
    }

    fn stamp(&self, p: &Path) -> Option<Stamp> {
        if self.inner.on_disk(p) {
            return Workspace::default().stamp(p);
        }
        let (r, t) = (self.inner.rel(p)?, self.inner.view());
        match t.files.get(&r) {
            Some(f) => Some(Stamp { modified: f.since, mark: f.sha.mark() }),
            None => t.inside.get(&r).map(|i| Stamp { modified: SystemTime::UNIX_EPOCH, mark: i.len() as u64 }),
        }
    }

    fn kind(&self, p: &Path) -> Option<Kind> {
        if self.inner.on_disk(p) {
            return Workspace::default().kind(p);
        }
        let (r, t) = (self.inner.rel(p)?, self.inner.view());
        if t.files.contains_key(&r) { Some(Kind::File) } else { t.is_folder(&r).then_some(Kind::Folder) }
    }

    fn list(&self, dir: &Path) -> Result<Vec<Entry>, String> {
        if self.inner.on_disk(dir) {
            return Workspace::default().list(dir);
        }
        let t = self.inner.view();
        let all = self.inner.rel(dir).and_then(|r| t.inside.get(&r)).ok_or("it is not in the project any more")?;
        Ok(all.iter().map(|p| Entry { path: self.inner.root.join(p), kind: if t.is_folder(p) { Kind::Folder } else { Kind::File } }).collect())
    }

    fn canonical(&self, p: &Path) -> Result<PathBuf, String> {
        if self.kind(p).is_some() { Ok(p.to_path_buf()) } else { Err("it is not in the project".into()) }
    }

    fn write(&self, p: &Path, bytes: &[u8]) -> Result<(), String> {
        if self.inner.on_disk(p) {
            return Err(READ_ONLY.into());
        }
        self.put(p, bytes.to_vec(), false)
    }

    fn create(&self, p: &Path, folder: bool) -> Result<(), String> {
        let path = self.mine(p)?;
        self.change(if folder { Op::Folder { path } } else { Op::Create { path, content: Content::from(&b""[..]), executable: false } })
    }

    fn create_folders(&self, dir: &Path) -> Result<(), String> {
        if self.is_folder(dir) { Ok(()) } else { self.create(dir, true) }
    }

    fn rename(&self, from: &Path, to: &Path) -> Result<(), String> {
        self.change(Op::Rename { from: self.mine(from)?, to: self.mine(to)? })
    }

    fn trash(&self, p: &Path) -> Result<(), String> {
        self.change(Op::Delete { path: self.mine(p)? })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::fake::error;
    use crate::remote::team::Team;
    use serde_json::json;
    use std::time::{Duration, Instant};

    const ROOT: &str = "/no/such/folder/motor";
    const FILES: [(&str, &str); 4] = [("t.mpsde", "name = \"t\"\n"), ("main.c", "int main;\n"), ("src/a.c", "a\n"), ("data.bin", "\0one")];

    fn open(t: &Team) -> Box<Remote> {
        let c = Client::new(&t.server());
        let project = c.me().unwrap().projects.remove(0);
        let branch = Branch::main(&project.main);
        match Remote::open(c, Goal { server: t.server(), project, branch, me: "ana".into() }, ROOT.into(), egui::Context::default(), |_| ()).unwrap() {
            Opened::Project(r) => r,
            Opened::Empty => panic!("empty"),
        }
    }

    fn at(p: &str) -> PathBuf {
        Path::new(ROOT).join(p)
    }

    // Until the server has answered all changes.
    fn settle(r: &Remote) {
        let start = Instant::now();
        while r.has_unsent() || r.doing().is_some() {
            assert!(start.elapsed() < Duration::from_secs(20), "{:?}", r.doing());
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn names(r: &Remote, dir: &str) -> Vec<String> {
        let mut all: Vec<String> = r.list(&at(dir)).unwrap().iter().map(|e| e.path.strip_prefix(ROOT).unwrap().display().to_string()).collect();
        all.sort();
        all
    }

    #[test]
    fn a_project_is_read_into_memory_under_the_path_of_its_folder() {
        let t = Team::new("maintainer", &FILES);
        t.state().folders.push("docs/empty".into());
        let r = open(&t);
        assert_eq!(names(&r, ""), ["data.bin", "docs", "main.c", "src", "t.mpsde"]);
        assert_eq!((names(&r, "docs"), names(&r, "docs/empty"), names(&r, "src")), (vec!["docs/empty".into()], vec![], vec!["src/a.c".into()]));
        assert_eq!((r.read(&at("src/a.c")).unwrap(), r.read_start(&at("main.c"), 3).unwrap()), (b"a\n".to_vec(), b"int".to_vec()));
        assert_eq!((r.kind(&at("src")), r.kind(&at("src/a.c")), r.kind(&at("src/b.c"))), (Some(Kind::Folder), Some(Kind::File), None));
        // the path stands for nothing on the disk, and no way leads out of it to there
        assert!(!Path::new(ROOT).exists() && r.read(&at("../../../../etc/hosts")).is_err() && r.kind(&at("src/../main.c")).is_none());
        // reading again changes no time of a file that is the same
        let (a, b) = (r.stamp(&at("main.c")), r.stamp(&at("src/a.c")));
        t.state().put("src/a.c", b"b\n");
        r.snapshot().recv().unwrap().unwrap();
        assert_eq!(r.stamp(&at("main.c")), a);
        assert!(r.stamp(&at("src/a.c")) != b && r.read(&at("src/a.c")).unwrap() == b"b\n");
        // only the new content was fetched
        assert_eq!(t.fake.asked.lock().unwrap().iter().filter(|a| a.path.ends_with("contents/fetch")).count(), 2);
    }

    #[test]
    fn changes_show_at_once_and_reach_the_server_in_order() {
        let t = Team::new("maintainer", &FILES);
        let r = open(&t);
        t.state().slow = Duration::from_millis(60);
        r.create(&at("lib"), true).unwrap();
        r.create(&at("lib/new.c"), false).unwrap();
        r.rename(&at("src"), &at("lib/src")).unwrap();
        r.write(&at("data.bin"), b"\0two").unwrap();
        r.write(&at("lib/x.bin"), b"\0x").unwrap();
        r.trash(&at("main.c")).unwrap();
        // nobody waited, and all is seen
        assert!(r.has_unsent());
        assert_eq!((names(&r, ""), names(&r, "lib")), (vec!["data.bin".into(), "lib".into(), "t.mpsde".into()], vec!["lib/new.c".into(), "lib/src".into(), "lib/x.bin".into()]));
        assert_eq!(r.read(&at("data.bin")).unwrap(), b"\0two");
        settle(&r);
        assert_eq!(r.events(), []);
        assert_eq!(t.state().paths(), ["data.bin", "lib/new.c", "lib/src/a.c", "lib/x.bin", "t.mpsde"]);
        assert_eq!(t.state().text("data.bin").unwrap(), "\0two");
        // what cannot be is said at once, without the server
        let n = t.fake.asked.lock().unwrap().len();
        for (r, want) in [
            (r.create(&at("LIB/new.C"), false), "clashes"),
            (r.create(&at("lib/new.c"), false), "already"),
            (r.create(&at(".git"), true), "dot"),
            (r.create(&at("build/x.c"), false), "build folders"),
            (r.create(&at("other.mpsde"), false), "one .mpsde"),
            (r.trash(&at("t.mpsde")), "one .mpsde"),
            (r.trash(&at("")), "not in the project's folder"),
            (r.rename(&at("lib"), &at("lib/src/lib")), "itself"),
            (r.write(&at("lib/new.c"), b"text"), "live editing"),
            (r.write(Path::new("/etc/hosts"), b"x"), "not a file of the project"),
            (r.write(&at("big.bin"), &vec![0; 20 * 1024 * 1024 + 1]), "20 MB"),
        ] {
            assert!(r.as_ref().is_err_and(|e| e.contains(want)), "{want}: {r:?}");
        }
        assert_eq!(t.fake.asked.lock().unwrap().len(), n);
    }

    #[test]
    fn a_refused_change_is_taken_back_and_said() {
        let t = Team::new("maintainer", &FILES);
        let r = open(&t);
        // somebody else was faster, and this window has not seen it
        t.state().put("new.c", b"theirs");
        r.create(&at("new.c"), false).unwrap();
        r.create(&at("mine.c"), false).unwrap();
        settle(&r);
        let e = r.events();
        assert!(matches!(&e[..], [Event::Refused { title, back: None, .. }] if title == "new.c was not made"), "{e:?}");
        assert_eq!(r.read(&at("new.c")).unwrap(), b"theirs");
        assert!(r.is_file(&at("mine.c")));
        // another content of a binary file: theirs stays
        t.state().put("data.bin", b"\0theirs");
        r.write(&at("data.bin"), b"\0mine").unwrap();
        settle(&r);
        assert!(matches!(&r.events()[..], [Event::Refused { .. }]));
        assert_eq!((r.read(&at("data.bin")).unwrap(), t.state().text("data.bin").unwrap()), (b"\0theirs".to_vec(), "\0theirs".into()));
        // a rename that is taken back says from where to where, for the open file and breakpoints
        t.state().instead.push(("move".into(), error(409, "limit_reached", json!({}))));
        r.rename(&at("src"), &at("lib")).unwrap();
        settle(&r);
        assert!(matches!(&r.events()[..], [Event::Refused { back: Some((a, b)), .. }] if (a, b) == (&at("lib"), &at("src"))));
        assert!(r.is_file(&at("src/a.c")) && !r.is_folder(&at("lib")));
    }

    #[test]
    fn after_a_lost_answer_it_looks_before_it_says_anything() {
        let t = Team::new("maintainer", &FILES);
        let r = open(&t);
        t.state().lose.extend(["files".into(), "move".into(), "delete".into(), "content".into()]);
        r.create(&at("new.c"), false).unwrap();
        r.rename(&at("src"), &at("lib")).unwrap();
        r.trash(&at("main.c")).unwrap();
        r.write(&at("data.bin"), b"\0two").unwrap();
        settle(&r);
        // all four were done
        assert_eq!(r.events(), []);
        assert_eq!((names(&r, ""), t.state().paths()), (vec!["data.bin".into(), "lib".into(), "new.c".into(), "t.mpsde".into()], vec!["data.bin", "lib/a.c", "new.c", "t.mpsde"]));
        // and this one was not
        t.state().instead.push(("delete".into(), b"HTTP/1.1 503 X\r\nContent-Length: 0\r\n\r\n".to_vec()));
        r.trash(&at("new.c")).unwrap();
        settle(&r);
        assert!(matches!(&r.events()[..], [Event::Refused { .. }]) && r.is_file(&at("new.c")));
        assert_eq!(t.fake.asked.lock().unwrap().iter().filter(|a| a.path.ends_with("delete")).count(), 2, "nothing is sent twice");
    }

    #[test]
    fn a_contributor_changes_nothing_and_a_maintainer_not_the_project_file() {
        let t = Team::new("contributor", &FILES);
        let r = open(&t);
        assert!(r.create(&at("new.c"), false).unwrap_err().contains("contributor") && r.trash(&at("main.c")).is_err() && r.no_settings().is_some() && r.no_typing().is_some());
        let t = Team::new("maintainer", &FILES);
        let r = open(&t);
        assert!(r.no_changes().is_none() && r.no_settings().is_some());
        assert_eq!(r.save_project("name = \"x\"\n".into(), 1).recv().unwrap().unwrap_err().code(), "mpsde_admin_only");
        let t = Team::new("admin", &FILES);
        let r = open(&t);
        r.save_project("name = \"x\"\n".into(), 1).recv().unwrap().unwrap();
        assert_eq!(r.project_file().unwrap(), (at("t.mpsde"), "name = \"x\"\n".into(), 2));
        assert_eq!(r.save_project("name = \"y\"\n".into(), 1).recv().unwrap().unwrap_err().code(), "changed");
        t.state().lose.push("mpsde".into());
        r.save_project("name = \"z\"\n".into(), 2).recv().unwrap().unwrap();
    }

    #[test]
    fn the_view_stays_on_what_was_built_as_long_as_it_is_held() {
        let t = Team::new("maintainer", &FILES);
        let r = open(&t);
        let tree = r.snapshot().recv().unwrap().unwrap();
        r.set_built(&tree);
        assert!(!r.hold(true));
        t.state().put("main.c", b"newer\n");
        r.snapshot().recv().unwrap().unwrap();
        assert_eq!(r.read(&at("main.c")).unwrap(), b"int main;\n");
        assert!(r.hold(false));
        assert_eq!(r.read(&at("main.c")).unwrap(), b"newer\n");
    }

    // What the live connection says is read once, and not again when it was in the last reading.
    #[test]
    fn only_news_is_read_again() {
        let t = Team::new("maintainer", &FILES);
        t.state().put("dos.c", b"a\r\nb\r\n");
        let r = open(&t);
        let seq = t.state().host.seq;
        let tree = r.snapshot().recv().unwrap().unwrap();
        r.set_built(&tree);
        let change = |id: &str| serde_json::from_value::<Change>(json!({ "op": "add", "file": { "id": id, "path": "x.c", "kind": "text", "rev": 1, "sha256": null } })).unwrap();
        let other = "00000077-0000-4000-8000-000000000000";
        // a file that is gone again by now
        r.heard(seq, vec![change(other)]);
        r.follow();
        assert!(r.state().news.last.is_none(), "nothing is read for it");
        r.heard(seq + 1, vec![change(other)]);
        r.follow();
        assert!(r.state().news.last.is_some());
        // the server was set back: its numbers are lower now, and count all the same
        let r = open(&t);
        r.heard_all(seq - 1, Vec::new());
        assert_eq!(r.state().confirmed.seq, 0);
        // the text of a file with \r\n has only \n where it is typed in
        let r = open(&t);
        r.set_built(&tree);
        let id = r.text(&at("dos.c")).unwrap();
        assert_eq!((r.is_built(&id, "a\nb\n"), r.is_built(&id, "a\nb\nc")), (Some(true), Some(false)));
        r.set_live([(&id, "a\nc\n", true)].into_iter());
        assert_eq!(r.read(&at("dos.c")).unwrap(), b"a\r\nc\r\n");
    }

    #[test]
    fn closing_still_sends_what_was_changed() {
        let t = Team::new("maintainer", &FILES);
        let r = open(&t);
        t.state().slow = Duration::from_millis(100);
        r.create(&at("new.c"), false).unwrap();
        r.trash(&at("main.c")).unwrap();
        drop(r);
        let start = Instant::now();
        while t.state().paths() != ["data.bin", "new.c", "src/a.c", "t.mpsde"] {
            assert!(start.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}
