// RAM log decoder: a RAM ring of 16-bit words, word = module << 10 | code.

#[derive(Debug, PartialEq)]
pub struct Entry {
    pub word: u16,
    pub module: String,
    pub code: u16,
}

// Names of an enum's members, by value: typedef enum { LOG_MODULE_SYSTEM = 0, ... } LogModule_t;
pub fn parse_enum(header: &str, enum_name: &str) -> Vec<(u32, String)> {
    let Some(end) = header.find(&format!("}} {enum_name};")) else { return Vec::new() };
    let Some(start) = header[..end].rfind('{') else { return Vec::new() };
    let mut out = Vec::new();
    let mut next = 0;
    for item in strip_comments(&header[start + 1..end]).split(',') {
        let item = item.trim();
        if item.is_empty() {
            continue;
        }
        let (name, value) = match item.split_once('=') {
            Some((n, v)) => (n.trim(), crate::parse::parse_number(v).unwrap_or(next)),
            None => (item, next),
        };
        out.push((value, name.to_string()));
        next = value + 1;
    }
    out
}

fn strip_comments(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    loop {
        let line = rest.find("//");
        let block = rest.find("/*");
        match (line, block) {
            (Some(l), b) if b.is_none_or(|b| l < b) => {
                out.push_str(&rest[..l]);
                rest = rest[l..].find('\n').map_or("", |n| &rest[l + n..]);
            }
            (_, Some(b)) => {
                out.push_str(&rest[..b]);
                rest = rest[b..].find("*/").map_or("", |n| &rest[b + n + 2..]);
            }
            _ => {
                out.push_str(rest);
                return out;
            }
        }
    }
}

// "LOG_MODULE_MOTOR" -> "MOTOR"
fn short(name: &str, prefix: &str) -> String {
    name.strip_prefix(prefix).unwrap_or(name).to_string()
}

fn common_prefix(names: &[(u32, String)]) -> String {
    let Some(first) = names.first() else { return String::new() };
    let mut p = first.1.as_str();
    for (_, n) in names {
        while !n.starts_with(p) {
            p = &p[..p.len() - 1];
        }
    }
    // cut back to the last '_' so "LOG_MODULE_S..." does not eat a module's first letters
    p.rfind('_').map_or(String::new(), |i| p[..=i].to_string())
}

// Ring order: once full, the oldest word is at `head`; before that, slots 0..used.
pub fn decode(store: &[u16], head: usize, used: usize, modules: &[(u32, String)]) -> Vec<Entry> {
    let n = store.len();
    let order: Vec<usize> = if used < n { (0..used).collect() } else { (0..n).map(|i| (head + i) % n).collect() };
    let prefix = common_prefix(modules);
    order
        .into_iter()
        .map(|i| {
            let word = store[i];
            let m = (word >> 10) as u32;
            let module = modules.iter().find(|(v, _)| *v == m).map_or(format!("module {m}"), |(_, name)| short(name, &prefix));
            Entry { word, module, code: word & 0x3ff }
        })
        .collect()
}
