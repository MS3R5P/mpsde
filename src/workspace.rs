// Where a project's own files are. Everything that reads, lists or changes them goes through a
// Workspace; today that is always the local disk. A project on a server will have the same paths with
// no files behind them, so nothing else may look on the disk for a project's file. What needs real
// files stays on the disk: the build and its ELF, the compiler, MDB, the device packs and git.

use crate::files;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

// A file with the same stamp has the same content as before.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub struct Stamp {
    pub modified: SystemTime,
    // the size on the disk; elsewhere any number that changes with the content
    pub mark: u64,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    File,
    Folder,
    // links to one, or to nothing
    FileLink,
    FolderLink,
}

impl Kind {
    pub fn is_folder(self) -> bool {
        matches!(self, Kind::Folder | Kind::FolderLink)
    }

    pub fn is_link(self) -> bool {
        matches!(self, Kind::FileLink | Kind::FolderLink)
    }
}

pub struct Entry {
    pub path: PathBuf,
    pub kind: Kind,
}

// What a place for files has to do. Errors are the reason alone, without the path. Called from the
// window's thread, and `list` from the one that reads the folder too, so none of it may wait long.
pub trait Store: Send + Sync {
    fn read(&self, p: &Path) -> Result<Vec<u8>, String>;

    // At most `max` bytes from the start.
    fn read_start(&self, p: &Path, max: u64) -> Result<Vec<u8>, String>;

    // None: there is no such file or folder, or a link leads nowhere.
    fn stamp(&self, p: &Path) -> Option<Stamp>;

    // None: there is nothing with this name.
    fn kind(&self, p: &Path) -> Option<Kind>;

    // What is in a folder, in any order.
    fn list(&self, dir: &Path) -> Result<Vec<Entry>, String>;

    // Does a link in `dir` lead to `dir` itself or to a folder above it?
    fn leads_up(&self, _link: &Path, _dir: &Path) -> bool {
        false
    }

    // The path a project goes by, however it was typed.
    fn canonical(&self, p: &Path) -> Result<PathBuf, String>;

    // Replaces the whole file, or makes it. Its folder must be there.
    fn write(&self, p: &Path, bytes: &[u8]) -> Result<(), String>;

    // An empty file or a folder. Never replaces something that is already there.
    fn create(&self, p: &Path, folder: bool) -> Result<(), String>;

    // The folder and the ones above it, as far as they are missing.
    fn create_folders(&self, dir: &Path) -> Result<(), String>;

    // Rename or move a file or folder. Never replaces something that is already there.
    fn rename(&self, from: &Path, to: &Path) -> Result<(), String>;

    // Delete a file or folder in a way that can be taken back.
    fn trash(&self, p: &Path) -> Result<(), String>;

    fn read_text(&self, p: &Path) -> Result<String, String> {
        String::from_utf8(self.read(p)?).map_err(|_| "stream did not contain valid UTF-8".into())
    }

    fn is_folder(&self, p: &Path) -> bool {
        self.kind(p).is_some_and(Kind::is_folder)
    }

    fn is_file(&self, p: &Path) -> bool {
        self.kind(p).is_some_and(|k| !k.is_folder()) && self.stamp(p).is_some()
    }
}

// Clones are the same place.
#[derive(Clone)]
pub struct Workspace(pub Arc<dyn Store>);

impl Default for Workspace {
    fn default() -> Workspace {
        Workspace(Arc::new(Disk))
    }
}

impl std::ops::Deref for Workspace {
    type Target = dyn Store;

    fn deref(&self) -> &Self::Target {
        &*self.0
    }
}

struct Disk;

fn reason(e: std::io::Error) -> String {
    e.to_string()
}

impl Store for Disk {
    fn read(&self, p: &Path) -> Result<Vec<u8>, String> {
        std::fs::read(p).map_err(reason)
    }

    fn read_start(&self, p: &Path, max: u64) -> Result<Vec<u8>, String> {
        let mut start = Vec::new();
        std::fs::File::open(p).and_then(|f| f.take(max).read_to_end(&mut start)).map_err(reason)?;
        Ok(start)
    }

    fn stamp(&self, p: &Path) -> Option<Stamp> {
        disk_stamp(p)
    }

    fn kind(&self, p: &Path) -> Option<Kind> {
        Some(disk_kind(p, p.symlink_metadata().ok()?.file_type()))
    }

    fn list(&self, dir: &Path) -> Result<Vec<Entry>, String> {
        let entries = std::fs::read_dir(dir).map_err(reason)?.flatten();
        Ok(entries.map(|e| (e.path(), e.file_type())).map(|(path, t)| Entry { kind: t.map_or(Kind::File, |t| disk_kind(&path, t)), path }).collect())
    }

    fn leads_up(&self, link: &Path, dir: &Path) -> bool {
        matches!((link.canonicalize(), dir.canonicalize()), (Ok(to), Ok(here)) if here.starts_with(&to))
    }

    fn canonical(&self, p: &Path) -> Result<PathBuf, String> {
        p.canonicalize().map_err(reason)
    }

    fn write(&self, p: &Path, bytes: &[u8]) -> Result<(), String> {
        std::fs::write(p, bytes).map_err(reason)
    }

    fn create(&self, p: &Path, folder: bool) -> Result<(), String> {
        files::create(p, folder)
    }

    fn create_folders(&self, dir: &Path) -> Result<(), String> {
        std::fs::create_dir_all(dir).map_err(reason)
    }

    fn rename(&self, from: &Path, to: &Path) -> Result<(), String> {
        files::rename(from, to)
    }

    fn trash(&self, p: &Path) -> Result<(), String> {
        files::trash(p)
    }
}

fn disk_kind(p: &Path, t: std::fs::FileType) -> Kind {
    match (t.is_symlink(), t.is_dir()) {
        (true, _) if p.is_dir() => Kind::FolderLink,
        (true, _) => Kind::FileLink,
        (false, true) => Kind::Folder,
        (false, false) => Kind::File,
    }
}

// For files that are always on the disk, such as the ELF.
pub fn disk_stamp(p: &Path) -> Option<Stamp> {
    let m = std::fs::metadata(p).ok()?;
    Some(Stamp { modified: m.modified().ok()?, mark: m.len() })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{App, Creating, Offer};
    use crate::egui;
    use crate::project::Config;
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    // Files that are only in memory, as those of a project on a server will be. None is a folder.
    #[derive(Default)]
    struct Memory {
        all: Mutex<BTreeMap<PathBuf, Option<Vec<u8>>>>,
        // when each was changed last, counted
        changes: Mutex<(u64, BTreeMap<PathBuf, u64>)>,
    }

    impl Memory {
        fn touch(&self, p: &Path) {
            let mut c = self.changes.lock().unwrap();
            c.0 += 1;
            let n = c.0;
            c.1.insert(p.to_path_buf(), n);
            if let Some(d) = p.parent() {
                c.1.insert(d.to_path_buf(), n);
            }
        }

        fn put(&self, p: &Path, what: Option<Vec<u8>>) -> Result<(), String> {
            if !p.parent().is_some_and(|d| self.is_folder(d)) {
                return Err("no such folder".into());
            }
            self.all.lock().unwrap().insert(p.to_path_buf(), what);
            self.touch(p);
            Ok(())
        }
    }

    impl Store for Memory {
        fn read(&self, p: &Path) -> Result<Vec<u8>, String> {
            self.all.lock().unwrap().get(p).cloned().flatten().ok_or("no such file".into())
        }

        fn read_start(&self, p: &Path, max: u64) -> Result<Vec<u8>, String> {
            let mut b = self.read(p)?;
            b.truncate(max as usize);
            Ok(b)
        }

        fn stamp(&self, p: &Path) -> Option<Stamp> {
            self.kind(p)?;
            Some(Stamp { modified: SystemTime::UNIX_EPOCH, mark: self.changes.lock().unwrap().1.get(p).copied().unwrap_or(0) })
        }

        fn kind(&self, p: &Path) -> Option<Kind> {
            self.all.lock().unwrap().get(p).map(|f| if f.is_some() { Kind::File } else { Kind::Folder })
        }

        fn list(&self, dir: &Path) -> Result<Vec<Entry>, String> {
            if !self.is_folder(dir) {
                return Err("no such folder".into());
            }
            let paths: Vec<PathBuf> = self.all.lock().unwrap().keys().filter(|p| p.parent() == Some(dir)).cloned().collect();
            Ok(paths.into_iter().filter_map(|path| Some(Entry { kind: self.kind(&path)?, path })).collect())
        }

        fn canonical(&self, p: &Path) -> Result<PathBuf, String> {
            self.kind(p).map(|_| p.to_path_buf()).ok_or("no such file".into())
        }

        fn write(&self, p: &Path, bytes: &[u8]) -> Result<(), String> {
            if self.is_folder(p) { Err("a folder".into()) } else { self.put(p, Some(bytes.to_vec())) }
        }

        fn create(&self, p: &Path, folder: bool) -> Result<(), String> {
            if self.kind(p).is_some() {
                return Err(format!("{} already exists there", p.file_name().unwrap().to_string_lossy()));
            }
            self.put(p, (!folder).then(Vec::new))
        }

        fn create_folders(&self, dir: &Path) -> Result<(), String> {
            let missing: Vec<&Path> = dir.ancestors().filter(|d| self.kind(d).is_none()).collect();
            missing.into_iter().rev().for_each(|d| {
                self.all.lock().unwrap().insert(d.to_path_buf(), None);
                self.touch(d);
            });
            if self.is_folder(dir) { Ok(()) } else { Err("a file".into()) }
        }

        fn rename(&self, from: &Path, to: &Path) -> Result<(), String> {
            if from == to {
                return Ok(());
            }
            if to.starts_with(from) || self.kind(to).is_some() || self.kind(from).is_none() || !to.parent().is_some_and(|d| self.is_folder(d)) {
                return Err("cannot go there".into());
            }
            let mut all = self.all.lock().unwrap();
            *all = std::mem::take(&mut *all).into_iter().map(|(p, f)| (files::moved(&p, from, to), f)).collect();
            drop(all);
            self.touch(from);
            self.touch(to);
            Ok(())
        }

        fn trash(&self, p: &Path) -> Result<(), String> {
            self.kind(p).ok_or("no such file")?;
            self.all.lock().unwrap().retain(|f, _| !f.starts_with(p));
            self.touch(p);
            Ok(())
        }
    }

    // What the rest of MPSDE counts on, wherever the files are.
    fn keeps_the_rules(w: &Workspace, d: &Path) {
        let (a, sub) = (d.join("a.c"), d.join("src/deep"));
        assert!(w.kind(&a).is_none() && w.stamp(&a).is_none() && w.read(&a).is_err() && w.canonical(&a).is_err() && w.list(&d.join("no")).is_err());
        // a file needs its folder
        assert!(w.write(&sub.join("x.c"), b"x").is_err() && w.create(&sub, true).is_err());
        w.create_folders(&sub).unwrap();
        w.create_folders(&sub).unwrap();
        assert!(w.is_folder(&sub) && !w.is_file(&sub) && w.kind(&sub) == Some(Kind::Folder));

        w.create(&a, false).unwrap();
        assert!(w.is_file(&a) && !w.is_folder(&a) && w.read(&a).unwrap().is_empty());
        let empty = w.stamp(&a).unwrap();
        w.write(&a, "int č;\n".as_bytes()).unwrap();
        let full = w.stamp(&a).unwrap();
        assert!(full != empty && w.stamp(&a) == Some(full));
        assert_eq!((w.read_text(&a).unwrap().as_str(), w.read_start(&a, 3).unwrap().as_slice(), w.read_start(&a, 100).unwrap().len()), ("int č;\n", &b"int"[..], 8));
        // nothing is replaced by a new file or a move
        assert!(w.create(&a, false).unwrap_err().contains("a.c already exists") && w.create(&d.join("src"), true).is_err());
        w.write(&d.join("b.c"), b"\xff").unwrap();
        assert!(w.rename(&a, &d.join("b.c")).is_err() && w.rename(&d.join("src"), &sub.join("src")).is_err());
        assert!(w.read_text(&d.join("b.c")).unwrap_err().contains("UTF-8"));

        w.rename(&a, &sub.join("a.c")).unwrap();
        w.rename(&d.join("src"), &d.join("lib")).unwrap();
        assert_eq!(w.read_text(&d.join("lib/deep/a.c")).unwrap(), "int č;\n");
        assert!(w.kind(&a).is_none() && w.kind(&sub).is_none());
        let mut all: Vec<(PathBuf, Kind)> = w.list(d).unwrap().into_iter().map(|e| (e.path, e.kind)).collect();
        all.sort_by(|x, y| x.0.cmp(&y.0));
        assert_eq!(all, [(d.join("b.c"), Kind::File), (d.join("lib"), Kind::Folder)]);

        w.trash(&d.join("lib")).unwrap();
        assert!(w.kind(&d.join("lib/deep/a.c")).is_none() && w.trash(&d.join("lib")).is_err());
    }

    #[test]
    fn the_disk_and_memory_keep_the_same_rules() {
        let d = std::env::temp_dir().canonicalize().unwrap().join(format!("mpsde-workspace-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        keeps_the_rules(&Workspace::default(), &d);
        std::fs::remove_dir_all(&d).unwrap();
        let w = Workspace(Arc::new(Memory::default()));
        w.create_folders(&d).unwrap();
        keeps_the_rules(&w, &d);
        assert!(!d.exists());
    }

    #[cfg(unix)]
    #[test]
    fn links_on_the_disk_say_what_they_lead_to() {
        let d = std::env::temp_dir().canonicalize().unwrap().join(format!("mpsde-workspace-links-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("src")).unwrap();
        std::fs::write(d.join("a.c"), "").unwrap();
        for (to, link) in [("src", "folder"), ("a.c", "file"), ("gone", "nothing"), (".", "src/up")] {
            std::os::unix::fs::symlink(d.join(to), d.join(link)).unwrap();
        }
        let w = Workspace::default();
        assert_eq!(["folder", "file", "nothing"].map(|l| w.kind(&d.join(l))), [Some(Kind::FolderLink), Some(Kind::FileLink), Some(Kind::FileLink)]);
        assert!(w.is_folder(&d.join("folder")) && w.is_file(&d.join("file")) && !w.is_file(&d.join("nothing")));
        assert!(w.leads_up(&d.join("src/up"), &d.join("src")) && !w.leads_up(&d.join("folder"), &d));
        // the link goes, what it leads to stays
        w.trash(&d.join("folder")).unwrap();
        assert!(d.join("src").is_dir() && w.kind(&d.join("folder")).is_none());
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn a_project_works_without_a_folder_on_the_disk() {
        let d = std::env::temp_dir().canonicalize().unwrap().join(format!("mpsde-workspace-none-{}", std::process::id()));
        let w = Workspace(Arc::new(Memory::default()));
        for (f, text) in [
            ("t.mpsde", "name = \"t\"\n[build]\ncommand = \"make\"\nelf = \"t.elf\"\n[syslog]\nheader = \"src/syslog.h\"\n"),
            ("src/main.c", "int main;\r\n"),
            ("src/syslog.h", "typedef enum { LOG_MOTOR = 3 } LogModule_t;"),
            ("mpsde-mods/plot/mod.toml", "name = \"Plot\"\n"),
            ("mpsde-mods/plot/view.rhai", "heading(\"one\");"),
        ] {
            w.create_folders(d.join(f).parent().unwrap()).unwrap();
            w.write(&d.join(f), text.as_bytes()).unwrap();
        }
        let project = d.join("t.mpsde");
        assert!(Config::load(&project).is_err());
        let mut app = App::new_in(w.clone(), Config::load_from(&w, &project).unwrap(), egui::Context::default());
        app.finish_scan();
        assert_eq!((app.tree.all_files().len(), app.sources.len(), app.modules.clone()), (5, 2, vec![(3, "LOG_MOTOR".to_string())]));

        // typed, saved with its line ends, and changed by someone else
        let main = d.join("src/main.c");
        app.source.open(&main);
        assert_eq!(app.source.buf.text, "int main;\n");
        app.source.buf.text = "int two;\n".into();
        app.source.on_edit();
        assert!(app.save_file(&main, false), "{}", app.status);
        assert_eq!(w.read_text(&main).unwrap(), "int two;\r\n");
        app.source.buf.text = "mine\n".into();
        app.source.on_edit();
        w.write(&main, b"theirs\n").unwrap();
        assert!(!app.save_file(&main, false) && app.source.buf.conflict);
        app.reload_file(&main);
        assert_eq!((app.source.buf.text.as_str(), app.source.peek(&d.join("src/syslog.h")).unwrap().1), ("theirs\n", false));

        // the Files list
        app.create(&Creating { dir: d.join("src"), folder: true, name: "hal".into() });
        app.create(&Creating { dir: d.join("src/hal"), folder: false, name: "spi.c".into() });
        app.rename_path(&d.join("src/hal"), "drivers");
        assert_eq!(app.source.path, Some(d.join("src/drivers/spi.c")));
        app.move_into(&main, &d);
        app.ask_delete(&d.join("src/drivers"));
        assert!(app.message.take().unwrap().text.starts_with("The folder and everything in it"));
        app.accept(Offer::Delete(d.join("src/drivers")));
        app.finish_scan();
        assert!(w.is_file(&d.join("main.c")) && w.kind(&d.join("src/drivers")).is_none() && app.source.path.is_none(), "{}", app.status);
        assert_eq!(app.sources, [d.join("main.c"), d.join("src/syslog.h")]);

        // mods, and the project file
        assert_eq!(app.mods.list.iter().map(|m| (m.title(), m.error.clone())).collect::<Vec<_>>(), [("Plot", None)]);
        let args = serde_json::json!({ "mod": "map", "file": "mod.toml", "content": "name = \"Map\"\n" });
        app.mcp("write_mod_file", &args).unwrap();
        assert_eq!(app.mcp("read_mod_file", &args).unwrap()["content"], "name = \"Map\"\n");
        crate::mods::create(&w, &app.mods.dir, "new").unwrap();
        app.mods.reload();
        assert_eq!(app.mods.list.len(), 3);
        app.enable_software_breakpoints();
        assert!(Config::load_from(&w, &project).unwrap().software_breakpoints && app.cfg.software_breakpoints);
        assert!(!d.exists());
    }
}
