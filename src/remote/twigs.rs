// For the tests: the published branches, locks, merges and pull requests of the server in `team`
// (C8, C9 and C23 to C33). Its merges know whole files only: one that both sides changed is a conflict.

use crate::remote::api::{Content, Sha};
use crate::remote::fake::{error, http};
use crate::remote::host::Host;
use crate::remote::names;
use crate::remote::team::{Entry, MAIN, State, Told, uuid};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::mem::swap;

// What State has of a branch that is not asked for just now.
pub struct Twig {
    pub id: u32,
    pub name: String,
    pub by: String,
    pub files: Vec<Entry>,
    pub folders: Vec<String>,
    pub host: Host,
    told: Told,
}

// A version: `files` as they were then.
#[derive(Clone)]
pub struct Made {
    pub branch: u32,
    pub parents: Vec<usize>,
    pub files: Vec<Entry>,
}

pub struct Taken {
    pub id: String,
    pub name: String,
    pub by: String,
    pub branch: u32,
    pub version: usize,
    pub merge_from: Option<usize>,
}

pub struct Pulled {
    pub number: usize,
    pub title: String,
    pub description: String,
    pub state: &'static str,
    // the version it was merged with
    pub merged: Option<usize>,
    pub author: String,
    pub branch: u32,
    pub name: String,
}

const WHEN: &str = "2026-12-26T20:41:05Z";

fn person(who: &str) -> Value {
    json!({ "username": who, "display_name": format!("{who} K.") })
}

fn number(v: &Value) -> Option<u32> {
    u32::from_str_radix(v.as_str()?.get(..8)?, 16).ok()
}

struct Outcome {
    // the version it goes into, and the one it comes from
    into: usize,
    from: usize,
    base: usize,
    merged: Vec<(String, Option<Entry>)>,
    conflicts: Vec<Value>,
}

impl Outcome {
    fn changes_mpsde(&self) -> bool {
        self.merged.iter().map(|m| m.0.as_str()).chain(self.conflicts.iter().map(|c| c["path"].as_str().unwrap())).any(names::is_project_name)
    }

    fn json(&self) -> Value {
        let merged: Vec<Value> = self.merged.iter().map(|(p, f)| json!({ "path": p, "sha256": f.as_ref().map(|f| f.sha.to_string()), "size": f.as_ref().map(|f| f.size), "executable": f.as_ref().map(|f| f.executable) })).collect();
        json!({ "from": version_id(self.from), "into": version_id(self.into), "base": version_id(self.base), "clean": self.conflicts.is_empty(), "changes_mpsde": self.changes_mpsde(), "merged": merged, "conflicts": self.conflicts })
    }
}

fn version_id(n: usize) -> String {
    uuid(500 + n as u32)
}

impl State {
    // `f` with files, folders and host of this branch. None: there is no such branch.
    pub fn with<R>(&mut self, branch: u32, f: impl FnOnce(&mut State) -> R) -> Option<R> {
        if branch == self.here {
            return Some(f(self));
        }
        let i = self.twigs.iter().position(|t| t.id == branch)?;
        self.exchange(i);
        let before = std::mem::replace(&mut self.here, branch);
        let r = f(self);
        self.here = before;
        self.exchange(i);
        Some(r)
    }

    fn exchange(&mut self, i: usize) {
        let t = &mut self.twigs[i];
        swap(&mut t.files, &mut self.files);
        swap(&mut t.folders, &mut self.folders);
        swap(&mut t.host, &mut self.host);
        swap(&mut t.told, &mut self.told);
    }

    // Where a live connection is.
    pub fn branch_of(&self, conn: u32) -> u32 {
        self.twigs.iter().find(|t| t.host.has(conn)).map_or(MAIN, |t| t.id)
    }

    pub fn walk_over(&mut self, conn: u32, v: &Value) {
        let (from, to) = (self.branch_of(conn), number(&v["branch"]));
        if v["type"] == "join" && to != Some(from) && self.twigs.iter().any(|t| Some(t.id) == to) || v["type"] == "join" && to == Some(MAIN) && from != MAIN {
            let c = self.with(from, |s| s.host.give_up(conn)).unwrap().unwrap();
            self.with(to.unwrap(), |s| s.host.take_over(conn, c));
        }
    }

    fn say_all(&mut self, v: Value) {
        self.host.say(v.clone());
        self.twigs.iter_mut().for_each(|t| t.host.say(v.clone()));
    }

    // ---- versions

    // The branch as it is now. False: that is its newest one already.
    pub fn version(&mut self, more: &[usize]) -> (usize, bool) {
        let now: Vec<_> = self.files.iter().map(|f| (f.path.clone(), f.sha.clone())).collect();
        let last = self.newest(self.here);
        if let Some(n) = last.filter(|n| self.versions[n - 1] == now && more.is_empty()) {
            return (n, false);
        }
        self.versions.push(now);
        self.made.push(Made { branch: self.here, parents: last.into_iter().chain(more.iter().copied()).collect(), files: self.files.clone() });
        (self.versions.len(), true)
    }

    fn newest(&self, branch: u32) -> Option<usize> {
        self.made.iter().rposition(|m| m.branch == branch).map(|i| i + 1)
    }

    pub fn version_json(&self, n: usize) -> Value {
        json!({ "id": version_id(n), "number": n, "branch": "main", "made_at": WHEN, "reason": "asked", "people": [], "files_changed": 1, "parents": [], "restored_from": null })
    }

    fn version_of(&self, v: &Value) -> Option<usize> {
        number(v).and_then(|n| n.checked_sub(500)).map(|n| n as usize).filter(|n| (1..=self.made.len()).contains(n))
    }

    fn before(&self, n: usize) -> BTreeSet<usize> {
        let mut all = BTreeSet::from([n]);
        let mut open = vec![n];
        while let Some(n) = open.pop() {
            open.extend(self.made[n - 1].parents.iter().filter(|p| all.insert(**p)));
        }
        all
    }

    fn outcome(&mut self, from: usize, into: usize) -> Outcome {
        let base = *self.before(from).intersection(&self.before(into)).last().unwrap();
        let of = |n: usize, p: &str| self.made[n - 1].files.iter().find(|f| f.path == p).cloned();
        let paths: BTreeSet<String> = [base, from, into].iter().flat_map(|n| self.made[n - 1].files.iter().map(|f| f.path.clone())).collect();
        let (mut merged, mut both) = (Vec::new(), Vec::new());
        for p in paths {
            let [b, theirs, ours] = [base, from, into].map(|n| of(n, &p));
            let sha = |f: &Option<Entry>| f.as_ref().map(|f| f.sha.clone());
            if sha(&theirs) == sha(&b) || sha(&theirs) == sha(&ours) {
                continue;
            }
            if sha(&ours) == sha(&b) { merged.push((p, theirs)) } else { both.push((p, b, ours, theirs)) }
        }
        let mut conflicts = Vec::new();
        let whole = |p: &str, f: &Option<Entry>| f.as_ref().map(|f| json!({ "path": p, "sha256": f.sha.to_string(), "size": f.size, "executable": f.executable }));
        // a file on one side where the other one has a folder: what is in the folder merges by itself
        let has = |n: usize, p: &str| self.made[n - 1].files.iter().any(|f| f.path.starts_with(&format!("{p}/")));
        merged.retain(|(p, theirs)| {
            let folder = theirs.is_some() && has(into, p);
            if folder {
                conflicts.push(json!({ "path": p, "kind": "folder", "message": "It is a file on one side and a folder on the other.", "base": null, "ours": null, "theirs": whole(p, theirs), "marked": null }));
            }
            !folder
        });
        for f in self.made[into - 1].files.iter().filter(|f| has(from, &f.path)) {
            conflicts.push(json!({ "path": f.path, "kind": "folder", "message": "It is a file on one side and a folder on the other.", "base": null, "ours": whole(&f.path, &Some(f.clone())), "theirs": null, "marked": null }));
        }
        for (p, b, ours, theirs) in both {
            let text = |f: &Option<Entry>| f.as_ref().and_then(|f| std::str::from_utf8(&self.contents[&f.sha]).ok().filter(|t| !t.contains('\0')).map(str::to_string));
            let mut marked = None;
            let kind = match (&ours, &theirs) {
                (Some(_), Some(_)) => match (text(&ours), text(&theirs)) {
                    (Some(a), Some(b)) => {
                        let t: Content = format!("<<<<<<< ours\n{a}=======\n{b}>>>>>>> theirs\n").into_bytes().into();
                        marked = Some(Sha::of(&t));
                        self.contents.insert(Sha::of(&t), t);
                        "content"
                    }
                    _ => "binary",
                },
                _ => "deleted",
            };
            conflicts.push(json!({ "path": p, "kind": kind, "message": "Both sides changed it.", "base": whole(&p, &b), "ours": whole(&p, &ours), "theirs": whole(&p, &theirs), "marked": marked.map(|m| m.to_string()) }));
        }
        Outcome { into, from, base, merged, conflicts }
    }

    // ---- lists

    fn branch_json(&self, id: u32) -> Value {
        let t = self.twigs.iter().find(|t| t.id == id);
        json!({ "id": uuid(id), "name": t.map_or("main", |t| &t.name), "main": t.is_none(), "created_by": t.map(|t| person(&t.by)), "created_at": WHEN, "from_branch": t.map(|_| "main"), "version": null, "changed_at": WHEN,
            "open_pull": self.pulls.iter().find(|p| p.branch == id && p.state == "open").map(|p| p.number) })
    }

    pub fn branch_list(&self) -> Value {
        json!([MAIN].into_iter().chain(self.twigs.iter().rev().map(|t| t.id)).map(|id| self.branch_json(id)).collect::<Vec<_>>())
    }

    fn pull_json(&self, p: &Pulled, all: bool) -> Value {
        let mut v = json!({ "number": p.number, "title": p.title, "state": p.state, "author": person(&p.author), "branch_id": uuid(p.branch), "branch": p.name, "opened_at": WHEN, "ended_at": null, "ended_by": null, "merged_version": null });
        if all {
            v["description"] = json!(p.description);
        }
        v
    }

    pub fn open_pulls(&self) -> Value {
        json!(self.pulls.iter().rev().filter(|p| p.state == "open").map(|p| self.pull_json(p, false)).collect::<Vec<_>>())
    }

    // Somebody else publishes a branch: main with these files changed or new.
    pub fn publish_as(&mut self, who: &str, files: &[(&str, &str)]) -> u32 {
        let (n, _) = self.version(&[]);
        let mut now = self.made[n - 1].files.clone();
        for (p, t) in files {
            let content: Content = t.as_bytes().into();
            self.replace(&mut now, p, content, false, None);
        }
        let name = self.lock_name(who);
        self.sprout(name, who, now, Vec::new(), &[n])
    }

    // `id`: of a file that was renamed.
    fn replace(&mut self, files: &mut Vec<Entry>, path: &str, content: Content, executable: bool, id: Option<u32>) {
        let (sha, size) = (Sha::of(&content), content.len());
        self.contents.insert(sha.clone(), content);
        match files.iter_mut().find(|f| f.path == path) {
            Some(f) => (f.sha, f.size, f.executable, f.rev) = (sha, size, executable, f.rev + 1),
            None => {
                self.ids += 1;
                files.push(Entry { id: id.unwrap_or(self.ids), path: path.into(), sha, size, executable, rev: 1 });
            }
        }
    }

    fn lock_name(&self, who: &str) -> String {
        format!("mpsde-lock/2026-12-26T20-41-{:02}_{who}", self.locks.len() + self.twigs.len() + self.made.len())
    }

    // A new branch with these files.
    fn sprout(&mut self, name: String, who: &str, files: Vec<Entry>, folders: Vec<String>, parents: &[usize]) -> u32 {
        self.ids += 1;
        let id = 2000 + self.ids;
        self.twigs.push(Twig { id, name, by: who.into(), files: Vec::new(), folders: Vec::new(), host: Host::new(&[]), told: Default::default() });
        self.with(id, |s| {
            s.host.branch = json!(uuid(id));
            s.host.wrote.insert(who.into());
            s.folders = folders;
            for f in &files {
                if let Some(t) = std::str::from_utf8(&s.contents[&f.sha]).ok().filter(|t| !t.contains('\0') && !names::is_project_name(&f.path)) {
                    s.host.add(f.id, &f.path, t);
                }
            }
            s.files = files;
            s.settle();
            s.versions.push(s.files.iter().map(|f| (f.path.clone(), f.sha.clone())).collect());
            s.made.push(Made { branch: id, parents: parents.to_vec(), files: s.files.clone() });
        });
        self.tell_branch(id, false);
        id
    }

    fn tell_branch(&mut self, id: u32, deleted: bool) {
        let v = json!({ "type": "branch", "branch": self.branch_json(id), "deleted": deleted });
        self.say_all(v);
    }

    fn tell_pull(&mut self, n: usize) {
        let v = json!({ "type": "pull", "pull": self.pull_json(&self.pulls[n - 1], false) });
        self.say_all(v);
    }

    pub fn delete_twig(&mut self, id: u32) {
        self.tell_branch(id, true);
        let Some(i) = self.twigs.iter().position(|t| t.id == id) else { return };
        let mut t = self.twigs.remove(i);
        for conn in t.host.conns() {
            t.host.say(json!({ "type": "left", "reason": "branch_deleted" }));
            let c = t.host.give_up(conn).unwrap();
            self.host.take_over(conn, c);
        }
        self.pulls.iter_mut().filter(|p| p.branch == id && p.state == "open").for_each(|p| p.state = "closed");
    }

    // ---- merging

    // Has the branch edits that are not in this version?
    fn went_on(&mut self, branch: u32, n: usize) -> bool {
        let then: Vec<_> = self.made[n - 1].files.iter().map(|f| (f.path.clone(), f.sha.clone())).collect();
        self.with(branch, |s| s.files.iter().map(|f| (f.path.clone(), f.sha.clone())).ne(then)).unwrap()
    }

    // A new version of this branch, with another one in it.
    fn become_merged(&mut self, into: u32, files: Vec<Entry>, from: usize) -> usize {
        let n = self.with(into, |s| {
            s.why = "merge";
            s.files.retain(|x| files.iter().any(|f| f.path == x.path));
            for f in files {
                match s.files.iter().position(|x| x.path == f.path) {
                    Some(i) => {
                        s.files[i].executable = f.executable;
                        if s.files[i].sha != f.sha {
                            let c = s.contents[&f.sha].clone();
                            s.put(&f.path, &c);
                        }
                    }
                    None => {
                        if let Some(t) = std::str::from_utf8(&s.contents[&f.sha]).ok().filter(|t| !t.contains('\0') && !names::is_project_name(&f.path)) {
                            s.host.add(f.id, &f.path, t);
                        }
                        s.files.push(f);
                    }
                }
            }
            s.settle();
            s.why = "edit";
            let (n, _) = s.version(&[from]);
            let mut v = s.version_json(n);
            v["reason"] = json!("merge");
            s.host.say(json!({ "type": "version", "version": v }));
            n
        });
        // every request that is in main now is done
        let n = n.unwrap();
        for i in 0..self.pulls.len() {
            let of = self.pulls[i].branch;
            if into == MAIN && self.pulls[i].state == "open" && let Some(v) = self.newest(of) && self.before(n).contains(&v) && !self.went_on(of, v) {
                self.pulls[i].state = "merged";
                self.tell_pull(i + 1);
            }
        }
        n
    }

    fn merge(&mut self, role: &str, from: u32, seen: &Value, into: u32) -> Vec<u8> {
        if role == "contributor" && into == MAIN {
            return error(403, "forbidden", json!({}));
        }
        let Some(newest) = self.newest(from) else { return error(404, "not_found", json!({})) };
        if self.version_of(seen) != Some(newest) {
            return error(409, "moved_on", json!({}));
        }
        let Some((target, _)) = self.with(into, |s| s.version(&[])) else { return error(404, "not_found", json!({})) };
        let o = match self.may_merge(role, newest, target) {
            Ok(o) => o,
            Err(e) => return e,
        };
        if !o.conflicts.is_empty() {
            return error(409, "not_clean", json!({}));
        }
        let mut files = self.made[target - 1].files.clone();
        for (p, f) in o.merged {
            files.retain(|x| x.path != p);
            files.extend(f);
        }
        let n = self.become_merged(into, files, newest);
        let newer = self.went_on(from, newest);
        http(200, json!({ "version": self.version_json(n), "seq": 1, "newer_edits": newer }).to_string())
    }

    fn may_merge(&mut self, role: &str, from: usize, into: usize) -> Result<Outcome, Vec<u8>> {
        if self.before(into).contains(&from) {
            return Err(error(409, "nothing_to_merge", json!({})));
        }
        let o = self.outcome(from, into);
        if o.changes_mpsde() && role != "admin" { Err(error(403, "mpsde_admin_only", json!({}))) } else { Ok(o) }
    }

    // What is asked about branches, locks and pull requests. None: something else.
    pub fn about_branches(&mut self, method: &str, path: &str, v: &Value, who: &str) -> Option<Vec<u8>> {
        let role = self.role_of(who).to_string();
        let ok = |v: Value| http(200, v.to_string());
        let gone = || error(404, "not_found", json!({}));
        let (path, query) = path.split_once('?').unwrap_or((path, ""));
        let asked = |k: &str| query.split('&').find_map(|q| q.strip_prefix(&format!("{k}="))).map(|v| json!(v)).unwrap_or_default();
        let parts: Vec<&str> = path.split('/').collect();
        Some(match (method, &parts[..]) {
            ("GET", ["branches"]) => ok(json!({ "items": self.branch_list() })),
            ("DELETE", ["branches", id]) => {
                let id = number(&json!(id)).unwrap();
                match self.twigs.iter().find(|t| t.id == id) {
                    None if id == MAIN => error(403, "main_protected", json!({})),
                    None => gone(),
                    Some(t) if t.by != who && role != "admin" => error(403, "forbidden", json!({})),
                    Some(_) => {
                        self.delete_twig(id);
                        http(204, "")
                    }
                }
            }
            ("GET", ["versions", id, "files"]) => match self.version_of(&json!(id)) {
                Some(n) => ok(json!({ "version": self.version_json(n), "files": self.made[n - 1].files.iter().map(|f| self.entry(f)).collect::<Vec<_>>() })),
                None => gone(),
            },
            ("POST", ["branches", id, "locks"]) => {
                let branch = number(&json!(id)).unwrap();
                let Some((n, _)) = self.with(branch, |s| s.version(&[])) else { return Some(gone()) };
                let merge_from = self.version_of(&v["merge_from"]);
                let id = v["id"].as_str().expect("a lock needs an id").to_string();
                if let Some(l) = self.locks.iter().find(|l| l.id == id) {
                    if l.by != who || l.branch != branch || l.merge_from != merge_from {
                        return Some(error(409, "conflict", json!({})));
                    }
                    let (n, lock) = (l.version, self.lock_json(l));
                    let merge = merge_from.map(|from| self.outcome(from, n).json());
                    return Some(ok(json!({ "lock": lock, "files": self.made[n - 1].files.iter().map(|f| self.entry(f)).collect::<Vec<_>>(), "folders": self.with(branch, |s| s.folders.clone()), "merge": merge })));
                }
                let mut merge = Value::Null;
                if let Some(from) = merge_from {
                    let of = self.made[from - 1].branch;
                    if self.newest(of) != Some(from) {
                        return Some(error(409, "moved_on", json!({})));
                    }
                    match self.may_merge(&role, from, n) {
                        Ok(o) => merge = o.json(),
                        Err(e) => return Some(e),
                    }
                }
                let l = Taken { id, name: self.lock_name(who), by: who.into(), branch, version: n, merge_from };
                let lock = self.lock_json(&l);
                self.locks.push(l);
                let folders = self.with(branch, |s| s.folders.clone());
                http(201, json!({ "lock": lock, "files": self.made[n - 1].files.iter().map(|f| self.entry(f)).collect::<Vec<_>>(), "folders": folders, "merge": merge }).to_string())
            }
            ("GET", ["locks"]) => ok(json!({ "items": self.locks.iter().filter(|l| l.by == who).map(|l| self.lock_json(l)).collect::<Vec<_>>() })),
            (_, ["locks", id, rest @ ..]) => {
                if let Some(b) = self.past.iter().find(|p| p.0 == *id && p.1 == who).map(|p| p.2) && !rest.is_empty() {
                    let there = b == MAIN || self.twigs.iter().any(|t| t.id == b);
                    return Some(ok(json!({ "branch": there.then(|| self.branch_json(b)) })));
                }
                let Some(i) = self.locks.iter().position(|l| l.id == *id && l.by == who) else { return Some(gone()) };
                if rest.is_empty() {
                    self.locks.remove(i);
                    return Some(http(204, ""));
                }
                self.publish(i, v, &role)
            }
            ("GET", ["compare"]) => {
                let (Some(from), Some(into)) = (self.version_of(&asked("from")), self.version_of(&asked("into"))) else { return Some(gone()) };
                let o = self.outcome(from, into);
                let (old, new) = (self.made[o.base - 1].files.clone(), self.made[from - 1].files.clone());
                let side = |f: Option<&Entry>| f.map(|f| json!({ "sha256": f.sha.to_string(), "size": f.size, "kind": self.entry(f)["kind"] }));
                let mut items = Vec::new();
                for f in &new {
                    let b = old.iter().find(|b| b.id == f.id);
                    let change = match b {
                        None => "added",
                        Some(b) if b.path != f.path => "renamed",
                        Some(b) if b.sha != f.sha => "changed",
                        _ => continue,
                    };
                    items.push(json!({ "file": uuid(f.id), "change": change, "path": f.path, "old_path": b.filter(|b| b.path != f.path).map(|b| &b.path), "is_mpsde": names::is_project_name(&f.path), "old": side(b), "new": side(Some(f)) }));
                }
                for f in old.iter().filter(|b| !new.iter().any(|f| f.id == b.id)) {
                    items.push(json!({ "file": uuid(f.id), "change": "deleted", "path": f.path, "old_path": null, "is_mpsde": names::is_project_name(&f.path), "old": side(Some(f)), "new": null }));
                }
                // two on a page, and the result only on the first one
                let at: usize = asked("after").as_str().map_or(0, |a| a.parse().unwrap());
                let next = (at + 2 < items.len()).then(|| (at + 2).to_string());
                ok(json!({ "result": (at == 0).then(|| o.json()), "items": items.into_iter().skip(at).take(2).collect::<Vec<_>>(), "next": next }))
            }
            ("POST", ["branches", id, "merge"]) => {
                let Some(from) = number(&v["from_branch"]) else { return Some(gone()) };
                self.merge(&role, from, &v["from_version"], number(&json!(id)).unwrap())
            }
            ("GET", ["pulls"]) => {
                let state = asked("state");
                ok(json!({ "items": self.pulls.iter().rev().filter(|p| state == "all" || state == p.state).map(|p| self.pull_json(p, true)).collect::<Vec<_>>(), "next": null }))
            }
            ("POST", ["pulls"]) => {
                let id = number(&v["branch_id"]).unwrap();
                if !self.twigs.iter().any(|t| t.id == id) {
                    return Some(gone());
                }
                if self.pulls.iter().any(|p| p.branch == id && p.state == "open") {
                    return Some(error(409, "conflict", json!({})));
                }
                let (now, _) = self.version(&[]);
                if let Some(n) = self.newest(id) && self.before(now).contains(&n) && !self.went_on(id, n) {
                    return Some(error(409, "nothing_to_merge", json!({})));
                }
                let t = self.twigs.iter().find(|t| t.id == id).unwrap();
                let text = |k: &str| v[k].as_str().unwrap().to_string();
                assert!(!text("title").trim().is_empty());
                let p = Pulled { number: self.pulls.len() + 1, title: text("title"), description: text("description"), state: "open", merged: None, author: who.into(), branch: id, name: t.name.clone() };
                self.pulls.push(p);
                self.tell_pull(self.pulls.len());
                self.tell_branch(id, false);
                http(201, json!({ "pull": self.pull_json(self.pulls.last().unwrap(), true) }).to_string())
            }
            (_, ["pulls", n, rest @ ..]) => {
                let n: usize = n.parse().unwrap();
                let Some(p) = self.pulls.get(n - 1) else { return Some(gone()) };
                let (branch, open, own, merged) = (p.branch, p.state == "open", p.author == who, p.merged);
                match rest {
                    [] => {
                        let from = self.with(branch, |s| s.version(&[]).0).or(self.newest(branch)).unwrap();
                        let into = self.version(&[]).0;
                        ok(json!({ "pull": self.pull_json(&self.pulls[n - 1], true), "from": version_id(from), "into": version_id(into) }))
                    }
                    ["merge"] if merged.is_some() && merged == self.version_of(&v["from_version"]) => ok(json!({ "version": self.version_json(merged.unwrap()), "seq": 1 })),
                    _ if !open => error(409, "conflict", json!({})),
                    ["close"] if role == "contributor" && !own => error(403, "forbidden", json!({})),
                    ["close"] => {
                        self.pulls[n - 1].state = "closed";
                        self.tell_pull(n);
                        self.tell_branch(branch, false);
                        ok(json!({ "pull": self.pull_json(&self.pulls[n - 1], true) }))
                    }
                    ["merge"] => {
                        let said = self.merge(&role, branch, &v["from_version"], MAIN);
                        if said.starts_with(b"HTTP/1.1 200") {
                            (self.pulls[n - 1].merged, self.pulls[n - 1].state) = (self.version_of(&v["from_version"]), "merged");
                        }
                        said
                    }
                    _ => panic!("{path}"),
                }
            }
            _ => return None,
        })
    }

    fn lock_json(&self, l: &Taken) -> Value {
        json!({ "id": l.id, "name": l.name, "branch_id": uuid(l.branch), "branch": self.branch_json(l.branch)["name"], "version": version_id(l.version), "merge_from": l.merge_from.map(version_id), "created_at": WHEN })
    }

    fn publish(&mut self, i: usize, v: &Value, role: &str) -> Vec<u8> {
        let (branch, version, into) = (self.locks[i].branch, self.locks[i].version, v["into_branch"] == true);
        let mut files = self.made[version - 1].files.clone();
        let list = |k: &str| v[k].as_array().unwrap().iter().map(|p| p.as_str().unwrap().to_string()).collect::<Vec<_>>();
        let names = v["files"].as_array().unwrap().iter().map(|f| &f["path"]).chain(v["deleted"].as_array().unwrap());
        if role != "admin" && names.into_iter().any(|p| names::is_project_name(p.as_str().unwrap())) {
            return error(403, "mpsde_admin_only", json!({}));
        }
        if into {
            assert!(self.locks[i].merge_from.is_some());
            if role == "contributor" && branch == MAIN {
                return error(403, "forbidden", json!({}));
            }
            if branch != MAIN && !self.twigs.iter().any(|t| t.id == branch) {
                return error(409, "conflict", json!({}));
            }
            if self.newest(branch) != Some(version) || self.went_on(branch, version) {
                return error(409, "moved_on", json!({}));
            }
        }
        let ids: Vec<(String, u32)> = files.iter().map(|f| (f.path.clone(), f.id)).collect();
        for p in v["deleted"].as_array().unwrap() {
            let n = files.len();
            files.retain(|f| *p != *f.path);
            assert!(files.len() < n, "{p} is not in the lock's version");
        }
        for f in v["files"].as_array().unwrap() {
            let p = f["path"].as_str().unwrap();
            names::check(p, false).unwrap();
            assert!(!v["deleted"].as_array().unwrap().contains(&f["path"]));
            let Some(content) = self.contents.get(&Sha::try_from(f["sha256"].as_str().unwrap().to_string()).unwrap()).cloned() else { return error(409, "contents_missing", json!({})) };
            let from = f["from"].as_str().map(|p| {
                assert!(list("deleted").iter().any(|d| d == p), "{p} is not deleted");
                ids.iter().find(|x| x.0 == p).unwrap().1
            });
            self.replace(&mut files, p, content, f["executable"].as_bool().unwrap(), from);
        }
        let mut folders = self.with(branch, |s| s.folders.clone()).unwrap_or_default();
        for p in list("deleted_folders") {
            assert!(folders.contains(&p) && !files.iter().any(|f| f.path.starts_with(&format!("{p}/"))), "{p}");
            folders.retain(|f| *f != p);
        }
        folders.extend(list("folders"));
        let l = self.locks.remove(i);
        let parents: Vec<usize> = [l.version].into_iter().chain(l.merge_from).collect();
        let id = if into {
            self.become_merged(branch, files, l.merge_from.unwrap());
            branch
        } else {
            self.sprout(l.name, &l.by, files, folders, &parents)
        };
        self.past.push((l.id, l.by, id));
        http(201, json!({ "branch": self.branch_json(id) }).to_string())
    }
}
