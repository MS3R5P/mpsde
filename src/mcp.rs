// MCP: lets AI sessions (Claude Code and others) see what MPSDE shows and make mods.
// `mpsde mcp` is the MCP server a session starts (JSON-RPC lines on stdin/stdout). It passes each
// tool call over a Unix socket to the open MPSDE window, which answers from its own state, so the
// session sees exactly the values, logs and build output on screen. Nothing here touches the
// target except add_watch (read on the next halt) and build (the project's build command).

use crate::app::{App, BpState, Target, Where};
use crate::dwarf::Node;
use crate::egui;
use crate::mdb::LineKind;
use crate::mods::{self, Widget};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

const ANSWER_TIMEOUT: Duration = Duration::from_secs(10);

pub fn socket_path() -> PathBuf {
    crate::settings::config_dir().unwrap_or_default().join("mcp.sock")
}

// What to paste in a terminal to give Claude Code this server.
pub fn setup_command() -> String {
    let exe = std::env::current_exe().map_or("mpsde".into(), |p| p.to_string_lossy().into_owned());
    format!("claude mcp add --scope user mpsde -- '{exe}' mcp")
}

// ---- in the window: a socket the MCP server connects to

pub struct Call {
    pub tool: String,
    pub args: Value,
    reply: Sender<Result<Value, String>>,
}

impl Call {
    pub fn answer(self, r: Result<Value, String>) {
        let _ = self.reply.send(r);
    }
}

pub struct Bridge {
    pub calls: Receiver<Call>,
}

// Listen for MCP servers. The first MPSDE window keeps the socket; a second one leaves it alone.
pub fn listen(ctx: egui::Context) -> Result<Bridge, String> {
    let path = socket_path();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    if UnixStream::connect(&path).is_ok() {
        return Err("another MPSDE window answers MCP".into());
    }
    // left over from a window that quit
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    // only this user may talk to it
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    let (tx, calls) = channel();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let tx = tx.clone();
            let ctx = ctx.clone();
            std::thread::spawn(move || serve_connection(stream, tx, ctx));
        }
    });
    Ok(Bridge { calls })
}

fn serve_connection(stream: UnixStream, tx: Sender<Call>, ctx: egui::Context) {
    let Ok(mut out) = stream.try_clone() else { return };
    for line in BufReader::new(stream).lines().map_while(Result::ok) {
        let req: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
        let tool = req["tool"].as_str().unwrap_or_default().to_string();
        let (reply, answer) = channel();
        let _ = tx.send(Call { tool, args: req["args"].clone(), reply });
        ctx.request_repaint();
        let r = answer.recv_timeout(ANSWER_TIMEOUT).unwrap_or_else(|_| Err("the MPSDE window did not answer in time (is it minimized or busy?)".into()));
        let resp = match r {
            Ok(v) => json!({ "ok": v }),
            Err(e) => json!({ "error": e }),
        };
        if writeln!(out, "{resp}").is_err() {
            return;
        }
    }
}

// ---- `mpsde mcp`: the MCP server on stdin/stdout

const INSTRUCTIONS: &str = "MPSDE is the user's debugger for Microchip PIC/dsPIC firmware. These tools show what its window \
shows right now: target state, watches and locals as value trees, value history, the build log and the MDB debugger log. \
Values are read when the target halts (or every 500 ms with Live on). Use `variables` and `describe` to find names and \
types in the firmware. Mods are per-project custom screens (plots, gauges, tables, buttons): call `mods` for the guide and \
the current mods, then `write_mod_file`; MPSDE reloads the mod at once and the reply has its error, if any.";

pub fn serve_stdio() {
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    for line in stdin.lock().lines().map_while(Result::ok) {
        if line.trim().is_empty() {
            continue;
        }
        let msg: Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(e) => {
                let _ = writeln!(stdout, "{}", json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32700, "message": e.to_string() } }));
                continue;
            }
        };
        let Some(id) = msg.get("id").cloned() else { continue }; // a notification
        let params = &msg["params"];
        let result = match msg["method"].as_str().unwrap_or_default() {
            "initialize" => Ok(json!({
                "protocolVersion": params["protocolVersion"].as_str().unwrap_or("2025-06-18"),
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "mpsde", "version": env!("CARGO_PKG_VERSION") },
                "instructions": INSTRUCTIONS,
            })),
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({ "tools": tools() })),
            "tools/call" => Ok(call_tool(params["name"].as_str().unwrap_or_default(), params.get("arguments").cloned().unwrap_or(json!({})))),
            m => Err(json!({ "code": -32601, "message": format!("unknown method {m}") })),
        };
        let resp = match result {
            Ok(r) => json!({ "jsonrpc": "2.0", "id": id, "result": r }),
            Err(e) => json!({ "jsonrpc": "2.0", "id": id, "error": e }),
        };
        if writeln!(stdout, "{resp}").is_err() {
            return;
        }
        let _ = stdout.flush();
    }
}

fn call_tool(name: &str, args: Value) -> Value {
    let r = forward(name, &args).or_else(|e| match name {
        // the guide does not need the window
        "mods" => Ok(json!({ "note": e, "guide": mods::GUIDE })),
        _ => Err(e),
    });
    match r {
        Ok(v) => json!({ "content": [{ "type": "text", "text": serde_json::to_string_pretty(&v).unwrap_or_default() }] }),
        Err(e) => json!({ "content": [{ "type": "text", "text": e }], "isError": true }),
    }
}

// One tool call to the window.
pub fn forward(tool: &str, args: &Value) -> Result<Value, String> {
    let path = socket_path();
    let mut s = UnixStream::connect(&path).map_err(|_| "MPSDE is not running (open it with a project, then try again)".to_string())?;
    s.set_read_timeout(Some(ANSWER_TIMEOUT + Duration::from_secs(2))).ok();
    writeln!(s, "{}", json!({ "tool": tool, "args": args })).map_err(|e| e.to_string())?;
    let mut line = String::new();
    BufReader::new(s).read_line(&mut line).map_err(|e| format!("no answer from MPSDE: {e}"))?;
    let v: Value = serde_json::from_str(&line).map_err(|e| format!("bad answer from MPSDE: {e}"))?;
    match v.get("error") {
        Some(e) => Err(e.as_str().unwrap_or_default().to_string()),
        None => Ok(v["ok"].clone()),
    }
}

fn tool(name: &str, description: &str, properties: Value, required: &[&str]) -> Value {
    json!({ "name": name, "description": description, "inputSchema": { "type": "object", "properties": properties, "required": required } })
}

fn tools() -> Vec<Value> {
    vec![
        tool("status", "What MPSDE shows now: project, chip, debug tool and power, target state (off/connecting/halted/running), where it stopped (file, line, function, PC), the status line and the build state.", json!({}), &[]),
        tool(
            "watches",
            "The user's Watches pane: each watch with its value as a tree (struct fields, array elements, enums by name, bitfields), which values changed at the last read, and which are live. Values are read on every halt.",
            json!({ "include_mods": { "type": "boolean", "description": "also the values mods read (default false)" } }),
            &[],
        ),
        tool("locals", "The call stack where the target stopped; each frame with its locals as value trees.", json!({}), &[]),
        tool("breakpoints", "Breakpoints with location, address, state (set/waiting/off/pending/error) and the hardware breakpoint count.", json!({}), &[]),
        tool(
            "build_log",
            "The build output (the Bottom panel's Build tab), live while a build runs: each line with its level, the parsed errors and warnings (file, line, column, message), and the result. Use `since` with the returned `next` to read only new lines.",
            json!({
                "since": { "type": "integer", "description": "first line number to return (default: the last `tail` lines)" },
                "tail": { "type": "integer", "description": "how many lines at most (default 300)" },
                "problems_only": { "type": "boolean", "description": "only errors and warnings (default false)" }
            }),
            &[],
        ),
        tool(
            "debug_log",
            "The MDB debugger log (the MDB console): commands MPSDE sent and MDB's replies. JVM noise is left out unless asked.",
            json!({
                "since": { "type": "integer", "description": "first line number to return" },
                "tail": { "type": "integer", "description": "how many lines at most (default 200)" },
                "include_noise": { "type": "boolean" }
            }),
            &[],
        ),
        tool(
            "history",
            "Past values of a number (every read on halt or live sample) as [seconds, value] pairs, oldest first. Without `path` it lists the paths that have history.",
            json!({ "path": { "type": "string", "description": "C path like motor.speed_rpm" }, "last": { "type": "integer", "description": "newest N samples (default 200)" } }),
            &[],
        ),
        tool(
            "variables",
            "Variables in the firmware's ELF: globals and statics with type and address, or a function's locals and parameters.",
            json!({
                "filter": { "type": "string", "description": "part of the name, case-insensitive" },
                "function": { "type": "string", "description": "list this function's locals instead" },
                "limit": { "type": "integer", "description": "default 200" }
            }),
            &[],
        ),
        tool(
            "describe",
            "The type layout of a variable or path: size, fields with offsets and bitfields, array length, enum values.",
            json!({ "expr": { "type": "string" }, "function": { "type": "string", "description": "for a local: its function" }, "depth": { "type": "integer", "description": "nesting levels (default 4)" } }),
            &["expr"],
        ),
        tool(
            "add_watch",
            "Add a watch to the user's Watches pane (shown to the user too). It is read at once if the target is halted, else at the next halt; then read it with `watches`.",
            json!({ "expr": { "type": "string" }, "live": { "type": "boolean", "description": "also read while running when Live is on" } }),
            &["expr"],
        ),
        tool("remove_watch", "Remove a watch the user or a session added.", json!({ "expr": { "type": "string" } }), &["expr"]),
        tool("build", "Start the project's build command (like Cmd+B in MPSDE), then follow it with build_log.", json!({}), &[]),
        tool(
            "mods",
            "The project's mods (custom screens): the mods folder, each mod's manifest, files, error and what it draws now, plus the guide with the full script API. Read the guide before writing a mod.",
            json!({ "guide": { "type": "boolean", "description": "include the guide (default true)" } }),
            &[],
        ),
        tool(
            "read_mod_file",
            "Read a file of a mod (mod.toml, view.rhai, ...).",
            json!({ "mod": { "type": "string", "description": "the mod's folder name" }, "file": { "type": "string" } }),
            &["mod", "file"],
        ),
        tool(
            "show_mod",
            "Show a mod in MPSDE (turns it on if the user hid it) and bring it to the front: its tab, or its window if the user popped it out.",
            json!({ "mod": { "type": "string", "description": "the mod's folder name" } }),
            &["mod"],
        ),
        tool(
            "write_mod_file",
            "Create or replace a file of a mod; a new folder name makes a new mod. MPSDE reloads it at once; the reply has the mod's state, including any manifest, compile or run error to fix.",
            json!({ "mod": { "type": "string", "description": "folder name: letters, digits, - _" }, "file": { "type": "string", "description": "mod.toml, view.rhai, or another .rhai/.md file" }, "content": { "type": "string" } }),
            &["mod", "file", "content"],
        ),
    ]
}

// ---- the answers, from the window's state

fn node_json(n: &Node, changed: &std::collections::HashSet<String>, path: &str) -> Value {
    let mut v = json!({ "name": n.name, "type": n.ty });
    let text = n.val.show(false);
    if !text.is_empty() {
        v["value"] = json!(text);
    }
    if changed.contains(path) {
        v["changed"] = json!(true);
    }
    if !n.children.is_empty() {
        v["fields"] = n.children.iter().map(|c| node_json(c, changed, &format!("{path}/{}", c.name))).collect();
    }
    v
}

fn arg_u(args: &Value, key: &str) -> Option<usize> {
    args[key].as_u64().map(|n| n as usize)
}

pub fn level(line: &str) -> &'static str {
    let l = line.to_lowercase();
    if l.contains("error:") || l.starts_with("error") || (l.contains("***") && l.contains("error")) || l.contains("undefined reference") {
        "error"
    } else if l.contains("warning:") {
        "warning"
    } else if l.contains("note:") {
        "note"
    } else {
        "info"
    }
}

// "src/main.c:42:7: warning: unused variable 'x'" -> file, line, column, severity, message
pub fn diagnostic(line: &str) -> Option<Value> {
    for sev in ["error", "warning", "note"] {
        let Some(i) = line.find(&format!(": {sev}: ")) else { continue };
        let (loc, msg) = (&line[..i], &line[i + sev.len() + 4..]);
        let mut parts = loc.rsplitn(3, ':');
        let a = parts.next()?;
        let b = parts.next();
        let c = parts.next();
        let (file, line_no, col) = match (a.parse::<u32>(), b.and_then(|b| b.parse::<u32>().ok()), c) {
            (Ok(col), Some(l), Some(f)) => (f, Some(l), Some(col)),
            (Ok(l), _, _) => (loc.rsplit_once(':').map_or(loc, |x| x.0), Some(l), None),
            _ => (loc, None, None),
        };
        return Some(json!({ "file": file, "line": line_no, "column": col, "severity": sev, "message": msg }));
    }
    None
}

impl App {
    pub fn mcp(&mut self, tool: &str, args: &Value) -> Result<Value, String> {
        match tool {
            "status" => Ok(self.mcp_status()),
            "watches" => {
                let with_mods = args["include_mods"].as_bool().unwrap_or(false);
                let list: Vec<Value> = self
                    .watches
                    .iter()
                    .filter(|w| with_mods || w.owner.is_none())
                    .map(|w| {
                        let mut v = json!({ "expr": w.expr, "live": w.live });
                        if let Some(o) = &w.owner {
                            v["mod"] = json!(o);
                        }
                        match &w.value {
                            Some(Ok(n)) => v["value"] = node_json(n, &w.changed, &format!("/{}", n.name)),
                            Some(Err(e)) => v["error"] = json!(e),
                            None => v["value"] = json!("not read yet"),
                        }
                        v
                    })
                    .collect();
                Ok(json!({ "target": self.target_name(), "live_sampling": self.sample.on, "watches": list }))
            }
            "locals" => {
                let frames: Vec<Value> = self
                    .frames
                    .iter()
                    .enumerate()
                    .map(|(i, f)| {
                        let locals: Vec<Value> = self.locals.get(i).map_or(Vec::new(), |l| l.iter().map(|n| node_json(n, &self.locals_changed, &format!("#{i}/{}", n.name))).collect());
                        json!({ "frame": i, "where": f.text, "file": f.file, "line": f.line, "locals": locals })
                    })
                    .collect();
                Ok(json!({ "target": self.target_name(), "frames": frames }))
            }
            "breakpoints" => {
                let list: Vec<Value> = self
                    .breakpoints
                    .iter()
                    .map(|b| {
                        let state = match &b.state {
                            BpState::Off => "off".to_string(),
                            BpState::Pending => "pending".into(),
                            BpState::Set(n) => format!("set (MDB #{n})"),
                            BpState::Waiting => "waiting: all hardware breakpoints are in use, set when one is free".into(),
                            BpState::Error(e) => format!("error: {e}"),
                        };
                        let at = match &b.at {
                            Where::Function(f) => json!({ "function": f }),
                            Where::Line(f, l) => json!({ "file": f, "line": l }),
                        };
                        json!({ "at": at, "enabled": b.enabled, "address": b.address.map(|a| format!("0x{a:X}")), "state": state, "run_to_cursor": b.temporary })
                    })
                    .collect();
                Ok(json!({ "software_breakpoints": self.cfg.software_breakpoints, "hardware_limit": self.hw_bps, "complex": self.hw.map(|b| b.complex), "simple": self.hw.map(|b| b.simple), "software_supported": self.sw_support, "in_use": self.hw_in_use(), "breakpoints": list }))
            }
            "build_log" => {
                let lines = self.build.lines.lock().map(|l| l.clone()).unwrap_or_default();
                let tail = arg_u(args, "tail").unwrap_or(300).max(1);
                let only = args["problems_only"].as_bool().unwrap_or(false);
                let start = arg_u(args, "since").unwrap_or(lines.len().saturating_sub(tail)).min(lines.len());
                let shown: Vec<Value> = lines[start..]
                    .iter()
                    .enumerate()
                    .map(|(i, l)| (start + i, l, level(l)))
                    .filter(|(_, _, lv)| !only || matches!(*lv, "error" | "warning"))
                    .take(tail)
                    .map(|(n, l, lv)| json!({ "n": n, "level": lv, "text": l }))
                    .collect();
                let problems: Vec<Value> = lines.iter().filter_map(|l| diagnostic(l)).collect();
                let count = |s: &str| lines.iter().filter(|l| level(l) == s).count();
                let state = if self.build.running { "running" } else { match self.build_result() { Some(true) => "ok", Some(false) => "failed", None => "not run" } };
                Ok(json!({
                    "command": self.cfg.build.command, "state": state, "total_lines": lines.len(), "next": lines.len(),
                    "errors": count("error"), "warnings": count("warning"), "problems": problems, "lines": shown,
                }))
            }
            "debug_log" => {
                let tail = arg_u(args, "tail").unwrap_or(200).max(1);
                let noise = args["include_noise"].as_bool().unwrap_or(false);
                let base = self.console_dropped;
                let end = base + self.console.len();
                let start = arg_u(args, "since").unwrap_or(end.saturating_sub(tail)).clamp(base, end);
                let shown: Vec<Value> = self.console[start - base..]
                    .iter()
                    .enumerate()
                    .filter(|(_, (_, k))| noise || *k != LineKind::Noise)
                    .take(tail)
                    .map(|(i, (t, k))| json!({ "n": start + i, "kind": match k { LineKind::Command => "command", LineKind::Reply => "reply", LineKind::Noise => "noise" }, "text": t }))
                    .collect();
                Ok(json!({ "connected": self.mdb.is_some(), "next": end, "lines": shown }))
            }
            "history" => {
                let sh = self.mods.shared.borrow();
                match args["path"].as_str() {
                    Some(p) => match sh.history.get(p) {
                        Some(h) => {
                            let last = arg_u(args, "last").unwrap_or(200);
                            let pts: Vec<Value> = h.iter().skip(h.len().saturating_sub(last)).map(|(t, v)| json!([(t * 1000.0).round() / 1000.0, v])).collect();
                            Ok(json!({ "path": p, "total": h.len(), "samples": pts }))
                        }
                        None => {
                            let mut near: Vec<&String> = sh.history.keys().filter(|k| k.contains(p) || p.contains(k.as_str())).collect();
                            near.sort();
                            Err(format!("no history for {p}; it starts when the path (or its struct) is watched and read. Similar: {near:?}"))
                        }
                    },
                    None => {
                        let mut keys: Vec<&String> = sh.history.keys().collect();
                        keys.sort();
                        Ok(json!({ "paths": keys }))
                    }
                }
            }
            "variables" => {
                let filter = args["filter"].as_str().unwrap_or_default().to_lowercase();
                let limit = arg_u(args, "limit").unwrap_or(200);
                let d = &self.dwarf;
                let list: Vec<Value> = match args["function"].as_str() {
                    Some(f) => d.locals_of(f).into_iter().filter(|l| l.0.to_lowercase().contains(&filter)).take(limit).map(|(n, ty)| json!({ "name": n, "type": d.type_name(ty), "size": d.size_of(ty) })).collect(),
                    None => d
                        .globals()
                        .into_iter()
                        .filter(|g| g.0.to_lowercase().contains(&filter))
                        .take(limit)
                        .map(|(n, a, ty)| json!({ "name": n, "type": d.type_name(ty), "size": d.size_of(ty), "address": a.map(|a| format!("0x{a:X}")) }))
                        .collect(),
                };
                if list.is_empty() && self.symbols.len() == 0 {
                    return Err("no ELF loaded: build first".into());
                }
                Ok(json!({ "elf": self.cfg.elf, "variables": list }))
            }
            "describe" => {
                let expr = args["expr"].as_str().ok_or("expr is missing")?;
                let func = args["function"].as_str().map(str::to_string).or_else(|| self.frames.first().and_then(|f| f.text.split(" (").next().map(|s| s.trim().to_string())));
                let ty = self.dwarf.expr_type(expr, func.as_deref()).ok_or(format!("{expr}: not a known variable or path in the ELF"))?;
                let depth = args["depth"].as_u64().unwrap_or(4).min(8) as u32;
                Ok(json!({ "expr": expr, "layout": self.dwarf.layout(ty, depth) }))
            }
            "add_watch" => {
                let expr = args["expr"].as_str().ok_or("expr is missing")?.trim().to_string();
                self.add_watch_live(expr.clone(), args["live"].as_bool().unwrap_or(false));
                Ok(json!({ "added": expr, "note": if self.target == Target::Halted { "reading now; call watches" } else { "read at the next halt" } }))
            }
            "remove_watch" => {
                let expr = args["expr"].as_str().ok_or("expr is missing")?.trim();
                let before = self.watches.len();
                self.watches.retain(|w| !(w.owner.is_none() && w.expr == expr));
                Ok(json!({ "removed": before != self.watches.len() }))
            }
            "build" => {
                if let Some(why) = self.cfg.no_build() {
                    return Err(why);
                }
                if self.build.running {
                    return Ok(json!({ "note": "a build is already running; follow it with build_log" }));
                }
                self.start_build();
                if !self.build.running {
                    return Err(self.status.clone());
                }
                Ok(json!({ "started": self.cfg.build.command }))
            }
            "mods" => {
                self.mods.check_reload();
                let list: Vec<Value> = self.mods.list.iter().map(|m| self.mod_json(m)).collect();
                let mut v = json!({ "folder": self.mods.dir, "mods": list });
                if args["guide"].as_bool().unwrap_or(true) {
                    v["guide"] = json!(mods::GUIDE);
                }
                Ok(v)
            }
            "read_mod_file" => {
                let (id, file) = mod_file_args(args)?;
                std::fs::read_to_string(self.mods.dir.join(id).join(file)).map(|t| json!({ "content": t })).map_err(|e| format!("{id}/{file}: {e}"))
            }
            "write_mod_file" => {
                let (id, file) = mod_file_args(args)?;
                if !matches!(file.rsplit('.').next(), Some("toml" | "rhai" | "md" | "txt" | "json" | "csv")) {
                    return Err("mod files are .toml, .rhai, .md, .txt, .json or .csv".into());
                }
                let content = args["content"].as_str().ok_or("content is missing")?;
                let dir = self.mods.dir.join(id);
                std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
                std::fs::write(dir.join(file), content).map_err(|e| e.to_string())?;
                self.mods.reload();
                self.sync_mod_watches();
                self.mods.dirty = true;
                self.poll_mods_now();
                match self.mods.find(id) {
                    Some(m) => Ok(json!({ "written": dir.join(file), "mod": self.mod_json(m) })),
                    None => Ok(json!({ "written": dir.join(file), "note": format!("{id} is not a mod yet: it needs a {}", mods::MANIFEST) })),
                }
            }
            "show_mod" => {
                let id = args["mod"].as_str().ok_or("mod is missing")?;
                let i = self.mods.list.iter().position(|m| m.id == id).ok_or(format!("no mod {id}"))?;
                let window = self.mods.list[i].place.window;
                self.place_mod(i, mods::Place { shown: true, window });
                Ok(json!({ "shown": id }))
            }
            _ => Err(format!("unknown tool {tool}")),
        }
    }

    fn mcp_status(&self) -> Value {
        let stop = self.stop.as_ref().map(|s| {
            json!({ "pc": format!("0x{:X}", s.address), "file": s.file, "line": s.line, "function": self.frames.first().map(|f| f.text.clone()) })
        });
        let build = if self.build.running { "running" } else { match self.build_result() { Some(true) => "ok", Some(false) => "failed", None => "not run" } };
        json!({
            "project": { "name": self.cfg.name, "file": self.cfg.path, "folder": self.cfg.dir, "source_root": self.cfg.source_root, "elf": self.cfg.elf, "mods_folder": self.mods.dir },
            "chip": self.cfg.device,
            "tool": self.cfg.tool,
            "tool_powers_target": self.cfg.power_target,
            "connected": self.mdb.is_some(),
            "target": self.target_name(),
            "stopped_at": if self.target == Target::Halted { stop } else { None },
            "busy": self.busy,
            "status": self.status,
            "build": build,
            "live_sampling": self.sample.on,
            "open_file": self.source.path,
        })
    }

    fn mod_json(&self, m: &mods::Mod) -> Value {
        let files: Vec<String> = std::fs::read_dir(&m.dir).map(|r| r.filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().into_owned()).collect()).unwrap_or_default();
        let missing: Vec<&String> = m
            .manifest
            .watch
            .iter()
            .filter(|e| self.watches.iter().any(|w| w.owner.as_deref() == Some(m.id.as_str()) && &w.expr == *e && matches!(w.value, Some(Err(_)))))
            .collect();
        json!({
            "id": m.id, "name": m.title(), "description": m.manifest.description,
            "shown": m.place.shown, "place": if m.place.window { "window" } else { "tab" },
            "watch": m.manifest.watch, "live": m.manifest.live, "script": m.manifest.script, "files": files,
            "error": m.error, "watch_errors": missing, "widgets": m.widgets.iter().map(widget_summary).collect::<Vec<_>>(),
        })
    }

    // Run the mod scripts now (not rate-limited), so a write answers with the fresh result.
    fn poll_mods_now(&mut self) {
        self.mods.dirty = true;
        self.mods_run_now();
    }
}

fn mod_file_args(args: &Value) -> Result<(&str, &str), String> {
    let id = args["mod"].as_str().ok_or("mod is missing")?;
    let file = args["file"].as_str().ok_or("file is missing")?;
    if !mods::safe_name(id) || id.contains('.') {
        return Err(format!("bad mod name {id:?}: use letters, digits, - and _"));
    }
    if !mods::safe_name(file) {
        return Err(format!("bad file name {file:?}"));
    }
    Ok((id, file))
}

// A short description of a widget, so a session can check what its mod draws.
fn widget_summary(w: &Widget) -> Value {
    match w {
        Widget::Heading(t) => json!({ "heading": t }),
        Widget::Label(t, _) => json!({ "label": t }),
        Widget::Separator => json!("separator"),
        Widget::Stat { title, value, unit, .. } => json!({ "stat": title, "value": value, "unit": unit }),
        Widget::Gauge { title, value, min, max, unit, .. } => json!({ "gauge": title, "value": value, "min": min, "max": max, "unit": unit }),
        Widget::Plot { title, series, .. } => json!({ "plot": title, "series": series.iter().map(|s| json!({ "label": s.label, "samples": s.points.len(), "last": s.points.last().map(|p| p.1) })).collect::<Vec<_>>() }),
        Widget::Xy { title, points, .. } => json!({ "xy": title, "points": points.len() }),
        Widget::Bits { title, value, names } => json!({ "bits": title, "value": value, "names": names }),
        Widget::Table { headers, rows } => json!({ "table": headers, "rows": rows.len() }),
        Widget::Row(items) => json!({ "row": items.iter().map(widget_summary).collect::<Vec<_>>() }),
        Widget::Button { label, action } => json!({ "button": label, "action": format!("{action:?}") }),
        Widget::Map(m) => json!({ "map": m.title, "lat": m.lat, "lon": m.lon, "track_points": m.track.len(), "heading": m.heading, "accuracy_m": m.accuracy }),
    }
}
