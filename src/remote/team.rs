// For the tests: a server with one project, as API.md describes it (C2 to C17), on top of `fake`.

use crate::remote::api::{Content, Sha, bundle, tests::unbundle_all};
use crate::remote::fake::{Asked, Cert, Fake, error, http};
use crate::remote::names;
use crate::remote::servers::Server;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::Write;
use std::sync::{Arc, Mutex, MutexGuard};

#[derive(Clone)]
pub struct Entry {
    pub id: u32,
    pub path: String,
    pub sha: Sha,
    pub size: usize,
    pub executable: bool,
    pub rev: u64,
}

#[derive(Default)]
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
    pub slow: std::time::Duration,
    ids: u32,
}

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
            Some(f) => (f.sha, f.size, f.rev) = (sha, content.len(), f.rev + 1),
            None => {
                self.ids += 1;
                self.files.push(Entry { id: self.ids, path: path.into(), sha, size: content.len(), executable: false, rev: 1 });
            }
        }
    }

    pub fn text(&self, path: &str) -> Option<String> {
        self.files.iter().find(|f| f.path == path).map(|f| String::from_utf8_lossy(&self.contents[&f.sha]).into_owned())
    }

    pub fn paths(&self) -> Vec<&str> {
        let mut all: Vec<_> = self.files.iter().map(|f| f.path.as_str()).collect();
        all.sort();
        all
    }

    fn entry(&self, f: &Entry) -> Value {
        let content = &self.contents[&f.sha];
        let kind = if names::is_project_name(&f.path) { "mpsde" } else if content.contains(&0) { "binary" } else { "text" };
        json!({ "id": uuid(f.id), "path": f.path, "kind": kind, "size": f.size, "sha256": f.sha.to_string(), "executable": f.executable, "line_ends": null, "rev": f.rev })
    }

    fn one(&self, path: &str) -> Vec<u8> {
        http(200, json!({ "file": self.entry(self.files.iter().find(|f| f.path == path).unwrap()), "seq": 1 }).to_string())
    }

    fn taken(&self, path: &str) -> bool {
        self.files.iter().any(|f| names::key(&f.path) == names::key(path))
    }

    fn answer(&mut self, a: &Asked) -> Vec<u8> {
        let v: Value = serde_json::from_slice(&a.body).unwrap_or_default();
        let text = |k: &str| v[k].as_str().unwrap_or("").to_string();
        let path = a.path.strip_prefix("/api/v1").unwrap();
        if path == "/server" {
            return http(200, r#"{"name":"mpsde-server","version":"0.1.0","protocol":{"min":1,"max":1}}"#);
        }
        assert!(a.head.contains("\r\nMPSDE-Protocol: 1\r\n"));
        if path == "/me" {
            return http(200, json!({ "person": { "username": "ana", "display_name": "Ana K." }, "pat": { "name": "x", "expires_at": null }, "projects": [{ "id": uuid(900), "name": "Motor control", "slug": "motor", "role": self.role, "main": uuid(901) }] }).to_string());
        }
        let path = path.strip_prefix(&format!("/projects/{}/", uuid(900))).unwrap();
        let rest = path.strip_prefix(&format!("branches/{}/", uuid(901))).unwrap_or(path);
        let may = self.role != "contributor" || matches!(rest, "snapshot" | "contents" | "contents/fetch");
        if !may {
            return error(403, "forbidden", json!({}));
        }
        match (a.method.as_str(), rest) {
            ("POST", "snapshot") => http(200, json!({ "taken_at": "x", "version": null, "files": self.files.iter().map(|f| self.entry(f)).collect::<Vec<_>>(), "folders": self.folders }).to_string()),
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
                if self.role != "admin" {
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

impl Team {
    pub fn new(role: &str, files: &[(&str, &str)]) -> Team {
        let mut s = State { role: role.into(), ..Default::default() };
        files.iter().for_each(|(p, t)| s.put(p, t.as_bytes()));
        let state = Arc::new(Mutex::new(s));
        let cert = Cert::own(true);
        let all = state.clone();
        let fake = Fake::start(&cert, false, move |a, link| {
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
}
