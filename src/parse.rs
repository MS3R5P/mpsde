// Parsers for MDB's text output. The stream parser sees every line MDB prints;
// the reply parsers get only the lines between a command and its end marker.

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Stop {
    pub address: u32,
    pub file: Option<String>,
    pub line: Option<u32>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    Running,
    Halted,
    Stop(Stop),
}

// MDB prints its ">" prompt without a newline, so it sticks to the next line.
pub fn clean(line: &str) -> &str {
    line.trim_end_matches(['\r', '\n']).trim_start_matches('>')
}

pub fn parse_hex(s: &str) -> Option<u32> {
    let s = s.trim();
    let s = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")).unwrap_or(s);
    u32::from_str_radix(s, 16).ok()
}

pub fn parse_number(s: &str) -> Option<u32> {
    let s = s.trim();
    if s.starts_with("0x") || s.starts_with("0X") {
        parse_hex(s)
    } else {
        s.parse().ok()
    }
}

#[derive(Default)]
pub struct StreamParser {
    stop: Option<Stop>,
}

pub struct Fed {
    pub events: Vec<Event>,
    // true when the line was a run-state line, so it is not part of a command reply
    pub consumed: bool,
}

impl StreamParser {
    pub fn feed(&mut self, raw: &str) -> Fed {
        // MDB's prompt can land at the end of a run-state line too: "Stop at>", "file:main.c>"
        let line = clean(raw).trim_end_matches('>');
        let mut events = Vec::new();

        if let Some(stop) = self.stop.as_mut() {
            if let Some(rest) = line.strip_prefix('\t') {
                let rest = rest.trim();
                if let Some(a) = rest.strip_prefix("address:") {
                    stop.address = parse_hex(a).unwrap_or(0);
                } else if let Some(f) = rest.strip_prefix("file:") {
                    stop.file = Some(f.to_string());
                } else if let Some(l) = rest.strip_prefix("source line:") {
                    stop.line = l.trim().parse().ok();
                    events.push(Event::Stop(self.stop.take().unwrap()));
                }
                return Fed { events, consumed: true };
            }
            events.extend(self.flush());
        }

        let t = line.trim();
        let consumed = match t {
            "Stop at" => {
                self.stop = Some(Stop::default());
                true
            }
            "Running" => {
                events.push(Event::Running);
                true
            }
            "Target Halted" | "Simulator halted" => {
                events.push(Event::Halted);
                true
            }
            "Halting..." | "Stepping" => true,
            _ => t.starts_with("Single breakpoint: @"),
        };
        Fed { events, consumed }
    }

    // A stop with no source line ends with the address line; call this after a quiet moment.
    pub fn flush(&mut self) -> Option<Event> {
        self.stop.take().map(Event::Stop)
    }
}

const NO_SYMBOL: &str = "Symbol does not exist.";

// "Print x" replies: "x=" then the value on the next lines, or "PC=39d8" on one line.
pub fn parse_print(lines: &[String]) -> Result<String, String> {
    let lines: Vec<&str> = lines.iter().map(|l| clean(l)).filter(|l| !l.trim().is_empty()).collect();
    let Some(pos) = lines.iter().position(|l| l.contains('=')) else {
        return Err(join_or(&lines, "no reply"));
    };
    let rest = lines[pos].split_once('=').unwrap().1.trim();
    if rest == NO_SYMBOL {
        return Err(NO_SYMBOL.to_string());
    }
    if !rest.is_empty() {
        return Ok(rest.to_string());
    }
    let value = lines[pos + 1..].join("\n");
    if value.is_empty() { Err("empty value".to_string()) } else { Ok(value) }
}

// "x" replies: hex words separated by spaces, 16 per line.
pub fn parse_x(lines: &[String]) -> Result<Vec<u32>, String> {
    let mut words = Vec::new();
    for l in lines {
        let l = clean(l).trim();
        if l.is_empty() {
            continue;
        }
        for tok in l.split_whitespace() {
            match parse_hex(tok) {
                Some(v) => words.push(v),
                None => return Err(l.to_string()),
            }
        }
    }
    if words.is_empty() { Err("no data".to_string()) } else { Ok(words) }
}

// "Breakpoint 3 at file motor.c, line 77." / "... at function main." / "... at 0x0."
// "Breakpoint -1 at 0x7de.": the chip has no breakpoint left
pub fn break_refused(lines: &[String]) -> bool {
    lines.iter().any(|l| clean(l).trim().starts_with("Breakpoint -1 at "))
}

pub fn parse_break_set(lines: &[String]) -> Result<u32, String> {
    for l in lines {
        let l = clean(l).trim();
        if let Some(rest) = l.strip_prefix("Breakpoint ")
            && let Some((num, _)) = rest.split_once(" at ")
                && let Ok(n) = num.parse() {
                    return Ok(n);
                }
    }
    let lines: Vec<&str> = lines.iter().map(|l| clean(l).trim()).filter(|l| !l.is_empty()).collect();
    Err(join_or(&lines, "breakpoint not set"))
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Frame {
    pub text: String,
    pub file: Option<String>,
    pub line: Option<u32>,
    pub locals: Vec<(String, String)>,
}

// "backtrace full": "#0  main () at /abs/main.c:369" then "    name = value" per local.
pub fn parse_backtrace(lines: &[String]) -> Vec<Frame> {
    let mut frames: Vec<Frame> = Vec::new();
    for l in lines {
        let l = clean(l);
        if l.starts_with('#') {
            let text = l.split_once(char::is_whitespace).map(|x| x.1).unwrap_or(l).trim().to_string();
            let (file, line) = match text.rsplit_once(" at ").and_then(|(_, loc)| loc.rsplit_once(':')) {
                Some((f, n)) => (Some(f.to_string()), n.trim().parse().ok()),
                None => (None, None),
            };
            frames.push(Frame { text, file, line, locals: Vec::new() });
        } else if let (Some(frame), Some((name, value))) = (frames.last_mut(), l.split_once(" = "))
            && l.starts_with(' ') {
                frame.locals.push((name.trim().to_string(), value.trim().to_string()));
            }
    }
    frames
}

fn join_or(lines: &[&str], default: &str) -> String {
    if lines.is_empty() { default.to_string() } else { lines.join(" / ") }
}
