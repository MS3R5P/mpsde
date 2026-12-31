// The requests MPSDE makes, by their numbers in API.md (C2 to C17), and what comes back, checked.
// Those for branches, locks and merging are in branches.rs.

use crate::remote::client::{Body, Client, PROTOCOL, Request, Trouble, plain};
use crate::remote::names::{self, Clashes};
use serde::{Deserialize, Serialize};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::Arc;

pub const TEXT_SIZE: u64 = 1024 * 1024;
pub const FILE_SIZE: u64 = 20 * 1024 * 1024;
pub const BRANCH_SIZE: u64 = 200 * 1024 * 1024;
pub const BRANCH_FILES: usize = 20_000;
pub const BRANCH_FOLDERS: usize = 1_000;
// of contents in one request; the server takes 33 MB with the headers
const BUNDLE: usize = 32 * 1024 * 1024;

pub type Content = Arc<[u8]>;

// The SHA-256 of a content, as 64 digits.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
#[serde(try_from = "String", into = "String")]
pub struct Sha(Arc<str>);

impl TryFrom<String> for Sha {
    type Error = String;

    fn try_from(s: String) -> Result<Sha, String> {
        if s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) { Ok(Sha(s.into())) } else { Err("a SHA-256 is wrong".into()) }
    }
}

impl Sha {
    pub fn of(content: &[u8]) -> Sha {
        Sha(Sha256::digest(content).iter().map(|b| format!("{b:02x}")).collect::<String>().into())
    }

    // Enough of it to tell versions apart.
    pub fn mark(&self) -> u64 {
        u64::from_str_radix(&self.0[..16], 16).unwrap_or(0)
    }
}

impl From<Sha> for String {
    fn from(s: Sha) -> String {
        s.to_string()
    }
}

impl fmt::Display for Sha {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.0)
    }
}

// An id of the server. It goes into addresses, so it is nothing but digits and dashes.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
#[serde(try_from = "String", into = "String")]
pub struct Uuid(Arc<str>);

impl TryFrom<String> for Uuid {
    type Error = String;

    fn try_from(s: String) -> Result<Uuid, String> {
        let ok = s.len() == 36 && s.bytes().enumerate().all(|(i, b)| if matches!(i, 8 | 13 | 18 | 23) { b == b'-' } else { matches!(b, b'0'..=b'9' | b'a'..=b'f') });
        if ok { Ok(Uuid(s.into())) } else { Err("an id is wrong".into()) }
    }
}

impl Uuid {
    // Made up here, for a window or a text on its way.
    pub fn random() -> Uuid {
        let mut b: [u8; 16] = rand::random();
        (b[6], b[8]) = (b[6] & 15 | 64, b[8] & 63 | 128);
        let hex: String = b.iter().map(|b| format!("{b:02x}")).collect();
        Uuid(format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..]).into())
    }

    pub fn bytes(&self) -> [u8; 16] {
        let hex = self.0.replace('-', "");
        std::array::from_fn(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap_or(0))
    }
}

impl From<Uuid> for String {
    fn from(u: Uuid) -> String {
        u.to_string()
    }
}

impl fmt::Display for Uuid {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Admin,
    Maintainer,
    Contributor,
}

impl Role {
    pub fn name(self) -> &'static str {
        match self {
            Role::Admin => "Admin",
            Role::Maintainer => "Maintainer",
            Role::Contributor => "Contributor",
        }
    }
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct Project {
    pub id: Uuid,
    pub name: String,
    // a short name that fits into a folder's
    pub slug: String,
    pub role: Role,
    // the id of the branch main
    pub main: Uuid,
}

// Who the PAT belongs to, and what this person can open.
#[derive(Deserialize, Clone, PartialEq, Debug)]
pub struct Me {
    pub person: Person,
    pub projects: Vec<Project>,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct Person {
    pub username: String,
    pub display_name: String,
}

#[derive(Deserialize, Clone, Copy, PartialEq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum FileKind {
    Text,
    Binary,
    Mpsde,
}

#[derive(Deserialize, Clone, PartialEq, Debug)]
pub struct FileEntry {
    pub id: Uuid,
    pub path: String,
    pub kind: FileKind,
    pub size: u64,
    pub sha256: Sha,
    pub executable: bool,
    pub rev: u64,
}

// All of a branch at one moment.
#[derive(Deserialize, Clone, PartialEq, Debug, Default)]
pub struct Snapshot {
    // the live connection's number of the last change of the file list that is in it
    #[serde(default)]
    pub seq: u64,
    pub files: Vec<FileEntry>,
    pub folders: Vec<String>,
    // everybody who changed the branch since it was published
    #[serde(default)]
    pub people: Vec<Person>,
}

// One file to upload.
pub struct Manifest {
    pub path: String,
    pub sha256: Sha,
    pub executable: bool,
}

pub(super) fn wrong(e: impl fmt::Display) -> Trouble {
    Trouble::Answer(plain(&e.to_string(), 300))
}

pub(super) fn read<T: DeserializeOwned>(body: Vec<u8>) -> Result<T, Trouble> {
    serde_json::from_slice(&body).map_err(wrong)
}

// A file or folder that a changing request names, and the branch it is in.
#[derive(Clone, Debug)]
pub struct Place {
    pub project: Uuid,
    pub branch: Uuid,
}

impl Place {
    pub(super) fn path(&self, rest: &str) -> String {
        format!("/projects/{}/branches/{}/{rest}", self.project, self.branch)
    }
}

impl Client {
    // C2, and is it a server this MPSDE can talk to? The PAT is not sent for this.
    pub fn check_server(&self) -> Result<(), Trouble> {
        #[derive(Deserialize)]
        struct Protocol {
            min: u32,
            max: u32,
        }
        #[derive(Deserialize)]
        struct Server {
            name: String,
            version: String,
            protocol: Protocol,
        }
        let s: Server = match self.call_openly(&Request::new("GET", "/server")) {
            Ok(b) => read(b).ok().filter(|s: &Server| s.name == "mpsde-server").ok_or_else(|| wrong("this is no MPSDE server"))?,
            Err(Trouble::Refused(r)) if r.status == 404 => return Err(wrong("this is no MPSDE server")),
            Err(e) => return Err(e),
        };
        let version = plain(&s.version, 30);
        if s.protocol.min > PROTOCOL {
            return Err(Trouble::Version(format!("The server (version {version}) needs a newer MPSDE")));
        }
        if s.protocol.max < PROTOCOL {
            return Err(Trouble::Version(format!("The server (version {version}) is too old for this MPSDE")));
        }
        Ok(())
    }

    // C3
    pub fn me(&self) -> Result<Me, Trouble> {
        self.check_server()?;
        let mut me: Me = read(self.call(&Request::new("GET", "/me"))?)?;
        me.person.display_name = plain(&me.person.display_name, 64);
        me.person.username = plain(&me.person.username, 32);
        for p in &mut me.projects {
            p.name = plain(&p.name, 80);
            let b = p.slug.as_bytes();
            if b.is_empty() || b.len() > 48 || b[0] == b'-' || !b.iter().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-') {
                return Err(wrong("the short name of a project is wrong"));
            }
        }
        Ok(me)
    }

    // C17. Every path in it keeps the rules, and no two are the same file on some disk.
    pub fn snapshot(&self, at: &Place) -> Result<Snapshot, Trouble> {
        let mut s: Snapshot = read(self.call(&Request::new("POST", at.path("snapshot")).limit(32))?)?;
        s.check().map_err(wrong)?;
        s.people = s.people.into_iter().map(super::branches::person).collect();
        Ok(s)
    }

    // C6, as often as needed. `progress` gets the bytes that have come so far.
    pub fn fetch(&self, project: &Uuid, wanted: &[Sha], mut progress: impl FnMut(u64)) -> Result<HashMap<Sha, Content>, Trouble> {
        let mut out: HashMap<Sha, Content> = HashMap::new();
        let mut open: Vec<Sha> = wanted.iter().collect::<HashSet<_>>().into_iter().cloned().collect();
        let mut got = 0;
        while !open.is_empty() {
            let now = &open[..open.len().min(1000)];
            let list: Vec<String> = now.iter().map(Sha::to_string).collect();
            // 32 MB of contents at most, and what says which is which
            let body = self.call(&Request::new("POST", format!("/projects/{project}/contents/fetch")).json(json!({ "sha256": list })).limit(33))?;
            let (contents, missing) = unbundle(&body, now).map_err(wrong)?;
            if !missing.is_empty() {
                return Err(wrong(format!("{} contents of the project are not on the server", missing.len())));
            }
            if contents.is_empty() {
                return Err(wrong("it has none of the contents asked for"));
            }
            got += contents.iter().map(|(_, c)| c.len() as u64).sum::<u64>();
            out.extend(contents);
            open.retain(|s| !out.contains_key(s));
            progress(got);
        }
        Ok(out)
    }

    // C5, in parts the server takes. `progress` gets the bytes that are there.
    pub fn store(&self, project: &Uuid, contents: &[(Sha, Content)], mut progress: impl FnMut(u64)) -> Result<(), Trouble> {
        let mut rest = contents;
        let mut sent = 0;
        while !rest.is_empty() {
            let mut n = 0;
            let mut size = 0;
            while n < rest.len() && n < 5_000 && (n == 0 || size + rest[n].1.len() <= BUNDLE) {
                size += rest[n].1.len();
                n += 1;
            }
            let r = Request { body: Body::Bundle(bundle(&rest[..n])), ..Request::new("POST", format!("/projects/{project}/contents")).limit(1) };
            self.call(&r)?;
            sent += size as u64;
            progress(sent);
            rest = &rest[n..];
        }
        Ok(())
    }

    // C7
    pub fn upload(&self, project: &Uuid, files: &[Manifest], folders: &[String]) -> Result<(), Trouble> {
        let files: Vec<Value> = files.iter().map(|f| json!({ "path": f.path, "sha256": f.sha256.to_string(), "executable": f.executable })).collect();
        self.call(&Request::new("POST", format!("/projects/{project}/upload")).json(json!({ "files": files, "folders": folders })).limit(32)).map(|_| ())
    }

    // C10, a file. Its content has to be there already (C5), or it is empty.
    pub fn create_file(&self, at: &Place, path: &str, content: Option<&Sha>, executable: bool) -> Result<FileEntry, Trouble> {
        self.entry(Request::new("POST", at.path("files")).json(json!({ "path": path, "sha256": content.map(Sha::to_string), "executable": executable })))
    }

    // C10, an empty folder
    pub fn create_folder(&self, at: &Place, path: &str) -> Result<(), Trouble> {
        self.call(&Request::new("POST", at.path("files")).json(json!({ "path": path, "folder": true }))).map(|_| ())
    }

    // C11
    pub fn replace(&self, at: &Place, file: &Uuid, content: &Sha, base_rev: u64) -> Result<FileEntry, Trouble> {
        self.entry(Request::new("PUT", at.path(&format!("files/{file}/content"))).json(json!({ "sha256": content.to_string(), "base_rev": base_rev })))
    }

    // C13
    pub fn rename(&self, at: &Place, from: &str, to: &str) -> Result<(), Trouble> {
        self.call(&Request::new("POST", at.path("move")).json(json!({ "from": from, "to": to }))).map(|_| ())
    }

    // C14
    pub fn delete(&self, at: &Place, path: &str) -> Result<(), Trouble> {
        self.call(&Request::new("POST", at.path("delete")).json(json!({ "path": path }))).map(|_| ())
    }

    // C16
    pub fn save_project(&self, at: &Place, path: &str, text: &str, base_rev: Option<u64>) -> Result<FileEntry, Trouble> {
        self.entry(Request::new("PUT", at.path("mpsde")).json(json!({ "path": path, "text": text, "base_rev": base_rev })))
    }

    fn entry(&self, r: Request) -> Result<FileEntry, Trouble> {
        #[derive(Deserialize)]
        struct Changed {
            file: FileEntry,
        }
        let c: Changed = read(self.call(&r)?)?;
        names::check(&c.file.path, false).map_err(wrong)?;
        Ok(c.file)
    }
}

impl Snapshot {
    pub fn check(&self) -> Result<(), String> {
        let mut clashes = Clashes::default();
        let mut size = 0u64;
        let mut projects = 0;
        if self.files.len() > BRANCH_FILES || self.folders.len() > BRANCH_FOLDERS {
            return Err("it has more files than a project may have".into());
        }
        for f in &self.files {
            let bad = |e: String| format!("{}: {e}", plain(&f.path, 100));
            names::check(&f.path, false).map_err(bad)?;
            clashes.add(&f.path, false)?;
            if f.size > FILE_SIZE || f.kind == FileKind::Mpsde && f.size > names::PROJECT_SIZE as u64 {
                return Err(bad("it is bigger than it may be".into()));
            }
            size += f.size;
            projects += names::is_project_name(&f.path) as usize;
            if names::is_project_name(&f.path) != (f.kind == FileKind::Mpsde) {
                return Err(bad("it is not what its name says".into()));
            }
        }
        for f in &self.folders {
            names::check(f, true).map_err(|e| format!("{}: {e}", plain(f, 100)))?;
            clashes.add(f, true)?;
        }
        if size > BRANCH_SIZE {
            return Err("it is bigger than a project may be".into());
        }
        if projects > 1 {
            return Err("it has more than one .mpsde file".into());
        }
        Ok(())
    }
}

// ---- bundles (7.4)

const HEADER: usize = 131_072;

pub fn bundle(contents: &[(Sha, Content)]) -> Vec<u8> {
    let mut out = Vec::with_capacity(contents.iter().map(|(_, c)| c.len() + 100).sum::<usize>() + 20);
    let head = |out: &mut Vec<u8>, h: String| {
        out.extend_from_slice(&(h.len() as u32).to_be_bytes());
        out.extend_from_slice(h.as_bytes());
    };
    for (sha, c) in contents {
        head(&mut out, format!("{{\"sha256\":\"{sha}\",\"size\":{}}}", c.len()));
        out.extend_from_slice(c);
    }
    head(&mut out, "{\"end\":true}".into());
    out
}

type Unbundled = (Vec<(Sha, Content)>, Vec<Sha>);

// The contents in a bundle and those the server does not have. Nothing of it is used unless all of it
// is right: only what was asked for, each once and with its hash, and the end record at the end.
fn unbundle(body: &[u8], asked: &[Sha]) -> Result<Unbundled, String> {
    #[derive(Deserialize)]
    struct Head {
        sha256: Option<Sha>,
        size: Option<u64>,
        #[serde(default)]
        end: bool,
        #[serde(default)]
        missing: Vec<Sha>,
    }
    let mut open: HashSet<&Sha> = asked.iter().collect();
    let mut out = Vec::new();
    let mut rest = body;
    let mut take = |n: usize| {
        let (a, b) = rest.split_at_checked(n).ok_or("a bundle was cut off")?;
        rest = b;
        Ok::<_, String>(a)
    };
    loop {
        let n = u32::from_be_bytes(take(4)?.try_into().unwrap()) as usize;
        if !(1..=HEADER).contains(&n) {
            return Err("a bundle has a header of a wrong length".into());
        }
        let h: Head = serde_json::from_slice(take(n)?).map_err(|_| "a bundle has a header that cannot be read")?;
        if h.end {
            if !h.missing.iter().all(|m| open.remove(m)) {
                return Err("a bundle says that contents are missing that were not asked for".into());
            }
            if take(1).is_ok() {
                return Err("a bundle goes on after its end".into());
            }
            return Ok((out, h.missing));
        }
        let (Some(sha), Some(size)) = (h.sha256, h.size.filter(|s| *s <= FILE_SIZE)) else { return Err("a bundle has a content without a hash, or a far too big one".into()) };
        let content = take(size as usize)?;
        if !open.remove(&sha) {
            return Err("a bundle has a content that was not asked for".into());
        }
        if Sha::of(content) != sha {
            return Err("a content is not the one its hash says".into());
        }
        out.push((sha, content.into()));
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::remote::fake::{Fake, http};

    const ID: &str = "00000000-0000-4000-8000-000000000001";

    fn at() -> Place {
        let id = Uuid::try_from(ID.to_string()).unwrap();
        Place { project: id.clone(), branch: id }
    }

    fn file(path: &str, kind: &str, size: u64) -> Value {
        json!({ "id": ID, "path": path, "kind": kind, "size": size, "sha256": "0".repeat(64), "executable": false, "line_ends": "lf", "rev": 1 })
    }

    #[test]
    fn a_file_list_that_breaks_a_rule_is_refused_as_a_whole() {
        let of = |files: Vec<Value>, folders: Value| Fake::saying(http(200, json!({ "taken_at": "x", "version": null, "files": files, "folders": folders }).to_string())).1.snapshot(&at());
        let good = of(vec![file("a.mpsde", "mpsde", 5), file("src/main.c", "text", 10)], json!(["docs"])).unwrap();
        assert_eq!((good.files.len(), good.files[1].path.as_str(), good.folders.len()), (2, "src/main.c", 1));
        for (files, folders) in [
            (vec![file("../../etc/cron.d/x", "text", 1)], json!([])),
            (vec![file("/etc/passwd", "text", 1)], json!([])),
            (vec![file("src/a.c", "text", 1), file("SRC/b.c", "text", 1)], json!([])),
            (vec![file("src", "text", 1), file("src/b.c", "text", 1)], json!([])),
            (vec![file("a.c", "text", 1), file("a.c", "text", 1)], json!([])),
            (vec![file("a.c", "text", 1)], json!(["A.c"])),
            (vec![file("a.c", "text", 1)], json!(["../x"])),
            (vec![file("build/a.o", "binary", 1)], json!([])),
            (vec![file("a.c", "binary", FILE_SIZE + 1)], json!([])),
            (vec![file("a.mpsde", "text", 1)], json!([])),
            (vec![file("a.mpsde", "mpsde", 1), file("b.mpsde", "mpsde", 1)], json!([])),
            ((0..11).map(|i| file(&format!("{i}.bin"), "binary", FILE_SIZE)).collect(), json!([])),
        ] {
            let e = of(files.clone(), folders).unwrap_err();
            assert!(matches!(e, Trouble::Answer(_)), "{files:?}: {e:?}");
        }
        let mut f = file("a.c", "text", 1);
        f["id"] = json!("../../me");
        assert!(of(vec![f.clone()], json!([])).is_err(), "ids go into addresses");
        f["id"] = json!(ID);
        f["sha256"] = json!("zz");
        assert!(of(vec![f], json!([])).is_err());
    }

    fn some(texts: &[&str]) -> Vec<(Sha, Content)> {
        texts.iter().map(|t| (Sha::of(t.as_bytes()), t.as_bytes().into())).collect()
    }

    // What was uploaded, whatever it is.
    pub fn unbundle_all(mut body: &[u8]) -> Vec<(Sha, Content)> {
        let mut out = Vec::new();
        loop {
            let (n, rest) = body.split_at(4);
            let (h, rest) = rest.split_at(u32::from_be_bytes(n.try_into().unwrap()) as usize);
            let h: Value = serde_json::from_slice(h).unwrap();
            if h["end"] == true {
                assert!(rest.is_empty());
                return out;
            }
            let (c, rest) = rest.split_at(h["size"].as_u64().unwrap() as usize);
            assert_eq!(Sha::of(c).to_string(), h["sha256"]);
            out.push((Sha::of(c), c.into()));
            body = rest;
        }
    }

    #[test]
    fn a_bundle_comes_back_as_it_was_made() {
        let all = some(&["one", "", "three\0"]);
        let shas: Vec<Sha> = all.iter().map(|c| c.0.clone()).collect();
        let (got, missing) = unbundle(&bundle(&all), &shas).unwrap();
        assert_eq!((got, missing.len()), (all, 0));
    }

    #[test]
    fn a_false_bundle_is_refused() {
        let all = some(&["one", "two"]);
        let shas: Vec<Sha> = all.iter().map(|c| c.0.clone()).collect();
        let good = bundle(&all);
        for n in 0..good.len() {
            assert!(unbundle(&good[..n], &shas).is_err(), "cut off after {n} bytes");
        }
        assert!(unbundle(&[good.clone(), vec![0]].concat(), &shas).is_err(), "something follows it");
        assert!(unbundle(&good, &shas[..1]).is_err(), "a content nobody asked for");
        assert!(unbundle(&bundle(&[all.clone(), all.clone()].concat()), &shas).is_err(), "the same twice");
        let head = |n: u32, h: &str, rest: &[u8]| [&n.to_be_bytes()[..], h.as_bytes(), rest].concat();
        let one = |sha: &Sha, size: &str| format!("{{\"sha256\":\"{sha}\",\"size\":{size}}}");
        for (what, bad) in [
            ("no header", head(0, "", b"")),
            ("a header without end", head(u32::MAX, "{\"end\":true}", b"")),
            ("a longer header than it has", head(500, "{\"end\":true}", b"")),
            ("more than it has", { let h = one(&shas[0], "4000000"); head(h.len() as u32, &h, b"one") }),
            ("far too much", { let h = one(&shas[0], "18446744073709551615"); head(h.len() as u32, &h, b"one") }),
            ("less than nothing", { let h = one(&shas[0], "-1"); head(h.len() as u32, &h, b"one") }),
            ("another content", { let h = one(&shas[0], "3"); [head(h.len() as u32, &h, b"two"), bundle(&[])].concat() }),
            ("missing what was not asked for", { let h = format!("{{\"end\":true,\"missing\":[\"{}\"]}}", "0".repeat(64)); head(h.len() as u32, &h, b"") }),
        ] {
            assert!(unbundle(&bad, &shas).is_err(), "{what}");
        }
        // and one that is right but has nothing in it does not make it ask for ever
        let (f, c) = Fake::saying(http(200, bundle(&[])));
        assert!(c.fetch(&at().project, &shas, |_| ()).is_err());
        assert_eq!(f.asked.lock().unwrap().len(), 1);
    }

    #[test]
    fn a_server_of_another_kind_or_version_never_gets_the_pat() {
        for (said, want) in [
            (http(200, r#"{"name":"mpsde-server","version":"9","protocol":{"min":2,"max":3}}"#), "needs a newer MPSDE"),
            (http(200, r#"{"name":"mpsde-server","version":"0","protocol":{"min":0,"max":0}}"#), "too old for this MPSDE"),
            (http(200, r#"{"name":"router"}"#), "no MPSDE server"),
            (http(200, "<html>"), "no MPSDE server"),
            (http(404, "<html>"), "no MPSDE server"),
        ] {
            let (f, c) = Fake::saying(said);
            let e = c.me().unwrap_err().to_string();
            assert!(e.contains(want), "{e}");
            let asked = f.asked.lock().unwrap();
            assert!(asked.len() == 1 && !asked[0].head.contains("Bearer"));
        }
    }
}
