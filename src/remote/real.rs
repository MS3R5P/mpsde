// Tests by hand of live typing against a server that runs. MPSDE_TRY is a servers.toml with an admin, a
// maintainer and a contributor of the project MPSDE_TRY_OPEN, in this order; MPSDE_TRY_FOLDER the
// server's own folder, for the test that starts it again; MPSDE_TRY_PORTAL a command that does what an
// owner does in the portal: `role <username> <role>`, `revoke <username>` (the PAT used here). Each makes a file of its own, and deletes it.
//
//     cargo test real:: -- --ignored --nocapture --test-threads 1

use crate::egui::{Key, Modifiers};
use crate::panes::source_id;
use crate::remote::api::{Me, Place, Sha, Uuid};
use crate::remote::branches::Branch;
use crate::remote::client::Client;
use crate::remote::doc::tests::edit;
use crate::remote::line::Line;
use crate::remote::live::{Event, Give, Got, Live, Offer};
use crate::remote::servers::Server;
use crate::remote::store::Goal;
use crate::remote_page::tests::Window;
use rand::{prelude::*, rngs::StdRng};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub(super) struct Real {
    pub all: Vec<(Server, Me)>,
    pub place: Place,
    // the file of this test: its name and its number
    pub name: String,
    pub id: Uuid,
}

// The people of MPSDE_TRY, and main of MPSDE_TRY_OPEN.
pub(super) fn people() -> (Vec<(Server, Me)>, Place) {
    #[derive(serde::Deserialize)]
    struct List {
        server: Vec<Server>,
    }
    let list: List = toml::from_str(&std::fs::read_to_string(std::env::var("MPSDE_TRY").unwrap()).unwrap()).unwrap();
    let all: Vec<_> = list.server.into_iter().map(|s| (s.clone(), Client::new(&s).me().unwrap())).collect();
    let name = std::env::var("MPSDE_TRY_OPEN").unwrap();
    let p = all[0].1.projects.iter().find(|p| p.name == name).unwrap();
    let place = Place { project: p.id.clone(), branch: p.main.clone() };
    (all, place)
}

impl Real {
    pub fn new(text: &str) -> Real {
        let (all, place) = people();
        let mut r = Real { all, place, name: format!("try-{:08x}.c", rand::random::<u32>()), id: Uuid::random() };
        r.id = r.add(&r.name.clone(), text);
        r
    }

    pub fn client(&self, who: usize) -> Client {
        Client::new(&self.all[who].0)
    }

    fn add(&self, name: &str, text: &str) -> Uuid {
        let sha = Sha::of(text.as_bytes());
        self.client(0).store(&self.place.project, &[(sha.clone(), text.as_bytes().into())], |_| ()).unwrap();
        self.client(0).create_file(&self.place, name, Some(&sha), false).unwrap().id
    }

    // The text as the server has it on disk.
    fn there(&self, name: &str) -> String {
        let c = self.client(0);
        let s = c.snapshot(&self.place).unwrap();
        let sha = &s.files.iter().find(|f| f.path == name).unwrap().sha256;
        String::from_utf8(c.fetch(&self.place.project, std::slice::from_ref(sha), |_| ()).unwrap()[sha].to_vec()).unwrap()
    }

    pub fn window(&self, name: &str, who: usize, file: &str) -> Window {
        self.window_at(name, who, file, self.all[who].0.clone())
    }

    // `s`: the server under this address.
    pub fn window_at(&self, name: &str, who: usize, file: &str, s: Server) -> Window {
        let me = self.all[who].1.clone();
        let mut w = Window::of(name, s.clone());
        let project = me.projects.into_iter().find(|p| p.id == self.place.project).unwrap();
        let branch = Branch::main(&project.main);
        w.g.fetch_project(Goal { server: s, project, branch, me: me.person.username });
        w.until("open", |g| g.app.is_some() || g.error.is_some());
        assert_eq!(w.g.error, None);
        self.show(&mut w, file);
        w
    }

    pub fn show(&self, w: &mut Window, file: &str) {
        let p = w.app().cfg.dir.join(file);
        w.app().source.open(&p);
        w.until("live", |g| g.app.as_ref().unwrap().source.buf.live);
        w.g.ctx.memory_mut(|m| m.request_focus(source_id(&p)));
        w.turn();
    }

    // Until all windows have the same text and nothing is on its way; the server's own is the same.
    pub fn same(&self, all: &mut [&mut Window], file: &str) -> String {
        let start = Instant::now();
        let mut since = Instant::now();
        loop {
            all.iter_mut().for_each(|w| drop(w.turn()));
            let first = all[0].text();
            if !all.iter_mut().all(|w| !w.unsent() && w.text() == first) {
                since = Instant::now();
            }
            if since.elapsed() > Duration::from_millis(300) {
                assert_eq!(self.there(file), first);
                return first;
            }
            assert!(start.elapsed() < Duration::from_secs(40), "{:?}", all.iter_mut().map(|w| (w.text(), w.unsent())).collect::<Vec<_>>());
            std::thread::sleep(Duration::from_millis(3));
        }
    }
}

impl Drop for Real {
    fn drop(&mut self) {
        println!("{} deleted: {:?}", self.name, self.client(0).delete(&self.place, &self.name));
    }
}

// ---- windows without a window

struct One {
    live: Live,
    line: Line,
    offers: Vec<Offer>,
    names: Vec<String>,
}

impl One {
    fn turn(&mut self) {
        let now = Instant::now();
        while let Some(m) = self.line.take() {
            self.live.got(m, now);
        }
        self.live.poll(now);
        self.live.take_out().into_iter().for_each(|g| self.line.give(g));
        self.offers.extend(self.live.events().into_iter().filter_map(|e| if let Event::Offer(o) = e { Some(o) } else { None }));
    }

    fn text(&self, f: &Uuid) -> Option<&str> {
        self.live.texts.get(f)?.doc.as_ref().map(|d| d.text())
    }
}

// Whole new texts for files of a branch, typed at once by somebody without a window.
pub(super) fn type_over(c: Client, at: &Place, files: &[(Uuid, String, String)]) {
    let mut o = One { live: Live::new(at.project.clone(), at.branch.clone(), Instant::now()), line: Line::new(c, Arc::new(|| {})), offers: Vec::new(), names: Vec::new() };
    let want: Vec<_> = files.iter().map(|(id, path, _)| (id.clone(), path.clone())).collect();
    o.live.want(&want, Instant::now());
    let until = |what: &str, f: &dyn Fn(&One) -> bool, o: &mut One| {
        let start = Instant::now();
        while !f(o) {
            assert!(start.elapsed() < Duration::from_secs(60), "not {what}: {:?} {:?}", o.live.why(), o.offers);
            o.turn();
            std::thread::sleep(Duration::from_millis(2));
        }
    };
    until("open", &|o| files.iter().all(|f| o.text(&f.0).is_some()), &mut o);
    for (id, _, text) in files {
        o.live.typed(id, text, None, false);
    }
    until("stored", &|o| o.live.is_in() && o.live.unsent() == (0, 0), &mut o);
}

// Four of them, two people with two each, for a minute, with connections that break: in one text
// everything typed has a name and has to be there once, in the other one anything goes.
#[test]
#[ignore = "needs a server"]
fn simulated_windows_end_with_the_same_text() {
    let t = Real::new("int main(void) {\n    return 0;\n}\n");
    let wild = t.name.replace("try-", "try-wild-");
    let any = t.add(&wild, "void f(void) {\r\n    int a = 1;\r\n}\r\n");
    let files = [(t.id.clone(), t.name.clone()), (any.clone(), wild.clone())];
    let seed = rand::random();
    println!("seed {seed}");
    let mut r = StdRng::seed_from_u64(seed);
    let mut all: Vec<One> = [0, 0, 1, 1].into_iter().map(|who| One { live: Live::new(t.place.project.clone(), t.place.branch.clone(), Instant::now()), line: Line::new(t.client(who), Arc::new(|| {})), offers: Vec::new(), names: Vec::new() }).collect();
    all.iter_mut().for_each(|o| o.live.want(&files, Instant::now()));
    let turns = |all: &mut Vec<One>, ms: u64| {
        let end = Instant::now() + Duration::from_millis(ms);
        while Instant::now() < end {
            all.iter_mut().for_each(One::turn);
            std::thread::sleep(Duration::from_millis(2));
        }
    };
    turns(&mut all, 1500);
    assert!(all.iter().all(|o| o.text(&t.id).is_some() && o.text(&any).is_some()), "{:?}", all.iter().map(|o| o.live.why()).collect::<Vec<_>>());
    let start = Instant::now();
    let (mut n, mut cuts, mut wilds, mut next_cut) = (0, 0, 0, Instant::now() + Duration::from_secs(3));
    while start.elapsed() < Duration::from_secs(45) {
        let k = r.random_range(0..4);
        let o = &mut all[k];
        match r.random_range(0..10) {
            0..5 if o.text(&t.id).is_some() => {
                let text = o.text(&t.id).unwrap().to_string();
                // between words, so that it can be found again
                let spots: Vec<usize> = std::iter::once(0).chain(text.char_indices().filter(|c| c.1 == ' ' || c.1 == '\n').map(|c| c.0 + 1)).collect();
                let at = spots[r.random_range(0..spots.len())];
                let name = format!("w{k}n{n}_{} ", ["", "čšž", "🙂", "é"][r.random_range(0..4)]);
                n += 1;
                o.live.typed(&t.id, &format!("{}{name}{}", &text[..at], &text[at..]), Some(at + name.len()), false);
                o.live.cursor(&t.id, Some((at, at + name.len())));
                o.names.push(name);
            }
            5..8 if o.text(&any).is_some() => {
                let (new, c) = edit(o.text(&any).unwrap(), &mut r);
                if new.len() < 100_000 {
                    o.live.typed(&any, &new, Some(c), false);
                    wilds += 1;
                }
            }
            8 => drop(o.live.undo(&any, r.random_bool(0.4))),
            _ if Instant::now() > next_cut => {
                // the cable; everybody comes back after a second or more
                o.line.give(Give::Close);
                o.live.got(Got::Closed(1006, String::new()), Instant::now());
                cuts += 1;
                next_cut = Instant::now() + Duration::from_millis(2500);
            }
            _ => {}
        }
        let ms = r.random_range(0..12);
        turns(&mut all, ms);
    }
    let end = Instant::now();
    while !all.iter().all(|o| o.live.is_in() && o.live.unsent() == (0, 0)) {
        assert!(end.elapsed() < Duration::from_secs(40), "{:?}", all.iter().map(|o| (o.live.why(), o.live.unsent())).collect::<Vec<_>>());
        turns(&mut all, 50);
    }
    turns(&mut all, 1500);
    println!("{n} names, {wilds} other changes, {cuts} cuts, {:?} until all was there", end.elapsed());
    let there = t.there(&t.name);
    for (k, o) in all.iter().enumerate() {
        assert_eq!(o.text(&t.id).unwrap(), there, "window {k}");
        for name in &o.names {
            assert_eq!(there.matches(name.trim()).count(), 1, "window {k}: {name}");
        }
        assert_eq!(o.text(&any).unwrap().replace('\n', "\r\n"), t.there(&wild), "window {k}, the other one");
        assert!(o.offers.is_empty(), "{:?}", o.offers);
    }
    // whoever comes new gets the same
    let mut new = vec![One { live: Live::new(t.place.project.clone(), t.place.branch.clone(), Instant::now()), line: Line::new(t.client(2), Arc::new(|| {})), offers: Vec::new(), names: Vec::new() }];
    new[0].live.want(&files, Instant::now());
    turns(&mut new, 2000);
    assert_eq!(new[0].text(&t.id).unwrap(), there);
    t.client(0).delete(&t.place, &wild).unwrap();
}

// ---- whole windows

const UNDO: Modifiers = Modifiers::COMMAND;

#[test]
#[ignore = "needs a server"]
fn people_see_each_other_type() {
    let t = Real::new("int one;\nint two;\nint three;\n");
    let (mut a, mut b) = (t.window("real-a", 0, &t.name), t.window("real-b", 1, &t.name));
    let (ana, ben, cora) = (t.all[0].1.person.display_name.clone(), t.all[1].1.person.display_name.clone(), t.all[2].1.person.display_name.clone());
    // the same line at the same time, with letters of two and four bytes
    a.at("int one;", "int one;");
    b.at("int ", "int ");
    for (x, y) in [("č", "ž"), ("š", "🙂"), (" ", "é"), ("a", "b")] {
        a.types(x);
        b.types(y);
        a.turn();
    }
    let text = t.same(&mut [&mut a, &mut b], &t.name);
    println!("both in one line: {:?}", text.lines().next().unwrap());
    assert_eq!(text, "int ž🙂ébone;čš a\nint two;\nint three;\n");
    // names and cursors, and what is selected
    b.at("int two", "\nint ");
    a.wait_for(&ben);
    b.wait_for(&ana);
    a.until("selected", |g| g.app.as_ref().unwrap().others_here().first().is_some_and(|o| o.head.abs_diff(o.anchor) == 3));
    // only one's own typing goes back
    (0..4).for_each(|_| a.key(Key::Z, UNDO));
    let text = t.same(&mut [&mut a, &mut b], &t.name);
    println!("after undo: {:?}", text.lines().next().unwrap());
    assert!(text.starts_with("int ž🙂ébone;") && !text.contains('š'));
    (0..4).for_each(|_| a.key(Key::Z, UNDO | Modifiers::SHIFT));
    assert!(t.same(&mut [&mut a, &mut b], &t.name).starts_with("int ž🙂ébone;čš a\n"));
    // whoever only reads
    let mut c = t.window("real-c", 2, &t.name);
    // they are where they were before cora came
    c.wait_for(&ana);
    c.wait_for(&ben);
    c.at("int three", "int ");
    a.wait_for(&cora);
    a.until("cora's cursor", |g| g.app.as_ref().unwrap().others_here().iter().any(|o| o.name == cora));
    assert!(c.turn().iter().any(|s| s == "Read only"));
    c.types("x");
    println!("cora is told: {:?}", c.app().message.take().map(|m| (m.title, m.text)));
    b.at("int three;", "int three;");
    b.types("!");
    assert!(t.same(&mut [&mut a, &mut b, &mut c], &t.name).ends_with("int three;!\n"));
    // Cmd+S: a version of what was typed a moment ago, for whoever may only read, too
    a.types("v");
    for ana in [true, true, false] {
        let w = if ana { &mut a } else { &mut c };
        w.g.dispatch(crate::settings::Action::Save);
        w.until("made", |g| !g.app.as_ref().unwrap().status.starts_with("making"));
        println!("Cmd+S: {}", w.app().status);
    }
    // the same person on two monitors
    let mut a2 = t.window("real-a2", 0, &t.name);
    a2.at("int two", "int two");
    a.at("int three", "int three");
    a2.types("X");
    a.types("Y");
    let text = t.same(&mut [&mut a, &mut a2, &mut b], &t.name);
    assert!(text.contains("int twoX;") && text.contains("int threeY;"), "{text}");
    a2.key(Key::Z, UNDO);
    let text = t.same(&mut [&mut a, &mut a2, &mut b], &t.name);
    assert!(text.contains("int two;") && text.contains("int threeY;"), "undo of one's other window: {text}");
    a.until("the other window's cursor", |g| g.app.as_ref().unwrap().others_here().iter().any(|o| o.name == ana));
    // a file that is renamed and deleted while it is open
    let new = t.name.replace("try-", "try-new-");
    t.client(1).rename(&t.place, &t.name, &new).unwrap();
    a.until("renamed", |g| g.app.as_ref().unwrap().source.path.as_ref().is_some_and(|p| p.ends_with(&new)));
    t.client(1).rename(&t.place, &new, &t.name).unwrap();
    a.until("and back", |g| g.app.as_ref().unwrap().source.path.as_ref().is_some_and(|p| p.ends_with(&t.name)));
}

const BUILT: &str = "// built by ana\n";

// A build has what was typed a moment before, while somebody else goes on. `main.c` is as before afterwards.
#[test]
#[ignore = "needs a server and the project's compiler"]
fn a_build_while_somebody_types() {
    let t = Real::new("\n");
    // without what a try before may have left
    let was = t.there("main.c").replace(BUILT, "");
    let (mut a, mut b) = (t.window("real-build-a", 0, "main.c"), t.window("real-build-b", 1, "main.c"));
    a.events(vec![]);
    let line = was.lines().next().unwrap().to_string();
    a.at("", "");
    b.at(&line, &line);
    if !a.text().starts_with(BUILT) {
        a.types(BUILT);
    }
    a.app().start_build();
    let start = Instant::now();
    let mut asked = false;
    let mut n = 0;
    loop {
        if a.app().remote.as_ref().unwrap().ask.is_some() && !asked {
            asked = true;
            a.wait_for("Let them run");
            a.click_last("Let them run");
        }
        b.types(" //x");
        n += 1;
        b.key(Key::Backspace, Modifiers::NONE);
        a.turn();
        std::thread::sleep(Duration::from_millis(30));
        if asked && a.app().remote.as_ref().unwrap().ask.is_none() && !a.app().build.running && start.elapsed() > Duration::from_secs(2) {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(60));
    }
    let ok = a.app().build_result();
    println!("built {ok:?} after {:?}, while ben typed {n} times; {}", start.elapsed(), a.app().status);
    println!("the source that was built starts with {:?}", a.on_disk("main.c").map(|t| t.lines().take(2).map(String::from).collect::<Vec<_>>()));
    assert!(a.on_disk("main.c").unwrap().starts_with(BUILT));
    // as it was
    t.same(&mut [&mut a, &mut b], "main.c");
    a.app().source.buf.text = was.clone();
    a.app().source.on_edit();
    let now = t.same(&mut [&mut a, &mut b], "main.c");
    assert_eq!(now, was);
    assert_eq!(ok, Some(true));
}

// The server is stopped while both type, and started again.
#[test]
#[ignore = "needs a server, and starts it again"]
fn the_server_starts_again_while_people_type() {
    let folder = std::env::var("MPSDE_TRY_FOLDER").unwrap();
    let t = Real::new("start \n");
    let (mut a, mut b) = (t.window("real-stop-a", 0, &t.name), t.window("real-stop-b", 1, &t.name));
    a.at("start ", "start ");
    b.at("", "");
    let start = Instant::now();
    let server = std::thread::spawn(move || {
        let run = |what: &str| {
            let r = std::process::Command::new("sh").arg(format!("{folder}/private/scripts/{what}")).output().unwrap();
            println!("{:.1} s: {what}: {} {}", start.elapsed().as_secs_f64(), r.status, String::from_utf8_lossy(&r.stdout).trim());
        };
        std::thread::sleep(Duration::from_secs(3));
        run("stop.sh");
        std::thread::sleep(Duration::from_secs(4));
        run("dev.sh");
    });
    let mut names = Vec::new();
    let mut last = String::new();
    while !server.is_finished() || names.len() < 200 {
        for (k, w) in [&mut a, &mut b].into_iter().enumerate() {
            let name = format!("{}{} ", ["ana", "ben"][k], names.len());
            // letter by letter, as people do
            name.chars().for_each(|c| w.types(&c.to_string()));
            names.push(name);
        }
        let now = a.turn().into_iter().find(|s| s.starts_with("Server:")).unwrap_or_default();
        if now.split(',').next() != last.split(',').next() {
            println!("{:.1} s: {now}", start.elapsed().as_secs_f64());
            last = now;
        }
        std::thread::sleep(Duration::from_millis(60));
    }
    server.join().unwrap();
    let text = t.same(&mut [&mut a, &mut b], &t.name);
    println!("{:.1} s: the same everywhere, {} words", start.elapsed().as_secs_f64(), names.len());
    for n in &names {
        assert_eq!(text.matches(n.as_str()).count(), 1, "{n}");
    }
    assert_eq!(text.split_whitespace().count(), names.len() + 1);
    assert!([&mut a, &mut b].iter_mut().all(|w| w.app().remote.as_ref().unwrap().typing.offers.is_empty()));
}

// An owner takes the right to type away from ben while he types, gives it back, and revokes his PAT.
#[test]
#[ignore = "needs a server and its portal"]
fn the_role_and_the_pat_change_while_somebody_types() {
    let portal = |what: &str| {
        let r = std::process::Command::new("sh").arg("-c").arg(format!("{} {what}", std::env::var("MPSDE_TRY_PORTAL").unwrap())).output().unwrap();
        assert!(r.status.success(), "{what}: {}", String::from_utf8_lossy(&r.stderr));
    };
    let t = Real::new("start \n");
    let (mut a, mut b) = (t.window("real-role-a", 0, &t.name), t.window("real-role-b", 1, &t.name));
    let ben = t.all[1].1.person.username.clone();
    a.at("", "");
    b.at("start ", "start ");
    // ben types on until his window says that he cannot. What the server did not take is offered to him.
    let until_told = |b: &mut Window, a: &mut Window, name: &str| {
        let start = Instant::now();
        let mut n = 0;
        while b.app().no_typing().is_none() {
            let word = format!("{name}{n} ");
            b.types(&word);
            a.types("a");
            a.turn();
            // a key that the window does not take any more has to say why
            if b.text().contains(&word) {
                n += 1;
            } else {
                assert!(b.app().message.take().is_some_and(|m| m.text.contains("contributor")), "{word} is gone without a word");
            }
            assert!(start.elapsed() < Duration::from_secs(20), "ben can still type");
            std::thread::sleep(Duration::from_millis(15));
        }
        println!("{name}: ben is told after {:?} and {n} words: {:?}", start.elapsed(), b.app().no_typing());
        n
    };
    let check = |t: &Real, a: &mut Window, b: &mut Window, name: &str, n: usize| {
        let text = t.same(&mut [a], &t.name);
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(1) {
            b.turn();
            std::thread::sleep(Duration::from_millis(5));
        }
        let offers = format!("{:?}", b.app().remote.as_ref().unwrap().typing.offers);
        let (mut stored, mut offered) = (0, 0);
        for i in 0..n {
            let word = format!("{name}{i} ");
            match (text.matches(&word).count(), offers.contains(&word)) {
                (1, _) => stored += 1,
                (0, true) => offered += 1,
                (k, o) => panic!("{word}: {k} times in the text, offered: {o}\n{text}\n{offers}"),
            }
        }
        println!("{name}: {stored} words are on the server, {offered} are offered to ben");
    };
    let may_type = |b: &mut Window| b.until("ben may type", |g| g.app.as_ref().unwrap().no_typing().is_none());
    portal(&format!("role {ben} maintainer"));
    may_type(&mut b);
    let worker = |what: String| {
        let cmd = std::env::var("MPSDE_TRY_PORTAL").unwrap();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(700));
            assert!(std::process::Command::new("sh").arg("-c").arg(format!("{cmd} {what}")).status().unwrap().success());
        })
    };
    let w = worker(format!("role {ben} contributor"));
    let n = until_told(&mut b, &mut a, "role");
    w.join().unwrap();
    check(&t, &mut a, &mut b, "role", n);
    portal(&format!("role {ben} maintainer"));
    may_type(&mut b);
    b.app().remote.as_mut().unwrap().typing.offers.clear();
    // a text that only can be read lets go of the keyboard: a click into it, once it can be changed
    b.turn();
    (0..2).for_each(|_| b.at("start ", "start "));
    let w = worker(format!("revoke {ben}"));
    // typing goes on in memory without a connection: the state says why there is none
    let start = Instant::now();
    let mut n = 0;
    while b.app().remote.as_ref().unwrap().typing.live.over().is_none() {
        let word = format!("pat{n} ");
        b.types(&word);
        a.types("a");
        a.turn();
        if b.text().contains(&word) {
            n += 1;
        } else {
            assert!(b.app().message.take().is_some_and(|m| m.text.contains("PAT")), "{word} is gone without a word");
        }
        assert!(start.elapsed() < Duration::from_secs(20), "the PAT still works");
        std::thread::sleep(Duration::from_millis(15));
    }
    w.join().unwrap();
    println!("revoked: {:?}", b.app().remote.as_ref().unwrap().typing.live.over());
    let text = t.same(&mut [&mut a], &t.name);
    let mine = b.text();
    let on_server = (0..n).filter(|i| text.matches(&format!("pat{i} ")).count() == 1).count();
    assert!((0..n).all(|i| text.matches(&format!("pat{i} ")).count() <= 1 && mine.matches(&format!("pat{i} ")).count() == 1), "ben: {mine}\nserver: {text}");
    println!("pat: {n} words in ben's window, {on_server} of them on the server; unsent: {}", b.unsent());
    assert!(n > 5 && (on_server == n || b.unsent()));
}

// From a key in one window until the other one has drawn it. With --release, on a quiet PC.
#[test]
#[ignore = "a measurement, needs a server"]
fn how_long_a_key_takes_to_the_other_window() {
    for lines in [20, 5000] {
        let text: String = (0..lines).map(|i| format!("    if (value{i} > {i}) {{ PORTA |= 1 << (value{i} & 7); }} // line {i}\n")).collect();
        let t = Real::new(&text);
        let (mut a, mut b) = (t.window("real-time-a", 0, &t.name), t.window("real-time-b", 1, &t.name));
        a.at("value15 > 15", "value15 > 15");
        b.at("value10 > 10", "value10 > 10");
        let mut all = Vec::new();
        for i in 0..100 {
            // both keep still for a moment, so that a key is not collected with the one before
            let wait = Instant::now();
            while wait.elapsed() < Duration::from_millis(70) {
                a.turn();
                b.turn();
                std::thread::sleep(Duration::from_millis(2));
            }
            let n = a.text().len();
            let start = Instant::now();
            b.types(if i % 2 == 0 { "y" } else { "ž" });
            while a.text().len() == n {
                a.turn();
                assert!(start.elapsed() < Duration::from_secs(5));
            }
            all.push(start.elapsed().as_secs_f64() * 1e3);
        }
        all.sort_by(f64::total_cmp);
        println!("{lines} lines: {:.1} ms, 95 of 100 within {:.1} ms, the slowest {:.1} ms", all[50], all[94], all[99]);
        t.same(&mut [&mut a, &mut b], &t.name);
    }
}
