// The requests for branches, locks, merging and pull requests, by their numbers in API.md (C8, C9,
// C18 and C23 to C33), and what comes back, checked. The rest of them are in api.rs.

use crate::remote::api::{FileEntry, FileKind, Manifest, Person, Place, Sha, Snapshot, Uuid, read, wrong};
use crate::remote::client::{Client, Request, Trouble, plain};
use crate::remote::names;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub const TITLE: usize = 120;
pub const DESCRIPTION: usize = 10_000;
// A list may go on for ever, and each page of some counts as a heavy request.
const PAGES: usize = 5;

// When something was, as the server writes it: 2026-12-26T20:41:05Z.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug, Default)]
pub struct Time(String);

impl Time {
    // Seconds since 1970; 0 when it is no such time.
    pub fn seconds(&self) -> i64 {
        let n = |a: usize, b: usize| self.0.get(a..b).and_then(|s| s.parse::<i64>().ok());
        let all = || Some([n(0, 4)?, n(5, 7)?, n(8, 10)?, n(11, 13)?, n(14, 16)?, n(17, 19)?]);
        let Some([y, m, d, h, min, s]) = all() else { return 0 };
        // days since 1970, with the year starting in March
        let y = if m <= 2 { y - 1 } else { y };
        let (era, m) = (y.div_euclid(400), (m + 9) % 12);
        let of_year = (153 * m + 2) / 5 + d - 1;
        let year = y.rem_euclid(400);
        let days = era * 146_097 + year * 365 + year / 4 - year / 100 + of_year - 719_468;
        days * 86_400 + h * 3600 + min * 60 + s
    }

    pub fn since(&self) -> String {
        crate::git::since(self.seconds())
    }
}

#[derive(Deserialize, Clone, PartialEq, Debug)]
pub struct Branch {
    pub id: Uuid,
    pub name: String,
    pub main: bool,
    // None for main
    pub created_by: Option<Person>,
    pub from_branch: Option<String>,
    pub changed_at: Time,
    // the number of its open pull request
    pub open_pull: Option<u32>,
}

impl Branch {
    // As it is before the server has said more about it.
    pub fn main(id: &Uuid) -> Branch {
        Branch { id: id.clone(), name: "main".into(), main: true, created_by: None, from_branch: None, changed_at: Time::default(), open_pull: None }
    }

    pub fn is_of(&self, username: &str) -> bool {
        self.created_by.as_ref().is_some_and(|p| p.username == username)
    }

    fn clean(mut self) -> Branch {
        self.name = plain(&self.name, 200);
        self.from_branch = self.from_branch.map(|b| plain(&b, 200));
        self.created_by = self.created_by.map(person);
        self
    }
}

// Branches as a list has them; the live connection has the same.
pub fn clean_branches(all: Vec<Branch>) -> Vec<Branch> {
    all.into_iter().map(Branch::clean).collect()
}

pub(super) fn person(p: Person) -> Person {
    Person { username: plain(&p.username, 32), display_name: plain(&p.display_name, 64) }
}

// A state of a branch that stays.
#[derive(Deserialize, Clone, PartialEq, Debug)]
pub struct Version {
    pub id: Uuid,
    pub number: u64,
}

// A copy of a branch that one person works on alone, until it is published.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct Lock {
    pub id: Uuid,
    pub name: String,
    pub branch_id: Uuid,
    pub branch: String,
    // the state it was made from
    pub version: Uuid,
    // it is there to solve a merge of this version into the branch
    pub merge_from: Option<Uuid>,
    pub created_at: Time,
}

impl Lock {
    fn clean(mut self) -> Lock {
        (self.name, self.branch) = (plain(&self.name, 200), plain(&self.branch, 200));
        self
    }
}

pub struct Locked {
    pub lock: Lock,
    pub files: Snapshot,
    // for a merge that is to be solved
    pub merge: Option<Merge>,
}

// What merging `from` into `into` gives (7.7).
#[derive(Deserialize, Clone, PartialEq, Debug)]
pub struct Merge {
    pub from: Uuid,
    pub into: Uuid,
    pub clean: bool,
    pub changes_mpsde: bool,
    pub merged: Vec<Merged>,
    pub conflicts: Vec<Conflict>,
    // there are more than it lists
    #[serde(default)]
    pub more: bool,
}

#[derive(Deserialize, Clone, PartialEq, Debug)]
pub struct Merged {
    pub path: String,
    // None: it is deleted
    pub sha256: Option<Sha>,
    pub executable: Option<bool>,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Content,
    Binary,
    Deleted,
    Added,
    Rename,
    Mode,
    Folder,
    Rule,
    #[serde(other)]
    Other,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct Conflict {
    pub path: String,
    pub kind: Kind,
    pub message: String,
    // the file on each side; None: it is not there, or it is a folder there
    pub ours: Option<Whole>,
    pub theirs: Option<Whole>,
    // with <<<<<<<, ======= and >>>>>>> around the places
    pub marked: Option<Sha>,
}

// A file as one side of a merge has it. It may have another name there.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct Whole {
    pub path: String,
    pub sha256: Sha,
    pub executable: bool,
}

impl Merge {
    fn check(mut self) -> Result<Merge, Trouble> {
        let sides = self.conflicts.iter().flat_map(|c| [&c.ours, &c.theirs]).flatten().map(|s| &s.path);
        for p in self.merged.iter().map(|m| &m.path).chain(self.conflicts.iter().map(|c| &c.path)).chain(sides) {
            names::check(p, false).map_err(|e| wrong(format!("{}: {e}", plain(p, 100))))?;
        }
        self.conflicts.iter_mut().for_each(|c| c.message = plain(&c.message, 300));
        Ok(self)
    }
}

#[derive(Deserialize, Clone, Copy, PartialEq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum How {
    Added,
    Changed,
    Renamed,
    Deleted,
}

#[derive(Deserialize, Clone, PartialEq, Debug)]
pub struct Side {
    pub sha256: Sha,
    pub size: u64,
    pub kind: FileKind,
}

// One file in what a branch changed.
#[derive(Deserialize, Clone, PartialEq, Debug)]
pub struct FileChange {
    pub change: How,
    pub path: String,
    pub old_path: Option<String>,
    pub old: Option<Side>,
    pub new: Option<Side>,
}

// C27: what a merge would do, and what the branch changed.
#[derive(Clone, PartialEq, Debug)]
pub struct Compared {
    pub merge: Merge,
    pub changes: Vec<FileChange>,
    // there are more changes than these
    pub more: bool,
}

#[derive(Deserialize, Clone, Copy, PartialEq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum PullState {
    Open,
    Merged,
    Closed,
}

impl PullState {
    pub fn name(self) -> &'static str {
        match self {
            PullState::Open => "open",
            PullState::Merged => "merged",
            PullState::Closed => "closed",
        }
    }
}

#[derive(Deserialize, Clone, PartialEq, Debug)]
pub struct Pull {
    pub number: u32,
    pub title: String,
    // the live connection leaves it out
    #[serde(default)]
    pub description: String,
    pub state: PullState,
    pub author: Person,
    pub branch_id: Uuid,
    pub branch: String,
    pub opened_at: Time,
    pub ended_at: Option<Time>,
    pub ended_by: Option<Person>,
}

impl Pull {
    pub fn clean(mut self) -> Pull {
        self.title = plain(&self.title, TITLE);
        self.branch = plain(&self.branch, 200);
        // it has lines
        self.description = self.description.lines().take(2000).map(|l| plain(&l.replace('\t', "    "), 2000)).collect::<Vec<_>>().join("\n");
        (self.author, self.ended_by) = (person(self.author), self.ended_by.map(person));
        self
    }
}

// What becomes of a lock (C26).
#[derive(Default)]
pub struct Publish {
    // with the path a file had before it was renamed
    pub files: Vec<(Manifest, Option<String>)>,
    pub deleted: Vec<String>,
    // empty ones
    pub folders: Vec<String>,
    pub deleted_folders: Vec<String>,
    // the merge it was made for is finished in the locked branch itself
    pub into_branch: bool,
}

#[derive(Deserialize)]
struct Page<T> {
    items: Vec<T>,
    next: Option<String>,
}

#[derive(Deserialize)]
struct OnePull {
    pull: Pull,
}

#[derive(Deserialize)]
struct OneVersion {
    version: Version,
}

// A merge that was made.
#[derive(Deserialize)]
struct Done {
    #[serde(default)]
    newer_edits: bool,
}

impl Client {
    // The pages of a list one after the other. `path` has its `?` already. True: there are more.
    fn pages<T: DeserializeOwned>(&self, path: &str, mut each: impl FnMut(Vec<u8>) -> Result<Page<T>, Trouble>) -> Result<(Vec<T>, bool), Trouble> {
        let mut all = Vec::new();
        let mut after = String::new();
        for _ in 0..PAGES {
            let page = each(self.call(&Request::new("GET", format!("{path}limit=100{after}")).limit(32))?)?;
            all.extend(page.items);
            let Some(next) = page.next else { return Ok((all, false)) };
            // it goes into an address
            if next.is_empty() || next.len() > 200 || !next.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')) {
                return Err(wrong("the next page of a list has a wrong name"));
            }
            after = format!("&after={next}");
        }
        Ok((all, true))
    }

    // C8: main first, then the newest.
    pub fn branches(&self, project: &Uuid) -> Result<Vec<Branch>, Trouble> {
        #[derive(Deserialize)]
        struct All {
            items: Vec<Branch>,
        }
        let all: All = read(self.call(&Request::new("GET", format!("/projects/{project}/branches")))?)?;
        Ok(clean_branches(all.items))
    }

    // C9
    pub fn delete_branch(&self, at: &Place) -> Result<(), Trouble> {
        self.call(&Request::new("DELETE", format!("/projects/{}/branches/{}", at.project, at.branch))).map(|_| ())
    }

    // C18. False: nothing was changed since that one.
    pub fn version(&self, at: &Place) -> Result<(Version, bool), Trouble> {
        let (status, body) = self.ask(&Request::new("POST", at.path("versions")))?;
        Ok((read::<OneVersion>(body)?.version, status == 201))
    }

    // C23. `id`: made here, so the same request again gives the same lock. `merge_from`: a version
    // whose merge into this branch is to be solved.
    pub fn lock(&self, at: &Place, id: &Uuid, merge_from: Option<&Uuid>) -> Result<Locked, Trouble> {
        #[derive(Deserialize)]
        struct Made {
            lock: Lock,
            files: Vec<FileEntry>,
            folders: Vec<String>,
            merge: Option<Merge>,
        }
        let m: Made = read(self.call(&Request::new("POST", at.path("locks")).json(json!({ "id": id.to_string(), "merge_from": merge_from.map(Uuid::to_string) })).limit(64))?)?;
        let files = Snapshot { files: m.files, folders: m.folders, ..Default::default() };
        files.check().map_err(wrong)?;
        if m.merge.is_some() != merge_from.is_some() || m.lock.id != *id {
            return Err(wrong("the lock is not the one asked for"));
        }
        Ok(Locked { lock: m.lock.clean(), files, merge: m.merge.map(Merge::check).transpose()? })
    }

    // C24: one's own that are not published.
    pub fn locks(&self, project: &Uuid) -> Result<Vec<Lock>, Trouble> {
        #[derive(Deserialize)]
        struct All {
            items: Vec<Lock>,
        }
        let all: All = read(self.call(&Request::new("GET", format!("/projects/{project}/locks")))?)?;
        Ok(all.items.into_iter().map(Lock::clean).collect())
    }

    // C25. One that is gone already is fine.
    pub fn forget_lock(&self, project: &Uuid, lock: &Uuid) -> Result<(), Trouble> {
        match self.call(&Request::new("DELETE", format!("/projects/{project}/locks/{lock}"))) {
            Err(Trouble::Refused(r)) if r.status == 404 => Ok(()),
            r => r.map(|_| ()),
        }
    }

    // C26. The contents have to be there already (C5). False: it was published before, and not now.
    // None: and that branch was deleted since.
    pub fn publish(&self, project: &Uuid, lock: &Uuid, p: &Publish) -> Result<(Option<Branch>, bool), Trouble> {
        #[derive(Deserialize)]
        struct Made {
            branch: Option<Branch>,
        }
        let file = |(f, from): &(Manifest, Option<String>)| {
            let mut v = json!({ "path": f.path, "sha256": f.sha256.to_string(), "executable": f.executable });
            if let Some(from) = from {
                v["from"] = json!(from);
            }
            v
        };
        let mut v = json!({ "files": p.files.iter().map(file).collect::<Vec<Value>>(), "deleted": p.deleted, "folders": p.folders, "deleted_folders": p.deleted_folders });
        if p.into_branch {
            v["into_branch"] = json!(true);
        }
        let (status, body) = self.ask(&Request::new("POST", format!("/projects/{project}/locks/{lock}/publish")).json(v).limit(32))?;
        let branch = read::<Made>(body)?.branch.map(Branch::clean);
        if branch.is_none() && status == 201 {
            return Err(wrong("it does not say what it published"));
        }
        Ok((branch, status == 201))
    }

    // C27
    pub fn compare(&self, project: &Uuid, from: &Uuid, into: &Uuid) -> Result<Compared, Trouble> {
        #[derive(Deserialize)]
        struct Part {
            // on the first page
            result: Option<Merge>,
            #[serde(flatten)]
            page: Page<FileChange>,
        }
        let mut merge = None;
        let (changes, more) = self.pages(&format!("/projects/{project}/compare?from={from}&into={into}&"), |body| {
            let p: Part = read(body)?;
            merge = merge.take().or(p.result);
            Ok(p.page)
        })?;
        for c in &changes {
            for p in [Some(&c.path), c.old_path.as_ref()].into_iter().flatten() {
                names::check(p, false).map_err(|e| wrong(format!("{}: {e}", plain(p, 100))))?;
            }
        }
        let merge = merge.ok_or_else(|| wrong("it says nothing about the merge"))?.check()?;
        Ok(Compared { merge, changes, more })
    }

    // C28: into the branch `at`. True: the branch has edits that are not in it.
    pub fn merge(&self, at: &Place, from: &Uuid, version: &Uuid) -> Result<bool, Trouble> {
        let r = Request::new("POST", at.path("merge")).json(json!({ "from_branch": from.to_string(), "from_version": version.to_string() })).limit(1);
        Ok(read::<Done>(self.call(&r)?)?.newer_edits)
    }

    // C29. None: all of them.
    pub fn pulls(&self, project: &Uuid, state: Option<PullState>) -> Result<(Vec<Pull>, bool), Trouble> {
        let state = state.map_or("all", PullState::name);
        let (all, more) = self.pages(&format!("/projects/{project}/pulls?state={state}&"), read)?;
        Ok((all.into_iter().map(Pull::clean).collect(), more))
    }

    // C30
    pub fn open_pull(&self, at: &Place, title: &str, description: &str) -> Result<Pull, Trouble> {
        let r = Request::new("POST", format!("/projects/{}/pulls", at.project)).json(json!({ "branch_id": at.branch.to_string(), "title": title, "description": description }));
        Ok(read::<OnePull>(self.call(&r)?)?.pull.clean())
    }

    // C31, with the versions to compare.
    pub fn pull(&self, project: &Uuid, number: u32) -> Result<(Pull, Uuid, Uuid), Trouble> {
        #[derive(Deserialize)]
        struct One {
            pull: Pull,
            from: Uuid,
            into: Uuid,
        }
        let o: One = read(self.call(&Request::new("GET", format!("/projects/{project}/pulls/{number}")).limit(1))?)?;
        Ok((o.pull.clean(), o.from, o.into))
    }

    // C32
    pub fn close_pull(&self, project: &Uuid, number: u32) -> Result<Pull, Trouble> {
        Ok(read::<OnePull>(self.call(&Request::new("POST", format!("/projects/{project}/pulls/{number}/close")))?)?.pull.clean())
    }

    // C33, as C28.
    pub fn merge_pull(&self, project: &Uuid, number: u32, version: &Uuid) -> Result<bool, Trouble> {
        let r = Request::new("POST", format!("/projects/{project}/pulls/{number}/merge")).json(json!({ "from_version": version.to_string() })).limit(1);
        Ok(read::<Done>(self.call(&r)?)?.newer_edits)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::fake::http;
    use crate::remote::team::{MAIN, Team, uuid};

    fn place(t: &Team, branch: u32) -> (Client, Place) {
        (Client::new(&t.server_of("bob")), Place { project: Uuid::try_from(uuid(900)).unwrap(), branch: Uuid::try_from(uuid(branch)).unwrap() })
    }

    #[test]
    fn times_are_read() {
        for (t, s) in [("1970-01-01T00:00:00Z", 0), ("2026-12-26T20:41:05Z", 1_798_317_665), ("2024-02-29T12:00:00Z", 1_709_208_000), ("nonsense", 0), ("", 0)] {
            assert_eq!(Time(t.into()).seconds(), s, "{t}");
        }
    }

    #[test]
    fn the_server_says_why_something_is_not_done() {
        let t = Team::new("contributor", &[("motor.mpsde", ""), ("main.c", "one\n")]);
        let evas = t.state().publish_as("eva", &[("main.c", "two\n")]);
        let (c, main) = place(&t, MAIN);
        let (_, hers) = place(&t, evas);
        let code = |r: Result<(), Trouble>| r.unwrap_err().code().to_string();
        assert_eq!(code(c.delete_branch(&main)), "main_protected");
        assert_eq!(code(c.delete_branch(&hers)), "forbidden");
        let v = c.version(&hers).unwrap().0;
        assert_eq!(code(c.merge(&main, &hers.branch, &v.id).map(|_| ())), "forbidden");
        assert_eq!(code(c.lock(&hers, &Uuid::random(), Some(&v.id)).map(|_| ())), "nothing_to_merge");
        let id = Uuid::random();
        let l = c.lock(&main, &id, Some(&v.id)).unwrap();
        assert_eq!(l.merge.unwrap().merged[0].path, "main.c");
        // the same request again gives the same lock, and the id is of no use for another one
        assert_eq!(c.lock(&main, &id, Some(&v.id)).unwrap().lock, l.lock);
        assert_eq!(code(c.lock(&main, &id, None).map(|_| ())), "conflict");
        assert_eq!(t.state().locks.len(), 1);
        c.forget_lock(&main.project, &l.lock.id).unwrap();
        c.forget_lock(&main.project, &l.lock.id).unwrap();
    }

    #[test]
    fn a_path_that_leads_out_of_the_project_is_refused_everywhere() {
        let t = Team::new("contributor", &[("motor.mpsde", ""), ("main.c", "one\n")]);
        let (c, main) = place(&t, MAIN);
        let bad = "../../x.c";
        let sha = Sha::of(b"").to_string();
        let merge = |merged: Value, conflicts: Value| json!({ "from": uuid(501), "into": uuid(501), "base": uuid(501), "clean": true, "changes_mpsde": false, "merged": merged, "conflicts": conflicts });
        let ok = merge(json!([]), json!([]));
        let one = Uuid::try_from(uuid(501)).unwrap();
        for m in [merge(json!([{ "path": bad, "sha256": sha, "size": 0, "executable": false }]), json!([])), merge(json!([]), json!([{ "path": bad, "kind": "content", "message": "", "base": null, "ours": null, "theirs": null, "marked": null }]))] {
            t.state().instead.push(("limit=100".into(), http(200, json!({ "result": m, "items": [], "next": null }).to_string())));
            assert!(matches!(c.compare(&main.project, &one, &one), Err(Trouble::Answer(_))));
            let id = Uuid::random();
            let lock = json!({ "id": id.to_string(), "name": "x", "branch_id": uuid(MAIN), "branch": "main", "version": uuid(501), "merge_from": uuid(501), "created_at": "" });
            t.state().instead.push(("locks".into(), http(201, json!({ "lock": lock, "files": [], "folders": [], "merge": m }).to_string())));
            assert!(matches!(c.lock(&main, &id, Some(&one)), Err(Trouble::Answer(_))));
        }
        t.state().instead.push(("limit=100".into(), http(200, json!({ "result": ok, "items": [{ "change": "added", "path": bad, "old_path": null, "old": null, "new": null }], "next": null }).to_string())));
        assert!(matches!(c.compare(&main.project, &one, &one), Err(Trouble::Answer(_))));
        // nor does the name of the next page get into an address unchecked
        t.state().instead.push(("limit=100".into(), http(200, json!({ "result": ok, "items": [], "next": "a&into=b" }).to_string())));
        assert!(matches!(c.compare(&main.project, &one, &one), Err(Trouble::Answer(_))));
    }
}
