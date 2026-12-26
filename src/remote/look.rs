// What each server says about the user's projects, asked in the background: one that is slow or gone
// holds up neither the window nor the other servers.

use crate::egui;
use crate::remote::api::Me;
use crate::remote::client::{Client, Trouble};
use crate::remote::servers::Server;
use std::sync::mpsc::{Receiver, TryRecvError, channel};

// Something that waits for a server, on a thread of its own. The window is drawn again when it is done.
pub struct Job<T>(Receiver<Result<T, Trouble>>);

impl<T: Send + 'static> Job<T> {
    pub fn start(ctx: &egui::Context, f: impl FnOnce() -> Result<T, Trouble> + Send + 'static) -> Job<T> {
        let (tx, rx) = channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(f());
            ctx.request_repaint();
        });
        Job(rx)
    }

    // The outcome, once.
    pub fn take(&self) -> Option<Result<T, Trouble>> {
        match self.0.try_recv() {
            Ok(r) => Some(r),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err(Trouble::Answer("reading it failed".into()))),
        }
    }
}

pub struct Look {
    pub server: Server,
    job: Option<Job<Me>>,
    // the last outcome; it stays while the server is asked again
    pub said: Option<Result<Me, Trouble>>,
}

impl Look {
    pub fn busy(&self) -> bool {
        self.job.is_some()
    }
}

pub struct Looks {
    pub list: Vec<Look>,
    // off in tests that have no server
    pub on: bool,
}

impl Looks {
    pub fn new(on: bool) -> Looks {
        Looks { list: Vec::new(), on }
    }

    // One for each server in the list, asked once by itself. A changed address, PAT or certificate
    // makes it another server.
    pub fn follow(&mut self, ctx: &egui::Context, servers: &[Server]) {
        let same = |a: &Server, b: &Server| a.address == b.address && a.pat == b.pat && a.fingerprint == b.fingerprint;
        self.list.retain(|l| servers.iter().any(|s| same(s, &l.server)));
        for s in servers {
            match self.list.iter_mut().find(|l| same(s, &l.server)) {
                // the tool paths of its projects
                Some(l) => l.server.projects = s.projects.clone(),
                None => {
                    self.list.push(Look { server: s.clone(), job: None, said: None });
                    self.ask(ctx, s);
                }
            }
        }
        for l in &mut self.list {
            if let Some(r) = l.job.as_ref().and_then(Job::take) {
                l.said = Some(r);
                l.job = None;
            }
        }
    }

    pub fn ask(&mut self, ctx: &egui::Context, s: &Server) {
        if let Some(l) = self.list.iter_mut().find(|l| l.server == *s && l.job.is_none()).filter(|_| self.on) {
            let c = Client::new(s);
            l.job = Some(Job::start(ctx, move || c.me()));
        }
    }

    pub fn of(&self, s: &Server) -> Option<&Look> {
        self.list.iter().find(|l| l.server == *s)
    }
}
