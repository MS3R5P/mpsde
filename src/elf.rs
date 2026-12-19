// What we need from the ELF: symbol addresses (nm) and the DWARF line table (readelf), used for
// exact file:line breakpoints and address -> source lookups.

use std::collections::{BTreeMap, HashMap};
use std::path::{Component, Path, PathBuf};
use std::process::Command;

#[derive(Clone, Debug, PartialEq)]
pub struct Symbol {
    pub address: u32,
    pub size: Option<u32>,
    pub kind: char,
}

impl Symbol {
    pub fn is_code(&self) -> bool {
        matches!(self.kind, 't' | 'T' | 'w' | 'W')
    }
}

#[derive(Default)]
pub struct Symbols {
    map: HashMap<String, Symbol>,
    // absolute symbols as nm names them, e.g. __DEBUG from a debug build's --defsym
    pub absolute: std::collections::HashSet<String>,
}

impl Symbols {
    // `underscore`: C names carry a leading "_" (XC8, XC16, XC-DSC; not XC32).
    pub fn load(nm: &Path, elf: &Path, underscore: bool) -> Result<Symbols, String> {
        let out = Command::new(nm).arg("-S").arg(elf).output().map_err(|e| format!("{}: {e}", nm.display()))?;
        if !out.status.success() {
            return Err(String::from_utf8_lossy(&out.stderr).into_owned());
        }
        Ok(Self::parse(&String::from_utf8_lossy(&out.stdout), underscore))
    }

    // "00003164 00000032 d _motor" or "000039d8 W _main"; XC32: "a0000008 00000014 B motor".
    pub fn parse(text: &str, underscore: bool) -> Symbols {
        let mut map = HashMap::new();
        let mut absolute = std::collections::HashSet::new();
        for l in text.lines() {
            let cols: Vec<&str> = l.split_whitespace().collect();
            let (addr, size, kind, name) = match cols.len() {
                4 => (cols[0], u32::from_str_radix(cols[1], 16).ok(), cols[2], cols[3]),
                3 => (cols[0], None, cols[1], cols[2]),
                _ => continue,
            };
            let (Ok(address), Some(kind)) = (u32::from_str_radix(addr, 16), kind.chars().next()) else { continue };
            if kind == 'A' {
                absolute.insert(name.to_string());
            }
            // s/S and g/G: small data and bss (PIC32)
            if !matches!(kind, 'b' | 'B' | 'd' | 'D' | 'V' | 'v' | 't' | 'T' | 'w' | 'W' | 'r' | 'R' | 's' | 'S' | 'g' | 'G') {
                continue;
            }
            let name = name.rsplit(':').next().unwrap();
            let name = if underscore {
                let Some(n) = name.strip_prefix('_') else { continue };
                n
            } else if name.starts_with('_') || name.starts_with('.') || name.contains('$') {
                continue; // compiler and linker internals
            } else {
                name
            };
            let sym = Symbol { address, size, kind };
            // keep the entry that knows its size
            match map.get(name) {
                Some(Symbol { size: Some(_), .. }) => {}
                _ => {
                    map.insert(name.to_string(), sym);
                }
            }
        }
        Symbols { map, absolute }
    }

    pub fn get(&self, name: &str) -> Option<&Symbol> {
        self.map.get(name)
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }
}

#[derive(Default)]
pub struct LineTable {
    // file -> line -> lowest address of that line
    by_file: HashMap<PathBuf, BTreeMap<u32, u32>>,
    // (address, file, line), sorted by address
    by_addr: Vec<(u32, PathBuf, u32)>,
}

impl LineTable {
    pub fn load(readelf: &Path, elf: &Path, root: &Path, sources: &[PathBuf]) -> Result<LineTable, String> {
        let out = Command::new(readelf)
            .args(["-W", "--debug-dump=decodedline"])
            .arg(elf)
            .output()
            .map_err(|e| format!("{}: {e}", readelf.display()))?;
        Ok(Self::parse(&String::from_utf8_lossy(&out.stdout), root, sources))
    }

    // "CU: src/motor.c:" then rows "motor.c   77   0x73b2   [view]   x".
    // Rows name files by base name; a row for the CU's own file gets the CU path,
    // other files (headers) are looked up among the project's source files.
    pub fn parse(text: &str, root: &Path, sources: &[PathBuf]) -> LineTable {
        let mut by_base: HashMap<String, Vec<&PathBuf>> = HashMap::new();
        for s in sources {
            if let Some(b) = s.file_name().and_then(|b| b.to_str()) {
                by_base.entry(b.to_string()).or_default().push(s);
            }
        }
        let mut t = LineTable::default();
        let mut cu: Option<PathBuf> = None;
        for l in text.lines() {
            if let Some(rest) = l.strip_prefix("CU: ") {
                cu = Some(normalize(&root.join(rest.trim_end_matches(':'))));
                continue;
            }
            let cols: Vec<&str> = l.split_whitespace().collect();
            if cols.len() < 3 || !cols[2].starts_with("0x") || cols.last() != Some(&"x") {
                continue;
            }
            let (Ok(line), Some(addr)) = (cols[1].parse::<u32>(), crate::parse::parse_hex(cols[2])) else { continue };
            let base = cols[0];
            let file = match &cu {
                Some(c) if c.file_name().and_then(|b| b.to_str()) == Some(base) => c.clone(),
                _ => match by_base.get(base) {
                    Some(v) if v.len() == 1 => normalize(v[0]),
                    _ => continue,
                },
            };
            let lines = t.by_file.entry(file.clone()).or_default();
            let a = lines.entry(line).or_insert(addr);
            *a = (*a).min(addr);
            t.by_addr.push((addr, file, line));
        }
        t.by_addr.sort_by_key(|r| r.0);
        t
    }

    // Address of a line, or of the next line with code (within 30 lines).
    pub fn address(&self, file: &Path, line: u32) -> Option<(u32, u32)> {
        let lines = self.by_file.get(&normalize(file))?;
        lines.range(line..line + 30).next().map(|(l, a)| (*l, *a))
    }

    pub fn location(&self, addr: u32) -> Option<(PathBuf, u32)> {
        let i = self.by_addr.partition_point(|r| r.0 <= addr);
        let r = self.by_addr.get(i.checked_sub(1)?)?;
        Some((r.1.clone(), r.2))
    }

    pub fn code_lines(&self, file: &Path) -> Option<&BTreeMap<u32, u32>> {
        self.by_file.get(file)
    }
}

pub fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            c => out.push(c),
        }
    }
    out
}

pub fn source_files(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut dirs = vec![root.to_path_buf()];
    while let Some(d) = dirs.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            let name = e.file_name();
            let name = name.to_string_lossy();
            if name.starts_with('.') || name == "build" || name.starts_with("build-") {
                continue;
            }
            if p.is_dir() {
                dirs.push(p);
            } else if matches!(p.extension().and_then(|x| x.to_str()), Some("c" | "h" | "s" | "S")) {
                out.push(normalize(&p));
            }
        }
    }
    out.sort();
    out
}
