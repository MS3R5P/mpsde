// One long-lived MDB process. A worker thread owns its stdin and runs one command at a
// time: it writes the command, then "echo MDBG<n>", and collects the reply until MDB
// prints "/*MDBG<n>*/". Halts and stops can arrive at any time and are reported as events.

use crate::parse::{Event, StreamParser};
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::{Duration, Instant};

pub enum Out<T> {
    // console text: (line, kind)
    Console(String, LineKind),
    Reply { tag: T, cmd: String, lines: Vec<String> },
    Event(Event),
    Busy(Option<String>),
    // with the reason
    Exited(String),
}

#[derive(Clone, Copy, PartialEq)]
pub enum LineKind {
    Command,
    Reply,
    Noise,
}

enum In<T> {
    Line(String, bool),
    Request(String, T, bool),
    Urgent(String, bool),
    StdoutClosed,
}

pub struct Session<T> {
    to_worker: Sender<In<T>>,
    pub from_worker: Receiver<Out<T>>,
    child: Child,
}

impl<T: Send + 'static> Session<T> {
    pub fn start(mdb: &Path, wake: impl Fn() + Send + 'static) -> std::io::Result<Self> {
        // MDB writes defmplabxtrace.log into its working folder: keep that out of the projects
        let dir = std::env::temp_dir().join("mpsde");
        std::fs::create_dir_all(&dir)?;
        let mut child = Command::new(mdb).current_dir(dir).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();

        let (to_worker, inbox) = mpsc::channel();
        let (outbox, from_worker) = mpsc::channel();

        let tx = to_worker.clone();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if tx.send(In::Line(line, false)).is_err() {
                    return;
                }
            }
            let _ = tx.send(In::StdoutClosed);
        });
        let tx = to_worker.clone();
        thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                if tx.send(In::Line(line, true)).is_err() {
                    return;
                }
            }
        });
        thread::spawn(move || worker(stdin, inbox, outbox, wake));
        Ok(Session { to_worker, from_worker, child })
    }

    pub fn send(&self, cmd: impl Into<String>, tag: T) {
        let _ = self.to_worker.send(In::Request(cmd.into(), tag, true));
    }

    // Same, but kept out of the console (periodic reads).
    pub fn send_quiet(&self, cmd: impl Into<String>, tag: T) {
        let _ = self.to_worker.send(In::Request(cmd.into(), tag, false));
    }

    // Written immediately, even while another command is waiting for its reply.
    pub fn urgent(&self, cmd: &str, loud: bool) {
        let _ = self.to_worker.send(In::Urgent(cmd.to_string(), loud));
    }

    pub fn kill(&mut self) {
        kill_tree(&mut self.child);
    }

    pub fn quit(&mut self) {
        self.urgent("Quit", true);
        for _ in 0..50 {
            if let Ok(Some(_)) = self.child.try_wait() {
                return;
            }
            thread::sleep(Duration::from_millis(100));
        }
        self.kill();
    }
}

impl<T> Drop for Session<T> {
    fn drop(&mut self) {
        if let Ok(None) = self.child.try_wait() {
            kill_tree(&mut self.child);
        }
    }
}

// mdb.sh runs java as its child, so kill that too.
fn kill_tree(child: &mut Child) {
    let _ = Command::new("pkill").arg("-9").arg("-P").arg(child.id().to_string()).status();
    let _ = child.kill();
    let _ = child.wait();
}

const REPEAT_ECHO: Duration = Duration::from_secs(1);

struct Pending<T> {
    tag: T,
    cmd: String,
    marker: String,
    lines: Vec<String>,
    loud: bool,
}

fn worker<T>(mut stdin: ChildStdin, inbox: Receiver<In<T>>, outbox: Sender<Out<T>>, wake: impl Fn()) {
    let mut parser = StreamParser::default();
    let mut queue: VecDeque<(String, T, bool)> = VecDeque::new();
    let mut pending: Option<Pending<T>> = None;
    let mut seq = 0u64;
    let mut idle = false;
    // MDB asked "Do you wish to continue?": it takes everything already on stdin as the answer, our
    // echo too, so the reply would never end. Repeat the echo until the marker arrives; the
    // extra markers are skipped below.
    let mut asked: Option<Instant> = None;
    let send = |o: Out<T>| {
        let _ = outbox.send(o);
        wake();
    };

    loop {
        if pending.is_none() {
            if let Some((cmd, tag, loud)) = queue.pop_front() {
                seq += 1;
                let marker = format!("MDBG{seq}");
                if loud {
                    send(Out::Console(cmd.clone(), LineKind::Command));
                }
                send(Out::Busy(Some(cmd.clone())));
                idle = false;
                if writeln!(stdin, "{cmd}\necho {marker}").and_then(|_| stdin.flush()).is_err() {
                    send(Out::Exited("MDB exited".into()));
                    return;
                }
                asked = None;
                pending = Some(Pending { tag, cmd, marker: format!("/*{marker}*/"), lines: Vec::new(), loud });
            } else if !idle {
                send(Out::Busy(None));
                idle = true;
            }
        }

        if let (Some(at), Some(p)) = (asked, pending.as_ref())
            && at.elapsed() >= REPEAT_ECHO
        {
            asked = Some(Instant::now());
            if writeln!(stdin, "echo {}", p.marker.trim_matches(['/', '*'])).and_then(|_| stdin.flush()).is_err() {
                send(Out::Exited("MDB exited".into()));
                return;
            }
        }

        let input = match inbox.recv_timeout(Duration::from_millis(150)) {
            Ok(i) => i,
            Err(RecvTimeoutError::Timeout) => {
                if let Some(e) = parser.flush() {
                    send(Out::Event(e));
                }
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => return,
        };

        match input {
            In::Request(cmd, tag, loud) => queue.push_back((cmd, tag, loud)),
            In::Urgent(cmd, loud) => {
                if loud {
                    send(Out::Console(cmd.clone(), LineKind::Command));
                }
                if writeln!(stdin, "{cmd}").and_then(|_| stdin.flush()).is_err() {
                    send(Out::Exited("MDB exited".into()));
                    return;
                }
            }
            In::StdoutClosed => {
                if let Some(e) = parser.flush() {
                    send(Out::Event(e));
                }
                send(Out::Exited("MDB exited".into()));
                return;
            }
            In::Line(line, true) => send(Out::Console(line, LineKind::Noise)),
            In::Line(line, false) => {
                let clean = crate::parse::clean(&line).trim();
                if let Some(p) = pending.as_ref()
                    && clean == p.marker {
                        let p = pending.take().unwrap();
                        send(Out::Reply { tag: p.tag, cmd: p.cmd, lines: p.lines });
                        continue;
                    }
                if clean.starts_with("/*MDBG") {
                    continue;
                }
                if is_noise(clean) {
                    send(Out::Console(clean.to_string(), LineKind::Noise));
                    continue;
                }
                if asks_to_continue(clean) {
                    asked = Some(Instant::now());
                }
                let fed = parser.feed(&line);
                let loud = pending.as_ref().is_none_or(|p| p.loud) || fed.consumed;
                if !clean.is_empty() && loud {
                    send(Out::Console(crate::parse::clean(&line).to_string(), LineKind::Reply));
                }
                for e in fed.events {
                    send(Out::Event(e));
                }
                if !fed.consumed
                    && let Some(p) = pending.as_mut() {
                        p.lines.push(line);
                    }
            }
        }
    }
}

// "CAUTION: ... Do you wish to continue?" (PIC16 with a 5 V part), "... Invalid Device ID. ... Would you like to continue?"
fn asks_to_continue(line: &str) -> bool {
    line.ends_with("wish to continue?") || line.ends_with("like to continue?")
}

// JVM log chatter that MDB prints on stdout.
fn is_noise(line: &str) -> bool {
    ["INFO:", "WARNING:", "SEVERE:", "["].iter().any(|p| line.starts_with(p)) || is_log_header(line)
}

// "Nov 21, 2026 9:08:28 PM com.microchip.mplab..."
fn is_log_header(line: &str) -> bool {
    line.split(' ').nth(1).is_some_and(|d| d.ends_with(',')) && (line.contains(" AM ") || line.contains(" PM "))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    // A stand-in for MDB: Hwtool asks a question and takes all waiting input as the answer.
    #[test]
    fn a_question_that_eats_the_marker_does_not_hang_the_reply() {
        let path = std::env::temp_dir().join(format!("mpsde-fake-mdb-{}.sh", std::process::id()));
        let script = r#"#!/bin/sh
while read -r cmd arg; do
  case "$cmd" in
    echo) echo ">/*$arg*/" ;;
    Hwtool) echo "CAUTION: Check the device. Do you wish to continue?"; sleep 0.3; dd bs=4096 count=1 >/dev/null 2>&1; echo "Target device PIC16F18877 found." ;;
    Quit) exit 0 ;;
  esac
done
"#;
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut s = Session::start(&path, || {}).unwrap();
        s.send("Hwtool pickit5", 1);
        s.send("Step", 2);
        let mut replies = Vec::new();
        while replies.len() < 2 {
            match s.from_worker.recv_timeout(Duration::from_secs(5)) {
                Ok(Out::Reply { tag, lines, .. }) => replies.push((tag, lines)),
                Ok(_) => {}
                Err(e) => panic!("no reply: {e}"),
            }
        }
        s.quit();
        let _ = std::fs::remove_file(&path);
        assert_eq!(replies[0].0, 1);
        assert!(replies[0].1.iter().any(|l| l.contains("found.")));
        assert_eq!(replies[1].0, 2);
    }
}
