// The project's git repository: which files changed, its branches and worktrees. Everything runs
// the user's own `git` on a thread, so a big repository or a slow disk never stops the window.

use crate::files;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ffi::OsStr;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    New,
    Edited,
    Deleted,
    // changed on both sides of a merge, and not solved yet
    Conflict,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Staged {
    No,
    // changed again after it was added
    Partly,
    Yes,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Change {
    pub kind: Kind,
    pub staged: Staged,
}

impl Change {
    pub fn letter(self) -> &'static str {
        match self.kind {
            Kind::New => "N",
            Kind::Edited => "E",
            Kind::Deleted => "D",
            Kind::Conflict => "!",
        }
    }

    pub fn text(self) -> String {
        let kind = match self.kind {
            Kind::New => "New: not in the last commit",
            Kind::Edited => "Edited since the last commit",
            Kind::Deleted => "Deleted: still in the last commit",
            Kind::Conflict => return "Conflict: both sides changed it. Solve it in the file, then git add".into(),
        };
        let staged = match self.staged {
            Staged::No => "not added",
            Staged::Partly => "added, then changed again",
            Staged::Yes => "added for the next commit",
        };
        format!("{kind}, {staged}")
    }
}

#[derive(Clone, PartialEq, Debug)]
pub struct Branch {
    // main, or origin/main for a remote's
    pub name: String,
    pub remote: bool,
    pub current: bool,
    // checked out in another worktree: git does not allow it twice
    pub elsewhere: Option<PathBuf>,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Worktree {
    pub path: PathBuf,
    pub branch: Option<String>,
    pub current: bool,
}

impl Worktree {
    pub fn name(&self) -> String {
        name_of(&self.path)
    }
}

#[derive(Clone, PartialEq, Default, Debug)]
pub struct Repo {
    // the worktree the project is in
    pub root: PathBuf,
    // the folder in the Files tree, by the name used there (it may lead here through a link)
    shown: PathBuf,
    pub branch: Option<String>,
    // the commit, when no branch is checked out
    pub commit: String,
    pub upstream: Option<String>,
    pub ahead: u32,
    pub behind: u32,
    pub remotes: Vec<String>,
    pub changes: BTreeMap<PathBuf, Change>,
    pub branches: Vec<Branch>,
    pub worktrees: Vec<Worktree>,
    // folders with a change in them
    pub touched: HashSet<PathBuf>,
    // deleted files, under the folder that would list them, each with the name to show
    pub deleted: HashMap<PathBuf, Vec<(PathBuf, String)>>,
    // not this repository's: ignored files and folders, other repositories inside it
    foreign: BTreeSet<PathBuf>,
}

impl Repo {
    // None for a file git does not look after here.
    pub fn state(&self, p: &Path) -> Option<Option<Change>> {
        if let Some(c) = self.changes.get(p) {
            return Some(Some(*c));
        }
        let ours = (p.starts_with(&self.root) || p.starts_with(&self.shown)) && !p.ancestors().any(|a| self.foreign.contains(a));
        ours.then_some(None)
    }

    pub fn head(&self) -> String {
        self.branch.clone().unwrap_or_else(|| self.commit.chars().take(8).collect())
    }

    pub fn head_tip(&self) -> String {
        let Some(b) = &self.branch else { return format!("No branch: commit {} is checked out", self.head()) };
        let n = |n: u32| format!("{n} commit{}", if n == 1 { "" } else { "s" });
        match (&self.upstream, self.ahead, self.behind) {
            (None, ..) => format!("Branch {b}"),
            (Some(u), 0, 0) => format!("Branch {b}, same as {u}"),
            (Some(u), a, 0) => format!("Branch {b}, {} ahead of {u}", n(a)),
            (Some(u), 0, z) => format!("Branch {b}, {} behind {u}", n(z)),
            (Some(u), a, z) => format!("Branch {b}, {} ahead of {u} and {} behind", n(a), n(z)),
        }
    }

    pub fn worktree_name(&self) -> String {
        name_of(&self.root)
    }
}

fn name_of(p: &Path) -> String {
    p.file_name().map_or_else(|| p.to_string_lossy().into_owned(), |n| n.to_string_lossy().into_owned())
}

// The folder with .git that `dir` is in. Looked up here and not with git: on a Mac without
// Apple's developer tools, running git opens an installer.
pub fn find(dir: &Path) -> Option<PathBuf> {
    dir.ancestors().find(|d| d.join(".git").exists()).map(Path::to_path_buf)
}

fn git(dir: &Path, args: &[&str], paths: Option<&[PathBuf]>) -> Result<Vec<u8>, String> {
    let list: Option<Vec<u8>> = paths.map(|p| p.iter().flat_map(|p| [bytes(p.as_os_str()), b"\0".to_vec()].concat()).collect());
    let args: Vec<&str> = args.iter().copied().chain(paths.iter().flat_map(|_| ["--pathspec-from-file=-", "--pathspec-file-nul"])).collect();
    git_with(dir, &args, list.as_deref()).map(|o| o.0)
}

// Runs git with `input` on its stdin. Gives what it printed, and what it said on stderr.
fn git_with(dir: &Path, args: &[&str], input: Option<&[u8]>) -> Result<(Vec<u8>, String), String> {
    let mut c = Command::new("git");
    // a status in the background takes no lock (it could make the user's own git fail) and starts
    // no helper program the repository names
    c.args(["--no-optional-locks", "--literal-pathspecs", "-c", "core.fsmonitor=false"]).args(args);
    c.current_dir(dir).env("PATH", crate::app::build_path()).env("LC_ALL", "C").env("GIT_TERMINAL_PROMPT", "0").env("GIT_EDITOR", "true");
    // nobody can answer a question here: ssh asks a program instead of a terminal, and without one
    // it fails and says why, instead of waiting for ever
    c.env("SSH_ASKPASS_REQUIRE", "force");
    if std::env::var_os("SSH_ASKPASS").is_none() {
        c.env("SSH_ASKPASS", "/usr/bin/false");
    }
    for v in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"] {
        c.env_remove(v);
    }
    c.stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() });
    let mut child = c.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| format!("git: {e}"))?;
    if let (Some(input), Some(mut to)) = (input, child.stdin.take()) {
        let _ = to.write_all(input);
    }
    let out = child.wait_with_output().map_err(|e| format!("git: {e}"))?;
    let said = String::from_utf8_lossy(&out.stderr).trim().to_string();
    if out.status.success() {
        return Ok((out.stdout, said));
    }
    // a hook, and git commit with nothing to commit, speak on stdout
    let why = if said.is_empty() { String::from_utf8_lossy(&out.stdout).trim().to_string() } else { said };
    Err(if why.is_empty() { format!("git {} failed", args.first().unwrap_or(&"")) } else { why })
}

#[cfg(unix)]
fn bytes(s: &OsStr) -> Vec<u8> {
    std::os::unix::ffi::OsStrExt::as_bytes(s).to_vec()
}

#[cfg(not(unix))]
fn bytes(s: &OsStr) -> Vec<u8> {
    s.to_string_lossy().into_owned().into_bytes()
}

#[cfg(unix)]
fn path_of(b: &[u8]) -> PathBuf {
    <OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(b).into()
}

#[cfg(not(unix))]
fn path_of(b: &[u8]) -> PathBuf {
    String::from_utf8_lossy(b).into_owned().into()
}

// `git status --porcelain=v2 -z --branch`: entries ending in NUL, paths relative to the root.
fn parse_status(out: &[u8], root: &Path, r: &mut Repo) {
    for e in out.split(|b| *b == 0).filter(|e| e.len() > 2) {
        let text = String::from_utf8_lossy(e);
        // the path is what follows the `n`th space; it can have spaces of its own
        let path = |n: usize| e.iter().enumerate().filter(|(_, b)| **b == b' ').nth(n - 1).map(|(i, _)| root.join(path_of(&e[i + 1..])));
        match e[0] {
            b'#' => {
                let mut w = text.split(' ').skip(1);
                match (w.next(), w.next()) {
                    (Some("branch.oid"), Some(o)) => r.commit = o.into(),
                    (Some("branch.head"), Some(h)) if h != "(detached)" => r.branch = Some(h.into()),
                    (Some("branch.upstream"), Some(u)) => r.upstream = Some(u.into()),
                    (Some("branch.ab"), Some(a)) => {
                        r.ahead = a.trim_start_matches('+').parse().unwrap_or(0);
                        r.behind = w.next().and_then(|b| b.trim_start_matches('-').parse().ok()).unwrap_or(0);
                    }
                    _ => {}
                }
            }
            b'1' => {
                let (x, y) = (e[2], e[3]);
                let Some(p) = path(8) else { continue };
                let kind = match (x, y) {
                    (_, b'D') | (b'D', b'.') => Kind::Deleted,
                    (b'A', _) | (_, b'A') => Kind::New,
                    _ => Kind::Edited,
                };
                let staged = match (x != b'.', y != b'.') {
                    (true, false) => Staged::Yes,
                    (true, true) => Staged::Partly,
                    _ => Staged::No,
                };
                r.changes.insert(p, Change { kind, staged });
            }
            b'u' => {
                if let Some(p) = path(10) {
                    r.changes.insert(p, Change { kind: Kind::Conflict, staged: Staged::No });
                }
            }
            b'?' | b'!' => {
                let Some(p) = path(1) else { continue };
                // a folder is ignored as a whole, or a repository of its own
                if e[0] == b'!' || e.ends_with(b"/") {
                    r.foreign.insert(p.components().collect());
                } else if let Some(c) = r.changes.get_mut(&p) {
                    // its deletion was added, and it is back
                    *c = Change { kind: Kind::Edited, staged: Staged::Partly };
                } else {
                    r.changes.insert(p, Change { kind: Kind::New, staged: Staged::No });
                }
            }
            _ => {}
        }
    }
}

// `git worktree list --porcelain`: blocks of lines, one block for each.
fn parse_worktrees(text: &str, root: &Path) -> Vec<Worktree> {
    let mut out = Vec::new();
    for block in text.split("\n\n") {
        let get = |k: &str| block.lines().find_map(|l| l.strip_prefix(k));
        let Some(path) = get("worktree ").map(PathBuf::from) else { continue };
        if block.lines().any(|l| l == "bare" || l.starts_with("prunable")) {
            continue;
        }
        let branch = get("branch ").map(|b| b.trim_start_matches("refs/heads/").to_string());
        out.push(Worktree { current: path == root, path, branch });
    }
    out
}

// refname, NUL, `*` for the current one, NUL, the worktree it is checked out in, NUL, symref
const REFS: &str = "--format=%(refname)%00%(HEAD)%00%(worktreepath)%00%(symref)";

fn parse_branches(text: &str, root: &Path) -> Vec<Branch> {
    let mut out: Vec<Branch> = Vec::new();
    let mut remotes = Vec::new();
    for l in text.lines() {
        let f: Vec<&str> = l.split('\0').collect();
        let [name, head, at, link] = f[..] else { continue };
        if let Some(name) = name.strip_prefix("refs/heads/") {
            let elsewhere = Some(PathBuf::from(at)).filter(|p| head != "*" && !at.is_empty() && p != root);
            out.push(Branch { name: name.into(), remote: false, current: head == "*", elsewhere });
        } else if let Some(name) = name.strip_prefix("refs/remotes/").filter(|_| link.is_empty()) {
            remotes.push(Branch { name: name.into(), remote: true, current: false, elsewhere: None });
        }
    }
    // a remote branch that is here already is not listed twice
    let here: HashSet<String> = out.iter().map(|b| b.name.clone()).collect();
    out.extend(remotes.into_iter().filter(|b| b.name.split_once('/').is_none_or(|(_, n)| !here.contains(n))));
    out
}

// Everything about the repository `shown` (the folder in the Files tree) is in.
pub fn read(shown: &Path) -> Result<Repo, String> {
    let real = shown.canonicalize().map_err(|e| e.to_string())?;
    let root = find(&real).ok_or("not in a git repository")?;
    // git names the real folder; the Files tree may have come to it through a link
    let named = |p: PathBuf| p.strip_prefix(&real).map(|r| if r.as_os_str().is_empty() { shown.to_path_buf() } else { shown.join(r) }).unwrap_or(p);
    let mut r = Repo { root: root.clone(), shown: shown.to_path_buf(), ..Default::default() };
    let status = git(&root, &["status", "--porcelain=v2", "-z", "--branch", "--untracked-files=all", "--ignored=matching", "--no-renames"], None)?;
    parse_status(&status, &root, &mut r);
    // files of a submodule belong to its own repository
    let modules = std::fs::read_to_string(root.join(".gitmodules")).unwrap_or_default();
    r.foreign.extend(modules.lines().filter_map(|l| l.trim().strip_prefix("path")?.trim_start().strip_prefix('=')).map(|p| root.join(p.trim())));
    r.changes = std::mem::take(&mut r.changes).into_iter().map(|(p, c)| (named(p), c)).collect();
    r.foreign = std::mem::take(&mut r.foreign).into_iter().map(&named).collect();
    let refs = git(&root, &["for-each-ref", "--sort=-committerdate", REFS, "refs/heads", "refs/remotes"], None)?;
    r.branches = parse_branches(&String::from_utf8_lossy(&refs), &root);
    r.remotes = String::from_utf8_lossy(&git(&root, &["remote"], None)?).lines().map(String::from).collect();
    r.worktrees = parse_worktrees(&String::from_utf8_lossy(&git(&root, &["worktree", "list", "--porcelain"], None)?), &root);
    // a branch without a commit yet has no ref
    if let Some(b) = r.branch.clone().filter(|b| !r.branches.iter().any(|x| x.name == *b)) {
        r.branches.insert(0, Branch { name: b, remote: false, current: true, elsewhere: None });
    }
    for (p, c) in &r.changes {
        r.touched.extend(p.ancestors().skip(1).take_while(|d| d.starts_with(shown)).map(Path::to_path_buf));
        if c.kind != Kind::Deleted || !p.starts_with(shown) || p.symlink_metadata().is_ok() {
            continue;
        }
        let Some(dir) = p.ancestors().skip(1).find(|d| d.is_dir()) else { continue };
        let rel = p.strip_prefix(dir).unwrap_or(p);
        // what the Files tree leaves out stays out
        if p.strip_prefix(shown).is_ok_and(|r| r.iter().any(|n| files::skipped(&n.to_string_lossy()))) {
            continue;
        }
        r.deleted.entry(dir.to_path_buf()).or_default().push((p.clone(), rel.to_string_lossy().into_owned()));
    }
    Ok(r)
}

// What the user asked git to do.
#[derive(Clone, PartialEq, Debug)]
pub enum Job {
    // files to add for the next commit, and files to take back out of it
    Stage { add: Vec<PathBuf>, remove: Vec<PathBuf> },
    Switch(Branch),
    // what was added, with this message
    Commit(String),
    Push,
    Pull,
}

impl Job {
    // for the status line while it runs
    pub fn doing(&self) -> &'static str {
        match self {
            Job::Stage { .. } => "git: adding…",
            Job::Switch(_) => "git: switching…",
            Job::Commit(_) => "git: committing…",
            Job::Push => "git: pushing…",
            Job::Pull => "git: pulling…",
        }
    }

    pub fn failed(&self) -> &'static str {
        match self {
            Job::Stage { .. } => "Git add did not work",
            Job::Switch(_) => "Branch not switched",
            Job::Commit(_) => "Not committed",
            Job::Push => "Not pushed",
            Job::Pull => "Not pulled",
        }
    }

    // other files may be on disk afterwards
    pub fn changes_files(&self) -> bool {
        matches!(self, Job::Switch(_) | Job::Pull)
    }

    fn run(&self, dir: &Path) -> Result<String, String> {
        let count = |n: usize| format!("{n} file{}", if n == 1 { "" } else { "s" });
        match self {
            Job::Stage { add, remove } => {
                let real = |v: &[PathBuf]| -> Vec<PathBuf> { v.iter().map(|p| real_path(p)).collect() };
                if !add.is_empty() {
                    git(dir, &["add", "--all"], Some(&real(add)))?;
                }
                if !remove.is_empty() {
                    git(dir, &["reset", "--quiet"], Some(&real(remove)))?;
                }
                Ok(match (add.len(), remove.len()) {
                    (a, 0) => format!("git: added {}", count(a)),
                    (0, r) => format!("git: took {} back out", count(r)),
                    (a, r) => format!("git: added {}, took {} back out", count(a), count(r)),
                })
            }
            Job::Switch(b) => {
                let args: &[&str] = if b.remote { &["switch", "--track", &b.name] } else { &["switch", "--no-guess", &b.name] };
                git(dir, args, None)?;
                Ok(format!("git: on branch {}", if b.remote { b.name.split_once('/').map_or(b.name.as_str(), |x| x.1) } else { &b.name }))
            }
            Job::Commit(message) => {
                git_with(dir, &["commit", "--quiet", "--file=-"], Some(message.as_bytes()))?;
                let id = git(dir, &["rev-parse", "--short", "HEAD"], None)?;
                Ok(format!("git: committed {} {}", String::from_utf8_lossy(&id).trim(), message.trim().lines().next().unwrap_or("")))
            }
            Job::Push => {
                let mut r = Repo::default();
                parse_status(&git(dir, &["status", "--porcelain=v2", "-z", "--branch", "--untracked-files=no"], None)?, dir, &mut r);
                let branch = r.branch.ok_or("no branch is checked out")?;
                if let Some(up) = &r.upstream {
                    let (_, said) = git_with(dir, &["push"], None)?;
                    return Ok(if said.contains("Everything up-to-date") { format!("git: nothing to push, {up} has it all") } else { format!("git: pushed {branch} to {up}") });
                }
                // the first push of a branch: it follows the remote's from now on
                let remotes = git(dir, &["remote"], None)?;
                let remotes = String::from_utf8_lossy(&remotes);
                let to = remotes.lines().find(|r| *r == "origin").or_else(|| remotes.lines().next()).ok_or("this repository has no remote: git remote add origin <address>")?;
                git(dir, &["push", "--set-upstream", to, &format!("refs/heads/{branch}")], None)?;
                Ok(format!("git: pushed {branch} to {to}, a new branch there"))
            }
            Job::Pull => {
                let head = |d: &Path| git(d, &["rev-parse", "HEAD"], None).unwrap_or_default();
                let before = head(dir);
                git(dir, &["pull"], None)?;
                Ok(if head(dir) == before { "git: already up to date".into() } else { "git: pulled the new commits".into() })
            }
        }
    }
}

// The file by the name git knows: its folder without links. The file itself may be one, or be gone.
fn real_path(p: &Path) -> PathBuf {
    for d in p.ancestors().skip(1) {
        if let (Ok(real), Ok(rest)) = (d.canonicalize(), p.strip_prefix(d)) {
            return real.join(rest);
        }
    }
    p.to_path_buf()
}

struct Answer {
    // what a job did, or why not
    job: Option<(Job, Result<String, String>)>,
    // read after the job; None: git could not
    repo: Option<Repo>,
    took: Duration,
}

// The repository as last read, and the git command that is running (one at a time).
pub struct Git {
    dir: PathBuf,
    pub repo: Option<Arc<Repo>>,
    running: Option<Receiver<Answer>>,
    waiting: Option<Job>,
    pub busy: bool,
    read_at: Option<Instant>,
    took: Duration,
}

impl Git {
    pub fn new(dir: &Path) -> Git {
        Git { dir: dir.to_path_buf(), repo: None, running: None, waiting: None, busy: false, read_at: None, took: Duration::ZERO }
    }

    // Read again at the next poll: files were saved, moved or built.
    pub fn stale(&mut self) {
        self.read_at = None;
    }

    pub fn start(&mut self, job: Job) {
        self.busy = true;
        self.waiting = Some(job);
    }

    // Called often. Reads the repository every two seconds; a slow one, or while another program is in
    // front, less often. Gives the result of a finished job.
    pub fn poll(&mut self, dir: &Path, ctx: &crate::egui::Context) -> Option<(Job, Result<String, String>)> {
        if self.dir != dir {
            *self = Git::new(dir);
        }
        let mut done = None;
        if let Some(rx) = &self.running {
            match rx.try_recv() {
                Err(mpsc::TryRecvError::Empty) => return None,
                Err(mpsc::TryRecvError::Disconnected) => self.busy = false,
                Ok(a) => {
                    self.took = a.took;
                    // the same: whatever was worked out from the last one stays good
                    if a.repo.as_ref() != self.repo.as_deref() {
                        self.repo = a.repo.map(Arc::new);
                    }
                    if a.job.is_some() {
                        self.busy = self.waiting.is_some();
                        done = a.job;
                    }
                }
            }
            self.running = None;
        }
        let due = self.read_at.is_none_or(|t| t.elapsed() >= Duration::from_secs(if ctx.input(|i| i.focused) { 2 } else { 10 }).max(self.took * 10));
        if self.waiting.is_some() || due {
            let job = self.waiting.take();
            self.read_at = Some(Instant::now());
            let (tx, rx) = mpsc::channel();
            let (dir, ctx) = (self.dir.clone(), ctx.clone());
            std::thread::spawn(move || {
                let t = Instant::now();
                let root = dir.canonicalize().ok().and_then(|d| find(&d));
                let job = job.map(|j| {
                    let r = root.as_deref().ok_or("not in a git repository".to_string()).and_then(|d| j.run(d));
                    (j, r)
                });
                let _ = tx.send(Answer { job, repo: root.and_then(|_| read(&dir).ok()), took: t.elapsed() });
                ctx.request_repaint();
            });
            self.running = Some(rx);
        }
        done
    }
}

#[cfg(all(test, unix))]
pub mod tests {
    use super::*;

    // A repository with one commit: main.c, src/a.c, src/b.c, old/x.c, and *.o ignored.
    pub fn sample(name: &str) -> PathBuf {
        let d = std::env::temp_dir().canonicalize().unwrap().join(format!("mpsde-git-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        for (f, t) in [("main.c", "int main;\n"), ("src/a.c", "a\n"), ("src/b.c", "b\n"), ("old/x.c", "x\n"), (".gitignore", "*.o\nout/\n")] {
            std::fs::create_dir_all(d.join(f).parent().unwrap()).unwrap();
            std::fs::write(d.join(f), t).unwrap();
        }
        for args in [&["init", "-q", "-b", "main"][..], &["add", "-A"], &["commit", "-qm", "one"], &["branch", "feature"]] {
            run(&d, args);
        }
        d
    }

    pub fn run(d: &Path, args: &[&str]) {
        let ok = Command::new("git").args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"]).args(args).current_dir(d).status().unwrap();
        assert!(ok.success(), "{args:?}");
    }

    fn at(r: &Repo, p: PathBuf) -> (&'static str, Staged) {
        let c = r.changes.get(&p).unwrap_or_else(|| panic!("{p:?} not in {:?}", r.changes));
        (c.letter(), c.staged)
    }

    #[test]
    fn every_kind_of_change_has_its_letter() {
        let d = sample("kinds");
        let put = |f: &str, t: &str| std::fs::write(d.join(f), t).unwrap();
        put("main.c", "int main2;\n");
        put("new file é.c", "n\n");
        put("src/a.o", "o");
        std::fs::create_dir(d.join("out")).unwrap();
        put("out/a.c", "o");
        put("src/a.c", "a1\n");
        run(&d, &["add", "src/a.c"]);
        put("src/a.c", "a2\n");
        put("src/n.c", "n\n");
        run(&d, &["add", "src/n.c"]);
        std::fs::remove_file(d.join("src/b.c")).unwrap();
        std::fs::remove_dir_all(d.join("old")).unwrap();
        run(&d, &["add", "old/x.c"]);
        let r = read(&d).unwrap();
        assert_eq!(at(&r, d.join("main.c")), ("E", Staged::No));
        assert_eq!(at(&r, d.join("new file é.c")), ("N", Staged::No));
        assert_eq!(at(&r, d.join("src/a.c")), ("E", Staged::Partly));
        assert_eq!(at(&r, d.join("src/n.c")), ("N", Staged::Yes));
        assert_eq!(at(&r, d.join("src/b.c")), ("D", Staged::No));
        assert_eq!(at(&r, d.join("old/x.c")), ("D", Staged::Yes));
        assert_eq!(r.changes.len(), 6);
        // unchanged, ignored, outside
        assert_eq!(r.state(&d.join(".gitignore")), Some(None));
        assert_eq!((r.state(&d.join("src/a.o")), r.state(&d.join("out/a.c")), r.state(Path::new("/x.c"))), (None, None, None));
        // deleted files are listed where they were; a folder that is gone is part of the name
        assert_eq!(r.deleted[&d.join("src")], [(d.join("src/b.c"), "b.c".to_string())]);
        assert_eq!(r.deleted[&d], [(d.join("old/x.c"), "old/x.c".to_string())]);
        assert!(r.touched.contains(&d.join("src")) && r.touched.contains(&d));
        assert_eq!((r.branch.as_deref(), r.root.as_path()), (Some("main"), d.as_path()));
        // a rename is a deleted and a new file; a deletion that was added and undone is an edit
        run(&d, &["mv", "main.c", "app.c"]);
        put("old_x", "");
        std::fs::create_dir(d.join("old")).unwrap();
        put("old/x.c", "x\n");
        let r = read(&d).unwrap();
        assert_eq!((at(&r, d.join("main.c")).0, at(&r, d.join("app.c")).0, at(&r, d.join("old/x.c"))), ("D", "N", ("E", Staged::Partly)));
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn adding_and_taking_back_only_touch_the_files_named() {
        let d = sample("stage");
        for f in ["main.c", "src/a.c", "*.c", "src/new.c"] {
            std::fs::write(d.join(f), "changed\n").unwrap();
        }
        std::fs::remove_file(d.join("src/b.c")).unwrap();
        // `*.c` is a file's name here and not a pattern
        Job::Stage { add: vec![d.join("*.c"), d.join("src/b.c"), d.join("src/new.c")], remove: vec![] }.run(&d).unwrap();
        let r = read(&d).unwrap();
        assert_eq!((at(&r, d.join("*.c")), at(&r, d.join("src/b.c")), at(&r, d.join("src/new.c"))), (("N", Staged::Yes), ("D", Staged::Yes), ("N", Staged::Yes)));
        assert_eq!((at(&r, d.join("main.c")).1, at(&r, d.join("src/a.c")).1), (Staged::No, Staged::No));
        let done = Job::Stage { add: vec![d.join("main.c")], remove: vec![d.join("src/b.c"), d.join("src/new.c")] }.run(&d).unwrap();
        assert_eq!(done, "git: added 1 file, took 2 files back out");
        let r = read(&d).unwrap();
        assert_eq!((at(&r, d.join("main.c")).1, at(&r, d.join("src/b.c")), at(&r, d.join("src/new.c"))), (Staged::Yes, ("D", Staged::No), ("N", Staged::No)));
        assert_eq!(std::fs::read_to_string(d.join("src/new.c")).unwrap(), "changed\n");
        // a folder reached through a link
        let link = d.with_extension("link");
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(&d, &link).unwrap();
        let r = read(&link).unwrap();
        assert_eq!((at(&r, link.join("main.c")).0, r.state(&link.join(".gitignore")), r.worktrees.len()), ("E", Some(None), 1));
        Job::Stage { add: vec![link.join("src/a.c")], remove: vec![] }.run(&d).unwrap();
        assert_eq!(at(&read(&d).unwrap(), d.join("src/a.c")).1, Staged::Yes);
        std::fs::remove_file(link).unwrap();
        std::fs::remove_dir_all(d).unwrap();
        // before the first commit
        let d = std::env::temp_dir().canonicalize().unwrap().join(format!("mpsde-git-empty-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        run(&d, &["init", "-q", "-b", "main"]);
        std::fs::write(d.join("a.c"), "").unwrap();
        Job::Stage { add: vec![d.join("a.c")], remove: vec![] }.run(&d).unwrap();
        assert_eq!(at(&read(&d).unwrap(), d.join("a.c")), ("N", Staged::Yes));
        Job::Stage { add: vec![], remove: vec![d.join("a.c")] }.run(&d).unwrap();
        let r = read(&d).unwrap();
        assert_eq!((at(&r, d.join("a.c")).1, r.branches.len(), r.head()), (Staged::No, 1, "main".into()));
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn branches_and_worktrees() {
        let d = sample("trees");
        let other = d.with_extension("other tree");
        let clone = d.with_extension("clone");
        for x in [&other, &clone] {
            let _ = std::fs::remove_dir_all(x);
        }
        run(&d, &["worktree", "add", "-q", "-b", "side", other.to_str().unwrap()]);
        let r = read(&d).unwrap();
        let names: Vec<_> = r.worktrees.iter().map(|w| (w.path.clone(), w.branch.clone().unwrap(), w.current)).collect();
        assert_eq!(names, [(d.clone(), "main".into(), true), (other.clone(), "side".into(), false)]);
        assert!(r.branches.iter().any(|b| b.name == "side" && b.elsewhere.as_ref() == Some(&other)));
        assert!(r.branches.iter().any(|b| b.name == "main" && b.current && b.elsewhere.is_none()));
        assert_eq!(read(&other).unwrap().branch.as_deref(), Some("side"));
        // a change that the other branch would lose keeps git from switching, and nothing is lost
        run(&d, &["switch", "-q", "feature"]);
        std::fs::write(d.join("main.c"), "feature\n").unwrap();
        run(&d, &["commit", "-qam", "two"]);
        std::fs::write(d.join("main.c"), "not committed\n").unwrap();
        let main = Branch { name: "main".into(), remote: false, current: false, elsewhere: None };
        let e = Job::Switch(main.clone()).run(&d).unwrap_err();
        assert!(e.contains("would be overwritten") && e.contains("main.c"), "{e}");
        assert_eq!(std::fs::read_to_string(d.join("main.c")).unwrap(), "not committed\n");
        run(&d, &["checkout", "-q", "main.c"]);
        assert_eq!(Job::Switch(main).run(&d).unwrap(), "git: on branch main");
        assert_eq!(std::fs::read_to_string(d.join("main.c")).unwrap(), "int main;\n");
        // a remote's branch gets one here that follows it
        run(&d, &["clone", "-q", d.to_str().unwrap(), clone.to_str().unwrap()]);
        let r = read(&clone).unwrap();
        let list: Vec<_> = r.branches.iter().map(|b| b.name.as_str()).collect();
        assert!(list.contains(&"origin/feature") && list.contains(&"main") && !list.contains(&"origin/main") && !list.contains(&"origin/HEAD"), "{list:?}");
        assert!(r.head_tip().contains("same as origin/main"), "{}", r.head_tip());
        let b = r.branches.iter().find(|b| b.name == "origin/feature").unwrap().clone();
        assert_eq!(Job::Switch(b).run(&clone).unwrap(), "git: on branch feature");
        assert_eq!(read(&clone).unwrap().upstream.as_deref(), Some("origin/feature"));
        for x in [d, other, clone] {
            std::fs::remove_dir_all(x).unwrap();
        }
    }

    #[test]
    fn commit_push_and_pull() {
        let d = sample("remote");
        let (bare, clone) = (d.with_extension("bare"), d.with_extension("clone"));
        for x in [&bare, &clone] {
            let _ = std::fs::remove_dir_all(x);
        }
        for (k, v) in [("user.name", "t"), ("user.email", "t@t"), ("commit.gpgsign", "false")] {
            run(&d, &["config", k, v]);
        }
        // nothing added: nothing happens, and git says so
        std::fs::write(d.join("main.c"), "two\n").unwrap();
        let e = Job::Commit("two".into()).run(&d).unwrap_err();
        assert!(e.contains("no changes added to commit"), "{e}");
        Job::Stage { add: vec![d.join("main.c")], remove: vec![] }.run(&d).unwrap();
        // the message as it was typed, also a line with #
        let done = Job::Commit("Faster loop\n\n#42: č\n".into()).run(&d).unwrap();
        assert!(done.starts_with("git: committed ") && done.ends_with(" Faster loop"), "{done}");
        let log = git(&d, &["log", "-1", "--format=%B"], None).unwrap();
        assert_eq!(String::from_utf8_lossy(&log).trim(), "Faster loop\n\n#42: č");
        // no remote yet
        assert!(Job::Push.run(&d).unwrap_err().contains("no remote"));
        run(&d, &["init", "-q", "--bare", "-b", "main", bare.to_str().unwrap()]);
        run(&d, &["remote", "add", "origin", bare.to_str().unwrap()]);
        assert_eq!(Job::Push.run(&d).unwrap(), "git: pushed main to origin, a new branch there");
        assert_eq!(Job::Push.run(&d).unwrap(), "git: nothing to push, origin/main has it all");
        let r = read(&d).unwrap();
        assert_eq!((r.upstream.as_deref(), r.remotes.as_slice()), (Some("origin/main"), &["origin".to_string()][..]));
        // someone else is ahead
        run(&d, &["clone", "-q", bare.to_str().unwrap(), clone.to_str().unwrap()]);
        for (k, v) in [("user.name", "t"), ("user.email", "t@t"), ("commit.gpgsign", "false")] {
            run(&clone, &["config", k, v]);
        }
        std::fs::write(clone.join("main.c"), "three\n").unwrap();
        run(&clone, &["commit", "-qam", "three"]);
        assert_eq!(read(&clone).unwrap().ahead, 1);
        assert_eq!(Job::Push.run(&clone).unwrap(), "git: pushed main to origin/main");
        assert_eq!(Job::Pull.run(&d).unwrap(), "git: pulled the new commits");
        assert_eq!(std::fs::read_to_string(d.join("main.c")).unwrap(), "three\n");
        assert_eq!(Job::Pull.run(&d).unwrap(), "git: already up to date");
        // a push that the remote refuses says why
        std::fs::write(clone.join("main.c"), "four\n").unwrap();
        run(&clone, &["commit", "-qam", "four"]);
        Job::Push.run(&clone).unwrap();
        std::fs::write(d.join("src/a.c"), "mine\n").unwrap();
        run(&d, &["commit", "-qam", "mine"]);
        assert!(Job::Push.run(&d).unwrap_err().contains("rejected"));
        for x in [d, bare, clone] {
            std::fs::remove_dir_all(x).unwrap();
        }
    }
}
