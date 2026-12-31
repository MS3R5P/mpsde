// For the tests: the live part of a server as section 9 of API.md describes it, without a connection.
// It is strict: what a client may not send is a panic, unless the test wants it to be refused.

use crate::remote::api::TEXT_SIZE;
use crate::remote::doc::{Doc, check, merged};
use crate::remote::live::Give;
use crate::remote::team::uuid;
use data_encoding::BASE64;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use yrs::updates::decoder::Decode;
use yrs::{ClientID, StateVector, Update};

#[derive(Clone, PartialEq, Debug)]
pub enum Said {
    Text(String),
    Binary(Vec<u8>),
    Close(u16),
}

pub struct Shared {
    pub path: String,
    pub doc: Doc,
    pub epoch: u32,
    pub rev: u64,
    pub crlf: bool,
    old: HashMap<u32, Doc>,
    carried: HashSet<Vec<u8>>,
}

#[derive(Default)]
pub struct Conn {
    who: String,
    window: String,
    client: u64,
    joined: bool,
    // closed here: what still comes is not read
    closed: bool,
    channels: BTreeMap<u32, (String, u32)>,
    // where they are in which text
    cursors: BTreeMap<String, (Value, Value)>,
    last: u32,
    // how many bad edits and carries came
    bad: u32,
    out: Vec<Said>,
}

pub struct Host {
    pub texts: BTreeMap<String, Shared>,
    conns: BTreeMap<u32, Conn>,
    windows: HashMap<String, u64>,
    pub seq: u64,
    pub role: String,
    // whoever may not write
    pub readers: HashSet<String>,
    // the next EDIT is refused with this
    pub refuse: Option<&'static str>,
    // and so many joins and openings, with this
    pub fail: (u32, &'static str),
    // what `joined` lists besides the texts
    pub list: Vec<Value>,
    // the branches and pull requests it names
    pub branch: Value,
    pub branches: Value,
    pub pulls: Value,
    pub edits: usize,
    pub carries: usize,
    // everybody who changed something here
    pub wrote: BTreeSet<String>,
}

const HOST: u64 = 999;

// SAFETY: only the callbacks yrs could have in its undo list keep a text from going to another
// thread, and there are none.
unsafe impl Send for Host {}

impl Host {
    pub fn new(files: &[(u32, &str, &str)]) -> Host {
        let mut h = Host { texts: BTreeMap::new(), conns: BTreeMap::new(), windows: HashMap::new(), seq: 1, role: "maintainer".into(), readers: HashSet::new(), refuse: None, fail: (0, ""), list: Vec::new(), branch: json!(uuid(901)), branches: json!([]), pulls: json!([]), edits: 0, carries: 0, wrote: BTreeSet::new() };
        files.iter().for_each(|(id, path, text)| h.add(*id, path, text));
        h
    }

    pub fn add(&mut self, id: u32, path: &str, text: &str) {
        self.texts.insert(uuid(id), Shared { path: path.into(), doc: started(&text.replace("\r\n", "\n")), epoch: 1, rev: 1, crlf: text.contains("\r\n"), old: HashMap::new(), carried: HashSet::new() });
    }

    pub fn text(&self, id: u32) -> &str {
        self.texts[&uuid(id)].doc.text()
    }

    // ---- what happens at the server

    pub fn say(&mut self, v: Value) {
        for c in self.conns.values_mut().filter(|c| c.joined) {
            c.out.push(Said::Text(v.to_string()));
        }
    }

    pub fn has(&self, conn: u32) -> bool {
        self.conns.contains_key(&conn)
    }

    pub fn tree(&mut self, why: &str, changes: Value) {
        self.seq += 1;
        let v = json!({ "type": "tree", "seq": self.seq, "by": null, "why": why, "changes": changes });
        self.say(v);
    }

    // The history is dropped. `keep`: people who were away can still bring their edits.
    pub fn repack(&mut self, id: u32, keep: bool) {
        let s = self.texts.get_mut(&uuid(id)).unwrap();
        let new = started(s.doc.text());
        let old = std::mem::replace(&mut s.doc, new);
        if keep {
            s.old.insert(s.epoch, old);
        } else {
            s.old.clear();
        }
        s.epoch += 1;
        self.end(id, "repacked", None);
    }

    pub fn delete(&mut self, id: u32) {
        self.end(id, "deleted", None);
        self.texts.remove(&uuid(id));
    }

    fn end(&mut self, id: u32, reason: &str, code: Option<&str>) {
        for c in self.conns.values_mut() {
            c.end(&uuid(id), reason, code, 0);
        }
    }

    // A merge or a restore.
    pub fn change(&mut self, id: u32, text: &str) {
        let s = self.texts.get_mut(&uuid(id)).unwrap();
        s.crlf = text.contains("\r\n");
        s.doc.typed(&text.replace("\r\n", "\n"), None);
        self.spread(&uuid(id), 0);
    }

    // Goes to everybody but the one it is from, and to that one too after a CARRY.
    fn spread(&mut self, file: &str, peer: u32) {
        let s = self.texts.get_mut(file).unwrap();
        for u in s.doc.take_out() {
            s.rev += 1;
            for c in self.conns.values_mut() {
                c.pass(file, s.rev, peer, &u);
            }
        }
    }

    // Closed at the server's side.
    pub fn close(&mut self, conn: u32, code: u16) {
        if let Some(c) = self.conns.get_mut(&conn) {
            c.out.push(Said::Close(code));
            (c.joined, c.closed) = (false, true);
            c.channels.clear();
        }
        self.peers();
    }

    pub fn conns(&self) -> Vec<u32> {
        self.conns.iter().filter(|c| c.1.joined).map(|c| *c.0).collect()
    }

    // ---- connections

    pub fn connect(&mut self, conn: u32, who: &str) {
        self.conns.insert(conn, Conn { who: who.into(), ..Default::default() });
    }

    pub fn gone(&mut self, conn: u32) {
        if self.conns.remove(&conn).is_some_and(|c| c.joined) {
            self.peers();
        }
    }

    // To the branch it joins, and out of one that was deleted.
    pub fn give_up(&mut self, conn: u32) -> Option<Conn> {
        let c = self.conns.remove(&conn);
        self.peers();
        c
    }

    pub fn take_over(&mut self, conn: u32, mut c: Conn) {
        c.joined = false;
        c.channels.clear();
        self.conns.insert(conn, c);
    }

    pub fn take(&mut self, conn: u32) -> Vec<Said> {
        self.conns.get_mut(&conn).map(|c| std::mem::take(&mut c.out)).unwrap_or_default()
    }

    fn peers(&mut self) {
        let peers = self.people();
        self.say(json!({ "type": "peers", "peers": peers }));
    }

    fn people(&self) -> Vec<Value> {
        self.conns.iter().filter(|c| c.1.joined).map(|(p, c)| json!({ "peer": p, "username": c.who, "display_name": format!("{} K.", c.who) })).collect()
    }

    pub fn on(&mut self, conn: u32, m: Give) {
        if self.conns.get(&conn).is_none_or(|c| c.closed) {
            return;
        }
        match m {
            Give::Connect | Give::Close => {}
            Give::Text(t) => {
                assert!(t.len() < 128 * 1024);
                self.message(conn, &serde_json::from_str(&t).unwrap());
            }
            Give::Binary(b) => self.binary(conn, &b),
        }
    }

    fn message(&mut self, conn: u32, v: &Value) {
        let writes = !self.readers.contains(&self.conns[&conn].who);
        let text = |k: &str| v[k].as_str().unwrap_or("").to_string();
        match v["type"].as_str().unwrap() {
            "hello" => {
                let next = 100 + self.windows.len() as u64;
                let client = *self.windows.entry(text("window")).or_insert(next);
                // an old connection of the same window
                let old: Vec<u32> = self.conns.iter().filter(|(p, c)| **p != conn && c.window == text("window")).map(|c| *c.0).collect();
                old.iter().for_each(|p| self.close(*p, 4409));
                let c = self.conns.get_mut(&conn).unwrap();
                (c.window, c.client) = (text("window"), client);
                c.out.push(Said::Text(json!({ "type": "welcome", "client_id": client, "peer": conn, "server": "0" }).to_string()));
            }
            "join" | "text.open" if self.fail.0 > 0 => {
                self.fail.0 -= 1;
                let c = self.conns.get_mut(&conn).unwrap();
                c.last = v["ch"].as_u64().map_or(c.last, |ch| ch as u32);
                c.out.push(Said::Text(json!({ "type": "error", "code": self.fail.1, "message": "Not now.", "ch": v["ch"] }).to_string()));
            }
            // no such branch
            "join" if v["branch"] != self.branch => {
                let c = self.conns.get_mut(&conn).unwrap();
                c.out.push(Said::Text(json!({ "type": "error", "code": "not_found", "message": "There is no such branch.", "ch": null }).to_string()));
            }
            "join" => {
                let mut files = self.list.clone();
                files.extend(self.texts.iter().map(|(id, s)| json!({ "id": id, "path": s.path, "kind": "text", "size": 1, "sha256": null, "executable": false, "line_ends": s.ends(), "rev": s.rev })));
                let files = if v["seen"] == self.seq { Value::Null } else { json!(files) };
                let c = self.conns.get_mut(&conn).unwrap();
                assert!(c.client > 0);
                c.joined = true;
                c.channels.clear();
                let peers = self.people();
                let joined = json!({ "type": "joined", "project": { "id": v["project"], "name": "Motor control", "slug": "motor" }, "role": self.role, "write": writes, "seq": self.seq, "files": files, "folders": null, "branches": self.branches, "pulls": self.pulls, "peers": peers });
                self.conns.get_mut(&conn).unwrap().out.push(Said::Text(joined.to_string()));
                self.peers();
            }
            "text.open" => self.open(conn, v, writes),
            "text.close" => {
                let c = self.conns.get_mut(&conn).unwrap();
                let ch = v["ch"].as_u64().unwrap() as u32;
                if let Some((file, _)) = c.channels.remove(&ch) {
                    c.out.push(Said::Text(json!({ "type": "text.closed", "ch": ch, "reason": "asked", "code": null, "n": null }).to_string()));
                    self.cursor(conn, &file, Value::Null, Value::Null);
                }
            }
            "cursor" => {
                let Some((file, _)) = self.conns[&conn].channels.get(&(v["ch"].as_u64().unwrap() as u32)).cloned() else { return };
                self.cursor(conn, &file, v["head"].clone(), v["anchor"].clone());
            }
            t => panic!("{t}"),
        }
    }

    // The others who have the text open hear of it, and whoever opens it later.
    fn cursor(&mut self, conn: u32, file: &str, head: Value, anchor: Value) {
        for (_, c) in self.conns.iter_mut().filter(|c| *c.0 != conn) {
            c.show(file, conn, &(head.clone(), anchor.clone()));
        }
        self.conns.get_mut(&conn).unwrap().cursors.insert(file.into(), (head, anchor));
    }

    fn open(&mut self, conn: u32, v: &Value, writes: bool) {
        let others: Vec<_> = self.conns.iter().filter(|c| *c.0 != conn && c.1.joined).filter_map(|(p, c)| Some((*p, c.cursors.get(v["file"].as_str()?)?.clone()))).collect();
        let c = self.conns.get_mut(&conn).unwrap();
        let (ch, file) = (v["ch"].as_u64().unwrap() as u32, v["file"].as_str().unwrap().to_string());
        assert!(c.joined && ch > c.last && v["epoch"].is_null() == v["sv"].is_null());
        c.last = ch;
        let Some(s) = self.texts.get(&file) else {
            return c.out.push(Said::Text(json!({ "type": "error", "code": "not_found", "message": "No such file.", "ch": ch }).to_string()));
        };
        let same = v["epoch"] == s.epoch;
        let sv = v["sv"].as_str().map(|s| BASE64.decode(s.as_bytes()).unwrap());
        // more than the server knows
        if same && known(sv.as_deref().unwrap(), c.client) > known(&s.doc.vector(), c.client) + 1_000_000 {
            return c.end(&file, "refused", Some("ahead"), 0);
        }
        let state = if same { s.doc.since(&sv.unwrap()).unwrap() } else { s.doc.state() };
        let old = match v["epoch"].as_u64() {
            Some(e) if !same => s.old.get(&(e as u32)).map_or(json!({ "gone": true }), |d| json!({ "sv": BASE64.encode(&d.vector()) })),
            _ => Value::Null,
        };
        c.channels.insert(ch, (file.clone(), 0));
        c.out.push(Said::Text(json!({ "type": "text.opened", "ch": ch, "file": file, "epoch": s.epoch, "rev": s.rev, "write": writes, "line_ends": s.ends(), "sv": BASE64.encode(&s.doc.vector()), "old": old }).to_string()));
        let mut m = vec![0x81];
        m.extend(ch.to_be_bytes());
        m.extend(s.rev.to_be_bytes());
        m.extend(state);
        c.out.push(Said::Binary(m));
        others.iter().for_each(|(p, at)| c.show(&file, *p, at));
    }

    // The third one ends the connection.
    fn bad(&mut self, conn: u32, bad: bool) {
        let c = self.conns.get_mut(&conn).unwrap();
        c.bad += bad as u32;
        if bad && c.bad == 3 {
            self.close(conn, 4400);
        }
    }

    fn binary(&mut self, conn: u32, m: &[u8]) {
        assert!(m.len() <= 2 * 1024 * 1024 + 64);
        let c = self.conns.get_mut(&conn).unwrap();
        let ch = u32::from_be_bytes(m[1..5].try_into().unwrap());
        let number = u32::from_be_bytes(m[5..9].try_into().unwrap());
        // closed meanwhile: they do not know it yet
        let Some((file, n)) = c.channels.get_mut(&ch) else { return };
        let file = file.clone();
        let reads = self.readers.contains(&c.who);
        let s = self.texts.get_mut(&file).unwrap();
        match m[0] {
            1 => {
                *n += 1;
                assert_eq!(*n, number, "the numbers of the edits");
                if let Some(code) = self.refuse.take().or(reads.then_some("read_only")) {
                    c.end(&file, "refused", Some(code), number);
                    return self.bad(conn, code == "bad_edit");
                }
                self.edits += 1;
                self.wrote.insert(c.who.clone());
                let u = &m[9..];
                allowed(u, c.client, &s.doc);
                s.doc.apply(u).unwrap_or_else(|e| panic!("a bad edit: {e}"));
                assert!(s.on_disk().len() as u64 <= TEXT_SIZE && !s.doc.text().contains(['\r', '\0']));
                s.rev += 1;
                let mut ack = vec![0x83];
                ack.extend(ch.to_be_bytes());
                ack.extend(number.to_be_bytes());
                ack.extend(s.rev.to_be_bytes());
                c.out.push(Said::Binary(ack));
                for (_, c) in self.conns.iter_mut().filter(|c| *c.0 != conn) {
                    c.pass(&file, s.rev, conn, u);
                }
            }
            2 => {
                assert!(!reads);
                self.wrote.insert(c.who.clone());
                let (id, u) = (m[9..25].to_vec(), &m[25..]);
                let mut ok = true;
                if !s.carried.contains(&id) {
                    if let Some(old) = s.old.get_mut(&number) {
                        allowed(u, c.client, old);
                        let base = old.text().to_string();
                        old.apply(u).unwrap();
                        let new = merged(&base, old.text(), s.doc.text());
                        s.doc.take_in(&new);
                        s.carried.insert(id.clone());
                        self.carries += 1;
                    } else {
                        ok = false;
                    }
                }
                let hex: String = id.iter().map(|b| format!("{b:02x}")).collect();
                let id = format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..]);
                self.spread(&file, conn);
                self.conns.get_mut(&conn).unwrap().out.push(Said::Text(json!({ "type": "text.carried", "ch": ch, "carry": id, "ok": ok, "code": (!ok).then_some("bad_edit") }).to_string()));
                self.bad(conn, !ok);
            }
            k => panic!("{k}"),
        }
    }
}

impl Shared {
    pub fn on_disk(&self) -> String {
        if self.crlf { self.doc.text().replace('\n', "\r\n") } else { self.doc.text().into() }
    }

    fn ends(&self) -> &'static str {
        if self.crlf { "crlf" } else { "lf" }
    }
}

impl Conn {
    fn show(&mut self, file: &str, peer: u32, at: &(Value, Value)) {
        for ch in self.channels.iter().filter(|x| x.1.0 == file).map(|x| *x.0) {
            self.out.push(Said::Text(json!({ "type": "cursor", "ch": ch, "peer": peer, "head": at.0, "anchor": at.1 }).to_string()));
        }
    }

    fn pass(&mut self, file: &str, rev: u64, peer: u32, u: &[u8]) {
        for (ch, _) in self.channels.iter().filter(|x| x.1.0 == file) {
            let mut m = vec![0x82];
            m.extend(ch.to_be_bytes());
            m.extend(rev.to_be_bytes());
            m.extend(peer.to_be_bytes());
            m.extend(u);
            self.out.push(Said::Binary(m));
        }
    }

    fn end(&mut self, file: &str, reason: &str, code: Option<&str>, n: u32) {
        for ch in self.channels.iter().filter(|x| x.1.0 == file).map(|x| *x.0).collect::<Vec<_>>() {
            self.channels.remove(&ch);
            self.out.push(Said::Text(json!({ "type": "text.closed", "ch": ch, "reason": reason, "code": code, "n": (n > 0).then_some(n) }).to_string()));
        }
    }
}

fn started(text: &str) -> Doc {
    let mut d = Doc::new(HOST, crate::remote::doc::EMPTY).unwrap();
    d.typed(text, None);
    d.take_out();
    d
}

fn known(vector: &[u8], client: u64) -> u32 {
    StateVector::decode_v1(vector).unwrap().get(&ClientID::new(client))
}

// 9.4: what an update from a client may contain.
fn allowed(u: &[u8], client: u64, doc: &Doc) {
    check(u).unwrap();
    let u = Update::decode_v1(u).unwrap();
    let (from, me) = (u.state_vector_lower(), ClientID::new(client));
    assert!(from.iter().all(|(c, _)| *c == me), "blocks of somebody else");
    if from.contains_client(&me) {
        assert_eq!(from.get(&me), known(&doc.vector(), client), "a gap, or something twice");
    }
}
