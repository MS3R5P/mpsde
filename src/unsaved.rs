// Where the copies of unsaved changes are: one for each window and project, in MPSDE's settings
// folder, as <project>-1.json, <project>-2.json, ... A window holds the lock beside its copy as long
// as it has the project open, and the system lets go of it when the window crashes. So a copy whose
// lock is free was left over. The empty .lock files stay: deleting one that another window is just
// opening would give two windows the same copy.
// Text that a server does not have yet has copies too (remote/offers.rs), with live-<project>.
//
// Up to 0.4.1 all windows had one copy, <project>.json, without a lock. It counts as left over.

use std::fs::{File, TryLockError};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

pub struct Slot {
    pub file: PathBuf,
    // 0: the one of an older MPSDE
    number: u32,
    lock: File,
}

impl Drop for Slot {
    fn drop(&mut self) {
        // closing it is not enough: a program that is just being started can have it open too
        let _ = self.lock.unlock();
    }
}

impl Slot {
    // None: a window has it.
    fn take(dir: &Path, project: &str, number: u32) -> Result<Option<Slot>, String> {
        let name = if number == 0 { project.to_string() } else { format!("{project}-{number}") };
        let path = dir.join(format!("{name}.lock"));
        let lock = File::options().create(true).truncate(false).write(true).open(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        match lock.try_lock() {
            Ok(()) => Ok(Some(Slot { file: dir.join(format!("{name}.json")), number, lock })),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(e)) => Err(format!("{}: {e}", path.display())),
        }
    }

    // Can the window that took it keep its own copy there? Not where an older MPSDE would write too.
    pub fn can_stay(&self) -> bool {
        self.number > 0
    }

    pub fn written(&self) -> SystemTime {
        self.file.metadata().and_then(|m| m.modified()).unwrap_or(SystemTime::UNIX_EPOCH)
    }
}

// The copies whose window is gone, the last written first. They are this window's to take back.
pub fn left_over(dir: &Path, project: &str) -> Result<Vec<Slot>, String> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let Some(rest) = name.strip_prefix(project).and_then(|n| n.strip_suffix(".json")) else { continue };
        let number = if rest.is_empty() { Some(0) } else { rest.strip_prefix('-').and_then(|n| n.parse().ok()).filter(|n| *n > 0) };
        // looked at again with the lock: another window may have just taken it back
        if let Some(n) = number
            && let Some(s) = Slot::take(dir, project, n)?.filter(|s| s.file.exists())
        {
            out.push(s);
        }
    }
    out.sort_by_key(|s| (std::cmp::Reverse(s.written()), s.number));
    Ok(out)
}

// A place for a new copy.
pub fn free(dir: &Path, project: &str) -> Result<Slot, String> {
    let mut n = 1;
    loop {
        if let Some(s) = Slot::take(dir, project, n)?.filter(|s| !s.file.exists()) {
            return Ok(s);
        }
        n += 1;
    }
}
