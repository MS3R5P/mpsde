// Which lines of a C file sit in an #if / #ifdef branch the compiler leaves out, so the source
// view can grey them. The compiler's own preprocessor decides, with the build's flags: a copy of
// the file gets a marker line at the top of every branch, `gcc -E` runs on it, and a branch whose
// marker is missing from the output is inactive. That way every macro counts, also the ones from
// headers and the compiler's own (__dsPIC33C__, __DEBUG, ...).

use crate::syntax::{Kind, Span};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

// What a background run sends back: the inactive lines, or why it could not tell.
pub type Result = std::result::Result<Vec<bool>, String>;

#[derive(Clone, Debug)]
pub struct Flags {
    pub gcc: PathBuf,
    // -mcpu, -mdfp, -D and -I, as the build passes them
    pub args: Vec<String>,
}

// One branch of a conditional: its directive ends on `marker_after`, its lines are `body`.
#[derive(Debug, PartialEq)]
pub struct Branch {
    pub marker_after: usize,
    pub body: std::ops::Range<usize>,
}

// The directive on a line (`if`, `ifdef`, `else`, ...), when the line is one and not in a comment.
fn directive<'a>(line: &'a str, spans: &[Span]) -> Option<&'a str> {
    let t = line.trim_start();
    let col = line.chars().count() - t.chars().count();
    if !t.starts_with('#') || !spans.iter().any(|s| s.start == col && s.kind == Kind::Preproc) {
        return None;
    }
    let rest = t[1..].trim_start();
    Some(&rest[..rest.find(|c: char| !c.is_ascii_alphabetic()).unwrap_or(rest.len())])
}

pub fn branches(lines: &[String], spans: &[Vec<Span>]) -> Vec<Branch> {
    let mut out = Vec::new();
    // per open conditional: the current branch's index in `out`
    let mut open: Vec<usize> = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let d = directive(&lines[i], spans.get(i).map_or(&[][..], Vec::as_slice));
        let start = i;
        // a directive continues over lines that end with a backslash
        while lines[i].trim_end().ends_with('\\') && i + 1 < lines.len() {
            i += 1;
        }
        match d {
            Some("if" | "ifdef" | "ifndef") => {
                open.push(out.len());
                out.push(Branch { marker_after: i, body: i + 1..i + 1 });
            }
            Some("elif" | "elifdef" | "elifndef" | "else") => {
                if let Some(b) = open.last_mut() {
                    out[*b].body.end = start;
                    *b = out.len();
                    out.push(Branch { marker_after: i, body: i + 1..i + 1 });
                }
            }
            Some("endif") => {
                if let Some(b) = open.pop() {
                    out[b].body.end = start;
                }
            }
            _ => {}
        }
        i += 1;
    }
    for b in open {
        out[b].body.end = lines.len();
    }
    out
}

fn marker(i: usize) -> String {
    format!("__mpsde_branch_{i}__")
}

// The file with a marker line after every branch's directive.
pub fn marked(lines: &[String], branches: &[Branch]) -> String {
    let mut after: Vec<Vec<usize>> = vec![Vec::new(); lines.len()];
    for (i, b) in branches.iter().enumerate() {
        after[b.marker_after].push(i);
    }
    let mut out = String::new();
    for (line, ids) in lines.iter().zip(&after) {
        out.push_str(line);
        out.push('\n');
        for id in ids {
            out.push_str(&marker(*id));
            out.push('\n');
        }
    }
    out
}

// One flag per line: true when the line is in a branch the compiler leaves out.
pub fn inactive(file: &Path, lines: &[String], spans: &[Vec<Span>], flags: &Flags) -> Result {
    let branches = branches(lines, spans);
    let mut out = vec![false; lines.len()];
    if branches.is_empty() {
        return Ok(out);
    }
    static N: AtomicUsize = AtomicUsize::new(0);
    let tmp = std::env::temp_dir().join(format!("mpsde-cond-{}-{}.c", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
    std::fs::write(&tmp, marked(lines, &branches)).map_err(|e| e.to_string())?;
    let dir = file.parent().unwrap_or(Path::new("."));
    let r = Command::new(&flags.gcc).args(["-E", "-x", "c"]).args(&flags.args).arg(format!("-I{}", dir.display())).arg(&tmp).output();
    let _ = std::fs::remove_file(&tmp);
    let r = r.map_err(|e| format!("{}: {e}", flags.gcc.display()))?;
    if !r.status.success() {
        let err = String::from_utf8_lossy(&r.stderr);
        let first = err.lines().find(|l| l.contains("error")).or(err.lines().next()).unwrap_or("preprocessor failed");
        return Err(first.replace(&tmp.to_string_lossy().into_owned(), &file.to_string_lossy()));
    }
    let text = String::from_utf8_lossy(&r.stdout);
    let seen: HashSet<usize> = text.match_indices("__mpsde_branch_").filter_map(|(at, _)| text[at + 15..].split("__").next()?.parse().ok()).collect();
    for (i, b) in branches.iter().enumerate() {
        if !seen.contains(&i) {
            for l in b.body.clone() {
                out[l] = true;
            }
        }
    }
    Ok(out)
}
