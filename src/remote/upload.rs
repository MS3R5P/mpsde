// Fills an empty project on a server with a folder of this PC. First it is looked through: what
// stays here and what the server would refuse is said before anything is sent.

use crate::project::{Paths, ProjectFile};
use crate::remote::api::{BRANCH_FILES, BRANCH_FOLDERS, BRANCH_SIZE, Content, FILE_SIZE, Manifest, Place, Project, Sha};
use crate::remote::client::{Client, Trouble};
use crate::remote::names::{self, Clashes};
use std::collections::{BTreeMap, HashMap};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

pub struct Plan {
    pub dir: PathBuf,
    pub files: Vec<Item>,
    // the empty ones
    pub folders: Vec<String>,
    pub size: u64,
    // what stays on this PC, and why
    pub left_out: Vec<(String, &'static str)>,
    // what has to be put right first: nothing is sent while there is any
    pub problems: Vec<String>,
    // where this PC has its tools: they stay here
    pub paths: Paths,
}

pub struct Item {
    pub path: String,
    pub from: PathBuf,
    pub executable: bool,
    // the .mpsde file without its [paths]
    text: Option<String>,
}

const HIDDEN: &str = "hidden";
const BUILD: &str = "a build folder";
const LINK: &str = "a link";
const OTHER: &str = "not a file";

// Only what is there.
pub fn walk(dir: &Path) -> Plan {
    let mut p = Plan { dir: dir.into(), files: Vec::new(), folders: Vec::new(), size: 0, left_out: Vec::new(), problems: Vec::new(), paths: Paths::default() };
    p.folder(dir, "");
    p
}

pub fn look(dir: &Path) -> Plan {
    let mut p = walk(dir);
    let projects: Vec<usize> = (0..p.files.len()).filter(|i| names::is_project_name(&p.files[*i].path) && !p.files[*i].path.contains('/')).collect();
    match projects[..] {
        [i] => p.project_file(i),
        [] => p.problems.push("The folder has no .mpsde file. Choose the folder of an MPSDE project, or make one there with New project.".into()),
        _ => p.problems.push("The folder has more than one .mpsde file. A project on a server has one: move the others away.".into()),
    }
    if p.size > BRANCH_SIZE {
        p.problems.push(format!("All files together have {} MB, and a server takes 200.", p.size / 1024 / 1024));
    }
    if p.folders.len() > BRANCH_FOLDERS {
        p.problems.push(format!("There are {} empty folders, and a server takes {BRANCH_FOLDERS}.", p.folders.len()));
    }
    let mut c = Clashes::default();
    for (path, folder) in p.files.iter().map(|f| (&f.path, false)).chain(p.folders.iter().map(|f| (f, true))) {
        if let Err(e) = c.add(path, folder) {
            p.problems.push(format!("{e}."));
        }
    }
    p
}

impl Plan {
    fn folder(&mut self, dir: &Path, at: &str) {
        let list = match std::fs::read_dir(dir) {
            Ok(l) => l,
            Err(e) => return self.problems.push(format!("{}: {e}.", if at.is_empty() { "The folder" } else { at })),
        };
        let mut all: Vec<_> = list.flatten().collect();
        all.sort_by_key(|e| e.file_name());
        let before = self.files.len() + self.folders.len();
        for e in all {
            if self.files.len() > BRANCH_FILES {
                let text = format!("There are more than {BRANCH_FILES} files, the most a server takes.");
                if self.problems.last() != Some(&text) {
                    self.problems.push(text);
                }
                return;
            }
            let Ok(name) = e.file_name().into_string() else {
                self.problems.push(format!("{at}{}: its name is not valid text.", e.file_name().to_string_lossy()));
                continue;
            };
            // macOS disks may have the accents of a name apart from their letters
            let path = format!("{at}{}", names::nfc(&name));
            let kind = e.file_type();
            let folder = kind.as_ref().is_ok_and(|k| k.is_dir());
            let why = match &kind {
                _ if name.starts_with('.') => Some(HIDDEN),
                Ok(k) if k.is_symlink() => Some(LINK),
                Ok(_) if folder && names::is_build_folder(&name) => Some(BUILD),
                Ok(k) if folder || k.is_file() => None,
                _ => Some(OTHER),
            };
            if let Some(why) = why {
                self.left_out.push((if folder { format!("{path}/") } else { path }, why));
                continue;
            }
            if let Err(e) = names::check(&path, folder) {
                self.problems.push(format!("{path}: {e}."));
                continue;
            }
            if folder {
                self.folder(&e.path(), &format!("{path}/"));
                continue;
            }
            match e.metadata() {
                Ok(m) if m.len() > FILE_SIZE => self.problems.push(format!("{path} has {} MB, and a server takes files up to 20.", m.len() / 1024 / 1024)),
                Ok(m) => {
                    self.size += m.len();
                    self.files.push(Item { path, from: e.path(), executable: m.permissions().mode() & 0o111 != 0, text: None });
                }
                Err(e) => self.problems.push(format!("{path}: {e}.")),
            }
        }
        // nothing in it that goes to the server
        if self.files.len() + self.folders.len() == before && !at.is_empty() {
            self.folders.push(at.trim_end_matches('/').into());
        }
    }

    fn project_file(&mut self, i: usize) {
        let f = &mut self.files[i];
        let made = std::fs::read_to_string(&f.from).map_err(|e| e.to_string()).and_then(|t| toml::from_str::<ProjectFile>(&t).map_err(|e| e.message().to_string())).and_then(|mut file| {
            let paths = std::mem::take(&mut file.paths);
            let text = file.to_text()?;
            names::check_project(&text)?;
            Ok((text, paths))
        });
        match made {
            Ok((text, paths)) => {
                f.text = Some(text);
                // relative ones were meant from this folder
                let full = |p: Option<String>| p.filter(|p| !p.trim().is_empty()).map(|p| crate::elf::normalize(&self.dir.join(p)).to_string_lossy().into_owned());
                self.paths = Paths {
                    mdb: full(paths.mdb),
                    toolchain_bin: full(paths.toolchain_bin),
                    toolchain_prefix: paths.toolchain_prefix,
                    pack: full(paths.pack),
                    sfr_header: full(paths.sfr_header),
                    sfr_linker_script: full(paths.sfr_linker_script),
                    device_edc: full(paths.device_edc),
                };
            }
            Err(e) => self.problems.push(format!("{}: {e}.", f.path)),
        }
    }

    // Waits for the server: not for the window's thread.
    pub fn send(&self, client: &Client, project: &Project, say: impl Fn(String)) -> Result<(), Trouble> {
        let here = |p: &str, e: &dyn std::fmt::Display| Trouble::Here(format!("{p}: {e}"));
        let mut contents: HashMap<Sha, Content> = HashMap::new();
        let mut files = Vec::new();
        let mut size = 0;
        say("reading the files".into());
        for f in &self.files {
            let content: Content = match &f.text {
                Some(t) => t.as_bytes().into(),
                None => {
                    // it was looked at a moment ago
                    let m = f.from.symlink_metadata().map_err(|e| here(&f.path, &e))?;
                    if !m.is_file() || m.len() > FILE_SIZE {
                        return Err(here(&f.path, &"it changed meanwhile, start again"));
                    }
                    std::fs::read(&f.from).map_err(|e| here(&f.path, &e))?.into()
                }
            };
            size += content.len() as u64;
            if size > BRANCH_SIZE {
                return Err(here(&f.path, &"the folder has more than 200 MB now"));
            }
            let sha = Sha::of(&content);
            files.push(Manifest { path: f.path.clone(), sha256: sha.clone(), executable: f.executable });
            contents.insert(sha, content);
        }
        let contents: Vec<(Sha, Content)> = contents.into_iter().collect();
        let mb = |n: u64| format!("{:.1}", n as f64 / 1e6);
        let all: u64 = contents.iter().map(|c| c.1.len() as u64).sum();
        say(format!("sending {} files, {} MB", files.len(), mb(all)));
        client.store(&project.id, &contents, |n| say(format!("sending {} files, {} of {} MB", files.len(), mb(n), mb(all))))?;
        say("the server puts the files into the project".into());
        let Err(e) = client.upload(&project.id, &files, &self.folders) else { return Ok(()) };
        if !e.is_lost() {
            return Err(e);
        }
        // no answer: is it done?
        let there = client.snapshot(&Place { project: project.id.clone(), branch: project.main.clone() })?;
        let there: BTreeMap<&str, &Sha> = there.files.iter().map(|f| (f.path.as_str(), &f.sha256)).collect();
        if there.len() == files.len() && files.iter().all(|f| there.contains_key(f.path.as_str())) { Ok(()) } else { Err(e) }
    }
}
