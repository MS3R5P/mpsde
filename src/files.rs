// The project's folder as a tree, the way it is on disk (folders first, then files).

use std::path::{Path, PathBuf};

// Open a folder or link with the desktop's default app (`open` on macOS, `xdg-open` elsewhere).
// With `reveal` macOS selects the file in Finder; elsewhere its folder opens.
pub fn open_external(target: &std::ffi::OsStr, reveal: bool) {
    let mut c = std::process::Command::new(if cfg!(target_os = "macos") { "open" } else { "xdg-open" });
    if reveal && cfg!(target_os = "macos") {
        c.arg("-R").arg(target);
    } else if reveal {
        c.arg(Path::new(target).parent().unwrap_or(Path::new(".")));
    } else {
        c.arg(target);
    }
    let _ = c.spawn();
}

#[derive(Default, Debug, PartialEq)]
pub struct Dir {
    pub name: String,
    pub path: PathBuf,
    pub dirs: Vec<Dir>,
    pub files: Vec<PathBuf>,
}

// Hidden entries and build output folders are left out.
fn skipped(name: &str) -> bool {
    name.starts_with('.') || name == "build" || name.starts_with("build-")
}

pub fn scan(root: &Path) -> Dir {
    let mut d = Dir { name: root.file_name().map_or(String::new(), |n| n.to_string_lossy().into_owned()), path: root.to_path_buf(), ..Default::default() };
    let Ok(rd) = std::fs::read_dir(root) else { return d };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if skipped(&name) {
            continue;
        }
        let p = crate::elf::normalize(&e.path());
        if p.is_dir() {
            d.dirs.push(scan(&p));
        } else {
            d.files.push(p);
        }
    }
    d.dirs.sort_by_key(|x| x.name.to_lowercase());
    d.files.sort_by_key(|f| f.file_name().map(|n| n.to_string_lossy().to_lowercase()));
    d
}

impl Dir {
    pub fn all_files(&self) -> Vec<&PathBuf> {
        let mut out: Vec<&PathBuf> = self.dirs.iter().flat_map(|d| d.all_files()).collect();
        out.extend(&self.files);
        out
    }
}

// Rename or move a file or folder. Never replaces something that is already there.
pub fn rename(from: &Path, to: &Path) -> Result<(), String> {
    let name = to.file_name().map_or(String::new(), |n| n.to_string_lossy().into_owned());
    if from == to {
        return Ok(());
    }
    if to.starts_with(from) {
        return Err("a folder cannot go into itself".into());
    }
    // a.c -> A.c: on a disk that ignores case the new name "exists", but it is the same file
    let case_only = from.parent() == to.parent() && from.to_string_lossy().to_lowercase() == to.to_string_lossy().to_lowercase() && same_file(from, to);
    if to.symlink_metadata().is_ok() && !case_only {
        return Err(format!("{name} already exists there"));
    }
    std::fs::rename(from, to).map_err(|e| e.to_string())
}

fn same_file(a: &Path, b: &Path) -> bool {
    matches!((a.canonicalize(), b.canonicalize()), (Ok(a), Ok(b)) if a == b)
}

// A name typed for a file or folder: one path part.
pub fn check_name(name: &str) -> Result<&str, String> {
    let name = name.trim();
    match name {
        "" => Err("the name is empty".into()),
        "." | ".." => Err(format!("`{name}` is not a name")),
        _ if name.contains(['/', '\0']) => Err("a name cannot contain /".into()),
        _ => Ok(name),
    }
}

// Where `p` is after `from` became `to` (`from` itself or something in it).
pub fn moved(p: &Path, from: &Path, to: &Path) -> PathBuf {
    match p.strip_prefix(from) {
        Ok(rest) if rest.as_os_str().is_empty() => to.to_path_buf(),
        Ok(rest) => to.join(rest),
        Err(_) => p.to_path_buf(),
    }
}

pub fn is_code(p: &Path) -> bool {
    matches!(p.extension().and_then(|x| x.to_str()), Some("c" | "h" | "s" | "S" | "inc"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rename_and_move_never_replace_anything() {
        let d = std::env::temp_dir().join(format!("mpsde-files-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("src/sub")).unwrap();
        std::fs::write(d.join("a.c"), "a").unwrap();
        std::fs::write(d.join("src/a.c"), "other").unwrap();
        assert!(rename(&d.join("a.c"), &d.join("src/a.c")).is_err());
        assert_eq!(std::fs::read_to_string(d.join("src/a.c")).unwrap(), "other");
        assert!(rename(&d.join("src"), &d.join("src/sub/src")).is_err());
        rename(&d.join("a.c"), &d.join("A.c")).unwrap();
        assert!(std::fs::read_dir(&d).unwrap().flatten().any(|e| e.file_name() == "A.c"));
        rename(&d.join("A.c"), &d.join("src/b.c")).unwrap();
        assert_eq!(std::fs::read_to_string(d.join("src/b.c")).unwrap(), "a");
        rename(&d.join("src"), &d.join("lib")).unwrap();
        assert!(d.join("lib/sub").is_dir() && !d.join("src").exists());
        std::fs::remove_dir_all(d).unwrap();
        assert!(check_name("a/b").is_err() && check_name(" ").is_err() && check_name("..").is_err());
        assert_eq!(check_name(" a.c "), Ok("a.c"));
        let (from, to) = (Path::new("/p/src"), Path::new("/p/lib"));
        assert_eq!(moved(from, from, to).as_os_str(), "/p/lib");
        assert_eq!(moved(Path::new("/p/src/x/a.c"), from, to), Path::new("/p/lib/x/a.c"));
        assert_eq!(moved(Path::new("/p/src2/a.c"), from, to), Path::new("/p/src2/a.c"));
    }
}
