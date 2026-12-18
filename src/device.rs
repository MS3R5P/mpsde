// SFR names and bit fields from the pack's C header, their addresses from the pack's
// linker script, and the hardware breakpoint count from the pack's EDC file.

use std::collections::HashMap;
use std::path::Path;

#[derive(Clone, Debug, PartialEq)]
pub struct Field {
    pub name: String,
    pub bit: u32,
    pub width: u32,
}

#[derive(Clone, Debug)]
pub struct Sfr {
    pub name: String,
    pub address: u32,
    pub bytes: u32,
    pub fields: Vec<Field>,
}

pub fn load_sfrs(header: &Path, linker_script: &Path) -> Result<Vec<Sfr>, String> {
    let h = std::fs::read_to_string(header).map_err(|e| format!("{}: {e}", header.display()))?;
    let g = std::fs::read_to_string(linker_script).map_err(|e| format!("{}: {e}", linker_script.display()))?;
    Ok(parse_sfrs(&h, &g))
}

pub fn parse_sfrs(header: &str, gld: &str) -> Vec<Sfr> {
    let addrs = parse_gld(gld);
    let fields = parse_bit_structs(header);
    let mut out = Vec::new();
    for l in header.lines() {
        // extern volatile uint16_t RCON __attribute__((__sfr__));
        let Some(rest) = l.strip_prefix("extern volatile ") else { continue };
        if !rest.contains("__sfr__") {
            continue;
        }
        let mut words = rest.split_whitespace();
        let (Some(ty), Some(name)) = (words.next(), words.next()) else { continue };
        let bytes = match ty {
            "uint16_t" => 2,
            "uint8_t" => 1,
            _ => continue,
        };
        let Some(&address) = addrs.get(name) else { continue };
        out.push(Sfr { name: name.to_string(), address, bytes, fields: fields.get(name).cloned().unwrap_or_default() });
    }
    out.sort_by_key(|s| s.address);
    out
}

// " RCON         = 0xF80;"
fn parse_gld(gld: &str) -> HashMap<String, u32> {
    let mut m = HashMap::new();
    for l in gld.lines() {
        let Some((name, val)) = l.split_once('=') else { continue };
        let name = name.trim();
        if name.starts_with('_') || name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            continue;
        }
        if let Some(a) = crate::parse::parse_hex(val.trim().trim_end_matches(';')) {
            m.insert(name.to_string(), a);
        }
    }
    m
}

// typedef struct tagRCONBITS { uint16_t POR:1; uint16_t :1; ... } RCONBITS;
// Unions of several structs describe the same bits twice; only the first struct is kept.
fn parse_bit_structs(header: &str) -> HashMap<String, Vec<Field>> {
    let mut out = HashMap::new();
    let mut current: Option<(String, Vec<Field>)> = None;
    let mut bit = 0;
    let mut structs_seen = 0;
    for l in header.lines() {
        let t = l.trim();
        if let Some(rest) = t.split("typedef struct tag").nth(1) {
            if let Some(name) = rest.split_whitespace().next().and_then(|n| n.strip_suffix("BITS")) {
                current = Some((name.to_string(), Vec::new()));
                bit = 0;
                structs_seen = 0;
            }
            continue;
        }
        let Some((reg, fields)) = current.as_mut() else { continue };
        if t == "struct {" {
            structs_seen += 1;
            bit = 0;
        } else if t.starts_with('}') && t.ends_with("BITS;") {
            out.insert(std::mem::take(reg), std::mem::take(fields));
            current = None;
        } else if structs_seen <= 1 {
            // uint16_t NAME:3;   or   uint16_t :3;
            let Some(decl) = t.strip_suffix(';') else { continue };
            let Some((left, width)) = decl.split_once(':') else { continue };
            let Ok(width) = width.trim().parse::<u32>() else { continue };
            let name = left.split_whitespace().nth(1);
            if let Some(name) = name {
                fields.push(Field { name: name.to_string(), bit, width });
            }
            bit += width;
        }
    }
    out
}

// edc:hwbpcount="3"
pub fn hw_breakpoints(edc: &Path) -> Option<u32> {
    let text = std::fs::read_to_string(edc).ok()?;
    let rest = text.split("edc:hwbpcount=\"").nth(1)?;
    rest.split('"').next()?.parse().ok()
}
