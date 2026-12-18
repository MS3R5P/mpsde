// C syntax colors for the source view, and finding the variable under the mouse.
// Spans are char columns (the view is monospace and tabs are already spaces).

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Plain,
    Keyword,
    Type,
    Preproc,
    Comment,
    Str,
    Number,
    Macro,
    Func,
    Ident,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Span {
    pub start: usize,
    pub end: usize,
    pub kind: Kind,
}

const KEYWORDS: &[&str] = &[
    "auto", "break", "case", "const", "continue", "default", "do", "else", "enum", "extern", "for", "goto", "if",
    "inline", "register", "restrict", "return", "sizeof", "static", "struct", "switch", "typedef", "union",
    "volatile", "while", "_Static_assert", "static_assert", "_Alignas", "_Alignof", "_Noreturn", "__attribute__",
    "__asm__", "asm", "__inline", "__inline__", "__volatile__", "__extension__", "__builtin_expect",
];

const TYPES: &[&str] = &["void", "char", "short", "int", "long", "float", "double", "signed", "unsigned", "_Bool", "bool", "size_t"];

const CONSTANTS: &[&str] = &["true", "false", "NULL"];

// Whole file at once, so a /* comment */ can run over several lines.
pub fn highlight(lines: &[String]) -> Vec<Vec<Span>> {
    let mut in_comment = false;
    lines.iter().map(|l| line(l, &mut in_comment)).collect()
}

fn line(text: &str, in_comment: &mut bool) -> Vec<Span> {
    let c: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut push = |start: usize, end: usize, kind: Kind| {
        if end > start {
            out.push(Span { start, end, kind });
        }
    };
    let mut i = 0;
    if *in_comment {
        let end = find_comment_end(&c, 0);
        push(0, end.unwrap_or(c.len()), Kind::Comment);
        match end {
            Some(e) => {
                *in_comment = false;
                i = e;
            }
            None => return out,
        }
    }
    // "#include", "#define" ... at the start of the line
    let first = c.iter().position(|ch| !ch.is_whitespace());
    let mut include = false;
    if let Some(f) = first.filter(|&f| f >= i && c[f] == '#') {
        let mut e = f + 1;
        while e < c.len() && c[e] == ' ' {
            e += 1;
        }
        while e < c.len() && c[e].is_ascii_alphabetic() {
            e += 1;
        }
        include = c[f..e].iter().collect::<String>().ends_with("include");
        push(f, e, Kind::Preproc);
        i = e;
    }
    while i < c.len() {
        let ch = c[i];
        let next = c.get(i + 1).copied();
        let start = i;
        if ch == '/' && next == Some('/') {
            push(i, c.len(), Kind::Comment);
            break;
        } else if ch == '/' && next == Some('*') {
            match find_comment_end(&c, i + 2) {
                Some(e) => {
                    push(i, e, Kind::Comment);
                    i = e;
                }
                None => {
                    push(i, c.len(), Kind::Comment);
                    *in_comment = true;
                    break;
                }
            }
        } else if ch == '"' || ch == '\'' || (include && ch == '<') {
            let close = if ch == '<' { '>' } else { ch };
            i += 1;
            while i < c.len() && c[i] != close {
                i += if c[i] == '\\' { 2 } else { 1 };
            }
            i = (i + 1).min(c.len());
            push(start, i, Kind::Str);
        } else if ch.is_ascii_digit() || (ch == '.' && next.is_some_and(|n| n.is_ascii_digit())) {
            while i < c.len() && (c[i].is_ascii_alphanumeric() || c[i] == '.' || c[i] == '_') {
                i += 1;
            }
            push(start, i, Kind::Number);
        } else if ch.is_alphabetic() || ch == '_' {
            while i < c.len() && (c[i].is_alphanumeric() || c[i] == '_') {
                i += 1;
            }
            let word: String = c[start..i].iter().collect();
            let call = c[i..].iter().find(|ch| !ch.is_whitespace()) == Some(&'(');
            push(start, i, word_kind(&word, call));
        } else {
            while i < c.len() && !c[i].is_alphanumeric() && !matches!(c[i], '_' | '"' | '\'' | '/' | '.' | '<') {
                i += 1;
            }
            push(start, i.max(start + 1), Kind::Plain);
            i = i.max(start + 1);
        }
    }
    out
}

fn find_comment_end(c: &[char], from: usize) -> Option<usize> {
    (from..c.len().saturating_sub(1)).find(|&j| c[j] == '*' && c[j + 1] == '/').map(|j| j + 2)
}

fn word_kind(w: &str, call: bool) -> Kind {
    if KEYWORDS.contains(&w) {
        Kind::Keyword
    } else if TYPES.contains(&w) || (w.ends_with("_t") && w.len() > 2) {
        Kind::Type
    } else if CONSTANTS.contains(&w) {
        Kind::Number
    } else if w.len() > 1 && w.chars().any(|c| c.is_ascii_uppercase()) && !w.chars().any(|c| c.is_ascii_lowercase()) {
        Kind::Macro
    } else if call {
        Kind::Func
    } else {
        Kind::Ident
    }
}

// The expression under column `col`: `cfg.uart.baud` when the mouse is on `baud`,
// `buf[3].x` on `x`. Returns its columns and the text; only identifiers count.
pub fn expr_at(text: &str, spans: &[Span], col: usize) -> Option<(usize, usize, String)> {
    let s = spans.iter().find(|s| s.start <= col && col < s.end && matches!(s.kind, Kind::Ident | Kind::Macro))?;
    let c: Vec<char> = text.chars().collect();
    let mut start = s.start;
    loop {
        // step back over ".", "->" or "[123]" and the identifier before it
        let mut j = start;
        if j >= 1 && c[j - 1] == '.' {
            j -= 1;
        } else if j >= 2 && c[j - 1] == '>' && c[j - 2] == '-' {
            j -= 2;
        } else {
            break;
        }
        while j >= 1 && c[j - 1] == ']' {
            let open = c[..j - 1].iter().rposition(|&ch| ch == '[')?;
            if !c[open + 1..j - 1].iter().all(|ch| ch.is_ascii_alphanumeric()) {
                return None;
            }
            j = open;
        }
        let id_start = c[..j].iter().rposition(|ch| !(ch.is_alphanumeric() || *ch == '_')).map_or(0, |p| p + 1);
        if id_start == j {
            break;
        }
        start = id_start;
    }
    Some((start, s.end, c[start..s.end].iter().collect()))
}

// The variable an expression starts with: `cfg` for `cfg.uart.baud`.
pub fn base_name(expr: &str) -> &str {
    let end = expr.find(['.', '[', '-']).unwrap_or(expr.len());
    &expr[..end]
}
