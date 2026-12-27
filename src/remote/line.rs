// The connection of live typing: a thread of its own that carries the messages of `live.rs` and never
// looks into them. The window is never held up by it, and is woken when something came.

use crate::remote::client::{Client, Link, Trouble};
use crate::remote::live::{Give, Got};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use std::collections::VecDeque;
use std::io::{self, ErrorKind, Read, Write};
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tungstenite::protocol::{CloseFrame, Role, WebSocketConfig, frame::coding::CloseCode};
use tungstenite::{Error, Message, WebSocket};

// 9.1: without a sign of the server for so long the connection is dead
fn silent() -> Duration {
    // the tests do not wait for so long, except those with a real server
    Duration::from_secs(if cfg!(test) && std::env::var_os("MPSDE_TRY").is_none() { 3 } else { 45 })
}

// 9.1: longer than all a server sends, also the list of a branch with very many files
const MESSAGE: usize = 64 * 1024 * 1024;
// so much waits for the window at most
const WAITING: usize = 2 * MESSAGE;

type Wake = Arc<dyn Fn() + Send + Sync>;

pub struct Line {
    client: Client,
    wake: Wake,
    now: Option<Conn>,
}

// One connection. What still comes from one that was given up has nowhere to go.
struct Conn {
    both: Arc<Both>,
    // a byte into it wakes the thread
    bell: Option<UnixStream>,
    stop: Arc<AtomicBool>,
}

#[derive(Default)]
struct Both {
    out: Mutex<Vec<Message>>,
    // and how many bytes that is
    got: Mutex<(VecDeque<Got>, usize)>,
}

impl Line {
    pub fn new(client: Client, wake: Wake) -> Line {
        Line { client, wake, now: None }
    }

    pub fn give(&mut self, m: Give) {
        let m = match m {
            Give::Connect => return self.now = Some(self.connect()),
            Give::Close => return self.now = None,
            Give::Text(t) => Message::text(t),
            Give::Binary(b) => Message::binary(b),
        };
        if let Some(c) = &self.now {
            c.both.out.lock().unwrap().push(m);
            c.ring();
        }
    }

    pub fn take(&mut self) -> Option<Got> {
        let mut got = self.now.as_ref()?.both.got.lock().unwrap();
        let m = got.0.pop_front()?;
        got.1 -= size(&m);
        Some(m)
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.now.as_ref().is_none_or(|n| n.both.got.lock().unwrap().0.is_empty())
    }

    fn connect(&self) -> Conn {
        let both = Arc::new(Both::default());
        let stop = Arc::new(AtomicBool::new(false));
        let (bell, rings) = match UnixStream::pair().and_then(|p| p.0.set_nonblocking(true).and(p.1.set_nonblocking(true)).map(|_| p)) {
            Ok(p) => p,
            // no more files can be opened: a new try comes later
            Err(e) => {
                both.got.lock().unwrap().0.push_back(Got::Failed(Trouble::Here(e.to_string())));
                (self.wake)();
                return Conn { both, bell: None, stop };
            }
        };
        let work = Work { both: both.clone(), rings, stop: stop.clone(), wake: self.wake.clone() };
        let client = Client { stop: stop.clone(), ..self.client.clone() };
        std::thread::spawn(move || match client.live() {
            Ok((link, had)) => work.run(link, had),
            Err(e) => work.say(Got::Failed(e)),
        });
        Conn { both, bell: Some(bell), stop }
    }
}

impl Conn {
    fn ring(&self) {
        // full: then it is awake already
        let _ = self.bell.as_ref().map(|mut b| b.write(&[0]));
    }
}

impl Drop for Conn {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.ring();
    }
}

// `rustls` takes nothing while its own buffer is full, which means a broken connection to `tungstenite`.
struct Tls(Link);

impl Read for Tls {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.read(buf)
    }
}

impl Write for Tls {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self.0.write(buf) {
            Ok(0) if !buf.is_empty() => Err(ErrorKind::WouldBlock.into()),
            r => r,
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

fn size(m: &Got) -> usize {
    match m {
        Got::Text(t) => t.len(),
        Got::Binary(b) => b.len(),
        _ => 0,
    }
}

struct Work {
    both: Arc<Both>,
    rings: UnixStream,
    stop: Arc<AtomicBool>,
    wake: Wake,
}

impl Work {
    fn say(&self, m: Got) {
        if self.stop.load(Ordering::Relaxed) {
            return;
        }
        let mut got = self.both.got.lock().unwrap();
        got.1 += size(&m);
        got.0.push_back(m);
        drop(got);
        (self.wake)();
    }

    fn run(mut self, link: Link, had: Vec<u8>) {
        let config = WebSocketConfig::default().max_message_size(Some(MESSAGE)).max_frame_size(Some(MESSAGE)).write_buffer_size(0);
        let mut ws = WebSocket::from_partially_read(Tls(link), had, Role::Client, Some(config));
        self.say(Got::Up);
        let (code, reason) = self.carry(&mut ws);
        self.say(Got::Closed(code, reason));
    }

    // Until it ends: with which code, and why.
    fn carry(&mut self, ws: &mut WebSocket<Tls>) -> (u16, String) {
        let (mut heard, silent) = (Instant::now(), silent());
        loop {
            let stop = self.stop.load(Ordering::Relaxed);
            let out = std::mem::take(&mut *self.both.out.lock().unwrap());
            for m in out {
                if let Err(e) = ws.write(m).or_else(later) {
                    return ended(e);
                }
            }
            if stop {
                // the window does not wait for this: say goodbye, for a second at most
                let _ = ws.close(Some(CloseFrame { code: CloseCode::Normal, reason: "".into() }));
                let end = Instant::now() + Duration::from_secs(1);
                while matches!(ws.flush(), Err(Error::Io(e)) if e.kind() == ErrorKind::WouldBlock) && Instant::now() < end {
                    self.wait(ws, true, end);
                }
                return (1000, String::new());
            }
            loop {
                match ws.read() {
                    Ok(m) => {
                        heard = Instant::now();
                        match m {
                            Message::Text(t) => self.say(Got::Text(t.as_str().into())),
                            Message::Binary(b) => self.say(Got::Binary(b.into())),
                            Message::Close(f) => {
                                let _ = ws.flush();
                                return f.map_or((1005, String::new()), |f| (f.code.into(), f.reason.as_str().into()));
                            }
                            _ => {}
                        }
                        if self.both.got.lock().unwrap().1 > WAITING {
                            return (1006, "the window did not keep up with it".into());
                        }
                        if self.stop.load(Ordering::Relaxed) {
                            break;
                        }
                    }
                    Err(Error::Io(e)) if e.kind() == ErrorKind::WouldBlock => break,
                    Err(e) => return ended(e),
                }
            }
            // also the answers to pings
            let full = match ws.flush() {
                Ok(()) => false,
                Err(Error::Io(e)) if e.kind() == ErrorKind::WouldBlock => true,
                Err(e) => return ended(e),
            };
            if heard.elapsed() >= silent {
                return (1006, "nothing was heard of the server any more".into());
            }
            self.wait(ws, full, heard + silent);
        }
    }

    // Until there is something to do.
    fn wait(&mut self, ws: &WebSocket<Tls>, full: bool, until: Instant) {
        let left = until.saturating_duration_since(Instant::now()) + Duration::from_millis(1);
        let time = Timespec { tv_sec: left.as_secs() as _, tv_nsec: left.subsec_nanos() as _ };
        let what = if full { PollFlags::IN | PollFlags::OUT } else { PollFlags::IN };
        let mut both = [PollFd::new(&ws.get_ref().0.sock.tcp, what), PollFd::new(&self.rings, PollFlags::IN)];
        let _ = poll(&mut both, Some(&time));
        while matches!((&self.rings).read(&mut [0; 256]), Ok(256)) {}
    }
}

// The message is kept, and goes when there is room.
fn later(e: Error) -> Result<(), Error> {
    if matches!(&e, Error::Io(e) if e.kind() == ErrorKind::WouldBlock) { Ok(()) } else { Err(e) }
}

fn ended(e: Error) -> (u16, String) {
    let why = match e {
        Error::ConnectionClosed | Error::AlreadyClosed => String::new(),
        Error::Io(e) if e.kind() == ErrorKind::UnexpectedEof => String::new(),
        Error::Io(e) => e.to_string(),
        Error::Capacity(_) => "the server sent a message that is too long".into(),
        e => format!("the server sent something that cannot be understood ({e})"),
    };
    (1006, why)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::fake::{Asked, Cert, Fake, Stream, error, http, websocket};
    use std::sync::mpsc;

    fn line(f: &Fake, cert: &Cert) -> Line {
        Line::new(f.client(Some(cert)), Arc::new(|| {}))
    }

    fn with(reply: impl Fn(&Asked, &mut Stream) + Send + Sync + 'static) -> (Fake, Line) {
        let cert = Cert::own(false);
        let f = Fake::start(&cert, false, reply);
        let l = line(&f, &cert);
        (f, l)
    }

    fn next(l: &mut Line) -> Got {
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(g) = l.take() {
                return g;
            }
            assert!(Instant::now() < end, "nothing came");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn messages_go_both_ways() {
        let (f, mut l) = with(|a, s| {
            let mut ws = websocket(a, s);
            while let Ok(m) = ws.read() {
                match m {
                    // the list of a branch with very many files
                    Message::Text(t) if t.as_str() == "list" => ws.send(Message::text("x".repeat(20 << 20))).unwrap(),
                    Message::Text(t) if t.as_str() == "end" => drop(ws.close(Some(CloseFrame { code: 4408.into(), reason: "slow".into() }))),
                    m @ (Message::Text(_) | Message::Binary(_)) => ws.send(m).unwrap(),
                    _ => {}
                }
            }
        });
        l.give(Give::Connect);
        assert_eq!(next(&mut l), Got::Up);
        l.give(Give::Text("čau".into()));
        assert_eq!(next(&mut l), Got::Text("čau".into()));
        // far more than fits into the system's buffers, both ways at once
        let big: Vec<u8> = (0..2_000_000u32).map(|i| (i % 251) as u8).collect();
        (0..5).for_each(|_| l.give(Give::Binary(big.clone())));
        for _ in 0..5 {
            match next(&mut l) {
                Got::Binary(b) => assert!(b == big),
                g => panic!("{g:?}"),
            }
        }
        // how long a key takes there and back
        let mut times: Vec<_> = (0..200)
            .map(|_| {
                let t = Instant::now();
                l.give(Give::Binary(vec![1; 40]));
                while l.take().is_none() {
                    std::hint::spin_loop();
                }
                t.elapsed()
            })
            .collect();
        times.sort();
        println!("there and back: {:?}, the slowest {:?}", times[100], times[199]);
        l.give(Give::Text("list".into()));
        assert!(matches!(next(&mut l), Got::Text(t) if t.len() == 20 << 20));
        l.give(Give::Text("end".into()));
        assert_eq!(next(&mut l), Got::Closed(4408, "slow".into()));
        let head = f.asked.lock().unwrap()[0].head.clone();
        assert!(head.contains("\r\nMPSDE-Protocol: 1\r\n") && head.contains("\r\nAuthorization: ") && !head.contains("Extensions"));
    }

    #[test]
    fn a_connection_given_up_says_nothing_more() {
        let (said, heard) = mpsc::channel();
        let said = Mutex::new(said);
        let (_f, mut l) = with(move |a, s| {
            let mut ws = websocket(a, s);
            ws.send(Message::text("old")).unwrap();
            while !matches!(ws.read(), Ok(Message::Close(_)) | Err(_)) {}
            said.lock().unwrap().send(()).unwrap();
        });
        l.give(Give::Connect);
        assert_eq!(next(&mut l), Got::Up);
        l.give(Give::Close);
        assert!(l.take().is_none());
        // the server is told
        heard.recv_timeout(Duration::from_secs(5)).unwrap();
        l.give(Give::Connect);
        assert_eq!((next(&mut l), next(&mut l)), (Got::Up, Got::Text("old".into())));
        drop(l);
        heard.recv_timeout(Duration::from_secs(5)).unwrap();
    }

    #[test]
    fn an_ordinary_answer_is_the_reason() {
        let ask = |reply: Vec<u8>| {
            let (_f, mut l) = with(move |_, s| drop(s.write_all(&reply)));
            l.give(Give::Connect);
            next(&mut l)
        };
        assert_eq!(ask(error(401, "invalid_pat", serde_json::json!({}))), Got::Failed(Trouble::Pat));
        assert!(matches!(ask(error(429, "rate_limited", serde_json::json!({}))), Got::Failed(Trouble::Refused(r)) if r.status == 429));
        assert!(matches!(ask(http(200, "hello")), Got::Failed(Trouble::Answer(_))));
        assert!(matches!(ask(b"nonsense\r\n\r\n".to_vec()), Got::Failed(Trouble::Answer(_))));
        assert!(matches!(ask(Vec::new()), Got::Failed(_)));
        let up = "HTTP/1.1 101 X\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: abc\r\n\r\n";
        assert!(matches!(ask(up.into()), Got::Failed(Trouble::Answer(_))));
    }

    #[test]
    fn a_server_that_breaks_the_rules_is_left() {
        let ask = |bad: fn(&mut WebSocket<&mut Stream>)| {
            let (_f, mut l) = with(move |a, s| {
                let mut ws = websocket(a, s);
                bad(&mut ws);
                while ws.read().is_ok() {}
            });
            l.give(Give::Connect);
            assert_eq!(next(&mut l), Got::Up);
            next(&mut l)
        };
        // a frame that says it is 1 TB long
        assert_eq!(ask(|ws| ws.get_mut().write_all(&[0x82, 127, 0, 0, 1, 0, 0, 0, 0, 0]).unwrap()), Got::Closed(1006, "the server sent a message that is too long".into()));
        assert!(matches!(ask(|ws| ws.get_mut().write_all(&[0xff; 20]).unwrap()), Got::Closed(1006, e) if e.contains("cannot be understood")));
        assert!(matches!(ask(|ws| ws.get_mut().sock.shutdown(std::net::Shutdown::Both).unwrap()), Got::Closed(1006, _)));
        // no sign of life
        assert_eq!(ask(|_| std::thread::sleep(Duration::from_secs(5))), Got::Closed(1006, "nothing was heard of the server any more".into()));
        // with pings it stays, and they are answered
        let (_f, mut l) = with(|a, s| {
            let mut ws = websocket(a, s);
            for _ in 0..5 {
                std::thread::sleep(Duration::from_secs(1));
                ws.send(Message::Ping(vec![7].into())).unwrap();
                assert_eq!(ws.read().unwrap(), Message::Pong(vec![7].into()));
            }
            ws.send(Message::text("still there")).unwrap();
        });
        l.give(Give::Connect);
        assert_eq!((next(&mut l), next(&mut l)), (Got::Up, Got::Text("still there".into())));
    }
}
