// A locked project: a copy of a branch that one person works on alone, in the project's folder in
// /tmp like a local project, until it is published as a branch of its own or deleted.
//
// A restart can empty /tmp, and what cleans it up may take single files. So everything needed to go
// on is in MPSDE's settings folder too, in locks/<id of the lock>, until the server has confirmed that
// the lock is published or deleted: note.json says what the lock is and what the branch's files were,
// changes.json which files are others now, and contents/ has those files, by their SHA-256.

use crate::project::{Config, Paths};
use crate::remote::api::{BRANCH_FILES, Content, FILE_SIZE, Manifest, Place, Project, Role, Sha, Uuid};
use crate::remote::branches::{Branch, Conflict, Kind, Lock};
use crate::remote::client::{Client, Trouble};
use crate::remote::servers::{Address, Commands, Server};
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
    pub picked: Option<Pick>,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug)]
pub enum Pick {
    Ours,
    Theirs,
    // the file is as it is now
    Mine,
}

// What the lock is. It changes only when the person decides something.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct Note {
    pub address: Address,
    pub project: Project,
    pub me: String,
    pub lock: Lock,
    // what a yes to its commands counts for (session.rs)
    approval: String,
    // whose code that is, when it is somebody else's
    pub author: Option<String>,
    // the name of the folder in /tmp/mpsde-<uid>
    folder: String,
    // the branch's files when it was locked
    base: BTreeMap<String, Is>,
    folders: Vec<String>,
    // for a merge: the name of the branch that is merged into the locked one, and what is to be solved
    pub merges: Option<String>,
    pub conflicts: Vec<Open>,
    // it was on its way to the server like this, and nobody knows whether it got there
    publishing: Option<Publishing>,
    // it did, and files were changed here after that
    pub published: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
struct Publishing {
    what: Changes,
    // all that was changed then: some of it may have been left out on purpose
    all: Changes,
}

// What is another one than in the branch.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug, Default)]
pub struct Changes {
    pub files: BTreeMap<String, Is>,
    pub deleted: BTreeSet<String>,
}

impl Note {
    // Was this file in the branch?
    pub fn had(&self, path: &str) -> bool {
        self.base.contains_key(path)
    }
}

impl Changes {
    pub fn count(&self) -> usize {
        self.files.len() + self.deleted.len()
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
    let empty = plan.folders.iter().filter(|f| !note.folders.contains(f) && !note.base.keys().any(|p| p.starts_with(&format!("{f}/")))).count();
    if empty > 0 {
        out.notes.push(if empty == 1 { "1 new empty folder is not published.".into() } else { format!("{empty} new empty folders are not published.") });
    }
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
                    let new = l.changes.deleted.iter().any(|p| !have.as_ref().is_some_and(|h| h.deleted.contains(p)) && !gone.contains(p));
                    gone.clone_from(&l.changes.deleted);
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
        let before: Vec<Uuid> = client.locks(&at.project)?.into_iter().map(|l| l.id).collect();
        say("locking".into());
        let l = match client.lock(&at, merge.map(|m| m.0)) {
            Ok(l) => l,
            Err(e) => {
                // the answer was lost, and with it all that is needed: one that was made is forgotten
                if e.is_lost() {
                    for l in client.locks(&at.project).unwrap_or_default().iter().filter(|l| l.branch_id == at.branch && !before.contains(&l.id)) {
                        let _ = client.forget_lock(&at.project, &l.id);
                    }
                }
                return Err(e);
            }
        };
        let id = l.lock.id.clone();
        // from here on nobody needs the lock if it is not finished
        let made = || -> Result<Held, Trouble> {
            let base: BTreeMap<String, Is> = l.files.files.iter().map(|f| (f.path.clone(), Is { sha: f.sha256.clone(), executable: f.executable })).collect();
            // the branch with what merges by itself, and the marks where it does not
            let mut now = base.clone();
            let mut conflicts = Vec::new();
            if let Some(m) = &l.merge {
                for f in &m.merged {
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
                    conflicts.push(Open { conflict: c.clone(), picked: None });
                }
            }
            let theirs = conflicts.iter().flat_map(|c| [c.conflict.ours.clone(), c.conflict.theirs.clone()]).flatten();
            let contents = fetch(client, &at.project, now.values().map(|f| f.sha.clone()).chain(theirs).collect::<BTreeSet<_>>().into_iter(), known, say)?;
            // the code that is built then is also the one of the branch that is merged
            let of = merge.map_or_else(|| goal.clone(), |(_, b)| Goal { branch: b.clone(), ..goal.clone() });
            let note = Note {
                address: goal.server.address.clone(),
                project: goal.project.clone(),
                me: goal.me.clone(),
                approval: of.approval(),
                author: of.branch.created_by.as_ref().filter(|p| p.username != goal.me).map(|p| p.display_name.clone()),
                folder: format!("{}-{}-lock-{}", goal.server.address.host, goal.project.slug, &id.to_string()[..8]),
                lock: l.lock.clone(),
                base,
                folders: l.files.folders.clone(),
                merges: merge.map(|m| m.1.name.clone()),
                conflicts,
                publishing: None,
                published: None,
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
        for sha in note.conflicts.iter().flat_map(|c| [&c.conflict.ours, &c.conflict.theirs]).flatten() {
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
        if !missing.is_empty() {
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
            work.put(missing.iter().filter_map(|(p, f)| Some((p.as_str(), &**contents.get(&f.sha)?, f.executable))), &note.folders).map_err(here)?;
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
        self.server.approved.get(&self.note.approval) == Some(c)
    }

    pub fn approval(&self) -> &str {
        &self.note.approval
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
        let c = self.note.conflicts[i].conflict.clone();
        let sha = match pick {
            Pick::Ours => c.ours.as_ref(),
            Pick::Theirs => c.theirs.as_ref(),
            Pick::Mine => None,
        };
        if pick != Pick::Mine {
            names::check(&c.path, false)?;
            match sha {
                Some(s) => {
                    let from = self.kept.dir.join("sides").join(s.to_string());
                    let bytes = std::fs::read(&from).map_err(|e| named(&from, e))?;
                    let executable = self.note.base.get(&c.path).is_some_and(|f| f.executable);
                    self.work.put([(c.path.as_str(), &*bytes, executable)].into_iter(), &[])?;
                }
                None => {
                    let p = self.work.dir.join(&c.path);
                    if p.symlink_metadata().is_ok() {
                        std::fs::remove_file(&p).map_err(|e| named(&p, e))?;
                    }
                }
            }
        }
        self.note.conflicts[i].picked = Some(pick);
        self.write_note()
    }

    // Conflicts that nobody has decided. A text with marks is one until they are gone.
    pub fn undecided(&self, marked: &[String]) -> usize {
        self.note.conflicts.iter().filter(|c| if c.conflict.marked.is_some() { marked.contains(&c.conflict.path) } else { c.picked.is_none() }).count()
    }

    pub fn goal(&self) -> Goal {
        let mut branch = Branch::main(&self.note.lock.branch_id);
        (branch.main, branch.name) = (self.note.lock.branch_id == self.note.project.main, self.note.lock.branch.clone());
        Goal { server: self.server.clone(), project: self.note.project.clone(), branch, me: self.note.me.clone() }
    }

    // For the thread that publishes it. From now on nobody knows how far it got, until `published` or
    // `not_published`.
    // `all`: the changes it was chosen from.
    pub fn publishing(&mut self, what: &Changes, all: &Changes) -> Result<Sending, String> {
        let before = self.note.publishing.replace(Publishing { what: what.clone(), all: all.clone() }).is_some();
        self.write_note()?;
        Ok(Sending { project: self.note.project.id.clone(), lock: self.note.lock.clone(), what: what.clone(), dir: self.work.dir.clone(), kept: self.kept.clone(), before })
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
    dir: PathBuf,
    kept: Arc<Kept>,
    // it was tried before, and that may have worked
    before: bool,
}

pub enum Sent {
    // the branch it is now
    Yes(Box<Branch>),
    // it was that already, and has these files
    Before(Box<Branch>, BTreeMap<String, Sha>),
    // nothing happened at the server: it can be tried again
    No(Trouble),
    // nobody knows
    Perhaps(String),
}

impl Sending {
    pub fn send(&self, client: &Client, say: &dyn Fn(String)) -> Sent {
        if self.before {
            say("asking the server whether it is published already".into());
            if let Some(s) = self.find(client) {
                return s;
            }
        }
        let files = match self.upload(client, say) {
            Ok(f) => f,
            Err(e) => return Sent::No(e),
        };
        say("the server makes the branch".into());
        let deleted: Vec<String> = self.what.deleted.iter().cloned().collect();
        match client.publish(&self.project, &self.lock.id, &files, &deleted) {
            Ok(b) => Sent::Yes(Box::new(b)),
            // the lock is not there: perhaps it was published from here a moment ago
            Err(e) if e.is_lost() || e.code() == "not_found" => {
                say("the answer was lost: asking the server whether it is published".into());
                self.find(client).unwrap_or(Sent::No(e))
            }
            Err(e) => Sent::No(e),
        }
    }

    // Is it a branch? None: it is a lock still.
    fn find(&self, client: &Client) -> Option<Sent> {
        self.is_there(client).unwrap_or_else(|e| Some(Sent::Perhaps(e)))
    }

    fn is_there(&self, client: &Client) -> Result<Option<Sent>, String> {
        let no = |e: Trouble| format!("Nobody knows whether the branch is published: {e}. Your files stay here, and MPSDE looks again when you publish the next time");
        if client.locks(&self.project).map_err(no)?.iter().any(|l| l.id == self.lock.id) {
            return Ok(None);
        }
        let all = client.branches(&self.project).map_err(no)?;
        match all.into_iter().find(|b| b.name == self.lock.name) {
            Some(b) => {
                let s = client.snapshot(&Place { project: self.project.clone(), branch: b.id.clone() }).map_err(no)?;
                Ok(Some(Sent::Before(Box::new(b), s.files.into_iter().map(|f| (f.path, f.sha256)).collect())))
            }
            None => Err(format!("The server has neither the lock {} nor a branch with this name. Your files stay here, in {}", self.lock.name, self.dir.display())),
        }
    }

    fn upload(&self, client: &Client, say: &dyn Fn(String)) -> Result<Vec<Manifest>, Trouble> {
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
        Ok(self.what.files.iter().map(|(p, f)| Manifest { path: p.clone(), sha256: f.sha.clone(), executable: f.executable }).collect())
    }
}

// What a conflict is, for the list of them.
pub fn describe(c: &Conflict, ours: &str, theirs: &str) -> String {
    let gone = |s: &Option<Sha>, b: &str| s.is_none().then(|| format!("It was deleted in {b}."));
    match c.kind {
        Kind::Deleted => gone(&c.ours, ours).or_else(|| gone(&c.theirs, theirs)).map(|g| format!("{g} The other side changed it.")).unwrap_or_else(|| c.message.clone()),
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
        assert!(l.problems.is_empty() && l.notes.len() == 2 && l.notes[0].contains("only admins") && l.notes[1].contains("1 new empty folder"), "{l:?}");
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
    fn a_lost_answer_leaves_no_lock_behind() {
        let d = Desk::new("lost", "contributor");
        // one of before stays
        let first = d.lock("ana");
        d.t.state().lose.push(format!("branches/{}/locks", uuid(MAIN)));
        assert!(Held::make(&d.client("ana"), &d.goal("ana"), None, &d.tmp, &d.locks, &Known::new(), &quiet).is_err_and(|e| e.is_lost()));
        assert_eq!(d.t.state().locks.len(), 1);
        assert_eq!(all(&d.locks).len(), 1);
        drop(first);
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
            let s = h.publishing(&what, &l.changes).unwrap();
            if lost {
                d.t.state().lose.push("publish".into());
            }
            let before = d.t.state().twigs.len();
            let (b, there) = match s.send(&d.client("ana"), &quiet) {
                Sent::Yes(b) if !lost => (b, None),
                Sent::Before(b, there) if lost => (b, Some(there)),
                _ => panic!(),
            };
            assert_eq!((b.name.as_str(), d.t.state().twigs.len()), (h.note.lock.name.as_str(), before + 1));
            let id = d.t.state().twigs.last().unwrap().id;
            let has = d.t.state().with(id, |s| (s.paths().join(" "), s.text("main.c").unwrap())).unwrap();
            assert_eq!(has, ("main.c motor.mpsde src/a.c src/a.o".into(), "mine\n".into()));
            let now = h.look().recv().unwrap();
            assert!(h.published(&b.name, &now, there.as_ref()));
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
        let s = h.publishing(&l.changes, &l.changes).unwrap();
        assert!(matches!(s.send(&d.away(), &quiet), Sent::No(_)));
        drop((h, s));
        let mut h = d.go_on("ana").unwrap();
        assert!(h.was_publishing());
        let s = h.publishing(&l.changes, &l.changes).unwrap();
        assert!(matches!(s.send(&d.client("ana"), &quiet), Sent::Yes(_)));
        // it did, and MPSDE ended before it knew; then something was changed here
        drop((h, s));
        let mut h = d.go_on("ana").unwrap();
        put(&h, "main.c", "later\n");
        let l = now(&h);
        let s = h.publishing(&l.changes, &l.changes).unwrap();
        let Sent::Before(b, there) = s.send(&d.client("ana"), &quiet) else { panic!() };
        assert_eq!(d.t.state().twigs.len(), 1);
        // the branch has the text of before: what was changed after that stays here
        assert!(!h.published(&b.name, &Ok(l), Some(&there)));
        assert_eq!((text(&h, "main.c").as_str(), h.note.published.as_deref()), ("later\n", Some(b.name.as_str())));
        drop((h, s));
        assert_eq!(all(&d.locks).len(), 1);
    }

    #[test]
    fn a_lock_the_server_does_not_know_any_more_keeps_the_files() {
        let d = Desk::new("unknown", "contributor");
        let mut h = d.lock("ana");
        put(&h, "main.c", "mine\n");
        d.t.state().locks.clear();
        let l = now(&h);
        let s = h.publishing(&l.changes, &l.changes).unwrap();
        assert!(matches!(s.send(&d.client("ana"), &quiet), Sent::Perhaps(e) if e.contains("neither the lock")));
        assert_eq!(text(&h, "main.c"), "mine\n");
    }
}
