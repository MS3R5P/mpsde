// The rules for paths in a remote project (API.md 7.2) and for what a .mpsde file from a server may
// say (8.1). The server checks them too; here they are checked again before a name gets near the disk.

use crate::project::{EXTENSION, ProjectFile};
use icu_normalizer::ComposingNormalizerBorrowed;
use icu_properties::CodePointMapData;
use icu_properties::props::GeneralCategory;
use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::path::{Component, Path};

const NFC: ComposingNormalizerBorrowed<'static> = ComposingNormalizerBorrowed::new_nfc();
pub const PROJECT_SIZE: usize = 64 * 1024;

// Control characters, and those that show nothing or turn the text around them.
pub fn is_invisible(c: char) -> bool {
    matches!(c, '\0'..='\x1f' | '\x7f'..='\u{9f}' | '\u{ad}' | '\u{61c}' | '\u{180e}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}' | '\u{fff9}'..='\u{fffb}' | '\u{e0000}'..='\u{e007f}')
}

// One name in a path, without the rules that depend on its place.
fn check_part(part: &str) -> Result<(), String> {
    if part.is_empty() {
        return Err("a name in it is empty".into());
    }
    if part.len() > 255 {
        return Err("a name in it is longer than 255 bytes".into());
    }
    if part.starts_with('.') {
        return Err("names that start with a dot are not allowed".into());
    }
    if let Some(c) = part.chars().find(|c| *c == '\\' || is_invisible(*c) || CodePointMapData::<GeneralCategory>::new().get(*c) == GeneralCategory::Unassigned) {
        return Err(format!("the character U+{:04X} is not allowed", c as u32));
    }
    // the short name of .git on some disks
    let lower = part.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("git~").and_then(|r| r.strip_prefix(|c: char| c.is_ascii_digit())) {
        let rest = rest.trim_start_matches(['.', ' ']);
        if rest.is_empty() || rest.starts_with(':') {
            return Err("this name is reserved for git".into());
        }
    }
    Ok(())
}

pub fn is_build_folder(name: &str) -> bool {
    let n = name.to_lowercase();
    n == "build" || n.starts_with("build-")
}

pub fn is_project_name(name: &str) -> bool {
    name.to_lowercase().ends_with(&format!(".{EXTENSION}"))
}

// A path of the server, relative and with `/`. Never repaired: what breaks a rule is refused.
pub fn check(path: &str, folder: bool) -> Result<(), String> {
    if path.is_empty() {
        return Err("the path is empty".into());
    }
    if path.len() > 1024 {
        return Err("the path is longer than 1,024 bytes".into());
    }
    if path.starts_with('/') {
        return Err("the path is not relative".into());
    }
    if !NFC.is_normalized(path) {
        return Err("its accents are written in the wrong form (not NFC)".into());
    }
    let parts: Vec<&str> = path.split('/').collect();
    for (i, p) in parts.iter().enumerate() {
        check_part(p)?;
        let last = i + 1 == parts.len();
        if (folder || !last) && is_build_folder(p) {
            return Err("build folders stay on each PC".into());
        }
        if is_project_name(p) && (folder || parts.len() > 1) {
            return Err(format!("the one .{EXTENSION} file is in the top folder"));
        }
    }
    Ok(())
}

pub fn nfc(text: &str) -> String {
    NFC.normalize(text).into_owned()
}

// Two paths with the same key are the same file on some disk.
pub fn key(path: &str) -> String {
    nfc(&nfc(path).to_uppercase().to_lowercase().to_uppercase().to_lowercase())
}

// Finds paths that clash: equal but for upper and lower case, or a file where there is a folder.
#[derive(Default)]
pub struct Clashes(HashMap<String, (String, bool)>);

impl Clashes {
    pub fn add(&mut self, path: &str, folder: bool) -> Result<(), String> {
        for (i, _) in path.match_indices('/') {
            self.one(&path[..i], true)?;
        }
        self.one(path, folder)
    }

    fn one(&mut self, path: &str, folder: bool) -> Result<(), String> {
        match self.0.entry(key(path)) {
            Entry::Vacant(v) => {
                v.insert((path.into(), folder));
                Ok(())
            }
            // a folder comes once for everything in it
            Entry::Occupied(o) if folder && *o.get() == (path.to_string(), true) => Ok(()),
            Entry::Occupied(o) if o.get().0 == path => Err(format!("{path} is there twice")),
            Entry::Occupied(o) => Err(format!("{path} clashes with {}: some disks take them for the same", o.get().0)),
        }
    }
}

// The .mpsde file of a server. Its commands run on this PC, after the user has seen them; nothing
// else in it may reach outside the project's folder, name a program of this PC or slip a second
// command to MDB, which takes one per line.
pub fn check_project(text: &str) -> Result<ProjectFile, String> {
    if text.len() > PROJECT_SIZE {
        return Err("it is bigger than 64 KB".into());
    }
    let all: toml::Table = toml::from_str(text).map_err(|e| e.message().to_string())?;
    if all.contains_key("paths") {
        return Err("it has a [paths] section: where the tools are is set on each PC".into());
    }
    let at = |section: &str, key: &str| if section.is_empty() { all.get(key) } else { all.get(section).and_then(|s| s.get(key)) };
    for (section, key) in [("build", "elf"), ("build", "image"), ("build", "source_root"), ("", "mods"), ("syslog", "header")] {
        let Some(v) = at(section, key) else { continue };
        let name = format!("{section}{}{key}", if section.is_empty() { "" } else { "." });
        inside(v.as_str().ok_or(format!("{name} is not a text"))?).map_err(|e| format!("{name}: {e}"))?;
    }
    for (name, v) in &all {
        one_line(name, v)?;
    }
    let file: ProjectFile = all.try_into().map_err(|e: toml::de::Error| e.message().to_string())?;
    // it becomes part of file names and of the automatic build command
    if !file.pic.trim().chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_')) {
        return Err("pic is not the name of a chip".into());
    }
    Ok(file)
}

fn inside(path: &str) -> Result<(), String> {
    if path.contains('\\') || path.starts_with('~') || path.chars().any(char::is_control) || Path::new(path).is_absolute() {
        return Err("it has to be a path in the project's folder".into());
    }
    let mut depth = 0;
    for c in Path::new(path).components() {
        depth += match c {
            Component::Normal(_) => 1,
            Component::ParentDir => -1,
            _ => 0,
        };
        if depth < 0 {
            return Err("it leaves the project's folder".into());
        }
    }
    Ok(())
}

// Only a build command may have several lines.
fn one_line(name: &str, v: &toml::Value) -> Result<(), String> {
    let bad = |s: &str| s.chars().any(|c| c.is_control() && !(matches!(c, '\n' | '\t') && matches!(name, "build.command" | "build.clean")));
    match v {
        toml::Value::String(s) if bad(s) => Err(format!("{name} has a line end or another control character in it")),
        toml::Value::Array(a) => a.iter().try_for_each(|v| one_line(name, v)),
        toml::Value::Table(t) => t.iter().try_for_each(|(k, v)| if k.chars().any(char::is_control) { Err(format!("a name in {name} has a control character in it")) } else { one_line(&format!("{name}.{k}"), v) }),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_a_disk_or_git_could_misread_are_refused() {
        for good in ["main.c", "src/uart rx.c", "docs/načrt (1).md", "build", "src/build", "buildings/x", "a.mpsde", "git~x", "日本/語.c"] {
            assert_eq!(check(good, false), Ok(()), "{good}");
        }
        for bad in [
            "", "/etc/passwd", "a//b", "a/", "../a", "a/../b", "./a", ".git/config", "src/.env", "a\\b", "a\nb", "a\u{202e}c.exe", "a\u{200b}", "a\0", "build/x.o", "Build/x.o", "build-debug/x.o", "src/BUILD/x",
            "git~1", "GIT~1/config", "git~2 .", "git~1::$INDEX", "sub/a.mpsde", "sub/a.MPSDE/x", "c\u{30c}.c", "a\u{378}", "a\u{fffe}",
        ] {
            assert!(check(bad, false).is_err(), "{bad:?}");
        }
        for bad in ["build", "BUILD-1", "x.mpsde"] {
            assert!(check(bad, true).is_err(), "{bad:?}");
        }
        assert!(check(&"a".repeat(256), false).is_err() && check(&vec!["a"; 513].join("/"), false).is_err());
    }

    #[test]
    fn paths_that_are_one_file_on_some_disk_clash() {
        let two = |a: &str, b: &str| {
            let mut c = Clashes::default();
            c.add(a, false).unwrap();
            c.add(b, false)
        };
        for (a, b) in [("src/a.c", "src/A.c"), ("Src/a.c", "src/b.c"), ("src", "SRC/a.c"), ("src/a.c", "src"), ("straße", "STRASSE"), ("ẞ", "ss"), ("ς", "Σ"), ("x", "x"), ("ŠČ.c", "šč.c")] {
            assert!(two(a, b).is_err(), "{a} {b}");
        }
        two("src/a.c", "src/b.c").unwrap();
        two("a/b.c", "b/a.c").unwrap();
        let mut c = Clashes::default();
        c.add("docs", true).unwrap();
        c.add("docs/a.md", false).unwrap();
        assert!(c.add("Docs", true).is_err());
    }

    #[test]
    fn a_project_file_of_a_server_stays_in_its_folder() {
        let good = "name = \"x\"\npic = \"PIC16F18877\"\nmods = \"tools/../mods\"\n[build]\ncommand = \"\"\"\nmake\nmake hex\"\"\"\nelf = \"build/a.elf\"\nsource_root = \".\"\n[own]\nsetting = 1\n";
        assert_eq!(check_project(good).unwrap().pic, "PIC16F18877");
        for bad in [
            "[paths]\nmdb = \"/tmp/evil\"", "paths = 1", "mods = \"/etc\"", "mods = \"..\"", "mods = 3", "[build]\nelf = \"a/../../b\"", "[build]\nimage = \"~/x.hex\"", "[build]\nsource_root = \"C:\\\\x\"",
            "[syslog]\nheader = \"../../etc/hosts\"", "[build]\nelf = \"a\\nb\"", "[tool]\nhwtool = \"sim\\nprogram /etc/passwd\"", "[mdb_options]\nx = \"1\\nset y 2\"", "[mdb_options]\n\"a\\nb\" = \"1\"",
            "[build]\ndefines = [\"A\\rB\"]", "pic = \"PIC16; rm -rf ~\"", "pic = \"../x\"", "not toml",
        ] {
            assert!(check_project(bad).is_err(), "{bad}");
        }
        assert!(check_project(&format!("name = \"{}\"", "x".repeat(PROJECT_SIZE))).is_err());
    }
}
