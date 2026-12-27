// The project's folder as a tree, the way it is on disk (folders first, then files), and how files
// are made, moved and deleted on the disk. The rest of MPSDE does that through workspace.rs.

use crate::workspace::{Kind, Workspace};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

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
pub fn skipped(name: &str) -> bool {
    name.starts_with('.') || name == "build" || name.starts_with("build-")
}

#[cfg(test)]
pub fn scan(root: &Path) -> Dir {
    scan_in(&Workspace::default(), root, false)
}

pub fn name_of(p: &Path) -> String {
    p.file_name().map_or(String::new(), |n| n.to_string_lossy().into_owned())
}

// `linked`: already inside a folder reached through a link. Links in there are not followed, nor
// one to a folder it lies in, so links in a circle end.
fn scan_in(files: &Workspace, root: &Path, linked: bool) -> Dir {
    let mut d = Dir::empty(root);
    let Ok(list) = files.list(root) else { return d };
    for e in list {
        if skipped(&name_of(&e.path)) {
            continue;
        }
        let p = crate::elf::normalize(&e.path);
        match e.kind {
            Kind::FolderLink if linked || files.leads_up(&p, root) => d.dirs.push(Dir::empty(&p)),
            Kind::FolderLink => d.dirs.push(scan_in(files, &p, true)),
            Kind::Folder => d.dirs.push(scan_in(files, &p, linked)),
            Kind::File | Kind::FileLink => d.files.push(p),
        }
    }
    d.dirs.sort_by_cached_key(|x| x.name.to_lowercase());
    d.files.sort_by_cached_key(|f| name_of(f).to_lowercase());
    d
}

impl Dir {
    pub fn empty(root: &Path) -> Dir {
        Dir { name: name_of(root), path: root.to_path_buf(), ..Default::default() }
    }

    pub fn all_files(&self) -> Vec<&PathBuf> {
        let mut out = Vec::new();
        self.each(&mut |d| out.extend(&d.files));
        out
    }

    // Folders in it first, then itself.
    fn each<'a>(&'a self, f: &mut impl FnMut(&'a Dir)) {
        for d in &self.dirs {
            d.each(f);
        }
        f(self);
    }

    // The C and assembly files.
    pub fn sources(&self) -> Vec<PathBuf> {
        let mut out: Vec<PathBuf> = self.all_files().into_iter().filter(|p| matches!(p.extension().and_then(|x| x.to_str()), Some("c" | "h" | "s" | "S"))).cloned().collect();
        out.sort();
        out
    }

    // The folders with a header in them or below: where an #include can lead.
    pub fn include_dirs(&self) -> Vec<&Path> {
        let mut out = Vec::new();
        self.add_include_dirs(&mut out);
        out
    }

    fn add_include_dirs<'a>(&'a self, out: &mut Vec<&'a Path>) -> bool {
        let at = out.len();
        let mut any = self.files.iter().any(|f| matches!(f.extension().and_then(|x| x.to_str()), Some("h" | "inc")));
        for d in &self.dirs {
            any |= d.add_include_dirs(out);
        }
        if any {
            out.insert(at, &self.path);
        }
        any
    }
}

// A folder being read on its own thread, so that a huge one does not stop the window.
pub struct Scan {
    rx: std::sync::mpsc::Receiver<Scanned>,
}

pub struct Scanned {
    // None: the same as before
    pub changed: Option<(Arc<Dir>, Vec<PathBuf>)>,
    pub took: Duration,
}

impl Scan {
    pub fn start(files: Workspace, root: PathBuf, before: Arc<Dir>, done: impl FnOnce() + Send + 'static) -> Scan {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let t = Instant::now();
            let tree = scan_in(&files, &root, false);
            let changed = (tree != *before).then(|| {
                let sources = tree.sources();
                (Arc::new(tree), sources)
            });
            let _ = tx.send(Scanned { changed, took: t.elapsed() });
            done();
        });
        Scan { rx }
    }

    // The result, waiting for it at most this long.
    pub fn wait(&self, time: Duration) -> Option<Scanned> {
        self.rx.recv_timeout(time).ok()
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

// Make an empty file or a folder. Never replaces something that is already there.
pub fn create(p: &Path, folder: bool) -> Result<(), String> {
    let made = if folder { std::fs::create_dir(p) } else { std::fs::File::create_new(p).map(drop) };
    made.map_err(|e| match e.kind() {
        std::io::ErrorKind::AlreadyExists => format!("{} already exists there", name_of(p)),
        _ => e.to_string(),
    })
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

// Into the Trash, where it can be taken back from. Never deleted for good: when there is no Trash
// for it (some network disks), it stays and the reason is returned.
pub fn trash(p: &Path) -> Result<(), String> {
    // a link that leads nowhere is there too
    std::fs::symlink_metadata(p).map_err(|e| e.to_string())?;
    // tests do not fill the user's Trash
    if cfg!(test) {
        let dir = std::env::temp_dir().join(format!("mpsde-trash-{}", std::process::id()));
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        return std::fs::rename(p, dir.join(n.to_string())).map_err(|e| e.to_string());
    }
    system_trash(p)
}

#[cfg(target_os = "macos")]
fn system_trash(p: &Path) -> Result<(), String> {
    use objc2_foundation::{NSFileManager, NSString, NSURL};
    let path = p.to_str().ok_or("its name is not valid text")?;
    let url = NSURL::fileURLWithPath(&NSString::from_str(path));
    NSFileManager::defaultManager().trashItemAtURL_resultingItemURL_error(&url, None).map_err(|e| e.localizedDescription().to_string())
}

#[cfg(not(target_os = "macos"))]
fn system_trash(p: &Path) -> Result<(), String> {
    let out = std::process::Command::new("gio").args(["trash", "--"]).arg(p).stdin(std::process::Stdio::null()).output().map_err(|e| format!("`gio trash` did not start: {e}"))?;
    if out.status.success() { Ok(()) } else { Err(String::from_utf8_lossy(&out.stderr).trim().to_string()) }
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

    // Puts one small file into the real Trash: cargo test system_trash -- --ignored
    #[test]
    #[ignore]
    fn system_trash_takes_a_file() {
        let p = std::env::temp_dir().canonicalize().unwrap().join(format!("mpsde-trash-test-{}.txt", std::process::id()));
        std::fs::write(&p, "a test of MPSDE, can be deleted").unwrap();
        system_trash(&p).unwrap();
        assert!(!p.exists());
        assert!(system_trash(&p).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn links_in_a_circle_end_and_includes_need_a_header() {
        let d = std::env::temp_dir().canonicalize().unwrap().join(format!("mpsde-links-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        for f in ["src/a.c", "inc/deep/a.h", "docs/x.txt"] {
            std::fs::create_dir_all(d.join(f).parent().unwrap()).unwrap();
            std::fs::write(d.join(f), "").unwrap();
        }
        std::os::unix::fs::symlink(&d, d.join("src/up")).unwrap();
        std::os::unix::fs::symlink(d.join("inc"), d.join("src/inc")).unwrap();
        std::os::unix::fs::symlink(d.join("src"), d.join("inc/src")).unwrap();
        let t = scan(&d);
        assert!(t.sources().contains(&d.join("src/a.c")) && t.sources().contains(&d.join("src/inc/deep/a.h")));
        let inc = t.include_dirs();
        assert!(inc.contains(&d.join("inc").as_path()) && inc.contains(&d.join("inc/deep").as_path()) && !inc.contains(&d.join("docs").as_path()));
        std::fs::remove_dir_all(d).unwrap();
    }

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
