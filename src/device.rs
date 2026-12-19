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

// edc:hwbpcount="3"
pub fn hw_breakpoints(edc: &Path) -> Option<u32> {
    let text = std::fs::read_to_string(edc).ok()?;
    let rest = text.split("edc:hwbpcount=\"").nth(1)?;
    rest.split('"').next()?.parse().ok()
}
