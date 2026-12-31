// The folder where a remote project is built: /tmp/mpsde-<uid>/<server>-<project>. The compiler needs
// real files, so each build writes what changed on the server there and deletes what the server no
// longer has; what the build made stays. The folder goes when the project is closed.
//
// /tmp is open to every user of this PC, and paths come from a server. So: the folders belong to this
// user alone, nothing on the way is a link, and each name is opened from the folder before it.

use crate::remote::api::Uuid;
use crate::remote::names;
use crate::remote::store::Tree;
use rustix::fs::{AtFlags, FileType, Mode, OFlags, Stat};
use rustix::io::Errno;
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

// In each lock file. Only what has one next to it is ever deleted.
const MARK: &str = "An MPSDE window builds a remote project in the folder of this name.\n";

pub struct Work {
    pub dir: PathBuf,
    base: PathBuf,
    name: String,
    // held as long as this window has the project; the system lets it go when MPSDE ends in any way
    lock: std::fs::File,
    // what this window wrote, and how it looked right after that
    written: Mutex<BTreeMap<String, Written>>,
    // a lock's: it stays until `finish`
    stays: AtomicBool,
}

struct Written {
    sha: crate::remote::api::Sha,
    executable: bool,
    looks: Looks,
}

// inode, size, time and mode; the types differ from system to system
type Looks = [i128; 5];

fn looks(s: &Stat) -> Looks {
    [s.st_ino.into(), s.st_size.into(), s.st_mtime.into(), s.st_mtime_nsec.into(), s.st_mode.into()]
}

fn is(s: &Stat, t: FileType) -> bool {
    FileType::from_raw_mode(s.st_mode) == t
}

const FOLDER: OFlags = OFlags::RDONLY.union(OFlags::DIRECTORY).union(OFlags::NOFOLLOW).union(OFlags::CLOEXEC);

// The one folder all windows of this user share: made if it is not there, refused if it is not ours.
// macOS has /tmp as a link to /private/tmp; the real one is the path from here on.
fn base(tmp: &Path) -> Result<PathBuf, String> {
    let uid = rustix::process::getuid();
    let tmp = tmp.canonicalize().map_err(|e| format!("{}: {e}", tmp.display()))?;
    let dir = tmp.join(format!("mpsde-{}", uid.as_raw()));
    match rustix::fs::mkdir(&dir, Mode::RWXU) {
        Ok(()) | Err(Errno::EXIST) => {}
        Err(e) => return Err(format!("{}: {e}", dir.display())),
    }
    let s = rustix::fs::lstat(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    if !is(&s, FileType::Directory) {
        return Err(format!("{} is a link or a file, not a folder. MPSDE does not build there", dir.display()));
    }
    if s.st_uid != uid.as_raw() {
        return Err(format!("{} belongs to another user. MPSDE does not build there", dir.display()));
    }
    if s.st_mode as u32 & 0o777 != 0o700 {
        return Err(format!("{} can be opened by others: it needs the mode 0700. MPSDE does not build there", dir.display()));
    }
    Ok(dir)
}

// A lock file of ours that no window holds. None: there is none, somebody has it, or it is no such file.
fn take(base: &Path, name: &str, make: bool) -> Option<std::fs::File> {
    let path = base.join(format!("{name}.lock"));
    let open = |f: OFlags| rustix::fs::open(&path, OFlags::RDWR | OFlags::NOFOLLOW | OFlags::CLOEXEC | f, Mode::RUSR | Mode::WUSR);
    let fd = match open(OFlags::empty()) {
        Err(Errno::NOENT) if make => {
            // a folder without a lock file is not known here: it stays, whatever it is
            if rustix::fs::lstat(base.join(name)).is_ok() {
                return None;
            }
            open(OFlags::CREATE | OFlags::EXCL).ok()?
        }
        r => r.ok()?,
    };
    let mut f = std::fs::File::from(fd);
    f.try_lock().ok()?;
    // still the file of that name, not one another window has just deleted
    let (a, b) = (rustix::fs::fstat(&f).ok()?, rustix::fs::lstat(&path).ok()?);
    if a.st_ino != b.st_ino || a.st_dev != b.st_dev || !is(&a, FileType::RegularFile) {
        return None;
    }
    let mut text = String::new();
    f.read_to_string(&mut text).ok()?;
    match text.as_str() {
        MARK => Some(f),
        // just made, here or by a window that ended before it wrote anything
        "" if rustix::fs::lstat(base.join(name)).is_err() => f.write_all(MARK.as_bytes()).ok().map(|_| f),
        _ => None,
    }
}

// Deletes the folder of a lock that is held here, and then the lock file.
fn delete(base: &Path, name: &str) {
    let dir = base.join(name);
    let gone = match rustix::fs::lstat(&dir) {
        Err(e) => e == Errno::NOENT,
        // links in it are deleted, not followed
        Ok(s) if is(&s, FileType::Directory) && s.st_uid == rustix::process::getuid().as_raw() => std::fs::remove_dir_all(&dir).is_ok(),
        Ok(_) => false,
    };
    if gone {
        let _ = std::fs::remove_file(base.join(format!("{name}.lock")));
    }
}

// Folders of windows that ended without tidying up (a crash, a kill).
pub fn delete_left_over() {
    delete_left_over_in(Path::new("/tmp"));
}

pub(super) fn delete_left_over_in(tmp: &Path) {
    // nothing is made here only to look
    let there = tmp.canonicalize().is_ok_and(|t| t.join(format!("mpsde-{}", rustix::process::getuid().as_raw())).symlink_metadata().is_ok());
    let Some(base) = there.then(|| base(tmp).ok()).flatten() else { return };
    for e in std::fs::read_dir(&base).into_iter().flatten().flatten() {
        if let Some(name) = e.file_name().to_str().and_then(|n| n.strip_suffix(".lock"))
            && let Some(_lock) = take(&base, name, false)
        {
            delete(&base, name);
        }
    }
}

impl Work {
    // `name`: <server>-<project>. A second window on the same project gets one of its own.
    // `tmp` is /tmp, or another folder in tests.
    pub fn open(tmp: &Path, name: &str) -> Result<Work, String> {
        // it is put together from a host name and a slug, which are checked: this is the last look
        if name.is_empty() || name.len() > 200 || name.starts_with('.') || !name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.')) {
            return Err("the server's or project's name cannot be a folder's".into());
        }
        let base = base(tmp)?;
        for n in 1..=50 {
            let name = if n == 1 { name.to_string() } else { format!("{name}.{n}") };
            let Some(lock) = take(&base, &name, true) else { continue };
            let dir = base.join(&name);
            // what a window that crashed left there
            if dir.symlink_metadata().is_ok() {
                let meta = rustix::fs::lstat(&dir).map_err(|e| e.to_string())?;
                if !is(&meta, FileType::Directory) || std::fs::remove_dir_all(&dir).is_err() {
                    continue;
                }
            }
            rustix::fs::mkdir(&dir, Mode::RWXU).map_err(|e| format!("{}: {e}", dir.display()))?;
            return Ok(Work { dir, base, name, lock, written: Mutex::default(), stays: AtomicBool::new(false) });
        }
        Err(format!("no free folder for the build in {}", base.display()))
    }

    // The folder of a project that is locked (lock.rs), with what is in it. Its lock file says so,
    // and nothing else here ever deletes a folder with such a file.
    pub fn for_lock(tmp: &Path, name: &str, id: &Uuid) -> Result<Work, String> {
        if name.is_empty() || name.len() > 200 || name.starts_with('.') || !name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.')) {
            return Err("the server's or project's name cannot be a folder's".into());
        }
        let base = base(tmp)?;
        let (dir, path) = (base.join(name), base.join(format!("{name}.lock")));
        let bad = |e: Errno| format!("{}: {e}", path.display());
        let fd = rustix::fs::open(&path, OFlags::RDWR | OFlags::CREATE | OFlags::NOFOLLOW | OFlags::CLOEXEC, Mode::RUSR | Mode::WUSR).map_err(bad)?;
        let mut lock = std::fs::File::from(fd);
        lock.try_lock().map_err(|_| "another MPSDE window has this lock open")?;
        let (a, b) = (rustix::fs::fstat(&lock).map_err(bad)?, rustix::fs::lstat(&path).map_err(bad)?);
        if a.st_ino != b.st_ino || a.st_dev != b.st_dev || !is(&a, FileType::RegularFile) {
            return Err(format!("{} is not a lock file", path.display()));
        }
        let (mut text, mark) = (String::new(), format!("A project locked in MPSDE is in the folder of this name: {id}\n"));
        lock.read_to_string(&mut text).map_err(|e| e.to_string())?;
        match rustix::fs::lstat(&dir) {
            // a restart may have emptied /tmp
            Err(Errno::NOENT) => rustix::fs::mkdir(&dir, Mode::RWXU).map_err(|e| named(&dir.to_string_lossy(), e))?,
            Err(e) => return Err(named(&dir.to_string_lossy(), e)),
            Ok(s) if !is(&s, FileType::Directory) || s.st_uid != rustix::process::getuid().as_raw() => return Err(format!("{} is not a folder of yours", dir.display())),
            Ok(_) => {}
        }
        if text != mark {
            // of its own, or cleaned up. Anything else is not ours
            if !text.is_empty() {
                return Err(format!("{} belongs to something else", path.display()));
            }
            lock.write_all(mark.as_bytes()).map_err(|e| e.to_string())?;
        }
        Ok(Work { dir, base, name: name.into(), lock, written: Mutex::default(), stays: AtomicBool::new(true) })
    }

    // The folder goes with the last one who has it.
    pub fn finish(&self) {
        self.stays.store(false, Ordering::Relaxed);
    }

    pub fn is_over(&self) -> bool {
        !self.stays.load(Ordering::Relaxed)
    }

    // These files and folders are there then; the others stay.
    pub fn put<'a>(&self, files: impl Iterator<Item = (&'a str, &'a [u8], bool)>, folders: &[String]) -> Result<(), String> {
        let top = rustix::fs::open(&self.dir, FOLDER, Mode::empty()).map_err(|e| named(&self.dir.to_string_lossy(), e))?;
        for (p, content, executable) in files {
            names::check(p, false).map_err(|e| format!("{p}: {e}"))?;
            let (dir, name) = split(p);
            let d = walk(&top, dir, true).map_err(|e| named(p, e))?.ok_or_else(|| format!("{p}: its folder is not there"))?;
            write(&d, name, content, executable).map_err(|e| named(p, e))?;
        }
        for p in folders {
            names::check(p, true).map_err(|e| format!("{p}: {e}"))?;
            walk(&top, p, true).map_err(|e| named(p, e))?;
        }
        Ok(())
    }

    // Is the lock still the file of this name? What cleans up /tmp may have deleted it.
    fn is_ours(&self) -> bool {
        let there = rustix::fs::lstat(self.base.join(format!("{}.lock", self.name)));
        matches!((rustix::fs::fstat(&self.lock), there), (Ok(a), Ok(b)) if a.st_ino == b.st_ino && a.st_dev == b.st_dev)
    }

    // The folder has these files then, and what the build made. How many were written or deleted.
    pub fn sync(&self, tree: &Tree) -> Result<usize, String> {
        base(self.base.parent().unwrap_or(Path::new("/")))?;
        if !self.is_ours() {
            return Err(format!("something deleted the lock file of {}. Close the project and open it again", self.dir.display()));
        }
        // gone altogether: everything is written again
        let top = match rustix::fs::open(&self.dir, FOLDER, Mode::empty()) {
            Err(Errno::NOENT) => {
                rustix::fs::mkdir(&self.dir, Mode::RWXU).and_then(|_| rustix::fs::open(&self.dir, FOLDER, Mode::empty()))
            }
            r => r,
        }
        .map_err(|e| named(&self.dir.to_string_lossy(), e))?;
        let mut written = self.written.lock().unwrap();
        let mut n = 0;

        // Deleted first: a name that was a file may be a folder now. Only what this window wrote.
        let gone: Vec<String> = written.keys().filter(|p| !tree.files.contains_key(*p)).cloned().collect();
        for p in gone {
            let (dir, name) = split(&p);
            if let Some(d) = walk(&top, dir, false).map_err(|e| named(&p, e))? {
                match rustix::fs::unlinkat(&d, name, AtFlags::empty()) {
                    Ok(()) => n += 1,
                    // the build deleted it, or made a folder in its place
                    Err(Errno::NOENT | Errno::ISDIR | Errno::PERM) => {}
                    Err(e) => return Err(named(&p, e)),
                }
                remove_empty(&top, dir);
            }
            written.remove(&p);
        }
        for (p, f) in &tree.files {
            // the server's list was checked when it came; here is the disk, so once more
            names::check(p, false).map_err(|e| format!("{p}: {e}"))?;
            let (dir, name) = split(p);
            let d = walk(&top, dir, true).map_err(|e| named(p, e))?.ok_or_else(|| format!("{p}: its folder is not there"))?;
            let there = rustix::fs::statat(&d, name, AtFlags::SYMLINK_NOFOLLOW).ok();
            if written.get(p).is_some_and(|w| w.sha == f.sha && w.executable == f.executable && there.as_ref().is_some_and(|s| looks(s) == w.looks)) {
                continue;
            }
            let looks = write(&d, name, &f.content, f.executable).map_err(|e| named(p, e))?;
            written.insert(p.clone(), Written { sha: f.sha.clone(), executable: f.executable, looks });
            n += 1;
        }
        for p in &tree.folders {
            names::check(p, true).map_err(|e| format!("{p}: {e}"))?;
            walk(&top, p, true).map_err(|e| named(p, e))?;
        }
        Ok(n)
    }
}

impl Drop for Work {
    fn drop(&mut self) {
        if self.is_over() && self.is_ours() {
            delete(&self.base, &self.name);
        }
        // closing it is not enough: a program that is just being started can have it open too
        let _ = self.lock.unlock();
    }
}

fn named(p: &str, e: Errno) -> String {
    match e {
        Errno::LOOP | Errno::NOTDIR => format!("{p}: a link or a file is in the place of its folder. Close the project and open it again"),
        Errno::ISDIR | Errno::EXIST => format!("{p}: the build made a folder in its place. Close the project and open it again"),
        e => format!("{p}: {e}"),
    }
}

fn split(p: &str) -> (&str, &str) {
    p.rsplit_once('/').unwrap_or(("", p))
}

// The folder `path` below `top`, name by name, never through a link. None: it is not there.
fn walk(top: &OwnedFd, path: &str, make: bool) -> Result<Option<OwnedFd>, Errno> {
    let mut at = rustix::io::fcntl_dupfd_cloexec(top, 0)?;
    for name in path.split('/').filter(|n| !n.is_empty()) {
        at = match rustix::fs::openat(&at, name, FOLDER, Mode::empty()) {
            Ok(d) => d,
            Err(Errno::NOENT) if make => {
                rustix::fs::mkdirat(&at, name, Mode::RWXU)?;
                rustix::fs::openat(&at, name, FOLDER, Mode::empty())?
            }
            Err(Errno::NOENT) => return Ok(None),
            Err(e) => return Err(e),
        };
    }
    Ok(Some(at))
}

// The folders of a deleted file, as far as nothing is in them any more.
fn remove_empty(top: &OwnedFd, mut path: &str) {
    while !path.is_empty() {
        let (dir, name) = split(path);
        let Ok(Some(d)) = walk(top, dir, false) else { return };
        if rustix::fs::unlinkat(&d, name, AtFlags::REMOVEDIR).is_err() {
            return;
        }
        path = dir;
    }
}

// Under another name first, then in its place: a link there is replaced, not followed.
fn write(dir: &OwnedFd, name: &str, content: &[u8], executable: bool) -> Result<Looks, Errno> {
    // no name of the server starts with a dot
    const PART: &str = ".mpsde-part";
    let _ = rustix::fs::unlinkat(dir, PART, AtFlags::empty());
    let mode = if executable { Mode::RWXU } else { Mode::RUSR | Mode::WUSR };
    let fd = rustix::fs::openat(dir, PART, OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC, mode)?;
    let mut f = std::fs::File::from(fd);
    let r = f.write_all(content).map_err(|e| Errno::from_io_error(&e).unwrap_or(Errno::IO)).and_then(|_| rustix::fs::renameat(dir, PART, dir, name)).and_then(|_| rustix::fs::fstat(&f));
    if r.is_err() {
        let _ = rustix::fs::unlinkat(dir, PART, AtFlags::empty());
    }
    r.map(|s| looks(&s))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};

    // A folder that stands for /tmp.
    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().canonicalize().unwrap().join(format!("mpsde-work-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn text(w: &Work, p: &str) -> String {
        std::fs::read_to_string(w.dir.join(p)).unwrap_or_else(|e| e.kind().to_string())
    }

    #[test]
    fn a_build_folder_is_only_for_this_user_and_goes_with_the_project() {
        let t = tmp("own");
        let w = Work::open(&t, "fw.example-motor").unwrap();
        let base = w.dir.parent().unwrap().to_path_buf();
        assert_eq!(w.dir, t.join(format!("mpsde-{}/fw.example-motor", rustix::process::getuid().as_raw())));
        for d in [&base, &w.dir] {
            assert_eq!(d.metadata().unwrap().mode() & 0o777, 0o700);
        }
        // a second window has its own, and each goes with its window
        let two = Work::open(&t, "fw.example-motor").unwrap();
        assert_eq!(two.dir, base.join("fw.example-motor.2"));
        two.sync(&Tree::of(&[("a.c", "x", false)], &[])).unwrap();
        drop(w);
        assert!(!base.join("fw.example-motor").exists() && two.dir.join("a.c").exists());
        drop(two);
        assert_eq!(std::fs::read_dir(&base).unwrap().count(), 0);
        for bad in ["", "..", ".x", "a/b", "a\\b", "č"] {
            assert!(Work::open(&t, bad).is_err());
        }
        std::fs::remove_dir_all(t).unwrap();
    }

    #[test]
    fn a_folder_somebody_else_prepared_is_not_used() {
        let t = tmp("other");
        let base = t.join(format!("mpsde-{}", rustix::process::getuid().as_raw()));
        let elsewhere = t.join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        symlink(&elsewhere, &base).unwrap();
        assert!(Work::open(&t, "s-p").err().unwrap().contains("is a link"));
        std::fs::remove_file(&base).unwrap();
        std::fs::create_dir(&base).unwrap();
        std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(Work::open(&t, "s-p").err().unwrap().contains("can be opened by others"));
        std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o700)).unwrap();
        // one with the project's name that no MPSDE made: it stays, and so does what a link leads to
        std::fs::create_dir(base.join("s-p")).unwrap();
        std::fs::write(base.join("s-p/mine"), "x").unwrap();
        symlink(&elsewhere, base.join("s-p.2")).unwrap();
        std::fs::write(elsewhere.join("mine"), "x").unwrap();
        symlink(elsewhere.join("mine"), base.join("s-p.3.lock")).unwrap();
        std::fs::write(base.join("s-p.4.lock"), "another program's").unwrap();
        std::fs::create_dir(base.join("s-p.4")).unwrap();
        let w = Work::open(&t, "s-p").unwrap();
        assert!(w.dir.ends_with("s-p.5"));
        drop(w);
        delete_left_over_in(&t);
        assert!(base.join("s-p/mine").exists() && base.join("s-p.4").exists() && base.join("s-p.4.lock").exists());
        assert_eq!(std::fs::read_to_string(elsewhere.join("mine")).unwrap(), "x");
        std::fs::remove_dir_all(t).unwrap();
    }

    #[test]
    fn what_a_crash_left_goes_at_the_next_start() {
        let t = tmp("left");
        let open = Work::open(&t, "s-open").unwrap();
        let crashed = Work::open(&t, "s-crashed").unwrap();
        crashed.sync(&Tree::of(&[("src/a.c", "x", false)], &[])).unwrap();
        let elsewhere = t.join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        std::fs::write(elsewhere.join("mine"), "x").unwrap();
        symlink(&elsewhere, crashed.dir.join("link")).unwrap();
        // the window is gone, its files are not: the lock is let go without tidying up
        let dir = crashed.dir.clone();
        crashed.lock.unlock().unwrap();
        std::mem::forget(crashed);
        delete_left_over_in(&t);
        assert!(!dir.exists() && !dir.with_extension("lock").exists());
        assert!(open.dir.exists() && elsewhere.join("mine").exists());
        drop(open);
        std::fs::remove_dir_all(t).unwrap();
    }

    #[test]
    fn only_what_changed_is_written_and_only_what_was_written_is_deleted() {
        let t = tmp("sync");
        let w = Work::open(&t, "s-p").unwrap();
        let one = Tree::of(&[("main.c", "1", false), ("src/a.c", "a", false), ("src/deep/b.c", "b", false), ("go.sh", "#!", true)], &["docs"]);
        assert_eq!(w.sync(&one), Ok(4));
        assert!(w.dir.join("docs").is_dir() && w.dir.join("go.sh").metadata().unwrap().mode() & 0o100 != 0 && w.dir.join("main.c").metadata().unwrap().mode() & 0o777 == 0o600);
        let ino = |p: &str| w.dir.join(p).metadata().unwrap().ino();
        let before = ino("src/a.c");
        assert_eq!(w.sync(&one), Ok(0));
        // the build's output, one of it beside the sources, and a source the build changed
        std::fs::create_dir(w.dir.join("build")).unwrap();
        for p in ["build/app.elf", "src/a.o", "src/deep/b.o"] {
            std::fs::write(w.dir.join(p), "made").unwrap();
        }
        std::fs::write(w.dir.join("main.c"), "changed by the build").unwrap();
        let two = Tree::of(&[("main.c", "1", false), ("src/a.c", "a", false), ("src/new.c", "n", false), ("go.sh", "#!", false)], &[]);
        assert_eq!(w.sync(&two), Ok(4));
        assert_eq!((text(&w, "main.c"), text(&w, "src/new.c"), text(&w, "src/a.o"), text(&w, "src/deep/b.o"), text(&w, "build/app.elf")), ("1".into(), "n".into(), "made".into(), "made".into(), "made".into()));
        assert!(!w.dir.join("src/deep/b.c").exists() && ino("src/a.c") == before && w.dir.join("go.sh").metadata().unwrap().mode() & 0o100 == 0);
        // a folder where a file was, and the other way round
        let three = Tree::of(&[("main.c/x.c", "x", false), ("src", "s", false)], &[]);
        std::fs::remove_dir_all(w.dir.join("src")).unwrap();
        w.sync(&three).unwrap();
        assert_eq!((text(&w, "main.c/x.c"), text(&w, "src")), ("x".into(), "s".into()));
        // all of it deleted by something else
        std::fs::remove_dir_all(&w.dir).unwrap();
        assert_eq!(w.sync(&three), Ok(2));
        std::fs::remove_file(w.dir.parent().unwrap().join("s-p.lock")).unwrap();
        assert!(w.sync(&three).unwrap_err().contains("deleted the lock file"));
        // and what is not surely ours any more is not deleted
        let dir = w.dir.clone();
        drop(w);
        assert!(dir.exists());
        std::fs::remove_dir_all(t).unwrap();
    }

    #[test]
    fn writing_never_follows_a_link_and_never_leaves_the_folder() {
        let t = tmp("links");
        let w = Work::open(&t, "s-p").unwrap();
        let elsewhere = t.join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        std::fs::write(elsewhere.join("a.c"), "mine").unwrap();
        // a link where the file goes is replaced
        symlink(elsewhere.join("a.c"), w.dir.join("a.c")).unwrap();
        w.sync(&Tree::of(&[("a.c", "new", false)], &[])).unwrap();
        assert_eq!((text(&w, "a.c"), std::fs::read_to_string(elsewhere.join("a.c")).unwrap()), ("new".into(), "mine".into()));
        assert!(!w.dir.join("a.c").symlink_metadata().unwrap().is_symlink());
        // one where its folder should be is refused, for writing and for deleting
        w.sync(&Tree::of(&[("src/a.c", "new", false)], &[])).unwrap();
        std::fs::remove_dir_all(w.dir.join("src")).unwrap();
        symlink(&elsewhere, w.dir.join("src")).unwrap();
        for files in [&[("src/a.c", "newer", false)][..], &[("src/b.c", "newer", false)], &[]] {
            assert!(w.sync(&Tree::of(files, &[])).unwrap_err().contains("a link"));
        }
        assert_eq!((std::fs::read_to_string(elsewhere.join("a.c")).unwrap(), std::fs::read_dir(&elsewhere).unwrap().count()), ("mine".into(), 1));
        // names no server may send: were they to get this far, they stop here
        for bad in ["../out.c", "/etc/x", ".git/hooks/x", "a/../../out.c", "build/x"] {
            assert!(w.sync(&Tree::of(&[(bad, "x", false)], &[])).is_err(), "{bad}");
        }
        assert!(!w.dir.parent().unwrap().join("out.c").exists());
        std::fs::remove_dir_all(t).unwrap();
    }
}
