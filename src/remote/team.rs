// For the tests: a server with one project, as API.md describes it (C2 to C18, and live editing,
// which is in `host`), on top of `fake`. The other branches, locks and pull requests are in `twigs`.

use crate::remote::api::{Content, Sha, bundle, tests::unbundle_all};
use crate::remote::fake::{Asked, Cert, Fake, Stream, error, http, websocket};
use crate::remote::host::{Host, Said};
use crate::remote::live::Give;
use crate::remote::names;
use crate::remote::servers::{Server, tests::PAT};
use crate::remote::twigs::{Made, Pulled, Taken, Twig};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::Write;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tungstenite::{Error, Message, protocol::{CloseFrame, frame::coding::CloseCode}};

#[derive(Clone)]
pub struct Entry {
    pub id: u32,
    pub path: String,
    pub sha: Sha,
    pub size: usize,
    pub executable: bool,
    pub rev: u64,
}

pub struct State {
    pub role: String,
    pub files: Vec<Entry>,
    pub folders: Vec<String>,
    pub contents: HashMap<Sha, Content>,
    // answered instead of doing it: the end of the address, and the answer. Used once.
    pub instead: Vec<(String, Vec<u8>)>,
    // do it, but break the connection before the answer. Used once.
    pub lose: Vec<String>,
    // how long each answer takes
    pub slow: Duration,
    // the texts are here, and `files` follows them
    pub host: Host,
    // somebody's role, where it is not `role`
    pub roles: HashMap<String, String>,
    // no live connections: those that are there break, and there are no new ones
    pub down: bool,
    // the live connections break
    pub cuts: u32,
    // what each version was made of
    pub versions: Vec<Vec<(String, Sha)>>,
    // and the rest about it, in the same order
    pub made: Vec<Made>,
    // the branch that files, folders and host are of: main, but while another one is asked for
    pub here: u32,
    // the published branches
    pub twigs: Vec<Twig>,
    pub locks: Vec<Taken>,
    // those that were published: their id, whose they were, and the branch
    pub past: Vec<(String, String, u32)>,
    pub pulls: Vec<Pulled>,
    // the list as those who are connected know it
    pub told: Told,
    // why it changes now
    pub why: &'static str,
    pub ids: u32,
}

pub type Told = (Vec<(u32, String, u64)>, Vec<String>);

pub const MAIN: u32 = 901;

pub struct Team {
    pub fake: Fake,
    pub cert: Cert,
    state: Arc<Mutex<State>>,
}

pub fn uuid(n: u32) -> String {
    format!("{n:08x}-0000-4000-8000-000000000000")
}

impl State {
    pub fn put(&mut self, path: &str, content: &[u8]) {
        let sha = Sha::of(content);
        self.contents.insert(sha.clone(), content.into());
        match self.files.iter_mut().find(|f| f.path == path) {
            Some(f) => {
                if self.host.texts.contains_key(&uuid(f.id)) {
                    self.host.change(f.id, std::str::from_utf8(content).unwrap());
                }
                (f.sha, f.size, f.rev) = (sha, content.len(), f.rev + 1);
            }
            None => {
                self.ids += 1;
                if !names::is_project_name(path) && !content.contains(&0) {
                    self.host.add(self.ids, path, std::str::from_utf8(content).unwrap());
                }
                self.files.push(Entry { id: self.ids, path: path.into(), sha, size: content.len(), executable: false, rev: 1 });
            }
        }
        self.settle();
    }

    // `files` takes what was typed, the texts of files that are gone go, and those who are connected
    // hear of what is new in the list.
    pub fn settle(&mut self) {
        let gone: Vec<u32> = self.told.0.iter().map(|f| f.0).filter(|id| !self.files.iter().any(|f| f.id == *id)).collect();
        for id in &gone {
            if self.host.texts.contains_key(&uuid(*id)) {
                self.host.delete(*id);
            }
        }
        for f in &mut self.files {
            let Some(t) = self.host.texts.get_mut(&uuid(f.id)) else { continue };
            t.path = f.path.clone();
            let content = t.on_disk();
            if *self.contents[&f.sha] != *content.as_bytes() {
                (f.sha, f.size, f.rev) = (Sha::of(content.as_bytes()), content.len(), f.rev + 1);
                self.contents.insert(f.sha.clone(), content.as_bytes().into());
            }
        }
        self.host.list = self.files.iter().filter(|f| !self.host.texts.contains_key(&uuid(f.id))).map(|f| self.entry(f)).collect();
        let now: (Vec<_>, _) = (self.files.iter().map(|f| (f.id, f.path.clone(), f.rev)).collect(), self.folders.clone());
        if now == self.told {
            return;
        }
        let before = std::mem::replace(&mut self.told, now);
        let mut changes: Vec<Value> = gone.iter().map(|id| json!({ "op": "remove", "id": uuid(*id) })).collect();
        for f in &self.files {
            match before.0.iter().find(|o| o.0 == f.id) {
                None => changes.push(json!({ "op": "add", "file": self.entry(f) })),
                Some(o) if o.1 != f.path => changes.push(json!({ "op": "move", "id": uuid(f.id), "path": f.path })),
                Some(o) if o.2 != f.rev => changes.push(json!({ "op": "change", "file": self.entry(f) })),
                _ => {}
            }
        }
        changes.extend(self.folders.iter().filter(|f| !before.1.contains(f)).map(|f| json!({ "op": "folder_add", "path": f })));
        changes.extend(before.1.iter().filter(|f| !self.folders.contains(f)).map(|f| json!({ "op": "folder_remove", "path": f })));
        self.host.tree(self.why, json!(changes));
    }

    pub fn role_of(&self, who: &str) -> &str {
        self.roles.get(who).unwrap_or(&self.role)
    }

    // One turn of somebody's live connection.
    fn live(&mut self, conn: u32, who: &str, said: Option<Give>) -> Vec<Said> {
        if let Some(Give::Text(t)) = &said {
            self.walk_over(conn, &serde_json::from_str(t).unwrap());
        }
        let role = self.role_of(who).to_string();
        let (branches, pulls) = (self.branch_list(), self.open_pulls());
        self.with(self.branch_of(conn), |s| {
            (s.host.role, s.host.branches, s.host.pulls) = (role.clone(), branches, pulls);
            if role == "contributor" && s.here == MAIN { s.host.readers.insert(who.into()) } else { s.host.readers.remove(who) };
            if let Some(g) = said {
                s.host.on(conn, g);
                s.settle();
            }
            s.host.take(conn)
        })
        .unwrap()
    }

    pub fn text(&self, path: &str) -> Option<String> {
        self.files.iter().find(|f| f.path == path).map(|f| String::from_utf8_lossy(&self.contents[&f.sha]).into_owned())
    }

    pub fn paths(&self) -> Vec<&str> {
        let mut all: Vec<_> = self.files.iter().map(|f| f.path.as_str()).collect();
        all.sort();
        all
    }

    pub fn entry(&self, f: &Entry) -> Value {
        let content = &self.contents[&f.sha];
        let kind = if names::is_project_name(&f.path) { "mpsde" } else if content.contains(&0) { "binary" } else { "text" };
        json!({ "id": uuid(f.id), "path": f.path, "kind": kind, "size": f.size, "sha256": f.sha.to_string(), "executable": f.executable, "line_ends": (kind == "text").then_some(if content.windows(2).any(|w| w == b"\r\n") { "crlf" } else { "lf" }), "rev": f.rev })
    }

    fn one(&self, path: &str) -> Vec<u8> {
        http(200, json!({ "file": self.entry(self.files.iter().find(|f| f.path == path).unwrap()), "seq": 1 }).to_string())
    }

    fn taken(&self, path: &str) -> bool {
        self.files.iter().any(|f| names::key(&f.path) == names::key(path))
    }

    fn answer(&mut self, a: &Asked) -> Vec<u8> {
        let v: Value = serde_json::from_slice(&a.body).unwrap_or_default();
        let path = a.path.strip_prefix("/api/v1").unwrap();
        let who = who(a);
        let role = self.role_of(&who).to_string();
        if path == "/server" {
            return http(200, r#"{"name":"mpsde-server","version":"0.1.0","protocol":{"min":1,"max":1}}"#);
        }
        assert!(a.head.contains("\r\nMPSDE-Protocol: 1\r\n"));
        if path == "/me" {
            return http(200, json!({ "person": { "username": who, "display_name": format!("{who} K.") }, "pat": { "name": "x", "expires_at": null }, "projects": [{ "id": uuid(900), "name": "Motor control", "slug": "motor", "role": role, "main": uuid(MAIN) }] }).to_string());
        }
        let path = path.strip_prefix(&format!("/projects/{}/", uuid(900))).unwrap();
        if let Some(said) = self.about_branches(a.method.as_str(), path, &v, &who) {
            return said;
        }
        let Some((id, rest)) = path.strip_prefix("branches/").and_then(|p| p.split_once('/')) else { return self.on_branch(a, path, &v, &role) };
        self.with(u32::from_str_radix(&id[..8], 16).unwrap(), |s| {
            if !matches!(rest, "snapshot" | "contents" | "contents/fetch" | "versions") {
                s.host.wrote.insert(who.clone());
            }
            let said = s.on_branch(a, rest, &v, &role);
            s.settle();
            said
        })
        .unwrap_or_else(|| error(404, "not_found", json!({})))
    }

    fn on_branch(&mut self, a: &Asked, rest: &str, v: &Value, role: &str) -> Vec<u8> {
        let text = |k: &str| v[k].as_str().unwrap_or("").to_string();
        let may = role != "contributor" || self.here != MAIN || matches!(rest, "snapshot" | "contents" | "contents/fetch" | "versions");
        if !may {
            return error(403, "forbidden", json!({}));
        }
        match (a.method.as_str(), rest) {
            ("POST", "snapshot") => http(200, json!({ "taken_at": "x", "version": null, "seq": self.host.seq, "files": self.files.iter().map(|f| self.entry(f)).collect::<Vec<_>>(), "folders": self.folders, "people": self.host.wrote.iter().map(|w| json!({ "username": w, "display_name": format!("{w} K.") })).collect::<Vec<_>>() }).to_string()),
            ("POST", "versions") => {
                let (n, new) = self.version(&[]);
                http(if new { 201 } else { 200 }, json!({ "version": self.version_json(n) }).to_string())
            }
            ("POST", "contents/fetch") => {
                let all: Vec<(Sha, Content)> = v["sha256"].as_array().unwrap().iter().map(|s| Sha::try_from(s.as_str().unwrap().to_string()).unwrap()).map(|s| (s.clone(), self.contents[&s].clone())).collect();
                http(200, bundle(&all))
            }
            ("POST", "contents") => {
                self.contents.extend(unbundle_all(&a.body));
                http(200, r#"{"stored":1}"#)
            }
            ("POST", "upload") => {
                if !self.files.is_empty() {
                    return error(409, "not_empty", json!({}));
                }
                for f in v["files"].as_array().unwrap() {
                    let content = self.contents[&Sha::try_from(f["sha256"].as_str().unwrap().to_string()).unwrap()].clone();
                    self.put(f["path"].as_str().unwrap(), &content);
                    self.files.last_mut().unwrap().executable = f["executable"].as_bool().unwrap();
                }
                self.folders = v["folders"].as_array().unwrap().iter().map(|f| f.as_str().unwrap().into()).collect();
                http(201, json!({ "version": {}, "files": [], "seq": 1 }).to_string())
            }
            ("POST", "files") => {
                let p = text("path");
                if self.taken(&p) {
                    return error(409, "path_taken", json!({ "path": p }));
                }
                if v["folder"] == true {
                    self.folders.push(p);
                    return http(201, r#"{"file":null,"seq":1}"#);
                }
                let content = v["sha256"].as_str().map_or(Content::from(&b""[..]), |s| self.contents[&Sha::try_from(s.to_string()).unwrap()].clone());
                self.put(&p, &content);
                self.one(&p)
            }
            ("POST", "move") => {
                let (from, to) = (text("from"), text("to"));
                let mut n = 0;
                for p in self.files.iter_mut().map(|f| &mut f.path).chain(&mut self.folders) {
                    if let Some(rest) = p.strip_prefix(&from).filter(|r| r.is_empty() || r.starts_with('/')) {
                        *p = format!("{to}{rest}");
                        n += 1;
                    }
                }
                if n == 0 { error(404, "not_found", json!({})) } else { http(200, json!({ "moved": n, "seq": 1 }).to_string()) }
            }
            ("POST", "delete") => {
                let p = text("path");
                let inside = |x: &str| x == p || x.starts_with(&format!("{p}/"));
                self.files.retain(|f| !inside(&f.path));
                self.folders.retain(|f| !inside(f));
                http(200, r#"{"deleted":1,"seq":1}"#)
            }
            ("PUT", "mpsde") => {
                if role != "admin" {
                    return error(403, "mpsde_admin_only", json!({}));
                }
                let p = text("path");
                let old = self.files.iter().find(|f| f.path == p).map(|f| f.rev);
                if v["base_rev"].as_u64() != old {
                    return error(409, "changed", json!({ "rev": old }));
                }
                self.put(&p, text("text").as_bytes());
                self.one(&p)
            }
            ("PUT", c) if c.ends_with("/content") => {
                let f = self.files.iter().find(|f| c.contains(&uuid(f.id))).unwrap().clone();
                if v["base_rev"] != f.rev {
                    return error(409, "changed", json!({ "rev": f.rev }));
                }
                let content = self.contents[&Sha::try_from(text("sha256")).unwrap()].clone();
                self.put(&f.path, &content);
                self.one(&f.path)
            }
            _ => panic!("{} {}", a.method, a.path),
        }
    }
}

// The name is behind the PAT that all tests have.
fn who(a: &Asked) -> String {
    let name = a.head.lines().find_map(|l| l.strip_prefix("Authorization: Bearer ")).and_then(|p| p.strip_prefix(PAT)).unwrap_or("");
    if name.is_empty() { "ana".into() } else { name.into() }
}

fn live(all: &Mutex<State>, a: &Asked, link: &mut Stream) {
    static CONNS: AtomicU32 = AtomicU32::new(1);
    let (conn, who) = (CONNS.fetch_add(1, Ordering::Relaxed), who(a));
    let cuts = {
        let mut s = all.lock().unwrap();
        if s.down {
            return;
        }
        s.host.connect(conn, &who);
        s.cuts
    };
    let mut ws = websocket(a, link);
    let _ = ws.get_mut().sock.set_read_timeout(Some(Duration::from_millis(1)));
    loop {
        let said = match ws.read() {
            Ok(Message::Text(t)) => Some(Give::Text(t.to_string())),
            Ok(Message::Binary(b)) => Some(Give::Binary(b.to_vec())),
            Ok(_) => None,
            Err(Error::Io(e)) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => None,
            Err(_) => break,
        };
        let out = {
            let mut s = all.lock().unwrap();
            if s.down || s.cuts != cuts {
                break;
            }
            s.live(conn, &who, said)
        };
        for m in out {
            let _ = match m {
                Said::Text(t) => ws.send(Message::text(t)),
                Said::Binary(b) => ws.send(Message::binary(b)),
                Said::Close(c) => ws.close(Some(CloseFrame { code: CloseCode::from(c), reason: "".into() })),
            };
        }
    }
    let mut s = all.lock().unwrap();
    let on = s.branch_of(conn);
    s.with(on, |s| s.host.gone(conn));
}

impl Team {
    pub fn new(role: &str, files: &[(&str, &str)]) -> Team {
        let mut s = State { role: role.into(), files: Vec::new(), folders: Vec::new(), contents: HashMap::new(), instead: Vec::new(), lose: Vec::new(), slow: Duration::ZERO, host: Host::new(&[]), roles: HashMap::new(), down: false, cuts: 0, versions: Vec::new(), made: Vec::new(), here: MAIN, twigs: Vec::new(), locks: Vec::new(), past: Vec::new(), pulls: Vec::new(), told: Default::default(), why: "edit", ids: 0 };
        files.iter().for_each(|(p, t)| s.put(p, t.as_bytes()));
        let state = Arc::new(Mutex::new(s));
        let cert = Cert::own(true);
        let all = state.clone();
        let fake = Fake::start(&cert, false, move |a, link| {
            if a.path.ends_with("/live") {
                return live(&all, a, link);
            }
            let slow = all.lock().unwrap().slow;
            std::thread::sleep(slow);
            let mut s = all.lock().unwrap();
            let here = |e: &String| a.path.ends_with(e.as_str());
            if let Some(i) = s.instead.iter().position(|(e, _)| here(e)) {
                let said = s.instead.remove(i).1;
                let _ = link.write_all(&said);
                return;
            }
            let said = s.answer(a);
            s.settle();
            if let Some(i) = s.lose.iter().position(here) {
                s.lose.remove(i);
                return;
            }
            let _ = link.write_all(&said);
        });
        Team { fake, cert, state }
    }

    pub fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    pub fn server(&self) -> Server {
        self.fake.server(Some(&self.cert))
    }

    // The same server for another person.
    pub fn server_of(&self, who: &str) -> Server {
        Server { pat: format!("{PAT}{who}").try_into().unwrap(), ..self.server() }
    }
}
