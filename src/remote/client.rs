// The connection to a server: TLS always, and one HTTP/1.1 request and its answer. The WebSocket of
// live editing goes over the same `Link`. Everything here waits, so it runs on threads of its own,
// never on the window's. What a server sends is not trusted: every answer has a size and a time limit.

use crate::remote::servers::{Address, Fingerprint, Pat};
use rustls::client::WebPkiServerVerifier;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, verify_tls12_signature, verify_tls13_signature};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{CertificateError, ClientConfig, ClientConnection, DigitallySignedStruct, RootCertStore, SignatureScheme};
use std::fmt;
use std::io::{self, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tungstenite::handshake::{client::generate_key, derive_accept_key};

// The version of API.md this was written for.
pub const PROTOCOL: u32 = 1;
const CONNECT: Duration = Duration::from_secs(8);
// without a byte from the server
const SILENT: Duration = Duration::from_secs(30);
const HEAD: usize = 32 * 1024;
const MB: usize = 1024 * 1024;
// an error, or anything else that is short
pub const SHORT: usize = MB;

// Why there is no answer, or not the one asked for.
#[derive(Clone, PartialEq, Debug)]
pub enum Trouble {
    // No connection, or it broke. `sent`: the request was on its way already.
    Connection { text: String, sent: bool },
    // No authority this PC knows vouches for it: the user has to compare the fingerprint.
    NewCertificate(Fingerprint),
    // Not the one the user confirmed.
    OtherCertificate(Fingerprint),
    BadCertificate(String),
    // The PAT is wrong, revoked or expired.
    Pat,
    Version(String),
    Refused(Box<Refusal>),
    // What came is not what API.md says.
    Answer(String),
    // Something on this PC, before the server was asked.
    Here(String),
    // The project was closed meanwhile.
    Stopped,
}

// An error answer: decide by `code`, show `message`.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct Refusal {
    pub status: u16,
    pub code: String,
    pub message: String,
    pub details: serde_json::Value,
    pub fields: Vec<(String, String)>,
    pub wait: Option<Duration>,
}

impl Trouble {
    // A changing request may have been carried out all the same: look before it is repeated.
    pub fn is_lost(&self) -> bool {
        match self {
            Trouble::Connection { sent, .. } => *sent,
            Trouble::Answer(_) => true,
            Trouble::Refused(r) => r.status >= 500 && r.code != "storage_full",
            _ => false,
        }
    }

    pub fn code(&self) -> &str {
        if let Trouble::Refused(r) = self { &r.code } else { "" }
    }
}

impl fmt::Display for Trouble {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Trouble::Connection { text, sent: false } => write!(f, "The server cannot be reached: {text}"),
            Trouble::Connection { text, sent: true } => write!(f, "The connection to the server broke: {text}"),
            Trouble::NewCertificate(_) => f.write_str("The server's certificate is not confirmed yet"),
            Trouble::OtherCertificate(_) => f.write_str("The server has another certificate than the one you confirmed. Somebody may be between you and it, so MPSDE does not connect. If the server really got a new certificate, ask who runs it for the new fingerprint and enter that in Settings, Servers"),
            Trouble::BadCertificate(e) => write!(f, "The server's certificate is not accepted: {e}"),
            Trouble::Pat => f.write_str("The server does not accept this PAT: it is wrong, revoked or expired. Enter another one in Settings, Servers"),
            Trouble::Version(e) => f.write_str(e),
            Trouble::Refused(r) => {
                f.write_str(&r.message)?;
                for (i, (field, code)) in r.fields.iter().take(5).enumerate() {
                    write!(f, "{}{field}: {}", if i == 0 { " (" } else { ", " }, code.replace('_', " "))?;
                }
                f.write_str(if r.fields.is_empty() { "" } else { ")" })?;
                match r.wait {
                    Some(w) => write!(f, ". Try again in {} s", w.as_secs().max(1)),
                    None => Ok(()),
                }
            }
            Trouble::Answer(e) => write!(f, "The server's answer cannot be used: {e}"),
            Trouble::Here(e) => f.write_str(e),
            Trouble::Stopped => f.write_str("Stopped"),
        }
    }
}

fn answer(text: impl Into<String>) -> Trouble {
    Trouble::Answer(text.into())
}

// ---- certificates

// The authorities this PC trusts, read once.
fn authorities() -> Arc<RootCertStore> {
    static ALL: OnceLock<Arc<RootCertStore>> = OnceLock::new();
    ALL.get_or_init(|| {
        #[cfg(test)]
        return crate::remote::fake::authorities();
        #[cfg(not(test))]
        {
            let mut all = RootCertStore::empty();
            all.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
            Arc::new(all)
        }
    })
    .clone()
}

// Accepts the one certificate the user confirmed or, when there is none, what a known authority
// signed for this name. Either way the server must also prove that it has the certificate's key:
// a certificate alone can be copied by anybody.
#[derive(Debug)]
struct Check {
    provider: Arc<CryptoProvider>,
    confirmed: Option<Fingerprint>,
    known: Option<Arc<WebPkiServerVerifier>>,
    // why it was not accepted
    verdict: Mutex<Option<Trouble>>,
}

impl ServerCertVerifier for Check {
    fn verify_server_cert(&self, cert: &CertificateDer, chain: &[CertificateDer], name: &ServerName, ocsp: &[u8], now: UnixTime) -> Result<ServerCertVerified, rustls::Error> {
        let shown = Fingerprint::of(cert);
        let (trouble, error) = match (&self.confirmed, &self.known) {
            (Some(c), _) if *c == shown => return Ok(ServerCertVerified::assertion()),
            (Some(_), _) => (Trouble::OtherCertificate(shown), CertificateError::ApplicationVerificationFailure.into()),
            (None, None) => (Trouble::NewCertificate(shown), CertificateError::UnknownIssuer.into()),
            (None, Some(known)) => match known.verify_server_cert(cert, chain, name, ocsp, now) {
                Ok(v) => return Ok(v),
                Err(e) => (refused_certificate(&e, shown), e),
            },
        };
        *self.verdict.lock().unwrap() = Some(trouble);
        Err(error)
    }

    fn verify_tls12_signature(&self, message: &[u8], cert: &CertificateDer, dss: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.proof(verify_tls12_signature(message, cert, dss, &self.provider.signature_verification_algorithms))
    }

    fn verify_tls13_signature(&self, message: &[u8], cert: &CertificateDer, dss: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.proof(verify_tls13_signature(message, cert, dss, &self.provider.signature_verification_algorithms))
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider.signature_verification_algorithms.supported_schemes()
    }
}

impl Check {
    fn proof(&self, r: Result<HandshakeSignatureValid, rustls::Error>) -> Result<HandshakeSignatureValid, rustls::Error> {
        if let Err(e) = &r {
            *self.verdict.lock().unwrap() = Some(Trouble::BadCertificate(format!("the server did not prove that it is its own ({e})")));
        }
        r
    }
}

// Only a certificate that nobody known signed can be confirmed by hand. One that expired or belongs
// to another name is a mistake on the server, or an attack.
fn refused_certificate(e: &rustls::Error, shown: Fingerprint) -> Trouble {
    use CertificateError::*;
    let rustls::Error::InvalidCertificate(why) = e else { return Trouble::BadCertificate(e.to_string()) };
    match why {
        // BadSignature: it only has the name of an authority this PC knows
        UnknownIssuer | BadSignature => Trouble::NewCertificate(shown),
        // how a self-signed one looks that may also sign others: openssl makes them like this
        Other(o) if o.to_string().contains("CaUsedAsEndEntity") => Trouble::NewCertificate(shown),
        Expired | ExpiredContext { .. } => Trouble::BadCertificate("it has expired".into()),
        NotValidYet | NotValidYetContext { .. } => Trouble::BadCertificate("it is not valid yet. Is this PC's clock right?".into()),
        NotValidForName | NotValidForNameContext { .. } => Trouble::BadCertificate("it is for another address".into()),
        _ => Trouble::BadCertificate(why.to_string()),
    }
}

// ---- the connection

// A TCP connection that never waits longer than it may, or, for live typing, that never waits.
pub struct Timed {
    pub tcp: TcpStream,
    end: Instant,
    stop: Arc<AtomicBool>,
    live: bool,
}

impl Timed {
    // Whoever has it takes care of the waiting.
    #[cfg(test)]
    pub fn live_now(&mut self) {
        self.live = true;
    }

    fn left(&self) -> io::Result<Duration> {
        if self.stop.load(Ordering::Relaxed) {
            return Err(io::Error::other("stopped"));
        }
        let left = self.end.saturating_duration_since(Instant::now());
        if left.is_zero() { Err(io::Error::new(io::ErrorKind::TimedOut, "it took too long")) } else { Ok(left.min(SILENT)) }
    }
}

// The system says "would block" when a time limit is over.
fn silent(e: io::Error) -> io::Error {
    if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) { io::Error::new(io::ErrorKind::TimedOut, "no answer in time") } else { e }
}

impl Read for Timed {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.live {
            return self.tcp.read(buf);
        }
        self.tcp.set_read_timeout(Some(self.left()?))?;
        self.tcp.read(buf).map_err(silent)
    }
}

impl Write for Timed {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.live {
            return self.tcp.write(buf);
        }
        self.tcp.set_write_timeout(Some(self.left()?))?;
        self.tcp.write(buf).map_err(silent)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.tcp.flush()
    }
}

// A connection to a server whose certificate was accepted.
pub type Link = rustls::StreamOwned<ClientConnection, Timed>;

// Nothing but the TLS handshake was said when this returns.
pub(super) fn connect(address: &Address, confirmed: Option<&Fingerprint>, time: Duration, stop: &Arc<AtomicBool>) -> Result<Link, Trouble> {
    let no = |text: String| Trouble::Connection { text, sent: false };
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let known = match confirmed {
        Some(_) => None,
        // no authority at all: then every certificate has to be confirmed
        None => WebPkiServerVerifier::builder_with_provider(authorities(), provider.clone()).build().ok(),
    };
    let check = Arc::new(Check { provider: provider.clone(), confirmed: confirmed.cloned(), known, verdict: Mutex::new(None) });
    let mut config = ClientConfig::builder_with_provider(provider).with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12]).map_err(|e| no(e.to_string()))?.dangerous().with_custom_certificate_verifier(check.clone()).with_no_client_auth();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    // each connection looks at the certificate again
    config.resumption = rustls::client::Resumption::disabled();
    let name = ServerName::try_from(address.host.clone()).map_err(|e| no(e.to_string()))?;

    let end = Instant::now() + time;
    let mut last = "no address was found for it".to_string();
    let mut tcp = None;
    for a in (address.host.as_str(), address.port).to_socket_addrs().map_err(|_| no(format!("the name {} is not known", address.host)))? {
        match TcpStream::connect_timeout(&a, CONNECT.min(time)) {
            Ok(t) => {
                tcp = Some(t);
                break;
            }
            Err(e) => last = if e.kind() == io::ErrorKind::ConnectionRefused { format!("nothing answers on port {}", address.port) } else { silent(e).to_string() },
        }
    }
    let tcp = tcp.ok_or_else(|| no(last))?;
    let _ = tcp.set_nodelay(true);
    let mut timed = Timed { tcp, end, stop: stop.clone(), live: false };
    let mut tls = ClientConnection::new(Arc::new(config), name).map_err(|e| no(e.to_string()))?;
    while tls.is_handshaking() {
        if let Err(e) = tls.complete_io(&mut timed) {
            if stop.load(Ordering::Relaxed) {
                return Err(Trouble::Stopped);
            }
            return Err(check.verdict.lock().unwrap().take().unwrap_or_else(|| no(format!("no secure connection: {e}"))));
        }
    }
    Ok(Link::new(tls, timed))
}

// ---- requests

pub enum Body {
    None,
    Json(serde_json::Value),
    Bundle(Vec<u8>),
}

pub struct Request {
    pub method: &'static str,
    // under /api/v1. Only what this program put together: ids are checked before they get here.
    pub path: String,
    pub body: Body,
    // an answer over this many bytes is not read
    pub limit: usize,
    pub time: Duration,
}

impl Request {
    pub fn new(method: &'static str, path: impl Into<String>) -> Request {
        Request { method, path: path.into(), body: Body::None, limit: SHORT, time: Duration::from_secs(60) }
    }

    pub fn json(self, v: serde_json::Value) -> Request {
        Request { body: Body::Json(v), ..self }
    }

    pub fn limit(self, mb: usize) -> Request {
        // big answers and bodies need their time too
        Request { limit: mb * MB, time: Duration::from_secs(600), ..self }
    }
}

// One server with one PAT.
#[derive(Clone)]
pub struct Client {
    pub address: Address,
    pub pat: Pat,
    pub confirmed: Option<Fingerprint>,
    // set when nobody wants the answers any more
    pub stop: Arc<AtomicBool>,
}

impl Client {
    pub fn new(s: &crate::remote::servers::Server) -> Client {
        Client { address: s.address.clone(), pat: s.pat.clone(), confirmed: s.fingerprint.clone(), stop: Arc::default() }
    }

    // The body of a good answer. One that says to wait a little is asked for again.
    pub fn call(&self, r: &Request) -> Result<Vec<u8>, Trouble> {
        self.ask(r).map(|a| a.1)
    }

    // With its status, where that says something.
    pub fn ask(&self, r: &Request) -> Result<(u16, Vec<u8>), Trouble> {
        for _ in 0..3 {
            match self.once(r, true) {
                Err(Trouble::Refused(r)) if r.status == 429 && r.wait.is_some_and(|w| w <= Duration::from_secs(10)) => {
                    let end = Instant::now() + r.wait.unwrap_or_default();
                    while Instant::now() < end {
                        if self.stop.load(Ordering::Relaxed) {
                            return Err(Trouble::Stopped);
                        }
                        std::thread::sleep(Duration::from_millis(50));
                    }
                }
                r => return r,
            }
        }
        self.once(r, true)
    }

    // Without the PAT: for what the server tells everybody.
    pub fn call_openly(&self, r: &Request) -> Result<Vec<u8>, Trouble> {
        self.once(r, false).map(|a| a.1)
    }

    fn once(&self, r: &Request, with_pat: bool) -> Result<(u16, Vec<u8>), Trouble> {
        let (kind, body) = match &r.body {
            Body::None => ("", Vec::new()),
            Body::Json(v) => ("application/json", v.to_string().into_bytes()),
            Body::Bundle(b) => ("application/vnd.mpsde.bundle", b.clone()),
        };
        let mut head = format!("{} /api/v1{} HTTP/1.1\r\nHost: {}\r\nUser-Agent: mpsde/{}\r\nConnection: close\r\n", r.method, r.path, self.address, env!("CARGO_PKG_VERSION"));
        if !kind.is_empty() {
            head += &format!("Content-Type: {kind}\r\n");
        }
        if r.method != "GET" {
            head += &format!("Content-Length: {}\r\n", body.len());
        }
        if with_pat {
            head += &format!("MPSDE-Protocol: {PROTOCOL}\r\n");
            head += &self.pat.header();
        }
        head += "\r\n";

        let mut link = connect(&self.address, self.confirmed.as_ref(), r.time, &self.stop)?;
        let sending = link.write_all(head.as_bytes()).and_then(|_| link.write_all(&body)).and_then(|_| link.flush());
        // a server that refuses a big body may answer before it has read all of it
        let got = read_answer(&mut link, r.limit);
        if self.stop.load(Ordering::Relaxed) {
            return Err(Trouble::Stopped);
        }
        let (status, wait, body) = match (got, sending) {
            (Ok(a), _) => a,
            (Err(_), Err(e)) => return Err(Trouble::Connection { text: e.to_string(), sent: true }),
            (Err(e), Ok(())) => return Err(e),
        };
        match status {
            200..=299 => Ok((status, body)),
            300..=399 => Err(answer("it points to another address, which MPSDE does not follow")),
            _ => Err(refusal(status, wait, &body)),
        }
    }
}

impl Client {
    // The connection for live typing (9.1). What came after the answer's head already is given back
    // with it. From here on it does not wait: whoever has it asks the system when there is something.
    pub fn live(&self) -> Result<(Link, Vec<u8>), Trouble> {
        let key = generate_key();
        let head = format!("GET /api/v1/live HTTP/1.1\r\nHost: {}\r\nUser-Agent: mpsde/{}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: {key}\r\nMPSDE-Protocol: {PROTOCOL}\r\n{}\r\n", self.address, env!("CARGO_PKG_VERSION"), self.pat.header());
        let mut link = connect(&self.address, self.confirmed.as_ref(), Duration::from_secs(20), &self.stop)?;
        let stopped = |t| if self.stop.load(Ordering::Relaxed) { Trouble::Stopped } else { t };
        let broke = |e: io::Error| stopped(Trouble::Connection { text: e.to_string(), sent: false });
        link.write_all(head.as_bytes()).and_then(|_| link.flush()).map_err(broke)?;
        let mut buf = Vec::new();
        let mut part = [0; 4096];
        loop {
            let n = link.read(&mut part).map_err(broke)?;
            buf.extend_from_slice(&part[..n]);
            let mut headers = [httparse::EMPTY_HEADER; 64];
            let mut h = httparse::Response::new(&mut headers);
            match h.parse(&buf) {
                Ok(httparse::Status::Complete(at)) if h.code == Some(101) => {
                    let said = |name: &str| h.headers.iter().find(|x| x.name.eq_ignore_ascii_case(name)).and_then(|x| std::str::from_utf8(x.value).ok()).unwrap_or("").trim();
                    if said("sec-websocket-accept") != derive_accept_key(key.as_bytes()) || !said("upgrade").eq_ignore_ascii_case("websocket") {
                        return Err(answer("it did not understand the request for live typing"));
                    }
                    // neither was asked for
                    if !said("sec-websocket-extensions").is_empty() || !said("sec-websocket-protocol").is_empty() {
                        return Err(answer("it wants something for live typing that MPSDE does not know"));
                    }
                    buf.drain(..at);
                    link.sock.tcp.set_nonblocking(true).map_err(broke)?;
                    link.sock.live = true;
                    return Ok((link, buf));
                }
                Ok(httparse::Status::Partial) if n > 0 && buf.len() < HEAD => {}
                // an ordinary answer, or none at all: that is looked at where all others are
                _ => {
                    let (status, wait, body) = read_answer(&mut buf.chain(link), SHORT).map_err(stopped)?;
                    return Err(if status < 400 { answer("it has no live typing") } else { refusal(status, wait, &body) });
                }
            }
        }
    }
}

type Answered = (u16, Option<Duration>, Vec<u8>);

fn read_answer(link: &mut impl Read, limit: usize) -> Result<Answered, Trouble> {
    let broke = |e: io::Error| Trouble::Connection { text: if e.kind() == io::ErrorKind::UnexpectedEof { "it was closed in the middle".into() } else { e.to_string() }, sent: true };
    let mut buf = Vec::new();
    let mut part = vec![0; 64 * 1024];
    // the head
    let (status, wait, length, chunked, at) = loop {
        let n = link.read(&mut part).map_err(broke)?;
        if n == 0 {
            return Err(broke(io::ErrorKind::UnexpectedEof.into()));
        }
        buf.extend_from_slice(&part[..n]);
        let mut headers = [httparse::EMPTY_HEADER; 64];
        let mut h = httparse::Response::new(&mut headers);
        match h.parse(&buf) {
            Ok(httparse::Status::Complete(at)) if at <= HEAD => {
                let all = |name: &str| h.headers.iter().filter(|x| x.name.eq_ignore_ascii_case(name)).map(|x| std::str::from_utf8(x.value).unwrap_or("?").trim().to_string()).collect::<Vec<_>>();
                let length = match all("content-length").as_slice() {
                    [] => None,
                    [n] if n.bytes().all(|b| b.is_ascii_digit()) => Some(n.parse::<usize>().map_err(|_| answer("it is far too long"))?),
                    _ => return Err(answer("its length is not a number")),
                };
                let chunked = match all("transfer-encoding").as_slice() {
                    [] => false,
                    [c] if c.eq_ignore_ascii_case("chunked") && length.is_none() => true,
                    _ => return Err(answer("its length is not clear")),
                };
                if all("content-encoding").iter().any(|c| !c.eq_ignore_ascii_case("identity")) {
                    return Err(answer("it is compressed, which was not asked for"));
                }
                let wait = all("retry-after").first().and_then(|s| s.parse().ok()).map(Duration::from_secs);
                break (h.code.unwrap_or(0), wait, length, chunked, at);
            }
            Ok(_) if buf.len() < HEAD => {}
            Ok(_) => return Err(answer("its head is too long")),
            Err(_) => return Err(answer("it is not HTTP. Is the port right?")),
        }
    };
    if !(200..=599).contains(&status) {
        return Err(answer(format!("the status {status} means nothing here")));
    }
    buf.drain(..at);
    // An error is short, whatever was asked for.
    let limit = if status >= 300 { limit.min(SHORT) } else { limit };
    let long = || answer("it is longer than it may be");
    if status == 204 {
        return Ok((status, wait, Vec::new()));
    }
    let mut more = |buf: &mut Vec<u8>| -> Result<bool, Trouble> {
        let n = link.read(&mut part).map_err(broke)?;
        buf.extend_from_slice(&part[..n]);
        Ok(n > 0)
    };
    if chunked {
        return Ok((status, wait, read_chunks(buf, limit, more)?));
    }
    if length.is_some_and(|l| l > limit) {
        return Err(long());
    }
    loop {
        if let Some(l) = length.filter(|l| buf.len() >= *l) {
            buf.truncate(l);
            break;
        }
        if buf.len() > limit {
            return Err(long());
        }
        if !more(&mut buf)? {
            if length.is_some() {
                return Err(broke(io::ErrorKind::UnexpectedEof.into()));
            }
            break;
        }
    }
    Ok((status, wait, buf))
}

// "Transfer-Encoding: chunked": each part with its length in front, the last one empty.
fn read_chunks(mut buf: Vec<u8>, limit: usize, mut more: impl FnMut(&mut Vec<u8>) -> Result<bool, Trouble>) -> Result<Vec<u8>, Trouble> {
    let mut out = Vec::new();
    let mut at = 0;
    let mut need = |buf: &mut Vec<u8>| more(buf)?.then_some(()).ok_or(Trouble::Connection { text: "it was closed in the middle".into(), sent: true });
    loop {
        let (from, len) = loop {
            match httparse::parse_chunk_size(&buf[at..]) {
                Ok(httparse::Status::Complete((n, len))) => break (at + n, usize::try_from(len).unwrap_or(usize::MAX)),
                Ok(_) if buf.len() - at < 1024 => need(&mut buf)?,
                _ => return Err(answer("a part of it has no length")),
            }
        };
        if len == 0 {
            // what may follow says nothing new
            return Ok(out);
        }
        if len > limit - out.len() {
            return Err(answer("it is longer than it may be"));
        }
        while buf.len() < from + len + 2 {
            need(&mut buf)?;
        }
        out.extend_from_slice(&buf[from..from + len]);
        if &buf[from + len..from + len + 2] != b"\r\n" {
            return Err(answer("a part of it is longer than it says"));
        }
        buf.drain(..from + len + 2);
        at = 0;
    }
}

fn refusal(status: u16, wait: Option<Duration>, body: &[u8]) -> Trouble {
    let v: serde_json::Value = serde_json::from_slice(body).unwrap_or_default();
    let e = &v["error"];
    let code = plain(e["code"].as_str().unwrap_or(""), 60);
    let message = plain(e["message"].as_str().unwrap_or(""), 400);
    match (status, code.as_str()) {
        (401, _) => Trouble::Pat,
        (_, "client_too_old") => Trouble::Version(format!("The server needs a newer MPSDE. {message}").trim().into()),
        (_, "client_too_new") => Trouble::Version(format!("The server is too old for this MPSDE. {message}").trim().into()),
        // from the web server in front of it, or something else altogether
        (_, "") => {
            let message = match status {
                404 => "There is no MPSDE server at this address".into(),
                413 => "That is too big for the server".into(),
                429 => "Too many requests".into(),
                502..=504 => "The server is not running at the moment".into(),
                _ => format!("The server answered with the error {status}"),
            };
            Trouble::Refused(Box::new(Refusal { status, message, wait, ..Default::default() }))
        }
        _ => {
            let fields = e["fields"].as_object().into_iter().flatten().take(100).flat_map(|(k, v)| v.as_array().into_iter().flatten().filter_map(|c| c.as_str()).map(|c| (plain(k, 200), plain(c, 60)))).collect();
            let mut message = message.trim_end_matches('.').to_string();
            if message.is_empty() {
                message = format!("The server refused: {code}");
            }
            if status == 500 && let Some(id) = e["request_id"].as_str() {
                message += &format!(" (request {})", plain(id, 60));
            }
            Trouble::Refused(Box::new(Refusal { status, code, message, details: e["details"].clone(), fields, wait }))
        }
    }
}

// Text from the server, to be shown: one line, without what cannot be seen, and not endless.
pub fn plain(text: &str, most: usize) -> String {
    let mut t: String = text.chars().map(|c| if c.is_whitespace() { ' ' } else { c }).filter(|c| !crate::remote::names::is_invisible(*c)).take(most).collect();
    if text.chars().nth(most).is_some() {
        t.push('…');
    }
    t.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::fake::{Cert, Fake, error, http};
    use crate::remote::servers::tests::PAT;

    fn get(c: &Client) -> Result<Vec<u8>, Trouble> {
        c.call(&Request::new("GET", "/me"))
    }

    #[test]
    fn a_certificate_of_a_known_authority_just_works() {
        for tls12 in [false, true] {
            let f = Fake::start(&Cert::signed("localhost", 2100), tls12, |_, s| s.write_all(&http(200, "hello")).unwrap());
            assert_eq!(get(&f.client(None)).unwrap(), b"hello");
            let a = f.asked.lock().unwrap()[0].clone();
            assert_eq!((a.method.as_str(), a.path.as_str()), ("GET", "/api/v1/me"));
            assert!(a.head.contains(&format!("\r\nAuthorization: Bearer {PAT}\r\n")) && a.head.contains("\r\nMPSDE-Protocol: 1\r\n"));
            assert!(!a.head.to_lowercase().contains("origin") && !a.head.to_lowercase().contains("sec-fetch"));
        }
    }

    #[test]
    fn an_expired_certificate_or_one_for_another_name_is_not_accepted_and_cannot_be_confirmed() {
        for (cert, why) in [(Cert::signed("localhost", 2021), "expired"), (Cert::signed("other.example", 2100), "another address")] {
            let f = Fake::start(&cert, false, |_, s| s.write_all(&http(200, "hello")).unwrap());
            let e = get(&f.client(None)).unwrap_err();
            assert!(matches!(&e, Trouble::BadCertificate(t) if t.contains(why)), "{e:?}");
            assert!(f.asked.lock().unwrap().is_empty());
        }
    }

    #[test]
    fn an_own_certificate_has_to_be_confirmed_first_and_then_stay_the_same() {
        for (ca, tls12) in [(false, false), (true, false), (true, true)] {
            let cert = Cert::own(ca);
            let f = Fake::start(&cert, tls12, |_, s| s.write_all(&http(200, "hello")).unwrap());
            assert_eq!(get(&f.client(None)), Err(Trouble::NewCertificate(cert.fingerprint())));
            assert!(f.asked.lock().unwrap().is_empty(), "nothing is said before it is confirmed, least of all the PAT");
            assert_eq!(get(&f.client(Some(&cert))).unwrap(), b"hello");

            // another one there now, even if a known authority signed it
            for other in [Cert::own(ca), Cert::signed("localhost", 2100)] {
                let f = Fake::start(&other, tls12, |_, s| s.write_all(&http(200, "hello")).unwrap());
                assert_eq!(get(&f.client(Some(&cert))), Err(Trouble::OtherCertificate(other.fingerprint())));
                assert!(f.asked.lock().unwrap().is_empty());
            }
        }
    }

    #[test]
    fn a_copied_certificate_without_its_key_is_not_enough() {
        for tls12 in [false, true] {
            let cert = Cert::own(false);
            let f = Fake::start(&cert.stolen(), tls12, |_, s| s.write_all(&http(200, "hello")).unwrap());
            let e = get(&f.client(Some(&cert))).unwrap_err();
            assert!(matches!(e, Trouble::BadCertificate(_)), "{e:?}");
            assert!(f.asked.lock().unwrap().is_empty());
        }
    }

    #[test]
    fn a_server_without_tls_gets_nothing() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let t = std::thread::spawn(move || {
            let mut s = l.accept().unwrap().0;
            let mut got = vec![0; 4096];
            let n = s.read(&mut got).unwrap();
            s.write_all(&http(200, "hello")).unwrap();
            got[..n].to_vec()
        });
        let mut c = Fake::saying("").1;
        c.address.port = port;
        assert!(matches!(get(&c), Err(Trouble::Connection { sent: false, .. })));
        let said = t.join().unwrap();
        assert!(!said.windows(6).any(|w| w == b"S3cret" || w == b"Bearer"));
        // and where nobody is. Not on the same port: another test may have it by now
        c.address.port = 1;
        let e = get(&c).unwrap_err();
        assert!(e.to_string().contains("nothing answers on port") && !e.is_lost(), "{e}");
    }

    #[test]
    fn redirects_are_not_followed() {
        let (f, c) = Fake::saying("HTTP/1.1 307 X\r\nLocation: https://localhost:1/\r\nContent-Length: 0\r\n\r\n");
        assert!(matches!(get(&c), Err(Trouble::Answer(_))));
        assert_eq!(f.asked.lock().unwrap().len(), 1);
    }

    #[test]
    fn answers_come_whole_or_in_chunks() {
        for (said, want) in [
            ("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n1;x=y\r\n!\r\n0\r\n\r\n", "hello!"),
            ("HTTP/1.1 200 OK\r\ncontent-length: 5\r\n\r\nhello and more", "hello"),
            ("HTTP/1.1 200 OK\r\n\r\nto the end", "to the end"),
            ("HTTP/1.1 204 No Content\r\n\r\n", ""),
        ] {
            assert_eq!(get(&Fake::saying(said).1).unwrap(), want.as_bytes());
        }
    }

    #[test]
    fn answers_that_are_not_what_they_say_are_refused() {
        for said in [
            "hello, I am not a web server\r\n\r\n",
            "HTTP/1.1 200 OK\r\nContent-Length: 50\r\n\r\nhello",
            "HTTP/1.1 200 OK\r\nContent-Length: -1\r\n\r\nhello",
            "HTTP/1.1 200 OK\r\nContent-Length: 5\r\nContent-Length: 6\r\n\r\nhello!",
            "HTTP/1.1 200 OK\r\nContent-Length: 99999999999999999999999\r\n\r\nhello",
            "HTTP/1.1 200 OK\r\nContent-Length: 5\r\nTransfer-Encoding: chunked\r\n\r\nhello",
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nffffffffffffffff\r\nhello\r\n0\r\n\r\n",
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nhello\r\n0\r\n\r\n",
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n",
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nxyz\r\nhello\r\n0\r\n\r\n",
            "HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nContent-Length: 5\r\n\r\nhello",
            "HTTP/1.1 101 X\r\n\r\n",
            "HTTP/1.1 200 OK\r\n",
            "",
        ] {
            let e = get(&Fake::saying(said).1).unwrap_err();
            assert!(matches!(e, Trouble::Answer(_) | Trouble::Connection { sent: true, .. }) && e.is_lost(), "{said:?}: {e:?}");
        }
    }

    #[test]
    fn endless_answers_end() {
        let cert = Cert::own(false);
        for start in ["HTTP/1.1 200 OK\r\n\r\n", "HTTP/1.1 200 OK\r\nX: ", "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n", "HTTP/1.1 500 X\r\n\r\n"] {
            let f = Fake::start(&cert, false, move |_, s| {
                let mut go = s.write_all(start.as_bytes());
                while go.is_ok() {
                    go = s.write_all(b"1000\r\n").and_then(|_| s.write_all(&[b'x'; 0x1000])).and_then(|_| s.write_all(b"\r\n"));
                }
            });
            let e = get(&f.client(Some(&cert))).unwrap_err();
            assert!(matches!(e, Trouble::Answer(_)), "{start:?}: {e:?}");
        }
        // one byte now and then: each comes in time, all together do not
        let f = Fake::start(&cert, false, |_, s| {
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1000\r\n\r\n");
            while s.write_all(b"x").and_then(|_| s.flush()).is_ok() {
                std::thread::sleep(Duration::from_millis(50));
            }
        });
        let start = Instant::now();
        let e = f.client(Some(&cert)).call(&Request { time: Duration::from_secs(1), ..Request::new("GET", "/me") }).unwrap_err();
        assert!(matches!(e, Trouble::Connection { sent: true, .. }) && start.elapsed() < Duration::from_secs(5), "{e:?}");
        // or nobody wants it any more
        let c = f.client(Some(&cert));
        let stop = c.stop.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            stop.store(true, Ordering::Relaxed);
        });
        assert_eq!(get(&c), Err(Trouble::Stopped));
    }

    #[test]
    fn errors_say_what_the_server_said() {
        let of = |said: Vec<u8>| get(&Fake::saying(said).1).unwrap_err();
        assert_eq!(of(error(401, "unauthorized", Default::default())), Trouble::Pat);
        assert!(matches!(of(error(400, "client_too_old", Default::default())), Trouble::Version(t) if t.contains("newer MPSDE")));
        let e = of(error(409, "changed", serde_json::json!({ "rev": 7 })));
        assert!(matches!(&e, Trouble::Refused(r) if r.details["rev"] == 7) && e.code() == "changed" && !e.is_lost());
        assert_eq!(e.to_string(), "It is changed");
        assert!(of(error(503, "busy", Default::default())).is_lost());
        let e = of(http(422, r#"{"error":{"code":"validation_failed","message":"Wrong.","fields":{"path":["starts_with_dot"]}}}"#));
        assert_eq!(e.to_string(), "Wrong (path: starts with dot)");
        // from something that is no MPSDE server, and text that hides something
        assert_eq!(of(http(404, "<html>")).to_string(), "There is no MPSDE server at this address");
        assert_eq!(of(http(409, "{\"error\":{\"code\":\"x\",\"message\":\"a\\u202eb\\nc\\u0007\"}}")).to_string(), "ab c");
    }

    #[test]
    fn asked_to_wait_a_little_it_waits_and_asks_again() {
        let cert = Cert::own(false);
        let n = std::sync::atomic::AtomicUsize::new(0);
        let f = Fake::start(&cert, false, move |_, s| {
            let said = if n.fetch_add(1, Ordering::Relaxed) == 0 { "HTTP/1.1 429 X\r\nRetry-After: 1\r\nContent-Length: 0\r\n\r\n" } else { "HTTP/1.1 200 X\r\nContent-Length: 2\r\n\r\nok" };
            s.write_all(said.as_bytes()).unwrap();
        });
        assert_eq!(get(&f.client(Some(&cert))).unwrap(), b"ok");
        let e = get(&Fake::saying("HTTP/1.1 429 X\r\nRetry-After: 60\r\nContent-Length: 0\r\n\r\n").1).unwrap_err();
        assert_eq!(e.to_string(), "Too many requests. Try again in 60 s");
    }

    #[test]
    fn nothing_of_the_connection_shows_the_pat() {
        let c = Fake::saying("").1;
        assert!(!format!("{:?} {:?} {}", c.pat, get(&c), get(&c).unwrap_err()).contains("S3cret"));
    }
}
