// A project is one .mpsde file (TOML). Relative paths in it are relative to the file's folder.
// What it leaves out is found automatically: MDB, the compiler and the device pack.

use crate::autobuild;
use crate::family::Family;
use crate::icsp;
use crate::workspace::Workspace;
use serde::{Deserialize, Serialize};
use crate::device::{self, Breakpoints};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub const EXTENSION: &str = "mpsde";
pub const TOOLS: [&str; 9] = ["pickit5", "pickit4", "pickit3", "icd5", "icd4", "ice4", "snap", "pkob4", "sim"];
pub const OWN_OPTIONS: [&str; 3] = ["poweroptions.powerenable", "voltagevalue", "debugoptions.useswbreakpoints"];
pub const VOLTAGE_RANGE: std::ops::RangeInclusive<f64> = 1.2..=5.5;

// The file as written. Saved back as it is, so relative paths stay relative.
#[derive(Serialize, Deserialize, Clone, PartialEq, Default, Debug)]
#[serde(default)]
pub struct ProjectFile {
    pub name: String,
    pub pic: String,
    // folder of this project's mods (screens made of mod.toml + a script); default mpsde-mods
    #[serde(skip_serializing_if = "String::is_empty")]
    pub mods: String,
    pub tool: Tool,
    pub build: Build,
    // more MDB tool options, sent as `set <key> <value>` before connecting
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub mdb_options: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub syslog: Option<Syslog>,
    #[serde(skip_serializing_if = "Paths::is_empty")]
    pub paths: Paths,
}

// What programs and debugs the chip.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Default, Debug)]
#[serde(rename_all = "lowercase")]
pub enum DebugWith {
    // Microchip's, with its probes and simulator
    #[default]
    Mdb,
    // the OPEN-ICSP box, without MDB
    OpenIcsp,
}

impl DebugWith {
    pub const ALL: [DebugWith; 2] = [DebugWith::Mdb, DebugWith::OpenIcsp];

    pub fn label(self) -> &'static str {
        match self {
            DebugWith::Mdb => "MDB (official)",
            DebugWith::OpenIcsp => icsp::NAME,
        }
    }

    fn is_mdb(&self) -> bool {
        *self == DebugWith::Mdb
    }
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(default)]
pub struct Tool {
    #[serde(skip_serializing_if = "DebugWith::is_mdb")]
    pub debugger: DebugWith,
    // MDB's probe; kept while OPEN-ICSP is chosen
    pub hwtool: String,
    pub power_target: bool,
    pub voltage: f64,
    // breakpoints written into flash: no hardware limit, but each set/clear rewrites a flash page
    pub software_breakpoints: bool,
    // the chip's hardware breakpoint units (datasheet "Debugger Development Support"). Complex ones
    // can also watch data (break on read/write of a variable, value, pass count); simple ones only
    // stop at a program address. Missing: complex from the device's EDC file, simple 0.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub complex_breakpoints: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub simple_breakpoints: Option<u32>,
}

impl Default for Tool {
    fn default() -> Tool {
        Tool { debugger: DebugWith::Mdb, hwtool: "pickit5".into(), power_target: false, voltage: 3.3, software_breakpoints: false, complex_breakpoints: None, simple_breakpoints: None }
    }
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(default)]
pub struct Build {
    // empty together with `elf`: worked out from the chip (autobuild.rs)
    pub command: String,
    // what Clean and build runs first. Unset: worked out from the command when that is make or cmake.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clean: Option<String>,
    pub elf: String,
    // what Program writes when the ELF is not the whole firmware (a bootloader and an application,
    // the secure and non-secure halves of a TrustZone chip): the combined hex. Unset: MPLAB X's
    // unified hex next to the ELF, else the ELF.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    // Program builds first. Unset: yes, when there is something to build (`builds_first`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub build_before_program: Option<bool>,
    // folder the compiler ran in: DWARF file names are relative to it
    pub source_root: String,
    // -D macros the build passes (NAME or NAME=value), for greying inactive #if branches.
    // __DEBUG is found on its own: a debug build leaves it in the ELF.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub defines: Vec<String>,
}

impl Build {
    // Nothing of its own: MPSDE builds. With only an ELF set, that file is programmed as it is.
    pub fn is_automatic(&self) -> bool {
        self.command.trim().is_empty() && self.elf.trim().is_empty()
    }

    // What is really run and programmed: `command` is the chip's automatic one, if there is one.
    pub fn with_automatic(&self, command: Option<&str>) -> Build {
        let mut b = self.clone();
        if let Some(c) = command.filter(|_| self.is_automatic()) {
            b.command = c.into();
            b.elf = autobuild::ELF.into();
            b.clean.get_or_insert(autobuild::CLEAN.into());
        }
        b
    }

    pub fn clean_command(&self) -> Option<String> {
        let own = self.clean.as_deref().map(str::trim).filter(|c| !c.is_empty());
        own.map(String::from).or_else(|| clean_for(&self.command))
    }

    // What Program does when the project does not say: build first, unless there is no build command
    // or an ELF was chosen as the thing to program. That one is written as it is.
    pub fn builds_by_default(&self) -> bool {
        let elf = |p: &String| Path::new(p.trim()).extension().is_some_and(|x| x.eq_ignore_ascii_case("elf"));
        !self.command.trim().is_empty() && !self.image.as_ref().is_some_and(elf)
    }

    pub fn builds_first(&self) -> bool {
        !self.command.trim().is_empty() && self.build_before_program.unwrap_or_else(|| self.builds_by_default())
    }
}

// `make debug -j8` -> `make -j8 clean`: the same makefile and options with another target. None for
// anything that is not plainly make or cmake: what a script leaves behind is not known here.
fn clean_for(command: &str) -> Option<String> {
    if command.contains(['"', '\'', '\\', '`', '$', ';', '|', '<', '>', '\n']) {
        return None;
    }
    let mut out = Vec::new();
    let mut found = false;
    for part in command.split("&&").map(str::trim) {
        let words: Vec<&str> = part.split_whitespace().collect();
        // CC=xc16-gcc make
        let at = words.iter().position(|w| !w.contains('='))?;
        let name = Path::new(words[at]).file_name()?.to_str()?;
        let mut keep: Vec<&str> = words[..=at].to_vec();
        let mut rest = words[at + 1..].iter().copied();
        match name {
            "cd" => keep = words,
            "make" | "gmake" | "gnumake" => {
                let mut x = false;
                while let Some(w) = rest.next() {
                    if matches!(w, "-C" | "-f" | "-I") {
                        keep.push(w);
                        keep.push(rest.next()?);
                        x |= w == "-f" && keep.last().is_some_and(|f| f.starts_with("nbproject/"));
                    } else if w.starts_with('-') || w.contains('=') {
                        keep.push(w);
                    }
                }
                // MPLAB X's own makefiles have their own name for it
                keep.push(if x { ".clean-conf" } else { "clean" });
                found = true;
            }
            "cmake" if words.get(at + 1) == Some(&"--build") => {
                keep.extend(["--build", words.get(at + 2)?]);
                if let Some(i) = words.iter().position(|w| *w == "--config" || *w == "--preset") {
                    keep.extend([words[i], words.get(i + 1)?]);
                }
                keep.extend(["--target", "clean"]);
                found = true;
            }
            _ => return None,
        }
        out.push(keep.join(" "));
    }
    found.then(|| out.join(" && "))
}

impl Default for Build {
    fn default() -> Build {
        Build { command: String::new(), clean: None, elf: String::new(), image: None, build_before_program: None, source_root: ".".into(), defines: Vec::new() }
    }
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Default, Debug)]
#[serde(default)]
pub struct Paths {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mdb: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub toolchain_bin: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub toolchain_prefix: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pack: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sfr_header: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sfr_linker_script: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device_edc: Option<String>,
}

impl Paths {
    fn is_empty(&self) -> bool {
        *self == Paths::default()
    }
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(default)]
pub struct Syslog {
    pub header: String,
    pub module_enum: String,
    pub store: String,
    pub head: String,
    pub used: String,
    // runtime ring length (init clamps it to the array size)
    pub size: String,
}

impl Default for Syslog {
    fn default() -> Syslog {
        Syslog {
            header: "syslog.h".into(),
            module_enum: "LogModule_t".into(),
            store: "store".into(),
            head: "store_head".into(),
            used: "store_used".into(),
            size: "store_size".into(),
        }
    }
}

impl ProjectFile {
    pub fn new(name: &str) -> ProjectFile {
        ProjectFile { name: name.into(), ..Default::default() }
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        self.save_to(&Workspace::default(), path)
    }

    pub fn to_text(&self) -> Result<String, String> {
        let body = toml::to_string_pretty(self).map_err(|e| e.to_string())?;
        Ok(format!("# MPSDE project. Relative paths are relative to this file.\n{body}"))
    }

    pub fn save_to(&self, files: &Workspace, path: &Path) -> Result<(), String> {
        let text = self.to_text()?;
        files.write(path, text.as_bytes()).map_err(|e| format!("{}: {e}", path.display()))
    }
}

// The project with every path made absolute and the missing ones found.
#[derive(Clone)]
pub struct Config {
    pub path: PathBuf,
    pub dir: PathBuf,
    pub file: ProjectFile,
    pub name: String,
    pub device: String,
    // from the chip name; None when it is empty or not a PIC MDB knows
    pub family: Option<Family>,
    pub debugger: DebugWith,
    // MDB's name of the probe, or OPEN-ICSP
    pub tool: String,
    pub power_target: bool,
    pub voltage: f64,
    pub software_breakpoints: bool,
    pub elf: PathBuf,
    // the file Program writes, when the project names one
    pub own_image: Option<PathBuf>,
    // the file's [build], or the automatic one
    pub build: Build,
    // the build command for this chip, or what is missing for one
    pub automatic: Result<String, String>,
    pub source_root: PathBuf,
    pub mdb: Option<PathBuf>,
    pub toolchain_bin: Option<PathBuf>,
    pub toolchain_prefix: String,
    // the device pack (DFP) that has this chip
    pub pack: Option<PathBuf>,
    pub sfr_header: Option<PathBuf>,
    pub sfr_linker_script: Option<PathBuf>,
    pub device_edc: Option<PathBuf>,
    pub complex_breakpoints: Option<u32>,
    pub simple_breakpoints: Option<u32>,
    pub mdb_options: Vec<(String, String)>,
    pub syslog: Option<Syslog>,
    pub mods_dir: PathBuf,
}

impl Config {
    pub fn load(path: &Path) -> Result<Config, String> {
        Config::load_from(&Workspace::default(), path)
    }

    pub fn load_from(files: &Workspace, path: &Path) -> Result<Config, String> {
        let path = &files.canonical(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let text = files.read_text(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let file: ProjectFile = toml::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(Config::resolve(file, path))
    }

    pub fn resolve(file: ProjectFile, path: &Path) -> Config {
        let dir = path.parent().unwrap_or(Path::new(".")).to_path_buf();
        let abs = |s: &str| crate::elf::normalize(&dir.join(s));
        let opt = |s: &Option<String>| s.as_deref().filter(|s| !s.trim().is_empty()).map(abs);

        let device = file.pic.trim().to_string();
        let family = Family::of(&device);
        let mdb = opt(&file.paths.mdb).or_else(find_mdb);
        let (toolchain_bin, found_prefix) = match opt(&file.paths.toolchain_bin) {
            Some(b) => {
                let p = prefix_in(&b);
                (Some(b), p)
            }
            None => find_toolchain(family).map_or((None, family.map_or("xc-dsc", |f| f.compilers()[0]).to_string()), |(b, p)| (Some(b), p)),
        };
        let pack = opt(&file.paths.pack).or_else(|| find_pack(&device, mdb.as_deref()));
        let sfr_header = opt(&file.paths.sfr_header).or_else(|| family?.header(pack.as_ref()?, &device));
        let syslog = file.syslog.clone().map(|mut s| {
            s.header = abs(&s.header).to_string_lossy().into_owned();
            s
        });
        // power and breakpoints have their own fields; a free-form option must not switch them
        let mdb_options = file
            .mdb_options
            .iter()
            .filter(|(k, _)| !OWN_OPTIONS.contains(&k.as_str()))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let name = if file.name.is_empty() { path.file_stem().map_or(String::new(), |s| s.to_string_lossy().into_owned()) } else { file.name.clone() };
        let mut cfg = Config {
            path: path.to_path_buf(),
            name,
            device,
            family,
            debugger: file.tool.debugger,
            tool: if file.tool.debugger == DebugWith::OpenIcsp { icsp::NAME.into() } else { file.tool.hwtool.trim().to_string() },
            // the box does not power the target
            power_target: file.tool.power_target && file.tool.debugger == DebugWith::Mdb,
            voltage: file.tool.voltage,
            software_breakpoints: file.tool.software_breakpoints,
            elf: PathBuf::new(),
            own_image: opt(&file.build.image),
            build: Build::default(),
            automatic: Err(String::new()),
            source_root: abs(&file.build.source_root),
            mdb,
            toolchain_bin,
            toolchain_prefix: file.paths.toolchain_prefix.clone().filter(|p| !p.is_empty()).unwrap_or(found_prefix),
            pack,
            sfr_header,
            sfr_linker_script: opt(&file.paths.sfr_linker_script),
            device_edc: opt(&file.paths.device_edc),
            complex_breakpoints: file.tool.complex_breakpoints,
            simple_breakpoints: file.tool.simple_breakpoints,
            mdb_options,
            syslog,
            mods_dir: abs(if file.mods.trim().is_empty() { "mpsde-mods" } else { file.mods.trim() }),
            dir,
            file,
        };
        cfg.automatic = autobuild::command(&cfg);
        cfg.build = cfg.file.build.with_automatic(cfg.automatic.as_deref().ok());
        if !cfg.build.elf.is_empty() {
            cfg.elf = crate::elf::normalize(&cfg.dir.join(&cfg.build.elf));
        }
        cfg
    }

    // Why there is nothing to build with, for the places that need a build.
    pub fn no_build(&self) -> Option<String> {
        if !self.build.command.trim().is_empty() {
            return None;
        }
        Some(match &self.automatic {
            Err(why) => format!("No build command: {why} (Settings > Project)"),
            Ok(_) => "No build command: the project only names an ELF (Settings > Project)".into(),
        })
    }

    // What Program writes: the project's own image, else the unified hex MPLAB X makes from a project
    // and its loadables (app.production.elf -> app.production.unified.hex), else the ELF. A unified
    // hex older than the ELF is from an earlier build.
    pub fn image(&self) -> PathBuf {
        if let Some(p) = &self.own_image {
            return p.clone();
        }
        let time = |p: &Path| p.metadata().and_then(|m| m.modified()).ok();
        let unified = self.elf.with_extension("unified.hex");
        match (time(&unified), time(&self.elf)) {
            (Some(u), Some(e)) if u >= e => unified,
            _ => self.elf.clone(),
        }
    }

    // The compiler driver: xc8-cc for XC8, <prefix>-gcc for the others.
    pub fn compiler(&self) -> PathBuf {
        let name = if self.toolchain_prefix == "xc8" { "xc8-cc".to_string() } else { format!("{}-gcc", self.toolchain_prefix) };
        match &self.toolchain_bin {
            Some(b) => b.join(name),
            None => name.into(),
        }
    }

    // nm or readelf. XC8 has neither: any GNU binutils read its ELF, so take the ones on PATH,
    // else another XC compiler's (XC32's read every PIC's ELF).
    pub fn binutil(&self, tool: &str) -> PathBuf {
        let own = self.toolchain_bin.as_ref().map(|b| b.join(format!("{}-{tool}", self.toolchain_prefix)));
        if let Some(p) = own.as_ref().filter(|p| exe_exists(p)) {
            return p.clone();
        }
        if let Some(p) = on_path(tool) {
            return p;
        }
        for c in ["xc32", "xc-dsc", "xc16"] {
            for root in microchip_roots() {
                if let Some(v) = newest(&root.join(c)) {
                    let p = v.join("bin").join(format!("{c}-{tool}"));
                    if exe_exists(&p) {
                        return p;
                    }
                }
            }
        }
        own.unwrap_or_else(|| tool.into())
    }

    // The linker script with the SFR addresses (PIC24/dsPIC only: the others have them in the header).
    pub fn linker_script(&self) -> Option<PathBuf> {
        if self.sfr_linker_script.is_some() {
            return self.sfr_linker_script.clone();
        }
        self.family?.sfr_linker_script(self.sfr_header.as_ref()?)
    }

    // The device's EDC file: <pack>/edc/<DEVICE>.PIC
    // The chip's breakpoints with this tool, when Microchip's files tell.
    pub fn breakpoints(&self) -> Option<Breakpoints> {
        if self.debugger == DebugWith::OpenIcsp {
            return icsp::can_debug(&self.device).then_some(icsp::BREAKPOINTS);
        }
        let table = self.mdb.as_deref().and_then(|m| device::breakpoints(m, &self.device, &self.tool));
        // the device file lists all of them only for 8-bit chips
        let listed = || device::hw_breakpoints(&self.edc_path()?).filter(|_| self.family == Some(Family::Pic8));
        table.or_else(|| Some(Breakpoints { complex: listed()?, simple: 0, software: None }))
    }

    pub fn edc_path(&self) -> Option<PathBuf> {
        if self.device_edc.is_some() {
            return self.device_edc.clone();
        }
        Some(self.pack.as_ref()?.join("edc").join(format!("{}.PIC", self.device.to_uppercase())))
    }

    // -mcpu/-mprocessor and -mdfp for the compiler, when the chip and its pack are known.
    pub fn chip_flags(&self) -> Option<Vec<String>> {
        let f = self.family?;
        Some(vec![f.cpu_flag(&self.device), format!("-mdfp={}", f.dfp(self.pack.as_ref()?).display())])
    }
}

// Store a picked path relative to the project folder when it is inside it.
pub fn relative_to(dir: &Path, p: &Path) -> String {
    match p.strip_prefix(dir) {
        Ok(r) if r.as_os_str().is_empty() => ".".into(),
        Ok(r) => r.to_string_lossy().into_owned(),
        Err(_) => p.to_string_lossy().into_owned(),
    }
}

// ---- finding the Microchip installation

// Where Microchip's installers put MPLAB X, the XC compilers and packs: /Applications/microchip on
// macOS, /opt/microchip on Linux, ~/microchip for an install without root. MPSDE_MICROCHIP_DIR
// points at another install folder.
pub fn microchip_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(d) = std::env::var_os("MPSDE_MICROCHIP_DIR").filter(|d| !d.is_empty()) {
        roots.push(PathBuf::from(d));
    }
    roots.push(PathBuf::from(if cfg!(target_os = "macos") { "/Applications/microchip" } else { "/opt/microchip" }));
    if let Some(home) = home() {
        roots.push(home.join("microchip"));
    }
    roots
}

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").filter(|h| !h.is_empty()).map(PathBuf::from)
}

fn exe_exists(p: &Path) -> bool {
    p.is_file()
}

fn on_path(tool: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?).map(|d| d.join(tool)).find(|p| exe_exists(p))
}

fn version_key(name: &str) -> Vec<u32> {
    name.split(|c: char| !c.is_ascii_digit()).filter(|s| !s.is_empty()).filter_map(|s| s.parse().ok()).collect()
}

// The child folder with the highest version number (v6.35, 1.15.423, ...).
fn newest(dir: &Path) -> Option<PathBuf> {
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.trim_start_matches('v').starts_with(|c: char| c.is_ascii_digit())))
        .max_by_key(|p| version_key(&p.file_name().unwrap().to_string_lossy()))
}

// MDB from an MPLAB X install, from a trimmed MDB-only tree (<root>/mdb/vX/bin/mdb), or `mdb`
// on PATH.
pub fn find_mdb() -> Option<PathBuf> {
    let roots = microchip_roots();
    roots
        .iter()
        .find_map(|root| Some(newest(&root.join("mplabx"))?.join("mplab_platform/bin/mdb.sh")).filter(|p| p.exists()))
        .or_else(|| roots.iter().find_map(|root| Some(newest(&root.join("mdb"))?.join("bin/mdb")).filter(|p| exe_exists(p))))
        .or_else(|| on_path("mdb"))
}

// The newest installed compiler for the family (any compiler when the chip is not set yet), as
// its bin folder and tool prefix.
pub fn find_toolchain(family: Option<Family>) -> Option<(PathBuf, String)> {
    let wanted: &[&str] = family.map_or(&["xc-dsc", "xc16", "xc32", "xc8"], |f| f.compilers());
    wanted.iter().find_map(|c| {
        microchip_roots().iter().find_map(|root| {
            let bin = newest(&root.join(c))?.join("bin");
            exe_exists(&bin.join(driver(c))).then(|| (bin, c.to_string()))
        })
    })
}

fn driver(prefix: &str) -> String {
    if prefix == "xc8" { "xc8-cc".into() } else { format!("{prefix}-gcc") }
}

// Which compiler a bin folder belongs to, by its driver.
fn prefix_in(bin: &Path) -> String {
    ["xc-dsc", "xc16", "xc32", "xc8"].iter().find(|c| bin.join(driver(c)).exists()).unwrap_or(&"xc-dsc").to_string()
}

// The trailing version of a pack folder: 1.32.471 in Microchip.PIC16F1xxxx_DFP.1.32.471 or in .../1.32.471
fn pack_version(dir: &Path) -> Vec<u32> {
    let name = dir.file_name().map_or(String::new(), |n| n.to_string_lossy().into_owned());
    let parts: Vec<&str> = name.split('.').collect();
    let start = parts.iter().rposition(|p| !p.chars().all(|c| c.is_ascii_digit()) || p.is_empty()).map_or(0, |i| i + 1);
    parts[start..].iter().filter_map(|p| p.parse().ok()).collect()
}

// Every installed pack, newest version of each. Packs live next to MPLAB X (<mplabx>/vX/packs),
// in ~/.mchp_packs, and in <root>/packs, either as Microchip/<Family>/<version> or as
// Microchip.<Family>.<version>.
pub fn installed_packs(mdb: Option<&Path>) -> Vec<PathBuf> {
    let mut nested: Vec<PathBuf> = Vec::new();
    let mut flat: Vec<PathBuf> = Vec::new();
    // the packs of the install MDB belongs to: the folder above it that has packs/
    if let Some(m) = mdb.and_then(|m| m.canonicalize().ok()).and_then(|m| m.ancestors().find(|a| a.join("packs/Microchip").is_dir()).map(Path::to_path_buf)) {
        nested.push(m.join("packs/Microchip"));
    }
    for root in microchip_roots() {
        if let Some(x) = newest(&root.join("mplabx")) {
            nested.push(x.join("packs/Microchip"));
        }
        nested.push(root.join("packs/Microchip"));
        flat.push(root.join("packs"));
    }
    if let Some(h) = home() {
        nested.push(h.join(".mchp_packs/Microchip"));
    }
    let mut out = Vec::new();
    for dir in nested {
        let Ok(families) = std::fs::read_dir(&dir) else { continue };
        out.extend(families.flatten().filter_map(|f| newest(&f.path())));
    }
    for dir in flat {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        let mut best: std::collections::HashMap<String, PathBuf> = std::collections::HashMap::new();
        for e in entries.flatten() {
            let p = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            if !p.is_dir() || !name.starts_with("Microchip.") {
                continue;
            }
            let v = pack_version(&p);
            let family = name.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.').to_string();
            if best.get(&family).is_none_or(|b| pack_version(b) < v) {
                best.insert(family, p);
            }
        }
        out.extend(best.into_values());
    }
    out.sort();
    out.dedup();
    out
}

// The folder of a pack that has the chip's files: the pack itself, or the chip series' folder in it.
fn device_folder(pack: &Path, edc: &str) -> Option<PathBuf> {
    let has = |d: &Path| d.join("edc").join(edc).is_file();
    if has(pack) {
        return Some(pack.to_path_buf());
    }
    std::fs::read_dir(pack).ok()?.flatten().map(|e| e.path()).find(|d| has(d))
}

// The newest installed pack that has the chip. Its EDC file is <pack>/edc/<DEVICE>.PIC, or for the
// Arm chips one folder deeper, <pack>/PIC32CK-SG01/edc/<DEVICE>.PIC: then that folder is the one
// with the headers, and the one -mdfp= takes.
pub fn find_pack(device: &str, mdb: Option<&Path>) -> Option<PathBuf> {
    if device.trim().is_empty() {
        return None;
    }
    let edc = format!("{}.PIC", device.trim().to_uppercase());
    installed_packs(mdb).into_iter().filter_map(|p| Some((pack_version(&p), device_folder(&p, &edc)?))).max_by(|a, b| a.0.cmp(&b.0)).map(|(_, dir)| dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_chip_folder_and_the_image() {
        let dir = std::env::temp_dir().join(format!("mpsde-image-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let series = dir.join("pack/PIC32CK-SG01");
        std::fs::create_dir_all(series.join("edc")).unwrap();
        std::fs::write(series.join("edc/PIC32CK2051SG01100.PIC"), "").unwrap();
        assert_eq!(device_folder(&dir.join("pack"), "PIC32CK2051SG01100.PIC"), Some(series.clone()));
        assert_eq!(device_folder(&series, "PIC32CK2051SG01100.PIC"), Some(series.clone()));
        assert_eq!(device_folder(&dir.join("pack"), "PIC16F18877.PIC"), None);

        let mut file = ProjectFile::new("t");
        file.build.elf = "app.X.production.elf".into();
        let resolve = |f: &ProjectFile| Config::resolve(f.clone(), &dir.join("t.mpsde")).image();
        let (elf, unified) = (dir.join("app.X.production.elf"), dir.join("app.X.production.unified.hex"));
        // from an earlier build: not used
        std::fs::write(&unified, "").unwrap();
        std::fs::File::options().write(true).open(&unified).unwrap().set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(60)).unwrap();
        std::fs::write(&elf, "").unwrap();
        assert_eq!(resolve(&file), elf);
        std::fs::write(&unified, "x").unwrap();
        assert_eq!(resolve(&file), unified);
        file.build.image = Some("all.hex".into());
        assert_eq!(resolve(&file), dir.join("all.hex"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_clean_command_follows_the_build_command() {
        let clean = |c: &str| Build { command: c.into(), ..Default::default() }.clean_command();
        for (build, want) in [
            ("make debug", "make clean"),
            ("make", "make clean"),
            ("make -C fw -j8 debug CONF=release", "make -C fw -j8 CONF=release clean"),
            ("cd fw && make debug", "cd fw && make clean"),
            ("CC=gcc /usr/bin/make all", "CC=gcc /usr/bin/make clean"),
            ("make -f nbproject/Makefile-default.mk SUBPROJECTS= .build-conf", "make -f nbproject/Makefile-default.mk SUBPROJECTS= .clean-conf"),
            ("cmake --build build -j8", "cmake --build build --target clean"),
        ] {
            assert_eq!(clean(build).as_deref(), Some(want), "{build}");
        }
        for build in ["", "./build.sh debug", "make debug && ./sign.sh", "make CFLAGS=\"-O1 -g\" all", "mkdir -p build && xc-dsc-gcc *.c", "make -C"] {
            assert_eq!(clean(build), None, "{build}");
        }
        let own = Build { command: "./build.sh".into(), clean: Some("rm -rf out".into()), ..Default::default() };
        assert_eq!(own.clean_command().as_deref(), Some("rm -rf out"));
    }

    #[test]
    fn program_builds_first_unless_there_is_nothing_to_build() {
        let mut b = Build { elf: "app.elf".into(), ..Default::default() };
        assert!(!b.builds_first());
        b.command = "make".into();
        assert!(b.builds_first());
        // the combined hex comes from the build, an ELF named here is programmed as it is
        b.image = Some("all.hex".into());
        assert!(b.builds_first());
        b.image = Some("release/app.ELF".into());
        assert!(!b.builds_first());
        b.build_before_program = Some(true);
        assert!(b.builds_first());
        (b.image, b.build_before_program) = (None, Some(false));
        assert!(!b.builds_first());
        let file = ProjectFile { build: b, ..Default::default() };
        let text = toml::to_string_pretty(&file).unwrap();
        assert!(text.contains("build_before_program = false"));
        assert_eq!(toml::from_str::<ProjectFile>(&text).unwrap(), file);
        assert!(!toml::to_string_pretty(&ProjectFile::new("t")).unwrap().contains("build_before"));
    }
}
