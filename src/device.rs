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

pub fn load_sfrs(header: &Path, linker_script: Option<&Path>) -> Result<Vec<Sfr>, String> {
    let h = std::fs::read_to_string(header).map_err(|e| format!("{}: {e}", header.display()))?;
    let g = match linker_script {
        Some(g) => std::fs::read_to_string(g).map_err(|e| format!("{}: {e}", g.display()))?,
        None => String::new(),
    };
    Ok(parse_sfrs(&h, &g))
}

// One register declaration from any XC compiler's device header:
//   XC16/XC-DSC  extern volatile uint16_t RCON __attribute__((__sfr__));     address from the .gld
//   XC8          extern volatile unsigned char PORTA __at(0x00C);
//   XC32         extern volatile uint32_t PORTA __attribute__((section("sfrs"), address(0xBF886010)));
fn parse_decl(line: &str) -> Option<(String, u32, Option<u32>)> {
    let rest = line.trim().strip_prefix("extern volatile ")?;
    let cut = ["__at(", "__attribute__", "__asm__", ";"].iter().filter_map(|m| rest.find(m)).min()?;
    let words: Vec<&str> = rest[..cut].split_whitespace().collect();
    let (name, ty) = words.split_last()?;
    let bytes = match ty.join(" ").as_str() {
        "uint8_t" | "unsigned char" | "char" => 1,
        "uint16_t" | "unsigned short" | "unsigned int" => 2,
        "unsigned short long" | "__uint24" => 3,
        "uint32_t" | "unsigned long" => 4,
        _ => return None, // bit-field unions (PORTAbits) and anything else
    };
    let attrs = &rest[cut..];
    let address = ["__at(", "address("].iter().find_map(|m| {
        let a = attrs.split(m).nth(1)?;
        crate::parse::parse_hex(a.split(')').next()?.trim())
    });
    if address.is_none() && !attrs.contains("__sfr__") {
        return None;
    }
    Some((name.to_string(), bytes, address))
}

pub fn parse_sfrs(header: &str, gld: &str) -> Vec<Sfr> {
    let addrs = parse_gld(gld);
    let fields = parse_bit_structs(header);
    let mut out: Vec<Sfr> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for l in header.lines() {
        let Some((name, bytes, address)) = parse_decl(l) else { continue };
        let Some(address) = address.or_else(|| addrs.get(&name).copied()) else { continue };
        if !seen.insert(name.clone()) {
            continue;
        }
        out.push(Sfr { fields: fields.get(&name).cloned().unwrap_or_default(), name, address, bytes });
    }
    // PIC32: FOOCLR, FOOSET and FOOINV only write FOO's bits; reading them tells nothing
    let names: std::collections::HashSet<String> = out.iter().map(|r| r.name.clone()).collect();
    out.retain(|r| !["CLR", "SET", "INV"].iter().any(|s| r.name.strip_suffix(s).is_some_and(|base| names.contains(base))));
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

// The register a bit-field type describes: RCONBITS (XC16), PORTAbits_t (XC8), __PORTAbits_t (XC32).
fn bits_owner(type_name: &str) -> Option<&str> {
    let t = type_name.trim_start_matches('_');
    t.strip_suffix("bits_t").or_else(|| t.strip_suffix("BITS")).filter(|r| !r.is_empty())
}

// The bit fields of each register, from typedefs like
//   typedef struct tagRCONBITS { uint16_t POR:1; uint16_t :1; ... } RCONBITS;
//   typedef union { struct { unsigned RA0 :1; ... }; struct { ... }; } PORTAbits_t;
// Unions of several structs describe the same bits twice; only the first struct is kept.
fn parse_bit_structs(header: &str) -> HashMap<String, Vec<Field>> {
    let mut out = HashMap::new();
    let mut fields: Vec<Field> = Vec::new();
    let mut in_typedef = false;
    let mut depth = 0i32;
    let mut bit = 0;
    let mut structs_seen = 0;
    for l in header.lines() {
        let t = l.trim();
        if !in_typedef {
            // a forward typedef (typedef struct foo foo_t;) has no body
            if (t.contains("typedef struct") || t.contains("typedef union")) && (t.contains('{') || !t.ends_with(';')) {
                in_typedef = true;
                depth = 0;
                fields.clear();
                bit = 0;
                structs_seen = 0;
            } else {
                continue;
            }
        }
        let opens = t.matches('{').count() as i32;
        let closes = t.matches('}').count() as i32;
        if t.starts_with("struct") && opens > 0 && depth > 0 {
            structs_seen += 1;
            bit = 0;
        }
        depth += opens - closes;
        if depth <= 0 && closes > 0 {
            // } RCONBITS;   } PORTAbits_t;
            let name = t.trim_start_matches('}').trim().trim_end_matches(';').trim();
            if let Some(reg) = bits_owner(name) {
                out.insert(reg.to_string(), std::mem::take(&mut fields));
            }
            in_typedef = false;
            continue;
        }
        if structs_seen > 1 || opens > 0 {
            continue;
        }
        // uint16_t NAME:3;   unsigned int RA0 :1;   uint16_t :3;
        let Some(decl) = t.strip_suffix(';') else { continue };
        let Some((left, width)) = decl.split_once(':') else { continue };
        let Ok(width) = width.trim().parse::<u32>() else { continue };
        let words: Vec<&str> = left.split_whitespace().collect();
        let name = words.last().filter(|w| words.len() > 1 && !matches!(**w, "unsigned" | "signed" | "int" | "char" | "short" | "long" | "uint8_t" | "uint16_t" | "uint32_t"));
        if let Some(name) = name {
            fields.push(Field { name: name.to_string(), bit, width });
        }
        bit += width;
    }
    out
}

// What a chip offers for breakpoints with one debug tool.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Breakpoints {
    pub complex: u32,
    pub simple: u32,
    // None: not known
    pub software: Option<bool>,
}

impl Breakpoints {
    pub fn total(self) -> u32 {
        self.complex + self.simple
    }

    // "1", or "3 complex + 5 simple"
    pub fn text(self) -> String {
        if self.simple > 0 { format!("{} complex + {} simple", self.complex, self.simple) } else { self.complex.to_string() }
    }
}

// From the table of debug features that MPLAB X brings along (docs/FeatureSupport). It is read once
// for each chip and tool.
pub fn breakpoints(mdb: &Path, device: &str, tool: &str) -> Option<Breakpoints> {
    type Known = std::collections::HashMap<(std::path::PathBuf, String, String), Option<Breakpoints>>;
    thread_local!(static KNOWN: std::cell::RefCell<Known> = std::cell::RefCell::default());
    let key = (mdb.to_path_buf(), device.to_uppercase(), tool.to_lowercase());
    if let Some(b) = KNOWN.with_borrow(|k| k.get(&key).copied()) {
        return b;
    }
    let read = || {
        let mdb = mdb.canonicalize().ok()?;
        let table = mdb.ancestors().map(|a| a.join("docs/FeatureSupport/HWToolDebugFeatures.csv")).find(|p| p.is_file())?;
        parse_breakpoints(&String::from_utf8_lossy(&std::fs::read(table).ok()?), &key.1, &key.2)
    };
    let b = read();
    KNOWN.with_borrow_mut(|k| k.insert(key.clone(), b));
    b
}

fn parse_breakpoints(table: &str, device: &str, tool: &str) -> Option<Breakpoints> {
    let mut lines = table.lines();
    let head: Vec<&str> = lines.find(|l| l.starts_with("Device,"))?.split(',').collect();
    let col = |name: &str| head.iter().position(|h| h.starts_with(name));
    let (hw, sw) = (col("Prog BPs")?, col("SW BPs")?);
    let row: Vec<&str> = lines.map(|l| l.split(',').collect::<Vec<_>>()).find(|r| r[0].eq_ignore_ascii_case(device))?;
    let tool = match tool.split(' ').next()? {
        "pickit5" => "PK5",
        "pickit4" => "PK4",
        "pickitbasic" => "PKB",
        "icd5" => "ICD5",
        "icd4" => "ICD4",
        "ice4" => "ICE4",
        "snap" => "Snap",
        _ => "",
    };
    // "3 + 5SP", or by tool: "1:ICE4-1:ICD5-...-N/A:Snap"
    let value = |cell: &str| -> Option<String> {
        let v = if cell.contains(':') { cell.split('-').find_map(|p| p.split_once(':').filter(|(_, t)| *t == tool))?.0 } else { cell };
        Some(v.trim().to_string()).filter(|v| v != "N/A")
    };
    let count = value(row.get(hw)?)?;
    let (complex, simple) = count.split_once('+').unwrap_or((&count, "0"));
    Some(Breakpoints {
        complex: complex.trim().parse().ok()?,
        simple: simple.trim().trim_end_matches("SP").parse().ok()?,
        software: row.get(sw).and_then(|c| value(c)).map(|v| v == "Yes"),
    })
}

// edc:hwbpcount="3"
pub fn hw_breakpoints(edc: &Path) -> Option<u32> {
    let text = std::fs::read_to_string(edc).ok()?;
    let rest = text.split("edc:hwbpcount=\"").nth(1)?;
    rest.split('"').next()?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn breakpoint_counts_come_from_the_table() {
        let t = "ICE4:PK5,ICE4:PK5\nDevice,Prog BPs (1),Data BPs (1),SW BPs\nPIC16F18877,1,1,Yes\ndsPIC33CK256MP508,3 + 5SP,5,Yes:ICD5-No:PK5-No:Snap\nPIC16F570,1:ICE4-1:PK5-N/A:Snap,0,No:ICE4-No:PK5-N/A:Snap\n";
        let get = |d, tool| parse_breakpoints(t, d, tool).map(|b| (b.complex, b.simple, b.software));
        assert_eq!(get("PIC16F18877", "pickit5"), Some((1, 0, Some(true))));
        assert_eq!(get("DSPIC33CK256MP508", "pickit5 1"), Some((3, 5, Some(false))));
        assert_eq!(get("DSPIC33CK256MP508", "icd5"), Some((3, 5, Some(true))));
        assert_eq!(get("PIC16F570", "pickit5"), Some((1, 0, Some(false))));
        assert_eq!(get("PIC16F570", "snap"), None);
        assert_eq!(get("PIC16F1", "pickit5"), None);
    }
}
