// A locked project: a copy of a branch that one person works on alone, in the project's folder in
// /tmp like a local project, until it is published as a branch of its own or deleted.
//
// A restart can empty /tmp, and what cleans it up may take single files. So everything needed to go
// on is in MPSDE's settings folder too, in locks/<id of the lock>, until the server has confirmed that
// the lock is published or deleted: note.json says what the lock is and what the branch's files were,
// changes.json which files are others now, and contents/ has those files, by their SHA-256.

use crate::project::{Config, Paths};
use crate::remote::api::{BRANCH_FILES, Content, FILE_SIZE, Manifest, Place, Project, Role, Sha, Uuid};
use crate::remote::branches::{Branch, Conflict, Kind, Lock, Publish};
use crate::remote::client::{Client, Trouble};
use crate::remote::servers::{Address, Commands, Server};
use crate::remote::session::Coder;
use crate::remote::store::Goal;
use crate::remote::work::Work;
use crate::remote::{names, session, upload};
use crate::settings::write_whole;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::{File, FileTimes};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

// How long a change is in /tmp alone at the most, unless the folder is a huge one.
const PAUSE: Duration = if cfg!(test) { Duration::from_millis(50) } else { Duration::from_secs(2) };
// What cleans up /tmp looks for files nobody has used for days.
const USED: Duration = Duration::from_secs(6 * 3600);

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct Is {
    pub sha: Sha,
    pub executable: bool,
}

// A place of a merge that nobody has decided yet, or that somebody has.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct Open {
    pub conflict: Conflict,
    // a file on one side where the other one has a folder: the files of that folder
    #[serde(default)]
    inside: BTreeMap<String, Is>,
    pub picked: Option<Pick>,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug)]
pub enum Pick {
    Ours,
    Theirs,
    // the file is as it is now
    Mine,
}

impl Open {
    // All that a person can take.
    fn contents(&self) -> impl Iterator<Item = &Sha> {
        [&self.conflict.ours, &self.conflict.theirs].into_iter().flatten().map(|s| &s.sha256).chain(self.inside.values().map(|f| &f.sha))
    }

    // A text with marks is to be decided until they are gone, or somebody says that they belong there.
    pub fn is_left(&self, marked: &[String]) -> bool {
        match self.picked {
            Some(Pick::Mine) => false,
            _ if self.conflict.marked.is_some() => marked.contains(&self.conflict.path),
            p => p.is_none(),
        }
    }
}

// What the lock is. It changes only when the person decides something.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct Note {
    pub address: Address,
    pub project: Project,
    pub me: String,
    pub lock: Lock,
    // the others whose code is in it
    pub coders: Vec<Coder>,
    // the name of the folder in /tmp/mpsde-<uid>
    folder: String,
    // the branch's files when it was locked
    base: BTreeMap<String, Is>,
    folders: Vec<String>,
    // files that were renamed here: the name each has now, and the one it had in the branch
    #[serde(default)]
    renamed: BTreeMap<String, String>,
    // for a merge: the name of the branch that is merged into the locked one, and what is to be solved
    pub merges: Option<String>,
    pub conflicts: Vec<Open>,
    // it was on its way to the server like this, and nobody knows whether it got there
    publishing: Option<Publishing>,
    // it did, and files were changed here after that
    pub published: Option<String>,
    // and that branch was deleted since
    #[serde(default)]
    pub gone: bool,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
struct Publishing {
    what: Changes,
    // all that was changed then: some of it may have been left out on purpose
    all: Changes,
    #[serde(default)]
    into_branch: bool,
}

// What is another one than in the branch.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug, Default)]
pub struct Changes {
    pub files: BTreeMap<String, Is>,
    pub deleted: BTreeSet<String>,
    // empty ones
    #[serde(default)]
    pub folders: BTreeSet<String>,
    #[serde(default)]
    pub deleted_folders: BTreeSet<String>,
}

impl Note {
    // Was this file in the branch?
    pub fn had(&self, path: &str) -> bool {
        self.base.contains_key(path)
    }
}

impl Changes {
    pub fn count(&self) -> usize {
        self.files.len() + self.deleted.len() + self.folders.len() + self.deleted_folders.len()
    }
}

// The folder as it was a moment ago.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct Look {
    pub changes: Changes,
    // new files that a build makes: they are not published unless the person wants it
    pub products: BTreeMap<String, Is>,
    // what cannot be published, and why
    pub problems: Vec<String>,
    // what is left out without asking
    pub notes: Vec<String>,
    // texts with the marks of a merge in them
    pub marked: Vec<String>,
}

fn named(p: &Path, e: impl std::fmt::Display) -> String {
    format!("{}: {e}", p.display())
}

fn read<T: DeserializeOwned>(p: &Path) -> Result<T, String> {
    serde_json::from_slice(&std::fs::read(p).map_err(|e| named(p, e))?).map_err(|e| named(p, e))
}

fn write<T: Serialize>(p: &Path, t: &T) -> Result<(), String> {
    write_whole(p, &serde_json::to_vec(t).map_err(|e| named(p, e))?, 0o600, true).map_err(|e| named(p, e))
}

// ---- its place in the settings folder

// The window that has the lock open holds the file beside its folder; the system lets go of it when
// MPSDE ends in any way.
struct Kept {
    dir: PathBuf,
    held: File,
}

impl Drop for Kept {
    fn drop(&mut self) {
        // closing it is not enough: a program that is just being started can have it open too
        let _ = self.held.unlock();
    }
}

impl Kept {
    // None: a window has it.
    fn take(locks: &Path, id: &Uuid) -> Result<Option<Kept>, String> {
        let path = locks.join(format!("{id}.lock"));
        std::fs::create_dir_all(locks).map_err(|e| named(locks, e))?;
        let held = File::options().create(true).truncate(false).write(true).open(&path).map_err(|e| named(&path, e))?;
        match held.try_lock() {
            Ok(()) => Ok(Some(Kept { dir: locks.join(id.to_string()), held })),
            Err(std::fs::TryLockError::WouldBlock) => Ok(None),
            Err(std::fs::TryLockError::Error(e)) => Err(named(&path, e)),
        }
    }

    fn content(&self, sha: &Sha) -> PathBuf {
        self.dir.join("contents").join(sha.to_string())
    }

    // First the contents, then the list that names them, then what no list names any more goes.
    fn keep(&self, now: &Changes, from: &HashMap<Sha, PathBuf>) -> Result<(), String> {
        for sha in now.files.values().map(|f| &f.sha) {
            let to = self.content(sha);
            if to.exists() {
                continue;
            }
            let Some(p) = from.get(sha) else { return Err(format!("{sha} is not there")) };
            let bytes = std::fs::read(p).map_err(|e| named(p, e))?;
            // it was changed again meanwhile: the next look takes it
            if Sha::of(&bytes) != *sha {
                return Err(named(p, "it is just being changed"));
            }
            write_whole(&to, &bytes, 0o600, true).map_err(|e| named(&to, e))?;
        }
        write(&self.dir.join("changes.json"), now)?;
        let named: BTreeSet<String> = now.files.values().map(|f| f.sha.to_string()).collect();
        for e in std::fs::read_dir(self.dir.join("contents")).into_iter().flatten().flatten() {
            if !named.contains(&*e.file_name().to_string_lossy()) {
                let _ = std::fs::remove_file(e.path());
            }
        }
        Ok(())
    }

    // The server has confirmed that it is published or deleted.
    fn delete(&self) {
        // without its note it is no lock any more
        let _ = std::fs::remove_file(self.dir.join("note.json"));
        let _ = std::fs::remove_dir_all(&self.dir);
        let _ = std::fs::remove_file(self.dir.with_extension("lock"));
    }
}

// A lock that is kept on this PC.
#[derive(Clone)]
pub struct Found {
    pub note: Note,
    // how many files are others than in the branch
    pub changed: usize,
    // no window has it open
    pub free: bool,
}

// `locks`: the folder for them in the settings folder. The newest first.
pub fn all(locks: &Path) -> Vec<Found> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(locks).into_iter().flatten().flatten() {
        let Ok(id) = Uuid::try_from(e.file_name().to_string_lossy().into_owned()) else { continue };
        let Ok(note) = read::<Note>(&e.path().join("note.json")) else { continue };
        let changed = read::<Changes>(&e.path().join("changes.json")).map_or(0, |c| c.count());
        out.push(Found { note, changed, free: matches!(Kept::take(locks, &id), Ok(Some(_))) });
    }
    out.sort_by_key(|f| std::cmp::Reverse(f.note.lock.created_at.seconds()));
    out
}

// The lock and its files on this PC, when no window has it open.
pub fn delete(note: &Note, tmp: &Path, locks: &Path) -> Result<(), String> {
    let kept = Kept::take(locks, &note.lock.id)?.ok_or("another window has this lock open")?;
    Work::for_lock(tmp, &note.folder, &note.lock.id)?.finish();
    kept.delete();
    Ok(())
}

// ---- the folder

// What compilers and make leave beside the sources.
fn is_product(path: &str) -> bool {
    let end = path.rsplit('/').next().and_then(|n| n.rsplit_once('.')).map_or(String::new(), |(_, e)| e.to_lowercase());
    matches!(end.as_str(), "o" | "d" | "p1" | "elf" | "hex" | "map" | "lst" | "cof" | "cmf" | "sym" | "sdb" | "obj" | "su" | "i" | "pre")
}

fn has_marks(bytes: &[u8]) -> bool {
    let starts = |m: &[u8]| bytes.starts_with(m) || bytes.windows(m.len() + 1).any(|w| w[0] == b'\n' && w[1..] == *m);
    starts(b"<<<<<<< ") && starts(b">>>>>>> ")
}

// What is known of the files that have not changed since the last look.
#[derive(Default)]
struct Seen(HashMap<PathBuf, (u64, SystemTime, u64, Sha, bool)>);

impl Seen {
    fn of(&mut self, p: &Path) -> Result<(Sha, bool), String> {
        let m = p.metadata().map_err(|e| named(p, e))?;
        let looks = (m.len(), m.modified().map_err(|e| named(p, e))?, std::os::unix::fs::MetadataExt::ino(&m));
        // one that was written just now may be written again without looking different
        let fresh = looks.1.elapsed().is_ok_and(|e| e < Duration::from_secs(2));
        if let Some(s) = self.0.get(p).filter(|s| (s.0, s.1, s.2) == looks && !fresh) {
            return Ok((s.3.clone(), s.4));
        }
        let bytes = std::fs::read(p).map_err(|e| named(p, e))?;
        let (sha, marks) = (Sha::of(&bytes), has_marks(&bytes));
        self.0.insert(p.into(), (looks.0, looks.1, looks.2, sha.clone(), marks));
        Ok((sha, marks))
    }
}

// The folder beside what the branch had, and where each content is. `admin`: may change the .mpsde
// file.
fn look(dir: &Path, note: &Note, admin: bool, seen: &mut Seen) -> Result<(Look, HashMap<Sha, PathBuf>), String> {
    let plan = upload::walk(dir);
    let there = |p: &String| plan.files.iter().any(|f| f.path == *p);
    // nobody deletes this one here: something cleans up the folder, and the rest may be gone too
    if !dir.is_dir() || note.base.keys().any(|p| names::is_project_name(p) && !there(p)) {
        return Err(format!("something deleted files in {}. Close the project and continue the lock: that brings them back", dir.display()));
    }
    let mut out = Look { problems: plan.problems.clone(), ..Default::default() };
    let mut from = HashMap::new();
    for f in &plan.files {
        let (sha, marks) = seen.of(&f.from)?;
        let is = Is { sha: sha.clone(), executable: f.executable };
        let old = note.base.get(&f.path);
        if old == Some(&is) {
            continue;
        }
        if names::is_project_name(&f.path) {
            if !admin {
                out.notes.push(format!("{} is another one here, and that is not published: only admins of the project change it.", f.path));
                continue;
            }
            if let Err(e) = std::fs::read_to_string(&f.from).map_err(|e| e.to_string()).and_then(|t| names::check_project(&t)) {
                out.problems.push(format!("{}: {e}.", f.path));
            }
        }
        if old.is_none() && is_product(&f.path) {
            out.products.insert(f.path.clone(), is);
            continue;
        }
        if marks {
            out.marked.push(f.path.clone());
        }
        from.insert(sha, f.from.clone());
        out.changes.files.insert(f.path.clone(), is);
    }
    if admin && plan.files.iter().filter(|f| names::is_project_name(&f.path)).count() > 1 {
        out.problems.push("There is more than one .mpsde file. A project on a server has one: move the others away.".into());
    }
    out.changes.folders = plan.folders.iter().filter(|f| !note.folders.contains(f)).cloned().collect();
    // one that got a file is still there
    out.changes.deleted_folders = note.folders.iter().filter(|f| !dir.join(f).is_dir()).cloned().collect();
    let paths: BTreeSet<&String> = plan.files.iter().map(|f| &f.path).collect();
    // one that is there and cannot be read or sent is not deleted: the problems say what it is. But
    // on a Mac main.c is also there when it is Main.c now
    let keys: BTreeSet<String> = plan.files.iter().map(|f| names::key(&f.path)).collect();
    let gone = |p: &String| keys.contains(&names::key(p)) || dir.join(p).symlink_metadata().is_err_and(|e| matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory));
    out.changes.deleted = note.base.keys().filter(|p| !paths.contains(p) && gone(p)).cloned().collect();
    for (p, why) in plan.left_out.iter().filter(|(p, _)| note.base.contains_key(p)) {
        out.problems.push(format!("{p} is {why} now: a server cannot have it like that."));
    }
    Ok((out, from))
}

// Files that are used are not cleaned up. Their own time stays.
fn use_files(dir: &Path) {
    let now = FileTimes::new().set_accessed(SystemTime::now());
    let touch = |p: &Path| drop(File::open(p).and_then(|f| f.set_times(now)));
    let plan = upload::walk(dir);
    let folders: BTreeSet<&Path> = plan.files.iter().flat_map(|f| f.from.ancestors().skip(1).take_while(|p| p.starts_with(dir))).chain([dir]).collect();
    plan.files.iter().map(|f| f.from.as_path()).chain(folders).for_each(touch);
    plan.folders.iter().for_each(|f| touch(&dir.join(f)));
    if let Some(n) = dir.file_name() {
        touch(&dir.with_file_name(format!("{}.lock", n.to_string_lossy())));
    }
}

type Looked = Result<Look, String>;

// Looks at the folder all the time, on a thread of its own, and keeps what changed.
struct Keeper {
    ask: Option<Sender<Sender<Looked>>>,
    last: Arc<Mutex<Result<Vec<String>, String>>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Keeper {
    fn start(kept: Arc<Kept>, work: Arc<Work>, note: Note) -> Keeper {
        let (ask, asked) = channel::<Sender<Looked>>();
        let last = Arc::new(Mutex::new(Ok(note.conflicts.iter().filter(|c| c.conflict.marked.is_some()).map(|c| c.conflict.path.clone()).collect())));
        let out = last.clone();
        let thread = std::thread::spawn(move || {
            let mut seen = Seen::default();
            let mut have: Option<Changes> = None;
            let mut used: Option<Instant> = None;
            let mut took = Duration::ZERO;
            // deleted at the last look, but not kept yet
            let mut gone = BTreeSet::new();
            loop {
                let (reply, over) = match asked.recv_timeout(if have.is_none() { Duration::ZERO } else { PAUSE.max(took * 10) }) {
                    Ok(r) => (Some(r), false),
                    Err(RecvTimeoutError::Timeout) => (None, false),
                    Err(RecvTimeoutError::Disconnected) => (None, true),
                };
                if work.is_over() {
                    return;
                }
                let start = Instant::now();
                if used.is_none_or(|u| u.elapsed() > USED) {
                    use_files(&work.dir);
                    used = Some(Instant::now());
                }
                let r = look(&work.dir, &note, note.project.role == Role::Admin, &mut seen).and_then(|(l, from)| {
                    // when something deletes the whole folder, single files are missing for a moment
                    // before that can be seen: such files must not be taken for deleted ones
                    let missing: BTreeSet<String> = l.changes.deleted.union(&l.changes.deleted_folders).cloned().collect();
                    let new = missing.iter().any(|p| !have.as_ref().is_some_and(|h| h.deleted.contains(p) || h.deleted_folders.contains(p)) && !gone.contains(p));
                    gone = missing;
                    if new && have.is_some() && reply.is_none() && !over {
                        return Ok(l);
                    }
                    if have.as_ref() != Some(&l.changes) {
                        kept.keep(&l.changes, &from)?;
                        have = Some(l.changes.clone());
                    }
                    Ok(l)
                });
                took = start.elapsed();
                *out.lock().unwrap() = r.as_ref().map(|l| l.marked.clone()).map_err(|e| e.clone());
                if let Some(to) = reply {
                    let _ = to.send(r);
                }
                if over {
                    return;
                }
            }
        });
        Keeper { ask: Some(ask), last, thread: Some(thread) }
    }
}

impl Drop for Keeper {
    // After one last look.
    fn drop(&mut self) {
        self.ask = None;
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

// ---- the lock that is open in a window

pub struct Held {
    pub note: Note,
    pub server: Server,
    // software breakpoints turned on by somebody who may not change the .mpsde file
    pub software: bool,
    // what the window has to ask about before it is built, and whether that is a clean build
    pub ask: Option<(Commands, bool)>,
    pub work: Arc<Work>,
    keeper: Keeper,
    kept: Arc<Kept>,
}

// Contents that are here already.
pub type Known = HashMap<Sha, Content>;

fn fetch(client: &Client, project: &Uuid, wanted: impl Iterator<Item = Sha>, known: &Known, say: &dyn Fn(String)) -> Result<Known, Trouble> {
    let mut out = Known::new();
    let mut missing = Vec::new();
    for s in wanted {
        match known.get(&s) {
            Some(c) => drop(out.insert(s, c.clone())),
            None => missing.push(s),
        }
    }
    if !missing.is_empty() {
        say(format!("reading {} files", missing.len()));
        out.extend(client.fetch(project, &missing, |_| ())?);
    }
    Ok(out)
}

impl Held {
    // Lock the branch of `goal`. `merge`: to solve the merge of this version, of a branch with this
    // name, into it. Waits for the server: not for the window's thread.
    pub fn make(client: &Client, goal: &Goal, merge: Option<(&Uuid, &Branch)>, tmp: &Path, locks: &Path, known: &Known, say: &dyn Fn(String)) -> Result<Held, Trouble> {
        let at = Place { project: goal.project.id.clone(), branch: goal.branch.id.clone() };
        let id = Uuid::random();
        say("locking".into());
        let once = || client.lock(&at, &id, merge.map(|m| m.0));
        // the answer was lost: the same request gives the same lock. Lost again, it may be there
        let l = once().or_else(|e| if e.is_lost() { once() } else { Err(e) }).inspect_err(|e| {
            if e.is_lost() {
                let _ = client.forget_lock(&at.project, &id);
            }
        })?;
        // from here on nobody needs the lock if it is not finished
        let made = || -> Result<Held, Trouble> {
            let base: BTreeMap<String, Is> = l.files.files.iter().map(|f| (f.path.clone(), Is { sha: f.sha256.clone(), executable: f.executable })).collect();
            // the branch with what merges by itself, and the marks where it does not
            let mut now = base.clone();
            let mut conflicts = Vec::new();
            if let Some(m) = &l.merge {
                // where one side has a file and the other one a folder, nothing changes before
                // somebody has decided which it is
                let folder = |p: &str| m.conflicts.iter().position(|c| c.kind == Kind::Folder && p.strip_prefix(&c.path).is_some_and(|r| r.starts_with('/')));
                for f in m.merged.iter().filter(|f| folder(&f.path).is_none()) {
                    match &f.sha256 {
                        Some(sha) => drop(now.insert(f.path.clone(), Is { sha: sha.clone(), executable: f.executable.unwrap_or(false) })),
                        None => drop(now.remove(&f.path)),
                    }
                }
                for c in &m.conflicts {
                    if let Some(sha) = &c.marked {
                        let executable = now.get(&c.path).is_some_and(|f| f.executable);
                        now.insert(c.path.clone(), Is { sha: sha.clone(), executable });
                    }
                    conflicts.push(Open { conflict: c.clone(), inside: BTreeMap::new(), picked: None });
                }
                let new = m.merged.iter().filter_map(|f| Some((&f.path, Is { sha: f.sha256.clone()?, executable: f.executable.unwrap_or(false) })));
                let old = base.iter().map(|(p, f)| (p, f.clone()));
                for (p, f, ours) in new.map(|(p, f)| (p, f, false)).chain(old.map(|(p, f)| (p, f, true))) {
                    if let Some(i) = folder(p).filter(|i| conflicts[*i].conflict.ours.is_none() == ours) {
                        conflicts[i].inside.insert(p.clone(), f);
                    }
                }
            }
            let theirs = conflicts.iter().flat_map(Open::contents).cloned().collect::<Vec<_>>();
            let contents = fetch(client, &at.project, now.values().map(|f| f.sha.clone()).chain(theirs).collect::<BTreeSet<_>>().into_iter(), known, say)?;
            // the code that is built then is also the one of the branch that is merged. Asked for after
            // the lock is made, so nobody whose code is in it is missing
            let mut coders = Vec::new();
            for b in [Some(&goal.branch), merge.map(|m| m.1)].into_iter().flatten().filter(|b| !b.main) {
                let people = match client.snapshot(&Place { project: at.project.clone(), branch: b.id.clone() }) {
                    Ok(s) => s.people,
                    // deleted a moment ago: its author is known
                    Err(e) if e.code() == "not_found" => Vec::new(),
                    Err(e) => return Err(e),
                };
                coders.extend(session::coders(b, &goal.me, &people));
            }
            let note = Note {
                address: goal.server.address.clone(),
                project: goal.project.clone(),
                me: goal.me.clone(),
                coders,
                folder: format!("{}-{}-lock-{}", goal.server.address.host, goal.project.slug, &id.to_string()[..8]),
                lock: l.lock.clone(),
                base,
                folders: l.files.folders.clone(),
                renamed: BTreeMap::new(),
                merges: merge.map(|m| m.1.name.clone()),
                conflicts,
                publishing: None,
                published: None,
                gone: false,
            };
            say("writing the files".into());
            Held::write(note, goal.server.clone(), &now, &contents, tmp, locks).map_err(Trouble::Here)
        };
        made().inspect_err(|_| {
            let _ = client.forget_lock(&at.project, &id);
            let _ = std::fs::remove_dir_all(locks.join(id.to_string()));
            let _ = std::fs::remove_file(locks.join(format!("{id}.lock")));
        })
    }

    // First what is needed to go on after a crash, then the folder.
    fn write(note: Note, server: Server, now: &BTreeMap<String, Is>, contents: &Known, tmp: &Path, locks: &Path) -> Result<Held, String> {
        let kept = Kept::take(locks, &note.lock.id)?.ok_or("another window has this lock")?;
        let mut changes = Changes { deleted: note.base.keys().filter(|p| !now.contains_key(*p)).cloned().collect(), ..Default::default() };
        changes.files = now.iter().filter(|(p, f)| note.base.get(*p) != Some(f)).map(|(p, f)| (p.clone(), f.clone())).collect();
        // the sides of a conflict, for when one of them is picked after a restart
        for sha in changes.files.values().map(|f| &f.sha) {
            let to = kept.content(sha);
            write_whole(&to, contents.get(sha).ok_or("a content is missing")?, 0o600, true).map_err(|e| named(&to, e))?;
        }
        for sha in note.conflicts.iter().flat_map(Open::contents) {
            let to = kept.dir.join("sides").join(sha.to_string());
            write_whole(&to, contents.get(sha).ok_or("a content is missing")?, 0o600, true).map_err(|e| named(&to, e))?;
        }
        write(&kept.dir.join("changes.json"), &changes)?;
        write(&kept.dir.join("note.json"), &note)?;
        let work = Work::for_lock(tmp, &note.folder, &note.lock.id)?;
        work.put(now.iter().filter_map(|(p, f)| Some((p.as_str(), &**contents.get(&f.sha)?, f.executable))), &note.folders).inspect_err(|_| work.finish())?;
        Ok(Held::of(note, server, work, kept))
    }

    fn of(note: Note, server: Server, work: Work, kept: Kept) -> Held {
        let (work, kept) = (Arc::new(work), Arc::new(kept));
        let keeper = Keeper::start(kept.clone(), work.clone(), note.clone());
        Held { note, server, software: false, ask: None, work, keeper, kept }
    }

    // Go on with a lock that is kept on this PC. What is in its folder is the newest; what is not
    // there any more comes from the settings folder and the server.
    pub fn go_on(client: &Client, server: Server, id: &Uuid, tmp: &Path, locks: &Path, say: &dyn Fn(String)) -> Result<Held, Trouble> {
        let here = Trouble::Here;
        // a window that shows the list of locks has it for a moment, and a build that is just ending too
        let mut kept = Kept::take(locks, id).map_err(here)?;
        for _ in 0..20 {
            if kept.is_none() {
                std::thread::sleep(Duration::from_millis(50));
                kept = Kept::take(locks, id).map_err(here)?;
            }
        }
        let kept = kept.ok_or_else(|| here("Another MPSDE window has this lock open".into()))?;
        let note: Note = read(&kept.dir.join("note.json")).map_err(here)?;
        let changes: Changes = read(&kept.dir.join("changes.json")).map_err(here)?;
        let work = Work::for_lock(tmp, &note.folder, id).map_err(here)?;
        let there: BTreeSet<String> = upload::walk(&work.dir).files.into_iter().map(|f| f.path).collect();
        let mut missing: BTreeMap<&String, &Is> = note.base.iter().filter(|(p, _)| !changes.deleted.contains(*p)).collect();
        missing.extend(&changes.files);
        missing.retain(|p, _| !there.contains(*p));
        let folders: Vec<String> = note.folders.iter().filter(|f| !changes.deleted_folders.contains(*f)).chain(&changes.folders).filter(|f| !work.dir.join(f).is_dir()).cloned().collect();
        if !missing.is_empty() || !folders.is_empty() {
            let mut known = Known::new();
            for f in missing.values() {
                if let Ok(b) = std::fs::read(kept.content(&f.sha))
                    && Sha::of(&b) == f.sha
                {
                    known.insert(f.sha.clone(), b.into());
                }
            }
            let wanted: BTreeSet<Sha> = missing.values().map(|f| f.sha.clone()).collect();
            let contents = fetch(client, &note.project.id, wanted.into_iter(), &known, say)?;
            say("writing the files".into());
            work.put(missing.iter().filter_map(|(p, f)| Some((p.as_str(), &**contents.get(&f.sha)?, f.executable))), &folders).map_err(here)?;
        }
        Ok(Held::of(note, server, work, kept))
    }

    // The .mpsde file of the folder, for this PC.
    pub fn config(&self) -> Result<Config, String> {
        let dir = &self.work.dir;
        let path = upload::walk(dir).files.into_iter().find(|f| names::is_project_name(&f.path)).map(|f| f.from).ok_or("the project has no .mpsde file")?;
        let text = std::fs::read_to_string(&path).map_err(|e| named(&path, e))?;
        self.config_of(&path, &text)
    }

    pub fn config_of(&self, path: &Path, text: &str) -> Result<Config, String> {
        let mut cfg = session::config(&self.server, &self.note.project.slug, path, text)?;
        cfg.software_breakpoints |= self.software;
        Ok(cfg)
    }

    pub fn approved(&self, c: &Commands) -> bool {
        session::approved(&self.server, &self.note.project.id, &self.note.coders, c)
    }

    pub fn no_settings(&self) -> Option<&'static str> {
        (self.note.project.role != Role::Admin).then_some("Only admins of the project change its .mpsde file")
    }

    // Why what is changed now is not kept in the settings folder.
    pub fn not_kept(&self) -> Option<String> {
        self.keeper.last.lock().unwrap().clone().err()
    }

    // Texts that had the marks of a merge in them a moment ago.
    pub fn marked(&self) -> Vec<String> {
        self.keeper.last.lock().unwrap().clone().unwrap_or_default()
    }

    // The folder as it is now, and that is kept.
    pub fn look(&self) -> Receiver<Looked> {
        let (tx, rx) = channel();
        if let Some(a) = &self.keeper.ask {
            let _ = a.send(tx);
        }
        rx
    }

    fn write_note(&self) -> Result<(), String> {
        write(&self.kept.dir.join("note.json"), &self.note)
    }

    // Take one side of a conflict, or say that the file is right as it is.
    pub fn pick(&mut self, i: usize, pick: Pick) -> Result<(), String> {
        if pick != Pick::Mine {
            self.take_side(i, pick)?;
        }
        self.note.conflicts[i].picked = Some(pick);
        self.write_note()
    }

    fn take_side(&mut self, i: usize, pick: Pick) -> Result<(), String> {
        let Open { conflict: c, inside, .. } = self.note.conflicts[i].clone();
        let (side, other) = if pick == Pick::Ours { (&c.ours, &c.theirs) } else { (&c.theirs, &c.ours) };
        let folder = c.kind == Kind::Folder;
        let mut new: Vec<(&str, &Sha, bool)> = side.iter().map(|s| (s.path.as_str(), &s.sha256, s.executable)).collect();
        if folder && side.is_none() {
            new.extend(inside.iter().map(|(p, f)| (p.as_str(), &f.sha, f.executable)));
        }
        // what goes: the file of the other side, under the name it has there, or the folder's files
        let mut old: BTreeSet<&str> = other.iter().map(|s| s.path.as_str()).chain(c.marked.is_some().then_some(c.path.as_str())).collect();
        if folder && side.is_some() {
            old.extend(inside.keys().map(String::as_str));
        }
        let ours = c.ours.as_ref().map(|s| s.path.as_str());
        // the name may be that of quite another file in the locked branch
        old.retain(|p| !new.iter().any(|n| n.0 == *p) && (ours == Some(*p) || inside.contains_key(*p) || !self.note.base.contains_key(*p)));

        let mut contents = Vec::new();
        for (p, sha, executable) in new {
            names::check(p, false)?;
            let from = self.kept.dir.join("sides").join(sha.to_string());
            contents.push((p, std::fs::read(&from).map_err(|e| named(&from, e))?, executable));
        }
        let at = self.work.dir.join(&c.path);
        if folder && side.is_some() && at.is_dir() {
            let mine = |p: &String| !inside.contains_key(p) && !is_product(p);
            if let Some(f) = upload::walk(&at).files.iter().map(|f| format!("{}/{}", c.path, f.path)).find(mine) {
                return Err(format!("{f} would be lost: move it away first"));
            }
            std::fs::remove_dir_all(&at).map_err(|e| named(&at, e))?;
        }
        for p in old {
            names::check(p, false)?;
            let p = self.work.dir.join(p);
            // the folder itself, when its side is taken already
            if p.symlink_metadata().is_ok_and(|m| !m.is_dir()) {
                std::fs::remove_file(&p).map_err(|e| named(&p, e))?;
            }
        }
        self.work.put(contents.iter().map(|(p, b, executable)| (*p, &**b, *executable)), &[])?;
        // the other branch renamed it: it is the same file still
        if let (Some(a), Some(b)) = (&c.ours, &c.theirs)
            && a.path != b.path
        {
            self.note.renamed.remove(&b.path);
            if pick == Pick::Theirs {
                self.note.renamed.insert(b.path.clone(), a.path.clone());
            }
        }
        Ok(())
    }

    // A file or folder was renamed or moved in MPSDE: at the server it stays the same file then.
    pub fn renamed(&mut self, from: &Path, to: &Path) -> Result<(), String> {
        let dir = self.work.dir.clone();
        let of = |p: &Path| p.strip_prefix(&dir).ok().map(|p| names::nfc(&p.to_string_lossy()));
        let (Some(from), Some(to)) = (of(from), of(to)) else { return Ok(()) };
        let moved = |p: &str| p.strip_prefix(from.as_str()).filter(|r| r.is_empty() || r.starts_with('/')).map(|r| format!("{to}{r}"));
        let (mut going, mut now): (BTreeMap<_, _>, BTreeMap<_, _>) = std::mem::take(&mut self.note.renamed).into_iter().partition(|(p, _)| moved(p).is_some());
        now.retain(|p, _| dir.join(p).is_file());
        for p in self.note.base.keys().filter(|p| moved(p).is_some()) {
            // what has this name now can be another file, whose own first name is known already
            if !going.contains_key(p) && !going.values().chain(now.values()).any(|o| o == p) {
                going.insert(p.clone(), p.clone());
            }
        }
        for (p, first) in going {
            if let Some(p) = moved(&p).filter(|p| *p != first && dir.join(p).is_file()) {
                now.insert(p, first);
            }
        }
        self.note.renamed = now;
        self.write_note()
    }

    // Conflicts that nobody has decided.
    pub fn undecided(&self, marked: &[String]) -> usize {
        self.note.conflicts.iter().filter(|c| c.is_left(marked)).count()
    }

    pub fn goal(&self) -> Goal {
        let mut branch = Branch::main(&self.note.lock.branch_id);
        (branch.main, branch.name) = (self.note.lock.branch_id == self.note.project.main, self.note.lock.branch.clone());
        Goal { server: self.server.clone(), project: self.note.project.clone(), branch, me: self.note.me.clone() }
    }

    // For the thread that publishes it. From now on nobody knows how far it got, until `published` or
    // `not_published`.
    // `all`: the changes it was chosen from. `into_branch`: a merge is finished in the locked branch.
    pub fn publishing(&mut self, what: &Changes, all: &Changes, into_branch: bool) -> Result<Sending, String> {
        let before = self.note.publishing.replace(Publishing { what: what.clone(), all: all.clone(), into_branch });
        self.write_note()?;
        let other = before.is_some_and(|b| b.what != *what);
        let renamed = self.note.renamed.iter().filter(|(p, first)| !self.note.had(p) && what.deleted.contains(*first)).map(|(p, o)| (p.clone(), o.clone())).collect();
        Ok(Sending { project: self.note.project.id.clone(), lock: self.note.lock.clone(), what: what.clone(), renamed, into_branch, dir: self.work.dir.clone(), kept: self.kept.clone(), other })
    }

    // May this person finish the merge in the locked branch, with these changes?
    pub fn may_merge(&self, what: &Changes) -> bool {
        let role = self.note.project.role;
        let mpsde = what.files.keys().chain(&what.deleted).any(|p| names::is_project_name(p));
        self.note.merges.is_some() && (role != Role::Contributor || self.note.lock.branch_id != self.note.project.main) && (role == Role::Admin || !mpsde)
    }

    // It was published, and the branch deleted before anybody here heard of it.
    pub fn branch_gone(&mut self) {
        (self.note.published, self.note.gone, self.note.publishing) = (Some(self.note.lock.name.clone()), true, None);
        let _ = self.write_note();
    }

    pub fn not_published(&mut self) {
        self.note.publishing = None;
        // else it only looks again the next time
        let _ = self.write_note();
    }

    // The server has it. True: exactly what is here, so the copy is of no use any more. `there`: the
    // branch's files, when it may have been published with other ones than those sent last.
    pub fn published(&mut self, as_what: &str, now: &Looked, there: Option<&BTreeMap<String, Sha>>) -> bool {
        let same = now.as_ref().is_ok_and(|n| match there {
            None => self.note.publishing.as_ref().is_some_and(|p| n.changes == p.all),
            Some(t) => {
                let mut here: BTreeMap<&String, &Sha> = self.note.base.iter().filter(|(p, _)| !n.changes.deleted.contains(*p)).map(|(p, f)| (p, &f.sha)).collect();
                here.extend(n.changes.files.iter().map(|(p, f)| (p, &f.sha)));
                here.iter().all(|(p, s)| t.get(*p) == Some(*s)) && t.iter().all(|(p, s)| here.contains_key(p) || n.products.get(p).is_some_and(|f| f.sha == *s))
            }
        });
        if same {
            self.finish();
        } else {
            self.note.published = Some(as_what.into());
            self.note.publishing = None;
            let _ = self.write_note();
        }
        same
    }

    #[cfg(test)]
    pub fn was_publishing(&self) -> bool {
        self.note.publishing.is_some()
    }

    // The folder and the kept files go, with the last one who uses them.
    pub fn finish(&self) {
        self.work.finish();
        self.kept.delete();
    }
}

// Everything the thread needs that publishes a lock.
pub struct Sending {
    project: Uuid,
    lock: Lock,
    what: Changes,
    // files that were renamed, and their names in the locked branch
    renamed: BTreeMap<String, String>,
    into_branch: bool,
    dir: PathBuf,
    kept: Arc<Kept>,
    // it was tried before with other files, and that may have worked
    other: bool,
}

pub enum Sent {
    // the branch it is now, or the locked one with the merge in it
    Yes(Box<Branch>),
    // it was that already, and has these files
    Before(Box<Branch>, BTreeMap<String, Sha>),
    // it was that already, and somebody has deleted it
    Gone,
    // nothing happened at the server: it can be tried again
    No(Trouble),
    // nobody knows
    Perhaps(String),
}

impl Sending {
    pub fn send(&self, client: &Client, say: &dyn Fn(String)) -> Sent {
        let what = match self.upload(client, say) {
            Ok(w) => w,
            Err(e) => return Sent::No(e),
        };
        say(if self.into_branch { "the server merges it" } else { "the server makes the branch" }.into());
        let once = || client.publish(&self.project, &self.lock.id, &what);
        // the answer was lost: the same again changes nothing when it is done
        let done = once().or_else(|e| if e.is_lost() { once() } else { Err(e) });
        let no = |e: Trouble| format!("Nobody knows whether it is published: {e}. Your files stay here. Publish again is safe: it is published only once");
        match done {
            Ok((None, _)) => Sent::Gone,
            // from an earlier try, with what was changed then
            Ok((Some(b), false)) if self.other => match client.snapshot(&Place { project: self.project.clone(), branch: b.id.clone() }) {
                Ok(s) => Sent::Before(Box::new(b), s.files.into_iter().map(|f| (f.path, f.sha256)).collect()),
                Err(e) => Sent::Perhaps(no(e)),
            },
            Ok((Some(b), _)) => Sent::Yes(Box::new(b)),
            Err(e) if e.is_lost() => Sent::Perhaps(no(e)),
            // or the project is closed to this person for now, and the lock is there again later
            Err(e) if e.code() == "not_found" => Sent::No(Trouble::Here(format!("The server does not know the lock {} any more, or you cannot open the project just now. Your files stay here, in {}", self.lock.name, self.dir.display()))),
            Err(e) => Sent::No(e),
        }
    }

    fn upload(&self, client: &Client, say: &dyn Fn(String)) -> Result<Publish, Trouble> {
        if self.what.count() > BRANCH_FILES {
            return Err(Trouble::Here(format!("More than {BRANCH_FILES} files were changed")));
        }
        let mut contents: HashMap<Sha, Content> = HashMap::new();
        for (p, f) in &self.what.files {
            let from = self.kept.content(&f.sha);
            // what a build made is not kept
            let bytes = std::fs::read(&from).or_else(|_| std::fs::read(self.dir.join(p))).map_err(|e| Trouble::Here(format!("{p}: {e}")))?;
            if bytes.len() as u64 > FILE_SIZE || Sha::of(&bytes) != f.sha {
                return Err(Trouble::Here(format!("{p} was changed meanwhile: publish again")));
            }
            contents.insert(f.sha.clone(), bytes.into());
        }
        let contents: Vec<(Sha, Content)> = contents.into_iter().collect();
        say(format!("sending {} files", contents.len()));
        client.store(&self.project, &contents, |_| ())?;
        let list = |s: &BTreeSet<String>| s.iter().cloned().collect();
        Ok(Publish {
            files: self.what.files.iter().map(|(p, f)| (Manifest { path: p.clone(), sha256: f.sha.clone(), executable: f.executable }, self.renamed.get(p).cloned())).collect(),
            deleted: list(&self.what.deleted),
            folders: list(&self.what.folders),
            deleted_folders: list(&self.what.deleted_folders),
            into_branch: self.into_branch,
        })
    }
}

// What a conflict is, for the list of them.
pub fn describe(c: &Conflict, ours: &str, theirs: &str) -> String {
    let runs = |x: bool| if x { "can be run as a program" } else { "cannot be run" };
    match (c.kind, &c.ours, &c.theirs) {
        (Kind::Deleted, None, _) => format!("It was deleted in {ours}. The other side changed it."),
        (Kind::Deleted, _, None) => format!("It was deleted in {theirs}. The other side changed it."),
        (Kind::Folder, Some(_), None) => format!("It is a file in {ours} and a folder in {theirs}."),
        (Kind::Folder, None, Some(_)) => format!("It is a folder in {ours} and a file in {theirs}."),
        (Kind::Rename, Some(a), Some(b)) if a.path != b.path => format!("It is {} in {ours} and {} in {theirs}.", a.path, b.path),
        (Kind::Mode, Some(a), Some(b)) if a.executable != b.executable => format!("It {} in {ours}, and it {} in {theirs}.", runs(a.executable), runs(b.executable)),
        _ => c.message.clone(),
    }
}

// The paths of the tools of this PC are never written into the project.
pub fn without_paths(mut f: crate::project::ProjectFile) -> crate::project::ProjectFile {
    f.paths = Paths::default();
    f
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::team::{MAIN, Team, uuid};

    const FILES: [(&str, &str); 4] = [("motor.mpsde", "name = \"motor\"\n"), ("main.c", "one\n"), ("src/a.c", "two\n"), ("data.bin", "\0three")];

    // A settings folder and a /tmp of its own.
    struct Desk {
        t: Team,
        tmp: PathBuf,
        locks: PathBuf,
    }

    impl Drop for Desk {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(self.tmp.parent().unwrap());
        }
    }

    fn quiet(_: String) {}

    impl Desk {
        fn new(name: &str, role: &str) -> Desk {
            let d = std::env::temp_dir().canonicalize().unwrap().join(format!("mpsde-locks-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&d);
            std::fs::create_dir_all(d.join("tmp")).unwrap();
            Desk { t: Team::new(role, &FILES), tmp: d.join("tmp"), locks: d.join("locks") }
        }

        fn client(&self, who: &str) -> Client {
            Client::new(&self.t.server_of(who))
        }

        // As if there was no network.
        fn away(&self) -> Client {
            let mut s = self.t.server();
            s.address.port = 1;
            Client::new(&s)
        }

        fn goal(&self, who: &str) -> Goal {
            let project = self.client(who).me().unwrap().projects.remove(0);
            Goal { server: self.t.server_of(who), branch: Branch::main(&project.main), project, me: who.into() }
        }

        fn lock(&self, who: &str) -> Held {
            Held::make(&self.client(who), &self.goal(who), None, &self.tmp, &self.locks, &Known::new(), &quiet).unwrap()
        }

        fn go_on(&self, who: &str) -> Result<Held, Trouble> {
            let f = all(&self.locks).remove(0);
            Held::go_on(&self.client(who), self.t.server_of(who), &f.note.lock.id, &self.tmp, &self.locks, &quiet)
        }
    }

    fn now(h: &Held) -> Look {
        h.look().recv().unwrap().unwrap()
    }

    fn text(h: &Held, p: &str) -> String {
        std::fs::read_to_string(h.work.dir.join(p)).unwrap_or_else(|e| e.kind().to_string())
    }

    fn put(h: &Held, p: &str, t: &str) {
        let p = h.work.dir.join(p);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, t).unwrap();
    }

    fn changed(c: &Changes) -> (Vec<&str>, Vec<&str>) {
        (c.files.keys().map(|k| k.as_str()).collect(), c.deleted.iter().map(|k| k.as_str()).collect())
    }

    #[test]
    fn a_lock_is_a_copy_of_the_branch_and_knows_what_was_changed() {
        let d = Desk::new("copy", "contributor");
        let h = d.lock("ana");
        assert!(h.note.lock.name.starts_with("mpsde-lock/") && h.note.lock.name.ends_with("_ana"));
        assert_eq!((text(&h, "main.c").as_str(), text(&h, "src/a.c").as_str(), text(&h, "data.bin").as_str()), ("one\n", "two\n", "\0three"));
        assert_eq!(now(&h), Look::default());
        // main goes on without it
        d.t.state().put("main.c", b"others\n");
        put(&h, "main.c", "mine\n");
        put(&h, "src/new.c", "new\n");
        put(&h, "src/a.o", "made by a build");
        put(&h, "build/app.elf", "that too");
        std::fs::remove_file(h.work.dir.join("data.bin")).unwrap();
        let l = now(&h);
        assert_eq!(changed(&l.changes), (vec!["main.c", "src/new.c"], vec!["data.bin"]));
        assert_eq!(l.products.keys().collect::<Vec<_>>(), ["src/a.o"]);
        assert_eq!(l.problems, Vec::<String>::new());
        // back as it was is no change
        put(&h, "main.c", "one\n");
        assert_eq!(changed(&now(&h).changes), (vec!["src/new.c"], vec!["data.bin"]));
        // the .mpsde file is the admins'
        put(&h, "motor.mpsde", "name = \"other\"\n");
        std::fs::create_dir(h.work.dir.join("empty")).unwrap();
        let l = now(&h);
        assert!(l.problems.is_empty() && l.notes.len() == 1 && l.notes[0].contains("only admins"), "{l:?}");
        assert_eq!(l.changes.folders, BTreeSet::from(["empty".to_string()]));
        assert!(!l.changes.files.contains_key("motor.mpsde"));
        assert!(h.no_settings().is_some());
        // a name in other letters is the same file on a Mac, and another one on the server
        put(&h, "motor.mpsde", FILES[0].1);
        std::fs::rename(h.work.dir.join("main.c"), h.work.dir.join("Main.c")).unwrap();
        assert_eq!(changed(&now(&h).changes), (vec!["Main.c", "src/new.c"], vec!["data.bin", "main.c"]));
    }

    #[test]
    fn a_file_that_cannot_be_sent_is_a_problem_and_not_deleted() {
        let d = Desk::new("cannot", "admin");
        let h = d.lock("ana");
        let f = File::create(h.work.dir.join("data.bin")).unwrap();
        f.set_len(FILE_SIZE + 1).unwrap();
        std::fs::remove_file(h.work.dir.join("main.c")).unwrap();
        std::os::unix::fs::symlink("/etc/hosts", h.work.dir.join("main.c")).unwrap();
        let l = now(&h);
        assert_eq!(changed(&l.changes), (vec![], vec![]));
        assert!(l.problems.len() == 2 && l.problems[0].contains("data.bin has 20 MB") && l.problems[1].contains("main.c is a link"), "{:?}", l.problems);
    }

    #[test]
    fn closing_keeps_the_folder_and_nothing_that_tidies_up_takes_it() {
        let d = Desk::new("closing", "contributor");
        let h = d.lock("ana");
        let dir = h.work.dir.clone();
        put(&h, "main.c", "mine\n");
        assert!(!all(&d.locks)[0].free && d.go_on("ana").is_err(), "it is open in a window");
        drop(h);
        let f = all(&d.locks).remove(0);
        assert!(f.free && f.changed == 1, "the last look was after the last change");
        crate::remote::work::delete_left_over_in(&d.tmp);
        assert_eq!(std::fs::read_to_string(dir.join("main.c")).unwrap(), "mine\n");
        // the project opened live has a folder of its own
        let other = Work::open(&d.tmp, dir.file_name().unwrap().to_str().unwrap()).unwrap();
        assert_ne!(other.dir, dir);
        // changed with another program meanwhile, and the server cannot be reached
        std::fs::write(dir.join("src/a.c"), "in vi\n").unwrap();
        let id = all(&d.locks)[0].note.lock.id.clone();
        let h = Held::go_on(&d.away(), d.t.server_of("ana"), &id, &d.tmp, &d.locks, &quiet).unwrap();
        assert_eq!((h.work.dir.clone(), text(&h, "main.c").as_str(), text(&h, "src/a.c").as_str()), (dir, "mine\n", "in vi\n"));
        assert_eq!(changed(&now(&h).changes), (vec!["main.c", "src/a.c"], vec![]));
    }

    #[test]
    fn after_tmp_was_emptied_everything_is_there_again() {
        let d = Desk::new("reboot", "contributor");
        let h = d.lock("ana");
        put(&h, "main.c", "mine\n");
        put(&h, "src/new.c", "new\n");
        std::fs::remove_file(h.work.dir.join("data.bin")).unwrap();
        now(&h);
        drop(h);
        d.t.state().put("src/a.c", b"others\n");
        std::fs::remove_dir_all(&d.tmp).unwrap();
        std::fs::create_dir(&d.tmp).unwrap();
        let h = d.go_on("ana").unwrap();
        assert_eq!((text(&h, "main.c").as_str(), text(&h, "src/new.c").as_str(), text(&h, "src/a.c").as_str()), ("mine\n", "new\n", "two\n"), "as it was when it was locked");
        assert_eq!(changed(&now(&h).changes), (vec!["main.c", "src/new.c"], vec!["data.bin"]));
        // only some of the files were cleaned up, the lock file too
        let dir = h.work.dir.clone();
        drop(h);
        std::fs::remove_file(dir.join("main.c")).unwrap();
        std::fs::remove_file(dir.join("motor.mpsde")).unwrap();
        std::fs::remove_file(dir.with_file_name(format!("{}.lock", dir.file_name().unwrap().to_str().unwrap()))).unwrap();
        crate::remote::work::delete_left_over_in(&d.tmp);
        let h = d.go_on("ana").unwrap();
        assert_eq!((text(&h, "main.c").as_str(), text(&h, "motor.mpsde").as_str()), ("mine\n", FILES[0].1));
        assert_eq!(changed(&now(&h).changes), (vec!["main.c", "src/new.c"], vec!["data.bin"]));
    }

    #[test]
    fn a_folder_that_is_emptied_while_it_is_open_loses_nothing() {
        let d = Desk::new("emptied", "contributor");
        let h = d.lock("ana");
        put(&h, "main.c", "mine\n");
        now(&h);
        let dir = h.work.dir.clone();
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(h.look().recv().unwrap().unwrap_err().contains("something deleted files"));
        drop(h);
        let h = d.go_on("ana").unwrap();
        assert_eq!((text(&h, "main.c").as_str(), text(&h, "src/a.c").as_str()), ("mine\n", "two\n"));
    }

    #[test]
    fn a_lost_answer_gives_the_same_lock_and_none_is_left_behind() {
        let d = Desk::new("lost", "contributor");
        // one of before stays
        let first = d.lock("ana");
        let lose = || d.t.state().lose.push(format!("branches/{}/locks", uuid(MAIN)));
        lose();
        let second = d.lock("ana");
        assert_eq!(d.t.state().locks.len(), 2);
        assert_eq!(d.t.state().locks[1].id, second.note.lock.id.to_string());
        lose();
        lose();
        assert!(Held::make(&d.client("ana"), &d.goal("ana"), None, &d.tmp, &d.locks, &Known::new(), &quiet).is_err_and(|e| e.is_lost()));
        assert_eq!(d.t.state().locks.len(), 2);
        assert_eq!(all(&d.locks).len(), 2);
        drop((first, second));
    }

    #[test]
    fn publishing_makes_the_branch_once_whatever_happens_to_the_answer() {
        let d = Desk::new("publish", "contributor");
        for lost in [false, true] {
            let mut h = d.lock("ana");
            put(&h, "main.c", "mine\n");
            put(&h, "src/a.o", "wanted");
            std::fs::remove_file(h.work.dir.join("data.bin")).unwrap();
            let l = now(&h);
            let mut what = l.changes.clone();
            what.files.extend(l.products.clone());
            let s = h.publishing(&what, &l.changes, false).unwrap();
            if lost {
                d.t.state().lose.push("publish".into());
            }
            let before = d.t.state().twigs.len();
            let Sent::Yes(b) = s.send(&d.client("ana"), &quiet) else { panic!() };
            assert_eq!((b.name.as_str(), d.t.state().twigs.len()), (h.note.lock.name.as_str(), before + 1));
            let id = d.t.state().twigs.last().unwrap().id;
            let has = d.t.state().with(id, |s| (s.paths().join(" "), s.text("main.c").unwrap())).unwrap();
            assert_eq!(has, ("main.c motor.mpsde src/a.c src/a.o".into(), "mine\n".into()));
            let now = h.look().recv().unwrap();
            assert!(h.published(&b.name, &now, None));
            let dir = h.work.dir.clone();
            drop((h, s));
            assert!(!dir.exists() && all(&d.locks).is_empty());
        }
    }

    #[test]
    fn a_crash_while_publishing_is_sorted_out_the_next_time() {
        let d = Desk::new("crash", "contributor");
        let mut h = d.lock("ana");
        put(&h, "main.c", "mine\n");
        let l = now(&h);
        // it did not get there
        let s = h.publishing(&l.changes, &l.changes, false).unwrap();
        assert!(matches!(s.send(&d.away(), &quiet), Sent::No(_)));
        drop((h, s));
        let mut h = d.go_on("ana").unwrap();
        assert!(h.was_publishing());
        let s = h.publishing(&l.changes, &l.changes, false).unwrap();
        assert!(matches!(s.send(&d.client("ana"), &quiet), Sent::Yes(_)));
        // it did, and MPSDE ended before it knew; then something was changed here
        drop((h, s));
        let mut h = d.go_on("ana").unwrap();
        put(&h, "main.c", "later\n");
        let l = now(&h);
        let s = h.publishing(&l.changes, &l.changes, false).unwrap();
        let Sent::Before(b, there) = s.send(&d.client("ana"), &quiet) else { panic!() };
        assert_eq!(d.t.state().twigs.len(), 1);
        // the branch has the text of before: what was changed after that stays here
        assert!(!h.published(&b.name, &Ok(l), Some(&there)));
        assert_eq!((text(&h, "main.c").as_str(), h.note.published.as_deref()), ("later\n", Some(b.name.as_str())));
        drop((h, s));
        assert_eq!(all(&d.locks).len(), 1);
    }

    #[test]
    fn renamed_files_stay_the_same_ones_and_empty_folders_are_published() {
        let d = Desk::new("renamed", "contributor");
        d.t.state().folders = vec!["docs".into(), "old".into()];
        let ids = |s: &crate::remote::team::State| s.files.iter().map(|f| (f.path.clone(), f.id)).collect::<BTreeMap<_, _>>();
        let before = ids(&d.t.state());
        let mut h = d.lock("ana");
        let mut to = |a: &str, b: &str| {
            let (a, b) = (h.work.dir.join(a), h.work.dir.join(b));
            std::fs::rename(&a, &b).unwrap();
            h.renamed(&a, &b).unwrap();
        };
        // a whole folder, a file twice, and another one takes the name that is free then
        to("src", "lib");
        to("lib/a.c", "lib/b.c");
        to("main.c", "first.c");
        to("data.bin", "main.c");
        to("main.c", "last.bin");
        to("last.bin", "data.bin");
        assert_eq!(h.note.renamed, BTreeMap::from([("lib/b.c".to_string(), "src/a.c".to_string()), ("first.c".into(), "main.c".into())]));
        put(&h, "first.c", "changed too\n");
        put(&h, "docs/a.txt", "not empty any more\n");
        std::fs::remove_dir(h.work.dir.join("old")).unwrap();
        std::fs::create_dir(h.work.dir.join("new")).unwrap();
        // it is known after a restart too, with /tmp emptied
        let l = now(&h);
        assert_eq!((l.changes.folders.len(), l.changes.deleted_folders.len(), l.changes.count()), (1, 1, 7));
        drop(h);
        std::fs::remove_dir_all(&d.tmp).unwrap();
        std::fs::create_dir(&d.tmp).unwrap();
        let mut h = d.go_on("ana").unwrap();
        assert!(h.work.dir.join("new").is_dir() && !h.work.dir.join("old").exists());
        let l = now(&h);
        let s = h.publishing(&l.changes, &l.changes, false).unwrap();
        assert!(matches!(s.send(&d.client("ana"), &quiet), Sent::Yes(_)));
        let id = d.t.state().twigs[0].id;
        let (after, folders) = d.t.state().with(id, |s| (ids(s), s.folders.clone())).unwrap();
        assert_eq!((after["lib/b.c"], after["first.c"], after["data.bin"]), (before["src/a.c"], before["main.c"], before["data.bin"]));
        assert_eq!((after.len(), folders.last().map(String::as_str)), (5, Some("new")));
        assert!(!folders.contains(&"old".to_string()));
    }

    #[test]
    fn a_branch_that_was_published_and_deleted_keeps_the_files_here() {
        let d = Desk::new("gone", "contributor");
        let mut h = d.lock("ana");
        put(&h, "main.c", "mine\n");
        let l = now(&h);
        let s = h.publishing(&l.changes, &l.changes, false).unwrap();
        d.t.state().lose.extend(["publish".to_string(), "publish".into()]);
        assert!(matches!(s.send(&d.client("ana"), &quiet), Sent::Perhaps(e) if e.contains("Publish again is safe")));
        let id = d.t.state().twigs[0].id;
        d.t.state().delete_twig(id);
        assert!(matches!(s.send(&d.client("ana"), &quiet), Sent::Gone));
        h.branch_gone();
        assert_eq!((text(&h, "main.c").as_str(), h.note.gone), ("mine\n", true));
        drop((h, s));
        assert!(all(&d.locks)[0].note.gone);
    }

    // A conflict the simulated server does not make, with the contents of its sides.
    fn conflict(h: &mut Held, kind: Kind, path: &str, ours: Option<(&str, &str, bool)>, theirs: Option<(&str, &str, bool)>) -> usize {
        let side = |s: Option<(&str, &str, bool)>| {
            s.map(|(p, t, executable)| {
                let sha = Sha::of(t.as_bytes());
                write_whole(&h.kept.dir.join("sides").join(sha.to_string()), t.as_bytes(), 0o600, true).unwrap();
                crate::remote::branches::Whole { path: p.into(), sha256: sha, executable }
            })
        };
        let conflict = Conflict { path: path.into(), kind, message: "?".into(), ours: side(ours), theirs: side(theirs), marked: None };
        h.note.conflicts.push(Open { conflict, inside: BTreeMap::new(), picked: None });
        h.note.conflicts.len() - 1
    }

    #[test]
    fn one_side_of_a_renamed_file_or_of_its_mode_can_be_taken_and_the_other_one_after_it() {
        let d = Desk::new("sides", "maintainer");
        let mut h = d.lock("ana");
        let i = conflict(&mut h, Kind::Rename, "first.c", Some(("main.c", "one\n", false)), Some(("start.c", "theirs\n", false)));
        assert_eq!(describe(&h.note.conflicts[i].conflict, "main", "b"), "It is main.c in main and start.c in b.");
        h.pick(i, Pick::Theirs).unwrap();
        assert_eq!((text(&h, "start.c").as_str(), h.work.dir.join("main.c").exists()), ("theirs\n", false));
        assert_eq!(h.note.renamed["start.c"], "main.c");
        h.pick(i, Pick::Ours).unwrap();
        assert_eq!((text(&h, "main.c").as_str(), h.work.dir.join("start.c").exists()), ("one\n", false));
        assert_eq!(now(&h).changes, Changes::default());
        assert!(h.note.renamed.is_empty());
        let i = conflict(&mut h, Kind::Mode, "src/a.c", Some(("src/a.c", "two\n", false)), Some(("src/a.c", "two\n", true)));
        h.pick(i, Pick::Theirs).unwrap();
        assert!(now(&h).changes.files["src/a.c"].executable);
        h.pick(i, Pick::Ours).unwrap();
        assert_eq!(now(&h).changes, Changes::default());
        // their name for it is that of another file here: that one stays, and is not lost
        let i = conflict(&mut h, Kind::Rename, "main.c", Some(("main.c", "one\n", false)), Some(("src/a.c", "theirs\n", false)));
        h.pick(i, Pick::Ours).unwrap();
        assert_eq!((text(&h, "main.c").as_str(), text(&h, "src/a.c").as_str()), ("one\n", "two\n"));
    }

    #[test]
    fn a_file_against_a_folder_is_solved_by_either_side() {
        for ours_is_the_file in [true, false] {
            let d = Desk::new(if ours_is_the_file { "file-folder" } else { "folder-file" }, "maintainer");
            let one = {
                let mut s = d.t.state();
                let (file, folder) = (&[("lib", "file\n")][..], &[("lib/a.c", "a\n"), ("lib/deep/b.c", "b\n")][..]);
                let (here, there) = if ours_is_the_file { (file, folder) } else { (folder, file) };
                let one = s.publish_as("eva", there);
                here.iter().for_each(|(p, t)| s.put(p, t.as_bytes()));
                one
            };
            let c = d.client("ana");
            let goal = d.goal("ana");
            let hers = c.branches(&goal.project.id).unwrap().into_iter().find(|b| b.id.to_string() == uuid(one)).unwrap();
            let v = c.version(&Place { project: goal.project.id.clone(), branch: hers.id.clone() }).unwrap().0.id;
            let mut h = Held::make(&c, &goal, Some((&v, &hers)), &d.tmp, &d.locks, &Known::new(), &quiet).unwrap();
            let there = |h: &Held| (h.work.dir.join("lib").is_file(), text(h, "lib/a.c") == "a\n" && text(h, "lib/deep/b.c") == "b\n");
            assert_eq!((there(&h), h.undecided(&[])), ((ours_is_the_file, !ours_is_the_file), 1));
            h.pick(0, Pick::Theirs).unwrap();
            assert_eq!(there(&h), (!ours_is_the_file, ours_is_the_file));
            h.pick(0, Pick::Ours).unwrap();
            assert_eq!((there(&h), now(&h).changes), ((ours_is_the_file, !ours_is_the_file), Changes::default()));
            // a file of one's own in the folder is not deleted with it
            let (file, folder) = if ours_is_the_file { (Pick::Ours, Pick::Theirs) } else { (Pick::Theirs, Pick::Ours) };
            h.pick(0, folder).unwrap();
            put(&h, "lib/mine.c", "mine\n");
            assert!(h.pick(0, file).unwrap_err().contains("lib/mine.c would be lost"));
            assert_eq!((there(&h).1, text(&h, "lib/mine.c").as_str()), (true, "mine\n"));
        }
    }

    #[test]
    fn a_lock_the_server_does_not_know_any_more_keeps_the_files() {
        let d = Desk::new("unknown", "contributor");
        let mut h = d.lock("ana");
        put(&h, "main.c", "mine\n");
        d.t.state().locks.clear();
        let l = now(&h);
        let s = h.publishing(&l.changes, &l.changes, false).unwrap();
        assert!(matches!(s.send(&d.client("ana"), &quiet), Sent::No(e) if e.to_string().contains("does not know the lock")));
        assert_eq!(text(&h, "main.c"), "mine\n");
    }
}
