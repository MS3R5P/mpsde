// Tests by hand of locks, publishing, merging and pull requests against a server that runs. They are
// started as those in real.rs, and need the project's compiler too. Each works in a folder of its own
// in main and on branches that it makes, and tidies up; what it did stays in the project's history.
//
//     cargo test real_locks:: -- --ignored --nocapture --test-threads 1

use crate::app::Creating;
use crate::branch_page::{Ask, Win};
use crate::gui::Gui;
use crate::gui::tests::click;
use crate::remote::api::{FileEntry, FileKind, Manifest, Place, Role, Sha, Uuid};
use crate::remote::branches::{Branch, Kind, Publish, PullState};
use crate::remote::client::{Request, Trouble, connect};
use crate::remote::fake::{Asked, Cert, Fake, Stream};
use crate::remote::lock::Pick;
use crate::remote::real::{Real, people, type_over};
use crate::remote::servers::Server;
use crate::remote_page::tests::Window;
use serde_json::Value;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, ErrorKind, Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const ANA: usize = 0;
const BEN: usize = 1;
const CORA: usize = 2;

type Files = BTreeMap<String, (Sha, bool)>;

struct Try {
    r: Real,
    // the folder of this test in main
    dir: String,
    before: (Files, Vec<String>),
    mpsde: String,
    // the locks that were made here, and their names, which are those of the branches
    made: RefCell<Vec<(Uuid, String)>>,
}

impl Try {
    fn new(text: &str) -> Try {
        let r = Real::new(text);
        let mut t = Try { dir: r.name.trim_end_matches(".c").into(), r, before: Default::default(), mpsde: String::new(), made: RefCell::default() };
        t.before = t.files(&t.main());
        t.before.0.remove(&t.r.name);
        let file = t.before.0.keys().find(|p| p.ends_with(".mpsde")).unwrap().clone();
        t.mpsde = t.text(&t.main(), &file).unwrap();
        t
    }

    fn main(&self) -> Place {
        self.r.place.clone()
    }

    fn at(&self, b: &Branch) -> Place {
        Place { project: self.r.place.project.clone(), branch: b.id.clone() }
    }

    fn main_branch(&self) -> Branch {
        Branch::main(&self.r.place.branch)
    }

    fn p(&self, name: &str) -> String {
        format!("{}/{name}", self.dir)
    }

    fn entries(&self, at: &Place) -> Vec<FileEntry> {
        self.r.client(ANA).snapshot(at).unwrap().files
    }

    fn files(&self, at: &Place) -> (Files, Vec<String>) {
        let s = self.r.client(ANA).snapshot(at).unwrap();
        (s.files.into_iter().map(|f| (f.path, (f.sha256, f.executable))).collect(), s.folders)
    }

    // None: it is not there.
    fn text(&self, at: &Place, path: &str) -> Option<String> {
        let sha = self.files(at).0.remove(path)?.0;
        let c = self.r.client(ANA).fetch(&at.project, std::slice::from_ref(&sha), |_| ()).unwrap();
        Some(String::from_utf8_lossy(&c[&sha]).into_owned())
    }

    fn store(&self, who: usize, text: &str) -> Sha {
        let sha = Sha::of(text.as_bytes());
        self.r.client(who).store(&self.r.place.project, &[(sha.clone(), text.as_bytes().into())], |_| ()).unwrap();
        sha
    }

    // Without a window. None: deleted.
    fn set(&self, who: usize, at: &Place, path: &str, text: Option<&str>) {
        self.set_all(who, at, &[(path, text)]);
    }

    // A text that is there is changed as if it was typed: the server takes it in no other way.
    fn set_all(&self, who: usize, at: &Place, all: &[(&str, Option<&str>)]) {
        let c = self.r.client(who);
        let there = self.entries(at);
        let mut typed = Vec::new();
        for (path, text) in all {
            let Some(text) = text else {
                c.delete(at, path).unwrap();
                continue;
            };
            match there.iter().find(|f| f.path == *path) {
                Some(f) if f.kind == FileKind::Text => typed.push((f.id.clone(), path.to_string(), text.to_string())),
                Some(f) => drop(c.replace(at, &f.id, &self.store(who, text), f.rev).unwrap()),
                None => drop(c.create_file(at, path, Some(&self.store(who, text)), false).unwrap()),
            }
        }
        if !typed.is_empty() {
            type_over(c, at, &typed);
        }
    }

    // A branch of main with these changes, published by this person without a window. `renamed`: from, to.
    fn branch(&self, who: usize, changes: &[(&str, Option<&str>)], renamed: &[(&str, &str)]) -> Branch {
        let c = self.r.client(who);
        let id = Uuid::random();
        let l = c.lock(&self.main(), &id, None).unwrap();
        self.made.borrow_mut().push((id.clone(), l.lock.name.clone()));
        let mut p = Publish::default();
        for (path, text) in changes {
            match text {
                Some(t) => p.files.push((Manifest { path: path.to_string(), sha256: self.store(who, t), executable: false }, None)),
                None => p.deleted.push(path.to_string()),
            }
        }
        for (from, to) in renamed {
            let sha = l.files.files.iter().find(|f| f.path == *from).unwrap().sha256.clone();
            p.files.push((Manifest { path: to.to_string(), sha256: sha, executable: false }, Some(from.to_string())));
            p.deleted.push(from.to_string());
        }
        c.publish(&self.r.place.project, &id, &p).unwrap().0.unwrap()
    }

    fn branches(&self) -> Vec<Branch> {
        self.r.client(ANA).branches(&self.r.place.project).unwrap()
    }

    // The lock that is open in this window belongs to the test from now on.
    fn note(&self, w: &mut Window) -> Uuid {
        let l = w.app().locked.as_ref().unwrap().note.lock.clone();
        self.made.borrow_mut().push((l.id.clone(), l.name));
        l.id
    }

    fn lock(&self, w: &mut Window) -> Uuid {
        w.lock();
        self.note(w)
    }

    fn published(&self, w: &mut Window) -> Branch {
        w.wait_for("The branch is published");
        let id = w.app().remote.as_ref().unwrap().store.branch().id;
        self.branches().into_iter().find(|b| b.id == id).unwrap()
    }

    fn versions(&self, at: &Place, query: &str) -> Vec<Value> {
        let v = self.r.client(ANA).call(&Request::new("GET", format!("/projects/{}/branches/{}/versions?limit=100{query}", at.project, at.branch))).unwrap();
        serde_json::from_slice::<Value>(&v).unwrap()["items"].as_array().unwrap().clone()
    }
}

impl Drop for Try {
    fn drop(&mut self) {
        let c = self.r.client(ANA);
        let project = &self.r.place.project;
        let all = c.branches(project).unwrap_or_default();
        for (id, name) in self.made.borrow().iter() {
            for who in [ANA, BEN, CORA] {
                if let Err(e) = self.r.client(who).forget_lock(project, id) {
                    println!("the lock {name} is still there: {e}");
                }
            }
            if let Some(b) = all.iter().find(|b| b.name == *name)
                && let Err(e) = c.delete_branch(&self.at(b))
            {
                println!("the branch {name} is still there: {e}");
            }
        }
        let main = self.main();
        let (now, folders) = self.files(&main);
        if now.keys().chain(&folders).any(|p| *p == self.dir || p.starts_with(&format!("{}/", self.dir))) {
            println!("{} deleted: {:?}", self.dir, c.delete(&main, &self.dir));
        }
        // the .mpsde file, when the test ended in the middle
        for f in self.entries(&main).into_iter().filter(|f| f.kind == FileKind::Mpsde) {
            if self.before.0.get(&f.path).is_some_and(|s| s.0 != f.sha256) {
                println!("{} is as before: {:?}", f.path, c.save_project(&main, &f.path, &self.mpsde, Some(f.rev)).map(|_| ()));
            }
        }
        let (mut now, folders) = self.files(&main);
        now.remove(&self.r.name);
        println!("main is as before: {}", (&now, &folders) == (&self.before.0, &self.before.1));
        assert!(std::thread::panicking() || (now, folders) == self.before);
    }
}

fn is_live(g: &Gui) -> bool {
    g.opening.is_none() && g.app.as_ref().is_some_and(|a| a.remote.as_ref().is_some_and(|r| !r.branches.is_empty()))
}

// The question that unlocks, with the list of what was changed.
fn unlock(w: &mut Window) -> Vec<String> {
    click(&mut w.g, "Unlock…");
    w.until("looked", |g| matches!(&g.branches.win, Some(Win::Unlock(u)) if u.is_ready()));
    // a long list has its place after a few frames
    (0..5).for_each(|_| drop(w.turn()));
    w.turn()
}

// The list of conflicts: it is long, and has its place after a few frames.
fn close_list(w: &mut Window) {
    w.wait_for("What both branches changed");
    (0..5).for_each(|_| drop(w.turn()));
    w.click_last("Close");
    w.turn();
    assert!(w.g.branches.win.is_none());
}

fn go(w: &mut Window, b: &Branch) {
    w.ask(Ask::Open((!b.main).then(|| Box::new(b.clone()))));
    w.until("the branch", |g| is_live(g) && g.app.as_ref().unwrap().remote.as_ref().unwrap().store.branch().id == b.id);
}

fn seen(w: &mut Window, text: &str) -> bool {
    w.turn().iter().any(|s| s.contains(text))
}

fn code<T>(r: Result<T, Trouble>) -> String {
    match r {
        Ok(_) => "done".into(),
        Err(e) => if e.code().is_empty() { e.to_string() } else { e.code().into() },
    }
}

fn turns(all: &mut [&mut Window], time: Duration) {
    let start = Instant::now();
    while start.elapsed() < time {
        all.iter_mut().for_each(|w| drop(w.turn()));
        std::thread::sleep(Duration::from_millis(5));
    }
}

// ---- 1

#[test]
#[ignore = "needs a server and the project's compiler"]
fn a_locked_copy_stays_as_it_was_and_is_published_exactly() {
    let t = Try::new("int one;\nint two;\n");
    let main = t.main();
    let c = t.r.client(ANA);
    for (n, text) in [("keep.c", "keep\n"), ("gone.c", "gone\n"), ("old.c", "old one\n"), ("tool.sh", "#!/bin/sh\n")] {
        t.set(ANA, &main, &t.p(n), Some(text));
    }
    c.version(&main).unwrap();
    // a second version of the one that is renamed later
    t.set(ANA, &main, &t.p("old.c"), Some("old two\n"));
    c.create_folder(&main, &t.p("empty")).unwrap();
    c.version(&main).unwrap();
    let first = t.entries(&main);
    let (base, folders) = t.files(&main);
    let id = |all: &[FileEntry], p: &str| all.iter().find(|f| f.path == p).unwrap_or_else(|| panic!("no {p}")).id.clone();

    let (mut a, mut b) = (t.r.window("locks-a", ANA, &t.r.name), t.r.window("locks-b", BEN, &t.r.name));
    let lock = t.lock(&mut a);
    b.at("int one", "int one");
    let mut n = 0;
    let mut bens = |b: &mut Window| {
        n += 1;
        b.types(&format!("b{n}_"));
        b.turn();
    };
    let dir = a.app().cfg.dir.clone();
    bens(&mut b);
    a.change(&t.p("keep.c"), "kept\n");
    bens(&mut b);
    let own = dir.join(&t.dir);
    a.app().create(&Creating { dir: own.clone(), folder: false, name: "new.c".into() });
    a.change(&t.p("new.c"), "new\n");
    bens(&mut b);
    a.app().rename_path(&own.join("old.c"), "renamed.c");
    let gone = own.join("gone.c");
    a.app().files.trash(&gone).unwrap();
    bens(&mut b);
    a.app().create(&Creating { dir: own.clone(), folder: true, name: "free".into() });
    std::fs::remove_dir(own.join("empty")).unwrap();
    std::fs::set_permissions(own.join("tool.sh"), std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    bens(&mut b);
    t.r.same(&mut [&mut b], &t.r.name);
    // nobody else's typing is in the copy, and it is built as a local project
    assert_eq!(a.on_disk(&t.r.name).unwrap(), "int one;\nint two;\n");
    assert_eq!(c.locks(&main.project).unwrap().iter().filter(|l| l.id == lock).count(), 1);
    a.build_with_a_yes();
    println!("built: {}", a.app().status);
    assert!(a.app().cfg.elf.is_file());
    bens(&mut b);
    assert_eq!(a.on_disk(&t.r.name).unwrap(), "int one;\nint two;\n");

    let said = unlock(&mut a);
    println!("asked: {:?}", said.iter().filter(|s| s.contains(&t.dir) || s.starts_with("new") || s.starts_with("changed") || s.starts_with("deleted")).collect::<Vec<_>>());
    click(&mut a.g, "Publish branch");
    let twig = t.published(&mut a);
    click(&mut a.g, "Later");
    let there = t.at(&twig);
    let mut want = base.clone();
    want.remove(&t.p("gone.c"));
    let renamed = want.remove(&t.p("old.c")).unwrap();
    want.insert(t.p("renamed.c"), renamed);
    want.insert(t.p("new.c"), (Sha::of(b"new\n"), false));
    want.get_mut(&t.p("keep.c")).unwrap().0 = Sha::of(b"kept\n");
    want.get_mut(&t.p("tool.sh")).unwrap().1 = true;
    let mut free: Vec<String> = folders.iter().filter(|f| **f != t.p("empty")).cloned().chain([t.p("free")]).collect();
    free.sort();
    assert_eq!(t.files(&there), (want, free), "the branch");
    let now = t.entries(&there);
    for (old, new) in [("old.c", "renamed.c"), ("keep.c", "keep.c"), ("tool.sh", "tool.sh")] {
        assert_eq!(id(&first, &t.p(old)), id(&now, &t.p(new)), "{new} is the same file");
    }
    let history = t.versions(&there, &format!("&file={}", id(&now, &t.p("renamed.c"))));
    let of = |v: &Value| format!("{} {} in {}", v["number"], v["reason"], v["branch"]);
    println!("history of the renamed file: {:?}", history.iter().map(of).collect::<Vec<_>>());
    assert!(history.len() >= 3 && history[0]["branch"] == twig.name.as_str() && history[1]["branch"] == "main");
    // main has what ben typed, and nothing of the copy
    let text = t.r.same(&mut [&mut b], &t.r.name);
    assert!((1..=n).all(|i| text.matches(&format!("b{i}_")).count() == 1), "{text}");
    let (mut now, still) = t.files(&main);
    now.insert(t.r.name.clone(), base[&t.r.name].clone());
    assert_eq!((now, still), (base, folders), "main");
    assert!(c.locks(&main.project).unwrap().iter().all(|l| l.id != lock) && !dir.exists());
}

// ---- 2

// Another MPSDE, for the test below, which kills it: it goes on with a lock and works in it.
#[test]
#[ignore = "started by the test after it"]
fn a_program_that_is_killed() {
    let Ok(v) = std::env::var("MPSDE_TRY_CHILD") else { return };
    let v: Value = serde_json::from_str(&v).unwrap();
    let (all, _) = people();
    let mut w = Window::of("locks-child", all[ANA].0.clone());
    let dir = Path::new(v["dir"].as_str().unwrap());
    (w.g.build_in, w.g.keep_in) = (dir.into(), Some(dir.join("unsaved")));
    w.g.go_on_with(Uuid::try_from(v["lock"].as_str().unwrap().to_string()).unwrap());
    w.until("locked", |g| g.app.as_ref().is_some_and(|a| a.locked.is_some()) || g.error.is_some());
    assert_eq!(w.g.error, None);
    w.change(v["saved"].as_str().unwrap(), "saved before it was killed\n");
    let p = w.app().cfg.dir.join(v["typed"].as_str().unwrap());
    w.app().source.open(&p);
    w.app().source.buf.text = "typed before it was killed\n".into();
    w.app().source.on_edit();
    turns(&mut [&mut w], Duration::from_secs(4));
    println!("\nready");
    turns(&mut [&mut w], Duration::from_secs(60));
}

#[test]
#[ignore = "needs a server"]
fn a_lock_is_deleted_and_another_one_outlives_a_kill_and_an_empty_tmp() {
    let t = Try::new("one\n");
    let main = t.main();
    let c = t.r.client(ANA);
    for n in ["saved.c", "typed.c", "gone.c", "same.c"] {
        t.set(ANA, &main, &t.p(n), Some(&format!("{n}\n")));
    }
    let mut a = t.r.window("locks-kill", ANA, &t.r.name);
    let has = |id: &Uuid| c.locks(&main.project).unwrap().iter().any(|l| l.id == *id);
    // deleted, with a change in it
    let lock = t.lock(&mut a);
    let dir = a.app().cfg.dir.clone();
    a.change(&t.p("saved.c"), "of no use\n");
    assert!(has(&lock) && dir.exists());
    unlock(&mut a);
    click(&mut a.g, "Delete branch");
    a.wait_for("Delete what you changed?");
    println!("asked: {:?}", a.turn().iter().find(|s| s.contains("Nobody can bring")));
    click(&mut a.g, "Delete them");
    a.until("live", is_live);
    assert!(!has(&lock) && !dir.exists() && a.here() == "main" && !a.g.has_locks());

    // the other one: MPSDE is killed
    let lock = t.lock(&mut a);
    let dir = a.app().cfg.dir.clone();
    std::fs::remove_file(dir.join(t.p("gone.c"))).unwrap();
    a.close();
    let v = serde_json::json!({ "lock": lock.to_string(), "dir": a.dir, "saved": t.p("saved.c"), "typed": t.p("typed.c") });
    let mut child = std::process::Command::new(std::env::current_exe().unwrap()).args(["remote::real_locks::a_program_that_is_killed", "--exact", "--ignored", "--nocapture"]).env("MPSDE_TRY_CHILD", v.to_string()).stdout(std::process::Stdio::piped()).spawn().unwrap();
    let ready = std::io::BufReader::new(child.stdout.take().unwrap()).lines().map_while(Result::ok).any(|l| l == "ready");
    child.kill().unwrap();
    println!("the other MPSDE: {}", child.wait().unwrap());
    let _ = std::fs::remove_dir_all(std::env::temp_dir().canonicalize().unwrap().join(format!("mpsde-servers-locks-child-{}", child.id())));
    assert!(ready);
    let project = std::env::var("MPSDE_TRY_OPEN").unwrap();
    let on = |a: &mut Window| {
        a.g.branches = Default::default();
        a.wait_for("changed files");
        click(&mut a.g, &project);
        a.until("locked", |g| g.app.as_ref().is_some_and(|a| a.locked.is_some()) || g.error.is_some());
        assert_eq!(a.g.error, None);
    };
    let check = |a: &mut Window| {
        let on_disk = |a: &mut Window, n: &str| a.on_disk(&t.p(n));
        assert_eq!((on_disk(a, "saved.c").as_deref(), on_disk(a, "same.c").as_deref(), on_disk(a, "gone.c")), (Some("saved before it was killed\n"), Some("same.c\n"), None));
        let p = a.app().cfg.dir.join(t.p("typed.c"));
        a.app().source.open(&p);
        assert_eq!(a.app().source.buf.text, "typed before it was killed\n");
    };
    on(&mut a);
    println!("after the kill: {}", a.app().status);
    check(&mut a);
    a.close();
    // a restart emptied /tmp
    for e in std::fs::read_dir(&a.dir).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().starts_with("mpsde-")) {
        std::fs::remove_dir_all(e.path()).unwrap();
    }
    assert!(!dir.exists());
    on(&mut a);
    check(&mut a);
    // Unlock saves what was typed
    unlock(&mut a);
    click(&mut a.g, "Publish branch");
    let twig = t.published(&mut a);
    click(&mut a.g, "Later");
    let at = t.at(&twig);
    let text = |n: &str| t.text(&at, &t.p(n));
    assert_eq!((text("saved.c").as_deref(), text("typed.c").as_deref(), text("same.c").as_deref(), text("gone.c")), (Some("saved before it was killed\n"), Some("typed before it was killed\n"), Some("same.c\n"), None));
    assert!(!has(&lock));
}

// ---- 3

#[test]
#[ignore = "needs a server"]
fn a_contributor_asks_and_a_maintainer_merges_while_somebody_types() {
    let t = Try::new("int one;\nint two;\nint three;\nint four;\nint five;\n");
    let name = &t.r.name;
    let (mut a, mut b, mut c) = (t.r.window("locks-pa", ANA, name), t.r.window("locks-pb", BEN, name), t.r.window("locks-pc", CORA, name));
    // main is only to be read, and she is offered a lock
    c.at("int two", "int two");
    c.types("x");
    let m = c.app().message.take().unwrap();
    println!("cora is told: {} {}", m.title, m.text);
    assert!(matches!(m.offer, Some(crate::app::Offer::Lock)) && !c.text().contains('x'));
    t.lock(&mut c);
    c.change(name, "int one;\nint two;\nint three;\nint four;\nint coras;\n");
    unlock(&mut c);
    click(&mut c.g, "Publish branch");
    let twig = t.published(&mut c);
    assert!(!seen(&mut c, "Merge into main"));
    click(&mut c.g, "Open pull request");
    let Some(Win::NewPull(n)) = &mut c.g.branches.win else { panic!() };
    // no letter of it is lost on its way
    let title = "Čas začetka 🙂 <b>";
    n.set(title, "Two lines.\nThe second one.");
    c.wait_for("Open it");
    click(&mut c.g, "Open it");
    c.wait_for("Maintainers and admins merge it.");
    let all = c.turn();
    assert!(!all.iter().any(|s| s == "Merge") && all.iter().any(|s| s == "Close the request") && all.iter().any(|s| s.starts_with(title)), "{all:?}");
    let pulls = t.r.client(CORA).pulls(&t.r.place.project, Some(PullState::Open)).unwrap().0;
    let pull = pulls.iter().find(|p| p.branch_id == twig.id).unwrap().clone();
    // nor does the server let her
    let cora = t.r.client(CORA);
    let (_, from, _) = cora.pull(&t.r.place.project, pull.number).unwrap();
    assert_eq!((code(cora.merge_pull(&t.r.place.project, pull.number, &from)), code(cora.merge(&t.main(), &twig.id, &from))), ("forbidden".into(), "forbidden".into()));

    // ben has it open, and ana types on all the time
    b.until("heard of", |g| g.app.as_ref().unwrap().remote.as_ref().unwrap().pulls.iter().any(|p| p.number == pull.number));
    b.ask(Ask::Pull(pull.number));
    b.wait_for("+ int coras;");
    a.at("int one", "int one");
    let mut n = 0;
    let mut types = |a: &mut Window| {
        a.types(&format!("a{n}_"));
        n += 1;
    };
    (0..10).for_each(|_| types(&mut a));
    b.click_last("Merge");
    let start = Instant::now();
    while !b.app().status.contains("is merged into main") {
        assert!(start.elapsed() < Duration::from_secs(20), "{:?}", b.turn());
        types(&mut a);
        b.turn();
        std::thread::sleep(Duration::from_millis(10));
    }
    (0..10).for_each(|_| types(&mut a));
    let text = t.r.same(&mut [&mut a, &mut b], name);
    println!("merged after {:?}, while ana typed {n} words; {text:?}", start.elapsed());
    assert!(text.ends_with("int coras;\n") && (0..n).all(|i| text.matches(&format!("a{i}_")).count() == 1));
    let p = cora.pull(&t.r.place.project, pull.number).unwrap().0;
    assert!(p.state == PullState::Merged && p.title == title && p.description == "Two lines.\nThe second one.", "{p:?}");
    // she looks again
    c.ask(Ask::Pull(pull.number));
    c.wait_for("merged by");
    assert!(!seen(&mut c, "Close the request"));
}

// ---- 4

const BIN: &str = "\0\u{1}";

// Both sides change the same files in all ways that a person has to decide. The branch.
fn both_change(t: &Try) -> Branch {
    let main = t.main();
    let p = |n: &str| t.p(n);
    let long = |n: &str| (0..20).map(|i| format!("{n} line {i}\n")).collect::<String>();
    let set = |all: Vec<(&str, Option<String>)>| {
        let all: Vec<(String, Option<String>)> = all.into_iter().map(|(n, x)| (p(n), x)).collect();
        t.set_all(BEN, &main, &all.iter().map(|(n, x)| (n.as_str(), x.as_deref())).collect::<Vec<_>>());
    };
    let of = |names: &[&'static str], f: &dyn Fn(&str) -> String| names.iter().map(|n| (*n, Some(f(n)))).collect::<Vec<_>>();
    let (cs, bs) = (["c1", "c2", "c3"], ["b1", "b2", "b3"]);
    set([of(&cs, &|_| "1\n2\n3\n".into()), of(&["d1", "d2", "d3", "d4", "r1", "r2", "r3"], &long), of(&bs, &|n| format!("{BIN}{n}"))].concat());
    let (c, theirs, d1) = ("1\nbranch\n3\n", |n: &str| format!("{BIN}branch {n}"), format!("{}branch\n", long("d1")));
    let (b1, b2, b3) = (theirs("b1"), theirs("b2"), theirs("b3"));
    let all = [("c1", Some(c)), ("c2", Some(c)), ("c3", Some(c)), ("d1", Some(&*d1)), ("d2", None), ("d3", None), ("d4", None), ("b1", Some(&*b1)), ("b2", Some(&*b2)), ("b3", Some(&*b3))].map(|(n, x)| (p(n), x));
    let changes: Vec<(&str, Option<&str>)> = all.iter().map(|(n, x)| (n.as_str(), *x)).collect();
    let names = ["r1", "r2", "r3"].map(|n| (p(n), p(&format!("{n}_branch"))));
    let twig = t.branch(CORA, &changes, &names.each_ref().map(|(a, b)| (a.as_str(), b.as_str())));
    set([of(&cs, &|_| "1\nmain\n3\n".into()), vec![("d1", None)], of(&["d2", "d3", "d4"], &|n| format!("{}main\n", long(n))), of(&bs, &|n| format!("{BIN}main {n}"))].concat());
    for n in ["r1", "r2", "r3"] {
        t.r.client(BEN).rename(&main, &p(n), &p(&format!("{n}_main"))).unwrap();
    }
    twig
}

// The first of each is that of the branch, the second that of main, the third is something else.
fn solve(t: &Try, w: &mut Window) {
    let kinds: BTreeMap<String, Kind> = w.app().locked.as_ref().unwrap().note.conflicts.iter().map(|c| (c.conflict.path.clone(), c.conflict.kind)).collect();
    println!("conflicts: {kinds:?}");
    assert_eq!(kinds.len(), 13);
    for (p, k) in &kinds {
        let want = match p.rsplit('/').next().unwrap().as_bytes()[0] {
            b'c' => Kind::Content,
            b'd' => Kind::Deleted,
            b'r' => Kind::Rename,
            _ => Kind::Binary,
        };
        assert_eq!(*k, want, "{p}");
    }
    assert!(w.on_disk(&t.p("c3")).unwrap().contains("<<<<<<<"));
    let pick = |w: &mut Window, n: &str, pick: Pick| {
        let h = w.app().locked.as_mut().unwrap();
        let i = h.note.conflicts.iter().position(|c| c.conflict.path == t.p(n)).unwrap_or_else(|| panic!("no {n}"));
        h.pick(i, pick).unwrap();
    };
    for n in ["c1", "d1", "d4", "r1_main", "b1"] {
        pick(w, n, Pick::Theirs);
    }
    for n in ["c2", "d2", "r2_main", "b2"] {
        pick(w, n, Pick::Ours);
    }
    let own = w.app().cfg.dir.join(&t.dir);
    w.change(&t.p("c3"), "1\nboth\n3\n");
    w.change(&t.p("d3"), "by hand\n");
    pick(w, "d3", Pick::Mine);
    w.app().rename_path(&own.join("r3_main"), "r3_both");
    pick(w, "r3_main", Pick::Mine);
    std::fs::write(own.join("b3"), format!("{BIN}both")).unwrap();
    pick(w, "b3", Pick::Mine);
}

fn check_solved(t: &Try) {
    let main = t.main();
    let has = |n: &str| t.text(&main, &t.p(n));
    let names: Vec<String> = t.files(&main).0.into_keys().filter_map(|p| p.strip_prefix(&format!("{}/", t.dir)).map(String::from)).collect();
    assert_eq!(names, ["b1", "b2", "b3", "c1", "c2", "c3", "d1", "d2", "d3", "r1_branch", "r2_main", "r3_both"]);
    for (n, want) in [("b1", "\0\u{1}branch b1"), ("b2", "\0\u{1}main b2"), ("b3", "\0\u{1}both"), ("c1", "1\nbranch\n3\n"), ("c2", "1\nmain\n3\n"), ("c3", "1\nboth\n3\n"), ("d3", "by hand\n")] {
        assert_eq!(has(n).unwrap(), want, "{n}");
    }
    assert!(has("d1").unwrap().ends_with("branch\n") && has("d2").unwrap().ends_with("main\n"));
}

#[test]
#[ignore = "needs a server"]
fn conflicts_are_solved_and_published_as_a_branch_after_main_went_on() {
    let t = Try::new("one\n");
    let twig = both_change(&t);
    let mut b = t.r.window("locks-ca", BEN, &t.r.name);
    b.ask(Ask::Merge(Box::new(twig.clone()), Box::new(t.main_branch())));
    b.wait_for("Both branches changed the same places in 13 files");
    click(&mut b.g, "Solve conflicts");
    b.wait_for("What both branches changed");
    t.note(&mut b);
    close_list(&mut b);
    solve(&t, &mut b);
    // main goes on meanwhile
    t.set(ANA, &t.main(), &t.r.name, Some("newer\n"));
    let before = t.files(&t.main());
    unlock(&mut b);
    click(&mut b.g, "Merge into main");
    b.wait_for("main was changed after you locked it");
    assert_eq!(t.files(&t.main()), before);
    click(&mut b.g, "Publish branch");
    let solved = t.published(&mut b);
    click(&mut b.g, "Merge into main");
    b.wait_for("into main?");
    b.turn();
    assert!(!seen(&mut b, "Both branches changed"));
    b.click_last("Merge");
    b.until("merged", |g| is_live(g) && g.app.as_ref().unwrap().remote.as_ref().unwrap().store.branch().main);
    check_solved(&t);
    assert_eq!(t.text(&t.main(), &t.r.name).unwrap(), "newer\n");
    // with both parents, nothing of the first branch is left to be merged
    let c = t.r.client(BEN);
    let v = c.version(&t.at(&twig)).unwrap().0.id;
    assert_eq!(code(c.merge(&t.main(), &twig.id, &v)), "nothing_to_merge");
    assert!(t.branches().iter().any(|x| x.id == solved.id));
}

#[test]
#[ignore = "needs a server"]
fn conflicts_are_solved_straight_into_main() {
    let t = Try::new("one\n");
    let twig = both_change(&t);
    let mut b = t.r.window("locks-cb", BEN, &t.r.name);
    b.ask(Ask::Merge(Box::new(twig.clone()), Box::new(t.main_branch())));
    b.wait_for("Both branches changed the same places in 13 files");
    // the branch goes on before the copy for solving is made
    t.set(CORA, &t.at(&twig), &t.r.name, Some("newer in the branch\n"));
    t.r.client(CORA).version(&t.at(&twig)).unwrap();
    click(&mut b.g, "Solve conflicts");
    // it is another version than the one that was looked at
    b.wait_for("Somebody changed it since you looked");
    assert!(b.app().locked.is_none());
    b.wait_for("+ newer in the branch");
    click(&mut b.g, "Solve conflicts");
    b.wait_for("What both branches changed");
    t.note(&mut b);
    close_list(&mut b);
    solve(&t, &mut b);
    unlock(&mut b);
    click(&mut b.g, "Merge into main");
    b.until("merged", |g| is_live(g) && g.app.as_ref().unwrap().status.contains("is merged into main"));
    assert_eq!(b.here(), "main");
    check_solved(&t);
    assert_eq!(t.text(&t.main(), &t.r.name).unwrap(), "newer in the branch\n");
    let v = &t.versions(&t.main(), "")[0];
    println!("version {} {} with {} parents", v["number"], v["reason"], v["parents"].as_array().unwrap().len());
    assert_eq!(v["parents"].as_array().unwrap().len(), 2);
}

// ---- 5

#[test]
#[ignore = "needs a server"]
fn only_an_admin_changes_the_project_file_by_any_route() {
    let t = Try::new("one\n");
    let main = t.main();
    let mpsde = t.before.0.keys().find(|p| p.ends_with(".mpsde")).unwrap().clone();
    let was = t.text(&main, &mpsde).unwrap();
    let other = format!("{was}# {}\n", t.dir);
    let project = &main.project;
    // one of ana's that changes it, and one of cora's that does not
    let anas = t.branch(ANA, &[(&mpsde, Some(&other))], &[]);
    let coras = t.branch(CORA, &[(&t.p("coras.c"), Some("coras\n"))], &[]);
    let newest = |b: &Branch| t.r.client(ANA).version(&t.at(b)).unwrap().0.id;
    let v = newest(&anas);
    let pull = t.r.client(CORA).open_pull(&t.at(&anas), "The project file", "").unwrap();
    for who in [BEN, CORA] {
        let c = t.r.client(who);
        let (name, role) = (&t.r.all[who].1.person.username, if who == BEN { Role::Maintainer } else { Role::Contributor });
        // the server
        let id = Uuid::random();
        let l = c.lock(&main, &id, None).unwrap().lock;
        t.made.borrow_mut().push((id.clone(), l.name));
        let file = |path: &str| (Manifest { path: path.into(), sha256: Sha::of(other.as_bytes()), executable: false }, None);
        let publish = code(c.publish(project, &id, &Publish { files: vec![file(&mpsde)], ..Default::default() }));
        let gone = code(c.publish(project, &id, &Publish { deleted: vec![mpsde.clone()], ..Default::default() }));
        let said = [publish, gone, code(c.lock(&main, &Uuid::random(), Some(&v))), code(c.merge(&main, &anas.id, &v)), code(c.merge_pull(project, pull.number, &v))];
        println!("{name}: publish, delete, lock for a merge, merge, pull request: {said:?}");
        let into_main = if role == Role::Maintainer { "mpsde_admin_only" } else { "forbidden" };
        assert_eq!(said, ["mpsde_admin_only", "mpsde_admin_only", "mpsde_admin_only", into_main, into_main]);
        // and the windows, before they ask it
        let mut w = t.r.window(&format!("locks-m{who}"), who, &t.r.name);
        for ask in [Ask::Merge(Box::new(anas.clone()), Box::new(t.main_branch())), Ask::Pull(pull.number)] {
            w.ask(ask);
            w.wait_for("It changes the .mpsde file, and only an admin of the project may merge that.");
            w.click_last("Not now");
            w.turn();
        }
        t.lock(&mut w);
        let p = w.app().cfg.path.clone();
        w.app().source.open(&p);
        assert!(!w.app().may_edit_source());
        println!("{name} in a lock: {:?}", w.app().message.take().map(|m| m.text));
        std::fs::write(&p, &other).unwrap();
        w.change(&t.r.name, "changed too\n");
        let all = unlock(&mut w);
        assert!(all.iter().any(|s| s.contains("only admins of the project change it")), "{all:?}");
        click(&mut w.g, "Publish branch");
        let b = t.published(&mut w);
        click(&mut w.g, "Later");
        assert_eq!((t.text(&t.at(&b), &mpsde).unwrap(), t.text(&t.at(&b), &t.r.name).unwrap()), (was.clone(), "changed too\n".into()));
    }
    // an admin can; now main has another one than cora's branch
    let mut a = t.r.window("locks-ma", ANA, &t.r.name);
    a.ask(Ask::Pull(pull.number));
    a.wait_for("The project file (");
    a.wait_for(&format!("+ # {}", t.dir));
    a.click_last("Merge");
    a.until("merged", |g| g.app.as_ref().unwrap().status.contains("is merged into main"));
    assert_eq!(t.text(&main, &mpsde).unwrap(), other);
    let v = newest(&t.main_branch());
    for (who, helps) in [(BEN, "or merge mpsde-lock/"), (CORA, "or ask a maintainer to merge mpsde-lock/")] {
        let c = t.r.client(who);
        assert_eq!((code(c.merge(&t.at(&coras), &main.branch, &v)), code(c.lock(&t.at(&coras), &Uuid::random(), Some(&v)))), ("mpsde_admin_only".into(), "mpsde_admin_only".into()));
        let mut w = t.r.window(&format!("locks-n{who}"), who, &t.r.name);
        go(&mut w, &coras);
        w.ask(Ask::Merge(Box::new(t.main_branch()), Box::new(coras.clone())));
        w.wait_for("only admins may bring that into another branch");
        let all = w.turn();
        let s = all.iter().find(|s| s.contains("only admins may")).unwrap();
        println!("{} is told: {s}", t.r.all[who].1.person.username);
        assert!(s.contains(helps));
        w.click_last("Not now");
        w.turn();
        if who == BEN {
            continue;
        }
        // what helps does help: ben merges the branch, and the .mpsde file of main stays
        let mut b = t.r.window("locks-mb", BEN, &t.r.name);
        b.ask(Ask::Merge(Box::new(coras.clone()), Box::new(t.main_branch())));
        b.wait_for("+ coras");
        b.click_last("Merge");
        b.until("merged", |g| g.app.as_ref().unwrap().status.contains("is merged into main"));
        assert_eq!((t.text(&main, &mpsde).unwrap(), t.text(&main, &t.p("coras.c")).unwrap()), (other.clone(), "coras\n".into()));
    }
    // and an admin brings it into the branch
    a.ask(Ask::Merge(Box::new(t.main_branch()), Box::new(coras.clone())));
    a.wait_for("Merge main into");
    a.click_last("Merge");
    a.until("merged", |g| g.app.as_ref().unwrap().status.contains("main is merged into"));
    assert_eq!(t.text(&t.at(&coras), &mpsde).unwrap(), other);
    let rev = t.entries(&main).into_iter().find(|f| f.path == mpsde).unwrap().rev;
    t.r.client(ANA).save_project(&main, &mpsde, &was, Some(rev)).unwrap();
}

// ---- 6

#[test]
#[ignore = "needs a server"]
fn a_branch_is_deleted_while_somebody_types_in_it() {
    let t = Try::new("one\n");
    let twig = t.branch(CORA, &[(&t.r.name, Some("coras\n"))], &[]);
    let mut b = t.r.window("locks-db", BEN, &t.r.name);
    go(&mut b, &twig);
    t.r.show(&mut b, &t.r.name);
    b.at("coras", "coras");
    let start = Instant::now();
    let c = t.r.client(CORA);
    let at = t.at(&twig);
    let gone = at.clone();
    let worker = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(700));
        c.delete_branch(&gone).unwrap();
    });
    let mut n = 0;
    while !b.app().message.as_ref().is_some_and(|m| m.title == "This branch is gone") {
        assert!(start.elapsed() < Duration::from_secs(20), "{n} words, {:?}, {:?}", b.app().message.take().map(|m| (m.title, m.text)), b.turn());
        let word = format!(" w{n}_");
        b.types(&word);
        if b.text().contains(&word) {
            n += 1;
        }
        std::thread::sleep(Duration::from_millis(3));
    }
    worker.join().unwrap();
    println!("ben is told after {n} words: {:?}", b.app().message.take().map(|m| m.text));
    let mine = b.text();
    let offers = b.app().remote.as_ref().unwrap().typing.offers.clone();
    // the last version of the branch has what the server took
    let last = &t.versions(&at, "")[0];
    println!("version {} {}", last["number"], last["reason"]);
    let files = t.r.client(ANA).call(&Request::new("GET", format!("/projects/{}/versions/{}/files", at.project, last["id"].as_str().unwrap()))).unwrap();
    let files: Value = serde_json::from_slice(&files).unwrap();
    let f: FileEntry = serde_json::from_value(files["files"].as_array().unwrap().iter().find(|f| f["path"] == t.r.name.as_str()).unwrap().clone()).unwrap();
    let there = String::from_utf8(t.r.client(ANA).fetch(&at.project, std::slice::from_ref(&f.sha256), |_| ()).unwrap()[&f.sha256].to_vec()).unwrap();
    let stored = (0..n).filter(|i| there.matches(&format!("w{i}_")).count() == 1).count();
    println!("{stored} of {n} words are in the last version, {} offers: {:?}", offers.len(), offers.iter().map(|o| &o.why).collect::<Vec<_>>());
    assert!(n > 10 && (0..n).all(|i| mine.contains(&format!("w{i}_"))), "what is open stays");
    assert!(stored == n || offers.iter().any(|o| (0..n).all(|i| there.contains(&format!("w{i}_")) || o.mine.contains(&format!("w{i}_")))), "{offers:?}");
    // and in main it is offered again
    b.ask(Ask::Open(None));
    b.until("main", |g| is_live(g) && g.app.as_ref().unwrap().remote.as_ref().unwrap().store.branch().main);
    let left = b.app().remote.as_ref().unwrap().typing.offers.len();
    assert_eq!(left, offers.len());
}

#[test]
#[ignore = "needs a server and the project's compiler"]
fn somebody_elses_code_is_asked_about_before_it_is_built() {
    let t = Try::new("one\n");
    let twig = t.branch(CORA, &[(&t.r.name, Some("coras\n"))], &[]);
    let (cora, ana) = (&t.r.all[CORA].1.person.display_name, &t.r.all[ANA].1.person.display_name);
    let mut b = t.r.window("locks-qb", BEN, &t.r.name);
    b.build_with_a_yes();
    go(&mut b, &twig);
    b.app().start_build();
    b.wait_for(&format!("written by {cora}"));
    click(&mut b.g, "Let them run");
    assert!(b.built());
    b.app().start_build();
    assert!(b.built(), "asked once");
    // ana types a letter in it, which is in no version yet
    let mut a = t.r.window("locks-qa", ANA, &t.r.name);
    go(&mut a, &twig);
    t.r.show(&mut a, &t.r.name);
    a.at("coras", "coras");
    a.types("!");
    a.until("stored", |g| g.app.as_ref().unwrap().remote.as_ref().unwrap().typing.live.unsent() == (0, 0));
    println!("people: {:?}", t.r.client(BEN).snapshot(&t.at(&twig)).unwrap().people.iter().map(|p| &p.username).collect::<Vec<_>>());
    b.app().start_build();
    b.wait_for(&format!("was changed by {ana} since you let it run"));
    click(&mut b.g, "Cancel");
    assert!(!b.built());
    b.app().start_build();
    b.wait_for(&format!("was changed by {ana} since you let it run"));
    click(&mut b.g, "Let them run");
    assert!(b.built());
    // main is everybody's
    go(&mut b, &t.main_branch());
    b.app().start_build();
    assert!(b.built());
}

// ---- 7

// Between MPSDE and the server: whatever comes goes on, but the answers to some requests are lost.
struct Between {
    fake: Fake,
    cert: Cert,
    // the ends of the addresses whose answer is lost, once for each entry
    lose: Arc<Mutex<Vec<String>>>,
    // the status of the answers that were lost, and those of the same addresses that got through
    lost: Arc<Mutex<Vec<(String, u16)>>>,
    through: Arc<Mutex<Vec<(String, u16)>>>,
    asked: Arc<Mutex<Vec<(String, u16)>>>,
    broken: Arc<AtomicUsize>,
}

impl Between {
    fn new(to: &Server) -> Between {
        let cert = Cert::own(false);
        let (lose, lost, through, asked, broken) = (Arc::new(Mutex::new(Vec::<String>::new())), Arc::<Mutex<Vec<_>>>::default(), Arc::<Mutex<Vec<_>>>::default(), Arc::<Mutex<Vec<_>>>::default(), Arc::<AtomicUsize>::default());
        let (to, all) = (to.clone(), (lose.clone(), lost.clone(), through.clone(), asked.clone(), broken.clone()));
        let fake = Fake::start(&cert, false, move |a, s| {
            let (lose, lost, through, asked, broken) = &all;
            let path = format!("{} {}", a.method, a.path);
            let cut = {
                let mut l = lose.lock().unwrap();
                l.iter().position(|e| path.ends_with(e.as_str())).map(|i| l.remove(i))
            };
            let r = pass(&to, a, s, cut.is_some());
            asked.lock().unwrap().push((path.clone(), *r.as_ref().unwrap_or(&0)));
            match r {
                // asked too often: nothing was done, so there is nothing to lose yet
                Ok(429) => lose.lock().unwrap().extend(cut),
                Ok(status) => if cut.is_some() { lost } else { through }.lock().unwrap().push((path, status)),
                Err(_) => drop(broken.fetch_add(1, Ordering::Relaxed)),
            }
        });
        Between { fake, cert, lose, lost, through, asked, broken }
    }

    // The server at this address, for whoever has this PAT.
    fn server(&self, of: &Server) -> Server {
        Server { pat: of.pat.clone(), ..self.fake.server(Some(&self.cert)) }
    }

    fn lose(&self, ends: &[&str]) {
        self.lost.lock().unwrap().clear();
        self.through.lock().unwrap().clear();
        *self.lose.lock().unwrap() = ends.iter().map(|s| s.to_string()).collect();
    }

    // How often everything was asked for that counts as heavy (30 a minute for one person), and was refused.
    fn heavy(&self) -> BTreeMap<String, (usize, usize)> {
        let mut all = BTreeMap::new();
        for (p, status) in self.asked.lock().unwrap().iter() {
            let end = p.split('?').next().unwrap().rsplit('/').next().unwrap();
            if ["snapshot", "versions", "locks", "publish", "compare", "merge"].contains(&end) && !(p.starts_with("GET") && end != "compare") {
                let n: &mut (usize, usize) = all.entry(end.into()).or_default();
                *(if *status == 429 { &mut n.1 } else { &mut n.0 }) += 1;
            }
        }
        all
    }

    // What was lost, and how the request to the same address went after it.
    fn went(&self, end: &str) -> (Vec<u16>, Vec<u16>) {
        let of = |all: &Mutex<Vec<(String, u16)>>| all.lock().unwrap().iter().filter(|(p, _)| p.ends_with(end)).map(|x| x.1).collect();
        assert!(self.lose.lock().unwrap().is_empty(), "nothing was lost");
        (of(&self.lost), of(&self.through))
    }
}

// The status of the answer. `cut`: the server has done it, and nobody hears of it.
fn pass(to: &Server, a: &Asked, s: &mut Stream, cut: bool) -> std::io::Result<u16> {
    let mut link = connect(&to.address, to.fingerprint.as_ref(), Duration::from_secs(90), &Arc::new(AtomicBool::new(false))).map_err(|e| std::io::Error::other(e.to_string()))?;
    let head: String = a.head.split_inclusive("\r\n").map(|l| if l.starts_with("Host: ") { format!("Host: {}\r\n", to.address) } else { l.into() }).collect();
    link.write_all(head.as_bytes())?;
    link.write_all(&a.body)?;
    link.flush()?;
    if a.head.contains("Upgrade: websocket") {
        // both ways until one of them ends
        link.sock.tcp.set_read_timeout(Some(Duration::from_millis(3)))?;
        link.sock.live_now();
        s.sock.set_read_timeout(Some(Duration::from_millis(3)))?;
        let mut buf = [0; 64 * 1024];
        loop {
            for there in [true, false] {
                let got = if there { link.read(&mut buf) } else { s.read(&mut buf) };
                match got {
                    Ok(0) => return Ok(101),
                    Ok(n) if there => s.write_all(&buf[..n]).and_then(|_| s.flush())?,
                    Ok(n) => link.write_all(&buf[..n]).and_then(|_| link.flush())?,
                    Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
                    Err(e) => return Err(e),
                }
            }
        }
    }
    let mut answer = Vec::new();
    // a server that ends without a goodbye has said all the same
    let r = link.read_to_end(&mut answer);
    if answer.is_empty() {
        r?;
    }
    let status = std::str::from_utf8(answer.get(9..12).unwrap_or_default()).ok().and_then(|s| s.parse().ok()).unwrap_or(0);
    if !cut || status == 429 {
        s.write_all(&answer)?;
    }
    Ok(status)
}

#[test]
#[ignore = "needs a server"]
fn what_was_done_but_not_answered_happens_once() {
    let t = Try::new("one\n");
    let main = t.main();
    let c = t.r.client(BEN);
    let between = Between::new(&t.r.all[BEN].0);
    let mut b = t.r.window_at("locks-lost", BEN, &t.r.name, between.server(&t.r.all[BEN].0));
    let locks = || c.locks(&main.project).unwrap();
    // the merges among the newest versions: by their ids, as an old one falls out when a new one comes
    let merges = || t.versions(&main, "").iter().filter(|v| v["parents"].as_array().unwrap().len() == 2).map(|v| v["id"].to_string()).collect::<BTreeSet<_>>();
    let new = |was: &BTreeSet<String>| merges().difference(was).count();
    let into_main = format!("branches/{}/merge", main.branch);

    let before = locks().len();
    between.lose(&["/locks"]);
    let id = t.lock(&mut b);
    println!("lock: {:?}", between.went("/locks"));
    assert_eq!(between.went("/locks"), (vec![201], vec![200]));
    assert!(locks().len() == before + 1 && locks().iter().any(|l| l.id == id));

    std::fs::create_dir(b.app().cfg.dir.join(&t.dir)).unwrap();
    b.change(&t.p("new.c"), "new\n");
    unlock(&mut b);
    let twigs = t.branches().len();
    between.lose(&["/publish"]);
    click(&mut b.g, "Publish branch");
    let twig = t.published(&mut b);
    println!("publish: {:?}", between.went("/publish"));
    assert_eq!(between.went("/publish"), (vec![201], vec![200]));
    assert_eq!((t.branches().len(), locks().len()), (twigs + 1, before));
    assert_eq!(t.text(&t.at(&twig), &t.p("new.c")).unwrap(), "new\n");

    let was = merges();
    between.lose(&["/merge"]);
    click(&mut b.g, "Merge into main");
    b.wait_for("into main?");
    b.click_last("Merge");
    b.until("merged", |g| is_live(g) && g.app.as_ref().unwrap().remote.as_ref().unwrap().store.branch().main);
    println!("merge: {:?}", between.went(&into_main));
    assert_eq!(between.went(&into_main), (vec![200], vec![409]));
    assert_eq!((new(&was), t.text(&main, &t.p("new.c")).unwrap()), (1, "new\n".into()));

    // a pull request: opened once, and merged once
    let two = t.branch(CORA, &[(&t.p("pull.c"), Some("pull\n"))], &[]);
    between.lose(&["/pulls", "/merge"]);
    b.ask(Ask::NewPull(Box::new(two.clone())));
    let Some(Win::NewPull(n)) = &mut b.g.branches.win else { panic!() };
    n.set("Lost", "");
    b.wait_for("Open it");
    click(&mut b.g, "Open it");
    b.wait_for("+ pull");
    let mine: Vec<_> = c.pulls(&main.project, None).unwrap().0.into_iter().filter(|p| p.branch_id == two.id).collect();
    assert_eq!(mine.len(), 1);
    let was = merges();
    b.click_last("Merge");
    b.until("merged", |g| g.app.as_ref().unwrap().status.contains("is merged into main"));
    let end = format!("pulls/{}/merge", mine[0].number);
    println!("pull request: opened {:?}, merged {:?}", between.went("/pulls"), between.went(&end));
    assert_eq!(between.went(&end), (vec![200], vec![200]));
    assert_eq!((new(&was), c.pull(&main.project, mine[0].number).unwrap().0.state), (1, PullState::Merged));

    // a solved merge, straight into main
    t.set(ANA, &main, &t.p("both.c"), Some("1\n2\n3\n"));
    let three = t.branch(CORA, &[(&t.p("both.c"), Some("1\nbranch\n3\n"))], &[]);
    t.set(ANA, &main, &t.p("both.c"), Some("1\nmain\n3\n"));
    b.ask(Ask::Merge(Box::new(three), Box::new(t.main_branch())));
    b.wait_for("Both branches changed the same places in 1 file");
    between.lose(&["/locks", "/publish"]);
    click(&mut b.g, "Solve conflicts");
    b.wait_for("What both branches changed");
    t.note(&mut b);
    close_list(&mut b);
    b.change(&t.p("both.c"), "1\nboth\n3\n");
    unlock(&mut b);
    let was = merges();
    click(&mut b.g, "Merge into main");
    b.until("merged", |g| is_live(g) && g.app.as_ref().unwrap().status.contains("is merged into main"));
    println!("solved: {:?} {:?}", between.went("/locks"), between.went("/publish"));
    assert_eq!((between.went("/locks"), between.went("/publish")), ((vec![201], vec![200]), (vec![201], vec![200])));
    assert_eq!((new(&was), t.text(&main, &t.p("both.c")).unwrap(), locks().len()), (1, "1\nboth\n3\n".into(), before));
    println!("heavy requests, done and refused: {:?}", between.heavy());
    println!("connections that broke on their own: {}", between.broken.load(Ordering::Relaxed));
}
