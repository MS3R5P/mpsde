// The servers this user added, in servers.toml in settings::config_dir(). It holds their access
// tokens (PATs), so only the user can read it, and no message or Debug text here may show one: what
// was typed or read is never quoted back.

use crate::project::Paths;
use crate::settings::write_whole;
use crate::workspace::{Stamp, disk_stamp};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt;
use std::net::Ipv4Addr;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::str::FromStr;

pub const PORT: u16 = 8420;

// An IPv4 address or a DNS name, and the port.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(try_from = "String", into = "String")]
pub struct Address {
    pub host: String,
    pub port: u16,
}

impl FromStr for Address {
    type Err = String;

    fn from_str(text: &str) -> Result<Address, String> {
        let text = text.trim();
        // copied from a browser
        let text = text.strip_prefix("https://").unwrap_or(text).trim_end_matches('/');
        let (host, port) = match text.split_once(':') {
            Some((h, p)) => (h, p.parse().ok().filter(|p| *p != 0 && text.matches(':').count() == 1).ok_or("the port is a number from 1 to 65535, after one `:`")?),
            None => (text, PORT),
        };
        if host.is_empty() {
            return Err("the address is empty".into());
        }
        let label = |l: &str| (1..=63).contains(&l.len()) && !l.starts_with('-') && !l.ends_with('-') && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
        // no name ends in a number: that is an IPv4 address with a mistake in it
        let number = host.rsplit('.').next().is_some_and(|l| l.chars().all(|c| c.is_ascii_digit()));
        let name = !number && host.len() <= 253 && host.split('.').all(label);
        if !name && host.parse::<Ipv4Addr>().is_err() {
            return Err("the address is not an IPv4 address or a DNS name".into());
        }
        Ok(Address { host: host.to_lowercase(), port })
    }
}

impl fmt::Display for Address {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{}:{}", self.host, self.port)
    }
}

impl TryFrom<String> for Address {
    type Error = String;

    fn try_from(text: String) -> Result<Address, String> {
        text.parse()
    }
}

impl From<Address> for String {
    fn from(a: Address) -> String {
        a.to_string()
    }
}

// A personal access token. It has no Display, and Debug hides it.
#[derive(Serialize, Deserialize, Clone, PartialEq)]
#[serde(try_from = "String")]
pub struct Pat(String);

impl fmt::Debug for Pat {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("Pat(hidden)")
    }
}

impl TryFrom<String> for Pat {
    type Error = String;

    fn try_from(text: String) -> Result<Pat, String> {
        let text = text.trim();
        if text.is_empty() {
            return Err("the PAT is empty".into());
        }
        // it is sent in a header line
        if text.len() > 256 || !text.chars().all(|c| c.is_ascii_graphic()) {
            return Err("that is not a PAT: it has spaces or other characters a PAT cannot have, or is too long".into());
        }
        Ok(Pat(text.into()))
    }
}

impl Pat {
    // The header line it is sent in: the only way out of here except servers.toml.
    pub fn header(&self) -> String {
        format!("Authorization: Bearer {}\r\n", self.0)
    }
}

// The SHA-256 of a certificate as it is usually shown: 3A:5F:...
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(try_from = "String", into = "String")]
pub struct Fingerprint(String);

impl TryFrom<String> for Fingerprint {
    type Error = String;

    fn try_from(text: String) -> Result<Fingerprint, String> {
        // openssl writes `sha256 Fingerprint=3A:5F:...`
        let hex: String = text.rsplit('=').next().unwrap_or("").chars().filter(|c| *c != ':' && !c.is_whitespace()).collect();
        if hex.len() != 64 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err("the fingerprint is not a SHA-256: that has 64 digits, 0 to 9 and A to F".into());
        }
        let pairs: Vec<&str> = (0..32).map(|i| &hex[i * 2..i * 2 + 2]).collect();
        Ok(Fingerprint(pairs.join(":").to_uppercase()))
    }
}

impl Fingerprint {
    // Of a certificate, given as it comes over the line.
    pub fn of(certificate: &[u8]) -> Fingerprint {
        let pairs: Vec<String> = Sha256::digest(certificate).iter().map(|b| format!("{b:02X}")).collect();
        Fingerprint(pairs.join(":"))
    }
}

impl fmt::Display for Fingerprint {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<Fingerprint> for String {
    fn from(f: Fingerprint) -> String {
        f.0
    }
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct Server {
    pub address: Address,
    pub pat: Pat,
    // the only certificate to accept from it; None: one that a known authority signed
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<Fingerprint>,
    // where this PC has MDB, the compiler and the pack, by project. They never come from the server:
    // they name programs to run.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub projects: BTreeMap<String, Paths>,
    // the commands of a project that the user has seen and lets run on this PC, by the project's id
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub approved: BTreeMap<String, Commands>,
}

// What a build runs. It comes from the server, so the user is asked when it is another one.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug, Default)]
pub struct Commands {
    pub build: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clean: Option<String>,
}

#[derive(Serialize, Deserialize, Default)]
struct File {
    #[serde(default)]
    server: Vec<Server>,
}

#[derive(Default, Debug)]
pub struct Servers {
    pub list: Vec<Server>,
    // why the file could not be read. Nothing is saved then: that would lose the PATs in it.
    pub error: Option<String>,
    // None in tests: they never touch the user's file
    pub file: Option<PathBuf>,
    stamp: Option<Stamp>,
}

impl Servers {
    pub fn load() -> Servers {
        Servers::at(crate::settings::config_dir().map(|d| d.join("servers.toml")))
    }

    fn at(file: Option<PathBuf>) -> Servers {
        let mut s = Servers { file, ..Default::default() };
        s.read();
        s
    }

    fn read(&mut self) {
        self.stamp = self.file.as_deref().and_then(disk_stamp);
        let r = self.file.as_deref().map_or(Ok(Vec::new()), read);
        self.error = r.as_ref().err().cloned();
        self.list = r.unwrap_or_default();
    }

    // Another MPSDE window may have changed the file.
    pub fn refresh(&mut self) {
        if self.file.as_deref().and_then(disk_stamp) != self.stamp {
            self.read();
        }
    }

    // Add a server, or put it in the place of `old`.
    pub fn put(&mut self, old: Option<&Server>, new: Server) -> Result<(), String> {
        self.change(|list| {
            if list.iter().any(|s| Some(s) != old && s.address == new.address && s.pat == new.pat) {
                return Err("this server is in the list already, with the same PAT".into());
            }
            match old {
                Some(o) => *find(list, o)? = new,
                None => list.push(new),
            }
            Ok(())
        })
    }

    pub fn remove(&mut self, old: &Server) -> Result<(), String> {
        self.change(|list| {
            find(list, old)?;
            list.retain(|s| s != old);
            Ok(())
        })
    }

    // Change what is kept about one project of a server. Another window may have changed the rest of
    // the entry meanwhile, so it is found by what it is. Gives back the entry as it is now.
    pub fn keep(&mut self, of: &Server, f: impl FnOnce(&mut Server)) -> Result<Server, String> {
        let same = |s: &Server| s.address == of.address && s.pat == of.pat;
        self.change(|list| {
            f(list.iter_mut().find(|s| same(s)).ok_or("this server is not in the list any more")?);
            Ok(())
        })?;
        self.list.iter().find(|s| same(s)).cloned().ok_or("this server is not in the list any more".into())
    }

    // Change what is in the file now, not what this window read earlier.
    fn change(&mut self, f: impl FnOnce(&mut Vec<Server>) -> Result<(), String>) -> Result<(), String> {
        self.read();
        if let Some(e) = &self.error {
            return Err(e.clone());
        }
        let mut list = self.list.clone();
        f(&mut list)?;
        let file = self.file.as_deref().ok_or("not saved: HOME is not set")?;
        write(file, &list).map_err(|e| format!("not saved: {}: {e}", file.display()))?;
        self.read();
        Ok(())
    }
}

fn find<'a>(list: &'a mut [Server], old: &Server) -> Result<&'a mut Server, String> {
    list.iter_mut().find(|s| *s == old).ok_or("this server was changed in another MPSDE window meanwhile: look at the list again".into())
}

fn read(file: &Path) -> Result<Vec<Server>, String> {
    let named = |e: std::io::Error| format!("{}: {e}", file.display());
    let bytes = match std::fs::read(file) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        r => r.map_err(named)?,
    };
    // written by hand, or copied here: the PATs are only for this user
    let mode = std::fs::metadata(file).map_err(named)?.permissions().mode();
    if mode & 0o077 != 0 {
        std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o600)).map_err(named)?;
    }
    let text = String::from_utf8(bytes).map_err(|_| format!("{} is not a text file", file.display()))?;
    toml::from_str::<File>(&text).map(|f| f.server).map_err(|e| {
        // only where: what toml says quotes the line, and that can be the one with the PAT
        let line = e.span().map_or(String::new(), |s| format!(", near line {}", text[..s.start.min(text.len())].matches('\n').count() + 1));
        format!("{} has a mistake in it{line}. Correct it or delete it; until then servers cannot be changed here.", file.display())
    })
}

// Never readable by others, not even for a moment.
fn write(file: &Path, list: &[Server]) -> Result<(), String> {
    let text = toml::to_string_pretty(&File { server: list.to_vec() }).map_err(|_| "a value cannot be written")?;
    let text = format!("# The servers MPSDE knows, with your access tokens (PATs). Do not share this file.\n\n{text}");
    write_whole(file, text.as_bytes(), 0o600, true).map_err(|e| e.to_string())
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub const PAT: &str = "mpsde_pat_S3cretS3cretS3cret";

    // A folder that is gone at the end, and the servers in a file in it.
    pub fn sample(name: &str) -> (PathBuf, Servers) {
        let d = std::env::temp_dir().canonicalize().unwrap().join(format!("mpsde-servers-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        (d.clone(), Servers::at(Some(d.join("settings/servers.toml"))))
    }

    pub fn server(address: &str, pat: &str) -> Server {
        Server { address: address.parse().unwrap(), pat: Pat::try_from(pat.to_string()).unwrap(), fingerprint: None, projects: BTreeMap::new(), approved: BTreeMap::new() }
    }

    fn mode(p: &Path) -> u32 {
        p.metadata().unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn addresses_are_ipv4_or_a_name_with_a_port() {
        for (typed, want) in [
            ("10.0.0.5", "10.0.0.5:8420"),
            (" Fw.Example.com ", "fw.example.com:8420"),
            ("https://fw.example.com:9000/", "fw.example.com:9000"),
            ("localhost:1", "localhost:1"),
            ("3com.example", "3com.example:8420"),
        ] {
            assert_eq!(typed.parse::<Address>().unwrap().to_string(), want);
        }
        for wrong in ["", ":8420", "10.0.0.300", "10.0.0", "1.2.3.4.5", "a..b", "-a.com", "a_b.com", "a b", "fw.com:0", "fw.com:70000", "fw.com:", "fw:1:2", "::1", "http://fw.com", "fw.com/x", "me@fw.com", PAT, &"a".repeat(64)] {
            let e = wrong.parse::<Address>().unwrap_err();
            assert!(wrong.len() < 5 || !e.contains(wrong), "{wrong}: {e}");
        }
    }

    #[test]
    fn a_fingerprint_is_kept_in_one_form() {
        let plain = "3a5f".repeat(16);
        let shown = String::from(Fingerprint::try_from(plain.clone()).unwrap());
        assert!(shown.starts_with("3A:5F:3A") && shown.len() == 95);
        assert_eq!(String::from(Fingerprint::try_from(format!("sha256 Fingerprint={shown}\n")).unwrap()), shown);
        for wrong in ["", "3a5f", &plain[1..], &"xy".repeat(32), &"č".repeat(32)] {
            assert!(Fingerprint::try_from(wrong.to_string()).is_err());
        }
    }

    #[test]
    fn servers_are_saved_for_this_user_only_and_come_back() {
        let (d, mut s) = sample("save");
        assert!(s.list.is_empty() && s.error.is_none());
        let mut a = server("10.0.0.5", PAT);
        a.fingerprint = Some(Fingerprint::try_from("3a5f".repeat(16)).unwrap());
        a.projects.insert("motor control".into(), Paths { mdb: Some("/opt/mdb".into()), ..Default::default() });
        s.put(None, a.clone()).unwrap();
        // the same server with another PAT is another entry
        s.put(None, server("10.0.0.5", "mpsde_pat_other")).unwrap();
        assert!(s.put(None, server("10.0.0.5:8420", PAT)).unwrap_err().contains("already"));
        let file = s.file.clone().unwrap();
        assert_eq!(mode(&file), 0o600);
        assert_eq!(std::fs::read_dir(file.parent().unwrap()).unwrap().count(), 1, "no other file is left");
        let back = Servers::at(Some(file.clone()));
        assert_eq!((back.list.len(), &back.list[0]), (2, &a));

        // edited in place, with its tool paths; removed
        let b = Server { address: "fw.example.com".parse().unwrap(), ..a.clone() };
        s.put(Some(&a), b.clone()).unwrap();
        s.remove(&back.list[1]).unwrap();
        assert_eq!(Servers::at(Some(file.clone())).list, [b]);

        // a file others could read is closed again
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(Servers::at(Some(file.clone())).error.is_none() && mode(&file) == 0o600);
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn two_windows_do_not_lose_each_others_servers() {
        let (d, mut one) = sample("two");
        one.put(None, server("a.example", PAT)).unwrap();
        let mut two = Servers::at(one.file.clone());
        two.put(None, server("b.example", PAT)).unwrap();
        one.put(None, server("c.example", PAT)).unwrap();
        two.refresh();
        assert_eq!(two.list.iter().map(|s| s.address.host.as_str()).collect::<Vec<_>>(), ["a.example", "b.example", "c.example"]);
        // removed there, edited here
        let a = one.list[0].clone();
        two.remove(&a).unwrap();
        assert!(one.put(Some(&a), server("x.example", PAT)).unwrap_err().contains("another MPSDE window"));
        assert_eq!(one.list.len(), 2);
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn a_failed_save_keeps_the_old_file() {
        let (d, mut s) = sample("fail");
        s.put(None, server("a.example", PAT)).unwrap();
        let file = s.file.clone().unwrap();
        let before = std::fs::read(&file).unwrap();
        let dir = file.parent().unwrap();
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o500)).unwrap();
        let r = s.put(None, server("b.example", PAT));
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let e = r.unwrap_err();
        assert!(e.starts_with("not saved") && !e.contains(PAT), "{e}");
        assert_eq!((std::fs::read(&file).unwrap(), s.list.len()), (before, 1));
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn no_message_shows_a_pat() {
        let (d, mut s) = sample("secret");
        s.put(None, server("a.example", PAT)).unwrap();
        assert!(!format!("{s:?} {:#?}", s.list).contains("S3cret"));
        let file = s.file.clone().unwrap();
        // mistakes in the file, each with the PAT in the part that is wrong
        for text in [
            format!("[[server]]\naddress = \"a.example\"\npat = \"{PAT}\n"),
            format!("[[server]]\naddress = \"{PAT}\"\npat = \"x\"\n"),
            format!("[[server]]\naddress = \"a.example\"\npat = \"{PAT} {PAT}\"\n"),
            format!("[[server]]\naddress = \"a.example\"\npat = \"x\"\nprojects = \"{PAT}\"\n"),
            format!("[[server]]\naddress = \"a.example\"\npat = \"x\"\nfingerprint = \"{PAT}\"\n"),
            format!("server = \"{PAT}\"\n"),
            format!("{PAT}\n"),
        ] {
            std::fs::write(&file, &text).unwrap();
            let mut s = Servers::at(Some(file.clone()));
            let e = s.error.clone().unwrap();
            assert!(e.contains("has a mistake in it, near line ") && !e.contains("S3cret"), "{e}");
            // and what is in it is not lost
            assert_eq!(s.put(None, server("b.example", PAT)).unwrap_err(), e);
            assert_eq!(std::fs::read_to_string(&file).unwrap(), text);
        }
        for wrong in [format!("{PAT} x"), format!("{PAT}\nx"), format!("{PAT}č"), PAT.repeat(20)] {
            assert!(!Pat::try_from(wrong).unwrap_err().contains("S3cret"));
        }
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn tests_do_not_know_the_users_file() {
        let mut s = Servers::load();
        assert!(s.file.is_none() && s.list.is_empty());
        assert!(s.put(None, server("a.example", PAT)).is_err());
    }
}
