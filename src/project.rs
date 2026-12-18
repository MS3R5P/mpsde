// A project is one .mpsde file (TOML). Relative paths in it are relative to the file's folder.
// What it leaves out is found automatically: MDB, the compiler and the device pack.

use serde::{Deserialize, Serialize};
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

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(default)]
pub struct Tool {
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
        Tool { hwtool: "pickit5".into(), power_target: false, voltage: 3.3, software_breakpoints: false, complex_breakpoints: None, simple_breakpoints: None }
    }
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(default)]
pub struct Build {
    pub command: String,
    pub elf: String,
    // folder the compiler ran in: DWARF file names are relative to it
    pub source_root: String,
    // -D macros the build passes (NAME or NAME=value), for greying inactive #if branches.
    // __DEBUG is found on its own: a debug build leaves it in the ELF.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub defines: Vec<String>,
}

impl Default for Build {
    fn default() -> Build {
        Build { command: String::new(), elf: String::new(), source_root: ".".into(), defines: Vec::new() }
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
        let body = toml::to_string_pretty(self).map_err(|e| e.to_string())?;
        let text = format!("# MPSDE project. Relative paths are relative to this file.\n{body}");
        std::fs::write(path, text).map_err(|e| format!("{}: {e}", path.display()))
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
    pub tool: String,
    pub power_target: bool,
    pub voltage: f64,
    pub software_breakpoints: bool,
    pub elf: PathBuf,
    pub build_command: String,
    pub source_root: PathBuf,
    pub mdb: Option<PathBuf>,
    pub toolchain_bin: Option<PathBuf>,
    pub toolchain_prefix: String,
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
        let path = &std::fs::canonicalize(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let file: ProjectFile = toml::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(Config::resolve(file, path))
    }

    pub fn resolve(file: ProjectFile, path: &Path) -> Config {
        let dir = path.parent().unwrap_or(Path::new(".")).to_path_buf();
        let abs = |s: &str| crate::elf::normalize(&dir.join(s));
        let opt = |s: &Option<String>| s.as_deref().filter(|s| !s.trim().is_empty()).map(abs);

        let mdb = opt(&file.paths.mdb).or_else(find_mdb);
        let (toolchain_bin, found_prefix) = match opt(&file.paths.toolchain_bin) {
            Some(b) => {
                let p = prefix_in(&b);
                (Some(b), p)
            }
            None => find_toolchain().map_or((None, "xc-dsc".into()), |(b, p)| (Some(b), p)),
        };
        let sfr_header = opt(&file.paths.sfr_header).or_else(|| find_header(mdb.as_deref()?, &file.pic));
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
        Config {
            path: path.to_path_buf(),
            name,
            device: file.pic.trim().to_string(),
            tool: file.tool.hwtool.trim().to_string(),
            power_target: file.tool.power_target,
            voltage: file.tool.voltage,
            software_breakpoints: file.tool.software_breakpoints,
            elf: if file.build.elf.is_empty() { PathBuf::new() } else { abs(&file.build.elf) },
            build_command: file.build.command.clone(),
            source_root: abs(&file.build.source_root),
            mdb,
            toolchain_bin,
            toolchain_prefix: file.paths.toolchain_prefix.clone().filter(|p| !p.is_empty()).unwrap_or(found_prefix),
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
        }
    }

    pub fn tool_path(&self, tool: &str) -> PathBuf {
        let name = format!("{}-{tool}", self.toolchain_prefix);
        match &self.toolchain_bin {
            Some(b) => b.join(name),
            None => name.into(),
        }
    }

    // The linker script sits next to the header: .../h/p33X.h -> .../gld/p33X.gld
    pub fn linker_script(&self) -> Option<PathBuf> {
        if self.sfr_linker_script.is_some() {
            return self.sfr_linker_script.clone();
        }
        let h = self.sfr_header.as_ref()?;
        let stem = h.file_stem()?.to_str()?;
        Some(h.parent()?.parent()?.join("gld").join(format!("{stem}.gld")))
    }

    // The device's EDC file is in the pack: <pack>/edc/<DEVICE>.PIC, pack = 5 levels above the header.
    pub fn edc_path(&self) -> Option<PathBuf> {
        if self.device_edc.is_some() {
            return self.device_edc.clone();
        }
        let pack = self.sfr_header.as_ref()?.ancestors().nth(5)?;
        Some(pack.join("edc").join(format!("{}.PIC", self.device.to_uppercase())))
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

// Where Microchip's installers put MPLAB X and the XC compilers: /Applications/microchip on macOS,
// /opt/microchip on Linux. MPSDE_MICROCHIP_DIR points at another install folder.
pub fn microchip_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(d) = std::env::var_os("MPSDE_MICROCHIP_DIR").filter(|d| !d.is_empty()) {
        roots.push(PathBuf::from(d));
    }
    roots.push(PathBuf::from(if cfg!(target_os = "macos") { "/Applications/microchip" } else { "/opt/microchip" }));
    roots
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

pub fn find_mdb() -> Option<PathBuf> {
    microchip_roots().iter().find_map(|root| {
        let p = newest(&root.join("mplabx"))?.join("mplab_platform/bin/mdb.sh");
        p.exists().then_some(p)
    })
}

pub fn find_toolchain() -> Option<(PathBuf, String)> {
    microchip_roots().iter().find_map(|root| {
        ["xc-dsc", "xc16"].iter().find_map(|c| {
            let bin = newest(&root.join(c))?.join("bin");
            bin.join(format!("{c}-nm")).exists().then(|| (bin, c.to_string()))
        })
    })
}

fn prefix_in(bin: &Path) -> String {
    if bin.join("xc16-nm").exists() && !bin.join("xc-dsc-nm").exists() { "xc16".into() } else { "xc-dsc".into() }
}

// dsPIC33CK1024MP710 -> p33CK1024MP710.h, PIC24FJ128GA010 -> p24FJ128GA010.h
fn header_name(pic: &str) -> String {
    let core = pic.trim();
    let core = core.strip_prefix("ds").or_else(|| core.strip_prefix("DS")).unwrap_or(core);
    let core = if core.len() > 3 && core[..3].eq_ignore_ascii_case("pic") { &core[3..] } else { core };
    format!("p{core}.h")
}

// Packs live next to MDB (<mplabx>/vX/packs) and in ~/.mchp_packs.
fn find_header(mdb: &Path, pic: &str) -> Option<PathBuf> {
    if pic.trim().is_empty() {
        return None;
    }
    let want = header_name(pic).to_lowercase();
    let mut roots = vec![mdb.ancestors().nth(3)?.join("packs/Microchip")];
    if let Ok(home) = std::env::var("HOME") {
        roots.push(Path::new(&home).join(".mchp_packs/Microchip"));
    }
    for root in roots {
        let Ok(families) = std::fs::read_dir(&root) else { continue };
        for fam in families.flatten() {
            let Some(ver) = newest(&fam.path()) else { continue };
            let Ok(subs) = std::fs::read_dir(ver.join("xc16/support")) else { continue };
            for sub in subs.flatten() {
                let Ok(hs) = std::fs::read_dir(sub.path().join("h")) else { continue };
                for h in hs.flatten() {
                    if h.file_name().to_string_lossy().to_lowercase() == want {
                        return Some(h.path());
                    }
                }
            }
        }
    }
    None
}
