// For the tests: a small server on this PC with TLS and certificates made for the test. It answers
// whatever the test tells it to, also what no honest server would.

use crate::remote::client::Client;
use crate::remote::servers::{Fingerprint, Server, tests::server};
use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair, date_time_ymd};
use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer};
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;
use rustls::{RootCertStore, ServerConfig, ServerConnection, StreamOwned};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tungstenite::{WebSocket, handshake::derive_accept_key, protocol::Role};

fn authority() -> &'static (Issuer<'static, KeyPair>, CertificateDer<'static>) {
    static CA: OnceLock<(Issuer<'static, KeyPair>, CertificateDer<'static>)> = OnceLock::new();
    CA.get_or_init(|| {
        let mut p = CertificateParams::new(vec![]).unwrap();
        p.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let key = KeyPair::generate().unwrap();
        let cert = p.self_signed(&key).unwrap().der().clone();
        (Issuer::new(p, key), cert)
    })
}

// What stands for the PC's authorities in tests: only the one made here.
pub fn authorities() -> Arc<RootCertStore> {
    let mut all = RootCertStore::empty();
    all.add(authority().1.clone()).unwrap();
    Arc::new(all)
}

#[derive(Clone)]
pub struct Cert {
    pub cert: CertificateDer<'static>,
    key: Arc<KeyPair>,
}

impl Cert {
    // From the authority this PC trusts.
    pub fn signed(name: &str, last_year: i32) -> Cert {
        let mut p = CertificateParams::new(vec![name.into()]).unwrap();
        p.not_before = date_time_ymd(2020, 1, 1);
        p.not_after = date_time_ymd(last_year, 1, 1);
        let key = KeyPair::generate().unwrap();
        Cert { cert: p.signed_by(&key, &authority().0).unwrap().der().clone(), key: Arc::new(key) }
    }

    // `ca`: may sign others too, which is what `openssl req -x509` makes.
    pub fn own(ca: bool) -> Cert {
        let mut p = CertificateParams::new(vec!["localhost".into()]).unwrap();
        if ca {
            p.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        }
        let key = KeyPair::generate().unwrap();
        Cert { cert: p.self_signed(&key).unwrap().der().clone(), key: Arc::new(key) }
    }

    // This certificate in the hands of somebody without its key.
    pub fn stolen(&self) -> Cert {
        Cert { cert: self.cert.clone(), key: Cert::own(false).key }
    }

    pub fn fingerprint(&self) -> Fingerprint {
        Fingerprint::of(&self.cert)
    }
}

#[derive(Debug)]
struct Always(Arc<CertifiedKey>);

impl ResolvesServerCert for Always {
    fn resolve(&self, _: ClientHello) -> Option<Arc<CertifiedKey>> {
        Some(self.0.clone())
    }
}

// A request as it came.
#[derive(Clone, Debug)]
pub struct Asked {
    pub method: String,
    pub path: String,
    pub head: String,
    pub body: Vec<u8>,
}

pub struct Fake {
    pub port: u16,
    pub asked: Arc<Mutex<Vec<Asked>>>,
}

pub type Stream = StreamOwned<ServerConnection, TcpStream>;

impl Fake {
    // `reply` writes the whole answer, and may do that badly.
    pub fn start(cert: &Cert, tls12: bool, reply: impl Fn(&Asked, &mut Stream) + Send + Sync + 'static) -> Fake {
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let key = provider.key_provider.load_private_key(PrivatePkcs8KeyDer::from(cert.key.serialize_der()).into()).unwrap();
        let versions: &[_] = if tls12 { &[&rustls::version::TLS12] } else { &[&rustls::version::TLS13] };
        let config = ServerConfig::builder_with_provider(provider).with_protocol_versions(versions).unwrap().with_no_client_auth().with_cert_resolver(Arc::new(Always(Arc::new(CertifiedKey::new(vec![cert.cert.clone()], key)))));
        let (config, reply) = (Arc::new(config), Arc::new(reply));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let asked = Arc::new(Mutex::new(Vec::new()));
        let all = asked.clone();
        std::thread::spawn(move || {
            for tcp in listener.incoming().flatten() {
                let (config, reply, all) = (config.clone(), reply.clone(), all.clone());
                std::thread::spawn(move || {
                    let _ = tcp.set_read_timeout(Some(Duration::from_secs(20)));
                    let mut s = Stream::new(ServerConnection::new(config).unwrap(), tcp);
                    if let Some(a) = read_request(&mut s) {
                        all.lock().unwrap().push(a.clone());
                        reply(&a, &mut s);
                        s.conn.send_close_notify();
                        let _ = s.flush();
                    }
                });
            }
        });
        Fake { port, asked }
    }

    // One that always says the same, byte by byte as given.
    pub fn saying(answer: impl Into<Vec<u8>>) -> (Fake, Client) {
        let cert = Cert::own(false);
        let answer = answer.into();
        let f = Fake::start(&cert, false, move |_, s| {
            let _ = s.write_all(&answer);
        });
        let c = f.client(Some(&cert));
        (f, c)
    }

    pub fn server(&self, confirmed: Option<&Cert>) -> Server {
        Server { fingerprint: confirmed.map(Cert::fingerprint), ..server(&format!("localhost:{}", self.port), crate::remote::servers::tests::PAT) }
    }

    pub fn client(&self, confirmed: Option<&Cert>) -> Client {
        Client::new(&self.server(confirmed))
    }
}

fn read_request(s: &mut Stream) -> Option<Asked> {
    let mut buf = Vec::new();
    let mut part = [0; 16 * 1024];
    let at = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
        let n = s.read(&mut part).ok().filter(|n| *n > 0)?;
        buf.extend_from_slice(&part[..n]);
    };
    let head = String::from_utf8(buf[..at].to_vec()).ok()?;
    let length = head.lines().find_map(|l| l.strip_prefix("Content-Length: ")).map_or(0, |l| l.parse().unwrap());
    let mut body = buf.split_off(at);
    while body.len() < length {
        let n = s.read(&mut part).ok().filter(|n| *n > 0)?;
        body.extend_from_slice(&part[..n]);
    }
    let mut first = head.split(' ');
    Some(Asked { method: first.next()?.into(), path: first.next()?.into(), head, body })
}

// The server's side of a live connection.
pub fn websocket<'a>(a: &Asked, s: &'a mut Stream) -> WebSocket<&'a mut Stream> {
    let key = a.head.lines().find_map(|l| l.strip_prefix("Sec-WebSocket-Key: ")).unwrap();
    let said = format!("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n\r\n", derive_accept_key(key.as_bytes()));
    s.write_all(said.as_bytes()).unwrap();
    s.flush().unwrap();
    WebSocket::from_raw_socket(s, Role::Server, None)
}

pub fn http(status: u16, body: impl AsRef<[u8]>) -> Vec<u8> {
    let body = body.as_ref();
    let mut out = format!("HTTP/1.1 {status} X\r\nContent-Length: {}\r\n\r\n", body.len()).into_bytes();
    out.extend_from_slice(body);
    out
}

pub fn error(status: u16, code: &str, details: serde_json::Value) -> Vec<u8> {
    http(status, serde_json::json!({ "error": { "code": code, "message": format!("It is {code}."), "request_id": "r1", "details": details } }).to_string())
}
