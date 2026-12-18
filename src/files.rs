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

pub fn is_code(p: &Path) -> bool {
    matches!(p.extension().and_then(|x| x.to_str()), Some("c" | "h" | "s" | "S" | "inc"))
}
