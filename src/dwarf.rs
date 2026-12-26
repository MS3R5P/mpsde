// Variable types from the ELF's DWARF info (xc-dsc-readelf --debug-dump=info), so values can be
// shown as a tree with field names: from raw memory (watches) or from MDB's unnamed {..} output (locals).

use std::collections::HashMap;
use std::path::Path;
use std::process::Command;

pub type TypeId = u64;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Enc {
    Signed,
    Unsigned,
    Float,
    Bool,
    Char,
}

#[derive(Debug)]
pub enum Ty {
    Base { name: String, size: u32, enc: Enc },
    Struct { name: Option<String>, size: u32, members: Vec<Member>, union: bool },
    Array { elem: TypeId, count: u32 },
    Pointer { size: u32 },
    Enum { name: Option<String>, size: u32, values: Vec<(i64, String)> },
    Alias { name: Option<String>, to: Option<TypeId> },
    Func,
}

#[derive(Debug)]
pub struct Member {
    pub name: String,
    pub offset: u32,
    pub ty: TypeId,
    // bitfield: (shift from bit 0, width) inside `storage` bytes
    pub bits: Option<(u32, u32)>,
    pub storage: u32,
}

#[derive(Clone, Copy, Debug)]
pub struct Var {
    pub address: Option<u32>,
    // a local without a fixed address: where it is while its function runs
    pub place: Option<Place>,
    pub ty: TypeId,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Place {
    // in this core register
    Reg(u32),
    // at this register plus an offset
    Based(u32, i32),
    // an offset from the function's frame, which the ELF gives as a rule and not as a register
    Frame(i32),
}

#[derive(Default)]
pub struct Dwarf {
    types: HashMap<TypeId, Ty>,
    globals: HashMap<String, Var>,
    // function -> its parameters and local variables
    locals: HashMap<String, HashMap<String, Var>>,
    // first address, last or end address, name; sorted
    functions: Vec<(u32, u32, String)>,
}

struct Die {
    depth: usize,
    off: u64,
    tag: String,
    attrs: Vec<(String, String)>,
}

impl Die {
    fn get(&self, a: &str) -> Option<&str> {
        self.attrs.iter().find(|(k, _)| k == a).map(|(_, v)| v.as_str())
    }
    fn name(&self) -> Option<String> {
        let v = self.get("DW_AT_name")?;
        Some(match v.rsplit_once("): ") {
            Some((_, n)) if v.starts_with("(indirect") => n.trim().to_string(),
            _ => v.trim().to_string(),
        })
    }
    fn reference(&self, a: &str) -> Option<u64> {
        let v = self.get(a)?;
        let i = v.find("<0x")?;
        u64::from_str_radix(v[i + 3..].split('>').next()?, 16).ok()
    }
    fn number(&self, a: &str) -> Option<i64> {
        number(self.get(a)?)
    }
    fn address(&self) -> Option<u32> {
        let v = self.get("DW_AT_location")?;
        let i = v.find("DW_OP_addr: ")?;
        u32::from_str_radix(v[i + 12..].split(|c: char| !c.is_ascii_hexdigit()).next()?, 16).ok()
    }
    // "1 byte block: 50 (DW_OP_reg0 (r0))", "2 byte block: 7e 4 (DW_OP_breg14 (r14): 4)",
    // "2 byte block: 91 4 (DW_OP_fbreg: 4)". Anything with more than one step is not taken.
    fn place(&self, attr: &str) -> Option<Place> {
        let v = self.get(attr)?;
        if v.matches("DW_OP_").count() != 1 {
            return None;
        }
        let op = &v[v.find("DW_OP_")? + 6..];
        let offset = || op.rsplit_once(':')?.1.trim().trim_end_matches(')').trim().parse::<i32>().ok();
        let reg = |t: &str| t.split(|c: char| !c.is_ascii_digit()).next()?.parse::<u32>().ok();
        if op.starts_with("fbreg") {
            Some(Place::Frame(offset()?))
        } else if let Some(t) = op.strip_prefix("breg") {
            Some(Place::Based(reg(t)?, offset()?))
        } else {
            Some(Place::Reg(reg(op.strip_prefix("reg")?)?))
        }
    }
}

// Newer readelf puts the DWARF form before each value: "(data1) 20", "(string) motor",
// "(strp) (offset: 0x14c): uptime_ms", "(ref4) <0x3f7>, long unsigned int". Older ones do not.
fn strip_form(v: &str) -> &str {
    let mut v = v;
    if let Some(rest) = v.strip_prefix('(')
        && let Some((form, after)) = rest.split_once(')')
        && !form.is_empty()
        && form.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        v = after.trim_start();
    }
    if v.starts_with("(offset: ") || v.starts_with("(indirect") {
        if let Some((_, after)) = v.split_once("): ") {
            v = after;
        }
    }
    v.trim()
}

fn number(v: &str) -> Option<i64> {
    if let Some(i) = v.find("DW_OP_plus_uconst: ") {
        return v[i + 19..].split(|c: char| !c.is_ascii_digit()).next()?.parse().ok();
    }
    let t = v.split_whitespace().next()?;
    match t.strip_prefix("0x") {
        Some(h) => u64::from_str_radix(h, 16).ok().map(|x| x as i64),
        None => t.parse().ok(),
    }
}

impl Dwarf {
    pub fn load(readelf: &Path, elf: &Path) -> Result<Dwarf, String> {
        let out = Command::new(readelf).args(["-W", "--debug-dump=info"]).arg(elf).output().map_err(|e| format!("{}: {e}", readelf.display()))?;
        Ok(Self::parse(&String::from_utf8_lossy(&out.stdout)))
    }

    // " <1><40d7>: Abbrev Number: 3 (DW_TAG_typedef)" starts an entry,
    // "    <40d8>   DW_AT_name        : motor_t" is one of its attributes.
    pub fn parse(text: &str) -> Dwarf {
        let mut dies: Vec<Die> = Vec::new();
        for l in text.lines() {
            let t = l.trim_start();
            if t.starts_with('<') && t.contains("Abbrev Number") {
                let mut parts = t[1..].splitn(2, '>');
                let depth = parts.next().and_then(|d| d.parse().ok()).unwrap_or(0);
                let off = parts.next().and_then(|r| r.strip_prefix('<')).and_then(|r| r.split('>').next()).and_then(|h| u64::from_str_radix(h, 16).ok()).unwrap_or(0);
                let tag = t.rsplit_once('(').map(|(_, x)| x.trim_end_matches(')').to_string()).unwrap_or_default();
                dies.push(Die { depth, off, tag, attrs: Vec::new() });
            } else if let (Some(d), Some(i)) = (dies.last_mut(), t.find("DW_AT_")) {
                let rest = &t[i..];
                if let Some((k, v)) = rest.split_once(':') {
                    d.attrs.push((k.trim().to_string(), strip_form(v.trim()).to_string()));
                }
            }
        }
        // children of each entry (entries with Abbrev Number 0 only close a level)
        let mut children: Vec<Vec<usize>> = vec![Vec::new(); dies.len()];
        let mut stack: Vec<usize> = Vec::new();
        for (i, d) in dies.iter().enumerate() {
            while stack.last().is_some_and(|&p| dies[p].depth >= d.depth) {
                stack.pop();
            }
            if let Some(&p) = stack.last() {
                children[p].push(i);
            }
            if !d.tag.is_empty() {
                stack.push(i);
            }
        }
        let names: HashMap<u64, String> = dies.iter().filter_map(|d| d.name().map(|n| (d.off, n))).collect();
        let mut dw = Dwarf::default();
        // the functions around this entry: depth, name, the register their frame is at
        let mut func: Vec<(usize, String, Option<Place>)> = Vec::new();
        for (i, d) in dies.iter().enumerate() {
            while func.last().is_some_and(|(depth, ..)| *depth >= d.depth) {
                func.pop();
            }
            let ty = match d.tag.as_str() {
                "DW_TAG_base_type" => {
                    let name = d.name().unwrap_or_default();
                    let enc = match d.number("DW_AT_encoding").unwrap_or(7) {
                        4 => Enc::Float,
                        2 => Enc::Bool,
                        5 => Enc::Signed,
                        // int8_t: a number with a sign, not text like a plain char
                        6 if name == "signed char" => Enc::Signed,
                        6 | 8 => Enc::Char,
                        _ => Enc::Unsigned,
                    };
                    Some(Ty::Base { name, size: d.number("DW_AT_byte_size").unwrap_or(2) as u32, enc })
                }
                "DW_TAG_structure_type" | "DW_TAG_union_type" => {
                    let members = children[i]
                        .iter()
                        .map(|&c| &dies[c])
                        .filter(|m| m.tag == "DW_TAG_member")
                        .filter_map(|m| {
                            let ty = m.reference("DW_AT_type")?;
                            let storage = m.number("DW_AT_byte_size").unwrap_or(0) as u32;
                            let mut offset = m.number("DW_AT_data_member_location").unwrap_or(0) as u32;
                            let mut storage = storage;
                            let bits = m.number("DW_AT_bit_size").map(|w| {
                                let w = w as u32;
                                // DWARF 4+: bits from the start of the struct, low bit first
                                if let Some(from_start) = m.number("DW_AT_data_bit_offset") {
                                    let from_start = from_start as u32;
                                    offset = from_start / 8;
                                    storage = (from_start % 8 + w).div_ceil(8);
                                    return (from_start % 8, w);
                                }
                                let from_msb = m.number("DW_AT_bit_offset").unwrap_or(0) as u32;
                                ((storage * 8).saturating_sub(from_msb + w), w)
                            });
                            Some(Member { name: m.name().unwrap_or_default(), offset, ty, bits, storage })
                        })
                        .collect();
                    Some(Ty::Struct { name: d.name(), size: d.number("DW_AT_byte_size").unwrap_or(0) as u32, members, union: d.tag == "DW_TAG_union_type" })
                }
                "DW_TAG_array_type" => {
                    let count = children[i]
                        .iter()
                        .map(|&c| &dies[c])
                        .filter(|s| s.tag == "DW_TAG_subrange_type")
                        .map(|s| s.number("DW_AT_count").or_else(|| s.number("DW_AT_upper_bound").map(|u| u + 1)).unwrap_or(0).clamp(0, u32::MAX as i64) as u32)
                        .product();
                    d.reference("DW_AT_type").map(|elem| Ty::Array { elem, count })
                }
                "DW_TAG_pointer_type" => Some(Ty::Pointer { size: d.number("DW_AT_byte_size").unwrap_or(2) as u32 }),
                "DW_TAG_enumeration_type" => {
                    let values = children[i].iter().map(|&c| &dies[c]).filter(|e| e.tag == "DW_TAG_enumerator").filter_map(|e| Some((e.number("DW_AT_const_value")?, e.name()?))).collect();
                    Some(Ty::Enum { name: d.name(), size: d.number("DW_AT_byte_size").unwrap_or(2) as u32, values })
                }
                "DW_TAG_typedef" => Some(Ty::Alias { name: d.name(), to: d.reference("DW_AT_type") }),
                "DW_TAG_const_type" | "DW_TAG_volatile_type" => Some(Ty::Alias { name: None, to: d.reference("DW_AT_type") }),
                "DW_TAG_subroutine_type" => Some(Ty::Func),
                _ => None,
            };
            if let Some(t) = ty {
                dw.types.insert(d.off, t);
            }
            match d.tag.as_str() {
                "DW_TAG_subprogram" => {
                    let name = d.name().or_else(|| d.reference("DW_AT_specification").or(d.reference("DW_AT_abstract_origin")).and_then(|o| names.get(&o).cloned()));
                    if let Some(n) = name {
                        if let (Some(low), Some(high)) = (d.number("DW_AT_low_pc"), d.number("DW_AT_high_pc")) {
                            // DWARF 4 and later can give the length instead
                            dw.functions.push((low as u32, if high < low { low + high } else { high } as u32, n.clone()));
                        }
                        func.push((d.depth, n, d.place("DW_AT_frame_base")));
                    }
                }
                "DW_TAG_variable" | "DW_TAG_formal_parameter" => {
                    let spec = d.reference("DW_AT_specification");
                    let name = d.name().or_else(|| spec.and_then(|o| names.get(&o).cloned()));
                    let ty = d.reference("DW_AT_type").or_else(|| spec.and_then(|o| dies.iter().find(|x| x.off == o)?.reference("DW_AT_type")));
                    let (Some(name), Some(ty)) = (name, ty) else { continue };
                    let mut var = Var { address: d.address(), place: d.place("DW_AT_location"), ty };
                    match func.last() {
                        Some((_, f, frame)) => {
                            var.place = match (var.place, frame) {
                                (Some(Place::Frame(o)), Some(Place::Reg(r))) => Some(Place::Based(*r, o)),
                                (Some(Place::Frame(o)), Some(Place::Based(r, b))) => Some(Place::Based(*r, b + o)),
                                (p, _) => p,
                            };
                            let known = dw.locals.entry(f.clone()).or_default().entry(name).or_insert(var);
                            // two blocks with a variable of the same name: which one is meant is not known
                            if known.place != var.place {
                                known.place = None;
                            }
                        }
                        None if var.address.is_some() => {
                            dw.globals.entry(name).or_insert(var);
                        }
                        None => {}
                    }
                }
                _ => {}
            }
        }
        dw.functions.sort();
        dw
    }

    // The function whose code is at this address.
    pub fn function_at(&self, address: u32) -> Option<&str> {
        let i = self.functions.partition_point(|f| f.0 <= address);
        let (_, end, name) = self.functions.get(i.checked_sub(1)?)?;
        (address <= *end).then_some(name.as_str())
    }

    fn strip(&self, mut id: TypeId) -> Option<&Ty> {
        for _ in 0..32 {
            match self.types.get(&id)? {
                Ty::Alias { to: Some(t), .. } => id = *t,
                Ty::Alias { to: None, .. } => return None,
                t => return Some(t),
            }
        }
        None
    }

    pub fn size_of(&self, id: TypeId) -> u32 {
        match self.strip(id) {
            Some(Ty::Base { size, .. } | Ty::Struct { size, .. } | Ty::Pointer { size } | Ty::Enum { size, .. }) => *size,
            Some(Ty::Array { elem, count }) => self.size_of(*elem).saturating_mul(*count),
            _ => 0,
        }
    }

    pub fn type_name(&self, id: TypeId) -> String {
        match self.types.get(&id) {
            Some(Ty::Alias { name: Some(n), .. }) => n.clone(),
            Some(Ty::Alias { name: None, to: Some(t) }) => self.type_name(*t),
            Some(Ty::Base { name, .. }) => name.clone(),
            Some(Ty::Struct { name, union, .. }) => name.clone().unwrap_or_else(|| if *union { "union".into() } else { "struct".into() }),
            Some(Ty::Enum { name, .. }) => name.clone().unwrap_or_else(|| "enum".into()),
            Some(Ty::Array { elem, count }) => format!("{}[{count}]", self.type_name(*elem)),
            Some(Ty::Pointer { .. }) => "pointer".into(),
            Some(Ty::Func) => "function".into(),
            _ => "?".into(),
        }
    }

    // A variable visible in `function`: its own local first, else a global or file static.
    pub fn variable(&self, function: Option<&str>, name: &str) -> Option<Var> {
        function.and_then(|f| self.locals.get(f)?.get(name).copied()).or_else(|| self.globals.get(name).copied())
    }

    // Globals and file statics, sorted by name: (name, address, type).
    pub fn globals(&self) -> Vec<(&str, Option<u32>, TypeId)> {
        let mut v: Vec<_> = self.globals.iter().map(|(n, v)| (n.as_str(), v.address, v.ty)).collect();
        v.sort_by_key(|g| g.0);
        v
    }

    // A function's parameters and locals, sorted by name.
    pub fn locals_of(&self, function: &str) -> Vec<(&str, TypeId)> {
        let mut v: Vec<_> = self.locals.get(function).map(|m| m.iter().map(|(n, v)| (n.as_str(), v.ty)).collect()).unwrap_or_default();
        v.sort_by_key(|l| l.0);
        v
    }

    // The type of an expression: a global path (`a.b[2]`) or a local of `function`.
    pub fn expr_type(&self, expr: &str, function: Option<&str>) -> Option<TypeId> {
        self.resolve(expr).map(|r| r.1).or_else(|| self.variable(function, expr.trim()).map(|v| v.ty))
    }

    // A type's layout as JSON for AI sessions: name, size, fields with offsets, enum values.
    pub fn layout(&self, ty: TypeId, depth: u32) -> serde_json::Value {
        use serde_json::json;
        let mut out = json!({ "type": self.type_name(ty), "size": self.size_of(ty) });
        match self.strip(ty) {
            Some(Ty::Struct { members, union, .. }) if depth > 0 => {
                out["kind"] = json!(if *union { "union" } else { "struct" });
                out["fields"] = members
                    .iter()
                    .take(128)
                    .map(|m| {
                        let mut f = self.layout(m.ty, depth - 1);
                        f["name"] = json!(m.name);
                        f["offset"] = json!(m.offset);
                        if let Some((shift, width)) = m.bits {
                            f["bits"] = json!({ "shift": shift, "width": width });
                        }
                        f
                    })
                    .collect();
            }
            Some(Ty::Array { elem, count }) => {
                out["kind"] = json!("array");
                out["count"] = json!(count);
                if depth > 0 {
                    out["element"] = self.layout(*elem, depth - 1);
                }
            }
            Some(Ty::Enum { values, .. }) => {
                out["kind"] = json!("enum");
                out["values"] = values.iter().take(256).map(|(v, n)| json!({ "name": n, "value": v })).collect();
            }
            Some(Ty::Pointer { .. }) => out["kind"] = json!("pointer"),
            Some(Ty::Base { .. }) => out["kind"] = json!("base"),
            _ => {}
        }
        out
    }

    // A global, file static, or a local of any function (the source view does not know the scope).
    pub fn is_variable(&self, name: &str) -> bool {
        self.globals.contains_key(name) || self.locals.values().any(|m| m.contains_key(name))
    }

    // "motor.cfg.mode" or "buf[3]" -> address and type. None when it needs MDB.
    pub fn resolve(&self, expr: &str) -> Option<(u32, TypeId)> {
        let expr = expr.trim();
        let end = expr.find(['.', '[']).unwrap_or(expr.len());
        let var = self.globals.get(&expr[..end])?;
        let (mut addr, mut ty) = (var.address?, var.ty);
        let mut rest = &expr[end..];
        while !rest.is_empty() {
            if let Some(r) = rest.strip_prefix('.') {
                let n = r.find(['.', '[']).unwrap_or(r.len());
                let Some(Ty::Struct { members, .. }) = self.strip(ty) else { return None };
                let m = members.iter().find(|m| m.name == r[..n])?;
                if m.bits.is_some() {
                    return None;
                }
                addr += m.offset;
                ty = m.ty;
                rest = &r[n..];
            } else {
                let r = rest.strip_prefix('[')?;
                let (i, r) = r.split_once(']')?;
                let i: u32 = crate::parse::parse_number(i.trim())?;
                let Some(Ty::Array { elem, count }) = self.strip(ty) else { return None };
                if i >= *count {
                    return None;
                }
                addr += i * self.size_of(*elem);
                ty = *elem;
                rest = r;
            }
        }
        Some((addr, ty))
    }

    // ---- values

    pub fn decode(&self, name: &str, ty: TypeId, bytes: &[u8], addr: u32) -> Node {
        let mut n = Node::new(name, self.type_name(ty));
        let size = self.size_of(ty) as usize;
        match self.strip(ty) {
            Some(Ty::Struct { members, .. }) => {
                for m in members {
                    let at = m.offset as usize;
                    let child = match m.bits {
                        Some((shift, width)) => {
                            let storage = if m.storage > 0 { m.storage } else { self.size_of(m.ty) };
                            let mut c = Node::new(&m.name, format!("{}:{width}", self.type_name(m.ty)));
                            match bytes.get(at..at + storage as usize) {
                                Some(b) => {
                                    let raw = (le(b) >> shift) & mask(width);
                                    let signed = matches!(self.strip(m.ty), Some(Ty::Base { enc: Enc::Signed, .. }));
                                    let v = if signed { sign_extend(raw, width) } else { raw as i64 };
                                    c.val = Val::Int { v, size: storage, signed };
                                    c.edit = Some(Edit { addr: addr + m.offset, size: storage, bits: Some((shift, width)), kind: EditKind::Int { signed } });
                                }
                                None => c.val = Val::Text("not read".into()),
                            }
                            c
                        }
                        None => self.decode(&m.name, m.ty, bytes.get(at..).unwrap_or(&[]), addr + m.offset),
                    };
                    n.children.push(child);
                }
            }
            Some(Ty::Array { elem, count }) => {
                let es = self.size_of(*elem) as usize;
                let is_text = matches!(self.strip(*elem), Some(Ty::Base { enc: Enc::Char, size: 1, .. }));
                if is_text {
                    let b = &bytes[..(*count as usize).min(bytes.len())];
                    let s: String = b.iter().take_while(|c| **c != 0).map(|&c| if (0x20..0x7f).contains(&c) { c as char } else { '.' }).collect();
                    n.val = Val::Text(format!("\"{s}\""));
                }
                for i in 0..(*count as usize).min(MAX_CHILDREN) {
                    n.children.push(self.decode(&format!("[{i}]"), *elem, bytes.get(i * es..).unwrap_or(&[]), addr + (i * es) as u32));
                }
                if *count as usize > MAX_CHILDREN {
                    n.children.push(Node { val: Val::Text(format!("{} more not shown", *count as usize - MAX_CHILDREN)), ..Node::new("…", String::new()) });
                }
            }
            Some(t) => match bytes.get(..size) {
                Some(b) if size > 0 => {
                    n.val = scalar(t, le(b));
                    n.edit = edit_kind(t).map(|kind| Edit { addr, size: size as u32, bits: None, kind });
                }
                _ => n.val = Val::Text("not read".into()),
            },
            None => n.val = Val::Text("?".into()),
        }
        n
    }

    // MDB prints values without names: { 29262 25708 { 7 3 ... } ... }. Put the names back
    // from the type; `addr` (a static variable) makes the leaves editable.
    pub fn label(&self, name: &str, ty: Option<TypeId>, raw: &Raw, addr: Option<u32>) -> Node {
        let mut n = Node::new(name, ty.map_or(String::new(), |t| self.type_name(t)));
        let t = ty.and_then(|t| self.strip(t));
        match (raw, t) {
            (Raw::List(items), Some(Ty::Struct { members, .. })) if items.len() == members.len() => {
                for (m, r) in members.iter().zip(items) {
                    let a = if m.bits.is_none() { addr.map(|a| a + m.offset) } else { None };
                    n.children.push(self.label(&m.name, Some(m.ty), r, a));
                }
            }
            (Raw::List(items), Some(Ty::Array { elem, .. })) => {
                let es = self.size_of(*elem);
                for (i, r) in items.iter().enumerate().take(MAX_CHILDREN) {
                    n.children.push(self.label(&format!("[{i}]"), Some(*elem), r, addr.map(|a| a + i as u32 * es)));
                }
            }
            (Raw::List(items), _) => {
                for (i, r) in items.iter().enumerate().take(MAX_CHILDREN) {
                    n.children.push(self.label(&format!("[{i}]"), None, r, None));
                }
            }
            (Raw::Val(text), Some(t)) => {
                let size = ty.map_or(0, |id| self.size_of(id));
                match parse_value(text) {
                    Some(raw) => {
                        let v = scalar(t, raw & mask(size * 8));
                        n.val = if matches!(v, Val::Text(_)) { Val::Text(text.clone()) } else { v };
                        n.edit = addr.and_then(|a| Some(Edit { addr: a, size, bits: None, kind: edit_kind(t)? }));
                    }
                    None => n.val = Val::Text(text.clone()),
                }
            }
            (Raw::Val(text), None) => {
                n.val = match parse_value(text) {
                    Some(v) => Val::Int { v: v as i64, size: 0, signed: text.starts_with('-') },
                    None => Val::Text(text.clone()),
                }
            }
        }
        n
    }
}

pub const MAX_CHILDREN: usize = 512;

// The value to store for an edit, as the raw bits of the field.
pub fn encode(e: &Edit, text: &str) -> Result<u64, String> {
    let text = text.trim();
    let bits = e.bits.map_or(e.size * 8, |(_, w)| w);
    let int = |t: &str| -> Result<u64, String> {
        let v = parse_value(t).or_else(|| one_char(t).filter(|_| bits == 8)).ok_or_else(|| if t.is_empty() { "type a value".to_string() } else { format!("not a number: {t}") })?;
        let fits = if bits >= 64 { true } else if t.starts_with('-') { (v as i64) >= -(1i64 << (bits - 1)) } else { v <= mask(bits) };
        if fits { Ok(v & mask(bits)) } else { Err(format!("{t} does not fit in {bits} bits")) }
    };
    match &e.kind {
        EditKind::Int { .. } | EditKind::Pointer => int(text),
        EditKind::Bool => parse_value(text).filter(|v| *v < 2).ok_or_else(|| "true or false".into()),
        EditKind::Enum(values) => match values.iter().find(|(_, n)| n == text) {
            Some((v, _)) => Ok(*v as u64 & mask(bits)),
            None => int(text),
        },
        EditKind::Float => {
            let f: f64 = text.parse().map_err(|_| format!("not a number: {text}"))?;
            Ok(if e.size == 8 { f.to_bits() } else { (f as f32).to_bits() as u64 })
        }
    }
}

// A letter without its quotes, for a value of one byte: A
fn one_char(t: &str) -> Option<u64> {
    let mut it = t.chars();
    match (it.next(), it.next()) {
        (Some(c), None) if c.is_ascii_alphabetic() => Some(c as u64),
        _ => None,
    }
}

fn le(b: &[u8]) -> u64 {
    b.iter().take(8).rev().fold(0, |a, &x| a << 8 | x as u64)
}

fn mask(bits: u32) -> u64 {
    if bits >= 64 { u64::MAX } else { (1 << bits) - 1 }
}

fn sign_extend(v: u64, bits: u32) -> i64 {
    if bits == 0 || bits >= 64 {
        return v as i64;
    }
    let s = 64 - bits;
    ((v << s) as i64) >> s
}

// "123", "-4", "0x9528"
fn parse_value(t: &str) -> Option<u64> {
    let t = t.trim();
    if let Some(n) = t.strip_prefix('-') {
        return parse_value(n).map(|v| (v as i64).wrapping_neg() as u64);
    }
    // a character as the char format shows it: 'A', '\n', '\0', '\x1B'
    if let Some(c) = t.strip_prefix('\'').and_then(|c| c.strip_suffix('\'')) {
        return match c {
            "\\0" => Some(0),
            "\\n" => Some(10),
            "\\r" => Some(13),
            "\\t" => Some(9),
            _ => match c.strip_prefix("\\x") {
                Some(h) => u64::from_str_radix(h, 16).ok(),
                None => {
                    let mut it = c.chars();
                    match (it.next(), it.next()) {
                        (Some(ch), None) if ch.is_ascii() => Some(ch as u64),
                        _ => None,
                    }
                }
            },
        };
    }
    match t {
        "true" => return Some(1),
        "false" => return Some(0),
        _ => {}
    }
    if let Some(b) = t.strip_prefix("0b").or_else(|| t.strip_prefix("0B")) {
        return u64::from_str_radix(b, 2).ok();
    }
    match t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        Some(h) => u64::from_str_radix(h, 16).ok(),
        None => t.parse().ok(),
    }
}

fn scalar(t: &Ty, raw: u64) -> Val {
    match t {
        Ty::Base { enc: Enc::Float, size: 8, .. } => Val::Float(f64::from_bits(raw)),
        Ty::Base { enc: Enc::Float, .. } => Val::Float(f32::from_bits(raw as u32) as f64),
        Ty::Base { enc: Enc::Bool, .. } => Val::Bool(raw != 0),
        Ty::Base { enc: Enc::Signed, size, .. } => Val::Int { v: sign_extend(raw, size * 8), size: *size, signed: true },
        Ty::Base { enc: Enc::Char, size, .. } => Val::Char(raw as u8, *size),
        Ty::Base { size, .. } => Val::Int { v: raw as i64, size: *size, signed: false },
        Ty::Enum { values, size, .. } => {
            let v = sign_extend(raw, size * 8);
            Val::Enum(v, values.iter().find(|(x, _)| *x == v || *x as u64 & mask(size * 8) == raw).map(|(_, n)| n.clone()))
        }
        Ty::Pointer { .. } => Val::Pointer(raw as u32),
        _ => Val::Text("?".into()),
    }
}

fn edit_kind(t: &Ty) -> Option<EditKind> {
    Some(match t {
        Ty::Base { enc: Enc::Float, .. } => EditKind::Float,
        Ty::Base { enc: Enc::Bool, .. } => EditKind::Bool,
        Ty::Base { enc: Enc::Signed, .. } => EditKind::Int { signed: true },
        Ty::Base { .. } => EditKind::Int { signed: false },
        Ty::Enum { values, .. } => EditKind::Enum(values.clone()),
        Ty::Pointer { .. } => EditKind::Pointer,
        _ => return None,
    })
}

// ---- the value tree shown in Watches and Variables

#[derive(Clone, Debug, PartialEq)]
pub enum Val {
    None,
    Int { v: i64, size: u32, signed: bool },
    Char(u8, u32),
    Float(f64),
    Bool(bool),
    Enum(i64, Option<String>),
    Pointer(u32),
    Text(String),
}

// How a watch or local shows a number. None everywhere means the type's own format.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Fmt {
    Dec,
    Hex,
    Char,
    Bool,
}

impl Fmt {
    pub const ALL: [Fmt; 4] = [Fmt::Dec, Fmt::Hex, Fmt::Char, Fmt::Bool];
    pub fn label(self) -> &'static str {
        match self {
            Fmt::Dec => "dec",
            Fmt::Hex => "hex",
            Fmt::Char => "char",
            Fmt::Bool => "bool",
        }
    }
}

fn char_literal(b: u8) -> String {
    match b {
        0 => "'\\0'".into(),
        b'\n' => "'\\n'".into(),
        b'\r' => "'\\r'".into(),
        b'\t' => "'\\t'".into(),
        0x20..0x7f => format!("'{}'", b as char),
        _ => format!("'\\x{b:02X}'"),
    }
}

impl Val {
    // Whether the format menu applies (integers, chars, bools, enums).
    pub fn formattable(&self) -> bool {
        matches!(self, Val::Int { .. } | Val::Char(..) | Val::Bool(_) | Val::Enum(..))
    }

    // The format the type shows by itself; None for an enum (shown by name).
    pub fn natural(&self) -> Option<Fmt> {
        match self {
            Val::Int { .. } => Some(Fmt::Dec),
            Val::Char(..) => Some(Fmt::Char),
            Val::Bool(_) => Some(Fmt::Bool),
            _ => None,
        }
    }

    // The value in a chosen format; None (or a value that has no number) shows it as its type does.
    pub fn show_as(&self, fmt: Option<Fmt>) -> String {
        let (v, size, signed): (i64, u32, bool) = match self {
            Val::Int { v, size, signed } => (*v, *size, *signed),
            Val::Char(c, size) => (*c as i64, (*size).max(1), false),
            Val::Bool(b) => (*b as i64, 1, false),
            Val::Enum(v, _) => (*v, 0, true),
            _ => return self.show(false),
        };
        let Some(fmt) = fmt else { return self.show(false) };
        let bits = if size == 0 { 64 } else { size * 8 };
        let u = v as u64 & mask(bits);
        match fmt {
            Fmt::Dec if signed => format!("{v}"),
            Fmt::Dec => format!("{u}"),
            Fmt::Hex if size > 0 => format!("0x{u:0w$X}", w = size as usize * 2),
            Fmt::Hex => format!("0x{u:X}"),
            Fmt::Char => char_literal((u & 0xff) as u8),
            Fmt::Bool => (u != 0).to_string(),
        }
    }

    // What the field starts with when the value is edited: something `encode` takes back.
    pub fn edit_text(&self, fmt: Option<Fmt>) -> String {
        match (self, fmt) {
            (Val::Enum(_, Some(name)), None) => name.clone(),
            (Val::Char(..), None) => self.show_as(Some(Fmt::Char)),
            _ => self.show_as(fmt),
        }
    }

    // The value as a number, for plots and scripts.
    pub fn num(&self) -> Option<f64> {
        match self {
            Val::Int { v, size, signed: false } if *size > 0 => Some((*v as u64 & mask(size * 8)) as f64),
            Val::Int { v, .. } | Val::Enum(v, _) => Some(*v as f64),
            Val::Char(c, _) => Some(*c as f64),
            Val::Float(f) => Some(*f),
            Val::Bool(b) => Some(*b as u8 as f64),
            Val::Pointer(p) => Some(*p as f64),
            Val::None | Val::Text(_) => None,
        }
    }

    pub fn show(&self, hex: bool) -> String {
        match self {
            Val::None => String::new(),
            Val::Int { v, size, .. } if hex && *size > 0 => format!("0x{:0w$X}", *v as u64 & mask(size * 8), w = *size as usize * 2),
            Val::Int { v, signed: false, size } if *size > 0 => format!("{}", *v as u64 & mask(size * 8)),
            Val::Int { v, .. } => format!("{v}"),
            Val::Char(c, _) if (0x20..0x7f).contains(c) => if hex { format!("0x{c:02X} '{}'", *c as char) } else { format!("{c} '{}'", *c as char) },
            Val::Char(c, _) => if hex { format!("0x{c:02X}") } else { format!("{c}") },
            Val::Float(f) => format!("{f}"),
            Val::Bool(b) => format!("{b}"),
            Val::Enum(v, Some(n)) => if hex { format!("{n} (0x{v:X})") } else { format!("{n} ({v})") },
            Val::Enum(v, None) => format!("{v}"),
            Val::Pointer(p) => format!("0x{p:04X}"),
            Val::Text(t) => t.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum EditKind {
    Int { signed: bool },
    Float,
    Bool,
    Enum(Vec<(i64, String)>),
    Pointer,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Edit {
    pub addr: u32,
    pub size: u32,
    pub bits: Option<(u32, u32)>,
    pub kind: EditKind,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Node {
    pub name: String,
    pub ty: String,
    pub val: Val,
    pub children: Vec<Node>,
    pub edit: Option<Edit>,
}

impl Node {
    pub fn new(name: &str, ty: String) -> Node {
        Node { name: name.to_string(), ty, val: Val::None, children: Vec::new(), edit: None }
    }

    // Take the addresses of the same value read from memory, when that memory holds what is shown
    // here. False, and nothing taken, when it does not: then it is not where this value is.
    pub fn take_edits(&mut self, mem: &Node) -> bool {
        let same = self.same_as(mem);
        if same {
            self.copy_edits(mem);
        }
        same
    }

    pub fn same_as(&self, mem: &Node) -> bool {
        if self.children.len() != mem.children.len() {
            return false;
        }
        match (self.children.is_empty(), &self.val, &mem.val) {
            (false, ..) => self.children.iter().zip(&mem.children).all(|(a, b)| a.same_as(b)),
            // MDB prints fewer digits than the value has
            (_, Val::Float(a), Val::Float(b)) => a == b || (a - b).abs() <= 1e-4 * a.abs().max(b.abs()) || a.is_nan() && b.is_nan(),
            (_, a, b) => a.num().is_some() && a.num() == b.num(),
        }
    }

    fn copy_edits(&mut self, mem: &Node) {
        self.edit = mem.edit.clone();
        for (a, b) in self.children.iter_mut().zip(&mem.children) {
            a.copy_edits(b);
        }
    }

    // Every node with its C path: `cfg`, `cfg.uart`, `cfg.uart.baud`, `buf[3]`.
    pub fn visit(&self, path: &str, f: &mut impl FnMut(&str, &Node)) {
        f(path, self);
        for c in &self.children {
            let p = if c.name.starts_with('[') { format!("{path}{}", c.name) } else { format!("{path}.{}", c.name) };
            c.visit(&p, f);
        }
    }

    // path -> shown value, to mark what changed since the last halt
    pub fn flatten(&self, prefix: &str, out: &mut HashMap<String, String>) {
        let path = format!("{prefix}/{}", self.name);
        out.insert(path.clone(), self.val.show(false));
        for c in &self.children {
            c.flatten(&path, out);
        }
    }
}

// MDB's value syntax: numbers and nested { }.
#[derive(Clone, Debug, PartialEq)]
pub enum Raw {
    Val(String),
    List(Vec<Raw>),
}

pub fn parse_raw(text: &str) -> Raw {
    fn list(tokens: &mut std::iter::Peekable<std::vec::IntoIter<String>>) -> Vec<Raw> {
        let mut out = Vec::new();
        while let Some(t) = tokens.next() {
            match t.as_str() {
                "{" => out.push(Raw::List(list(tokens))),
                "}" => break,
                _ => out.push(Raw::Val(t)),
            }
        }
        out
    }
    let spaced = text.replace('{', " { ").replace('}', " } ");
    let tokens: Vec<String> = spaced.split_whitespace().map(String::from).collect();
    let mut it = tokens.into_iter().peekable();
    let mut all = list(&mut it);
    if all.len() == 1 { all.pop().unwrap() } else { Raw::List(all) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn int(size: u32) -> Edit {
        Edit { addr: 0, size, bits: None, kind: EditKind::Int { signed: true } }
    }

    #[test]
    fn typed_values_in_every_notation() {
        let ok = |e: &Edit, t: &str| encode(e, t).unwrap();
        for t in ["65", "0x41", "0b1000001", "'A'", " 65 "] {
            assert_eq!(ok(&int(2), t), 65, "{t}");
        }
        assert_eq!(ok(&int(2), "-2"), 0xFFFE);
        for t in ["", "65536", "-32769", "12z", "0x", "-", "A"] {
            assert!(encode(&int(2), t).is_err(), "{t}");
        }
        assert_eq!(ok(&int(1), "A"), 65);
        let on = Edit { kind: EditKind::Bool, ..int(1) };
        assert_eq!((ok(&on, "true"), ok(&on, "0x00")), (1, 0));
        assert!(encode(&on, "2").is_err());
        let mode = Edit { kind: EditKind::Enum(vec![(0, "OFF".into()), (2, "RUN".into())]), ..int(2) };
        assert_eq!((ok(&mode, "RUN"), ok(&mode, "7")), (2, 7));
        assert!(encode(&mode, "WALK").is_err());
        assert_eq!(ok(&Edit { kind: EditKind::Float, ..int(4) }, "1.5"), 0x3FC0_0000);
        // what the field starts with is always something it takes back
        for v in [Val::Int { v: -4, size: 2, signed: true }, Val::Char(0x41, 1), Val::Char(0, 1), Val::Char(0x80, 1)] {
            for f in [None, Some(Fmt::Dec), Some(Fmt::Hex), Some(Fmt::Char)] {
                let size = if matches!(v, Val::Char(..)) { 1 } else { 2 };
                if f == Some(Fmt::Char) && size == 2 {
                    continue;
                }
                assert_eq!(ok(&int(size), &v.edit_text(f)) as u8, v.num().unwrap() as i64 as u8, "{v:?} {f:?}");
            }
        }
    }

    #[test]
    fn locals_know_their_register_or_place_on_the_stack() {
        let text = " <1><10>: Abbrev Number: 1 (DW_TAG_base_type)\n    <11>   DW_AT_name        : int\n    <12>   DW_AT_byte_size   : 2\n    <13>   DW_AT_encoding    : 5\t(signed)\n \
            <1><20>: Abbrev Number: 2 (DW_TAG_subprogram)\n    <21>   DW_AT_name        : step\n    <22>   DW_AT_frame_base  : 1 byte block: 5e \t(DW_OP_reg14 (r14))\n \
            <2><30>: Abbrev Number: 3 (DW_TAG_variable)\n    <31>   DW_AT_name        : i\n    <32>   DW_AT_type        : <0x10>\n    <33>   DW_AT_location    : 2 byte block: 91 4 \t(DW_OP_fbreg: 4)\n \
            <2><40>: Abbrev Number: 3 (DW_TAG_variable)\n    <41>   DW_AT_name        : j\n    <42>   DW_AT_type        : <0x10>\n    <43>   DW_AT_location    : 2 byte block: 7e 7e \t(DW_OP_breg14 (r14): -2)\n \
            <2><50>: Abbrev Number: 3 (DW_TAG_variable)\n    <51>   DW_AT_name        : k\n    <52>   DW_AT_type        : <0x10>\n    <53>   DW_AT_location    : 1 byte block: 50 \t(DW_OP_reg0 (r0))\n \
            <2><60>: Abbrev Number: 3 (DW_TAG_variable)\n    <61>   DW_AT_name        : k\n    <62>   DW_AT_type        : <0x10>\n    <63>   DW_AT_location    : 1 byte block: 51 \t(DW_OP_reg1 (r1))\n \
            <2><70>: Abbrev Number: 3 (DW_TAG_variable)\n    <71>   DW_AT_name        : m\n    <72>   DW_AT_type        : <0x10>\n    <73>   DW_AT_location    : 0x40 (location list)\n \
            <1><80>: Abbrev Number: 2 (DW_TAG_subprogram)\n    <81>   DW_AT_name        : newer\n    <82>   DW_AT_frame_base  : 1 byte block: 9c \t(DW_OP_call_frame_cfa)\n \
            <2><90>: Abbrev Number: 3 (DW_TAG_variable)\n    <91>   DW_AT_name        : i\n    <92>   DW_AT_type        : <0x10>\n    <93>   DW_AT_location    : 2 byte block: 91 6 \t(DW_OP_fbreg: 6)\n";
        let dw = Dwarf::parse(text);
        let place = |f: &str, n: &str| dw.variable(Some(f), n).unwrap().place;
        assert_eq!((place("step", "i"), place("step", "j")), (Some(Place::Based(14, 4)), Some(Place::Based(14, -2))));
        assert_eq!((place("step", "k"), place("step", "m")), (None, None));
        assert_eq!(place("newer", "i"), Some(Place::Frame(6)));
    }

    // XC8's int8_t (encoding 6, "signed char"), uint8_t (8) and GCC's plain char (6, "char")
    #[test]
    fn int8_keeps_its_sign_and_chars_stay_text() {
        let die = |off: &str, name: &str, enc: u32| {
            format!(" <1><{off}>: Abbrev Number: 6 (DW_TAG_base_type)\n    <1>   DW_AT_name        : {name}\n    <2>   DW_AT_byte_size   : 1\n    <3>   DW_AT_encoding    : {enc}\t(x)\n")
        };
        let dw = Dwarf::parse(&[die("a", "signed char", 6), die("b", "unsigned char", 8), die("c", "char", 6)].concat());
        let val = |id: TypeId| dw.decode("v", id, &[0xFB], 0).val;
        assert_eq!(val(0xa).show(false), "-5");
        assert_eq!(val(0xa).num(), Some(-5.0));
        assert_eq!(val(0xb).num(), Some(251.0));
        assert!(matches!(val(0xc), Val::Char(0xFB, 1)));
        assert_eq!(edit_kind(&dw.types[&0xa]), Some(EditKind::Int { signed: true }));
    }
}
