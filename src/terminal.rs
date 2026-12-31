// A terminal in the quick menu: the user's own shell in a pseudo terminal, so that cd, colors,
// Ctrl+C and full-screen programs work as they do elsewhere. It keeps running while the menu is
// closed, until the shell ends, another project is opened or MPSDE quits.

use crate::egui::{self, Color32, Event, EventFilter, Id, Key, Modifiers, Rect, Sense, Ui, pos2, vec2};
use crate::theme;
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
use std::io::{Read, Write};
use std::num::NonZeroU16;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

const SCROLLBACK: usize = 5000;
const LINE: f32 = 18.0;
const FONT: f32 = 13.0;

// Programs ask the terminal where the cursor is and what it can do, and some wait for the answer.
#[derive(Default)]
struct Answers {
    out: Vec<u8>,
}

impl vt100::Callbacks for Answers {
    fn unhandled_csi(&mut self, s: &mut vt100::Screen, i1: Option<u8>, _: Option<u8>, params: &[&[u16]], c: char) {
        let first = params.first().and_then(|p| p.first()).copied().unwrap_or(0);
        match (i1, first, c) {
            (None, 5, 'n') => self.out.extend(b"\x1b[0n"),
            (None, 6, 'n') => {
                let (r, col) = s.cursor_position();
                self.out.extend(format!("\x1b[{};{}R", r + 1, col + 1).bytes());
            }
            (None, 0, 'c') => self.out.extend(b"\x1b[?62;22c"),
            (Some(b'>'), 0, 'c') => self.out.extend(b"\x1b[>0;0;0c"),
            _ => {}
        }
    }
}

type Parser = vt100::Parser<Answers>;
type Writer = Arc<Mutex<Box<dyn Write + Send>>>;
// row and column on screen
type Cell = (u16, u16);

pub struct Terminal {
    pub dir: PathBuf,
    parser: Arc<Mutex<Parser>>,
    writer: Writer,
    master: Box<dyn MasterPty + Send>,
    child: Box<dyn Child + Send + Sync>,
    alive: Arc<AtomicBool>,
    size: (u16, u16),
    // lines scrolled back, with the part of a line a trackpad gives
    back: f32,
    // from where the mouse was pressed to where it is
    selected: Option<(Cell, Cell)>,
}

fn at_least_one(n: u16) -> NonZeroU16 {
    NonZeroU16::new(n).unwrap_or(NonZeroU16::MIN)
}

fn pty_size((rows, cols): (u16, u16)) -> PtySize {
    PtySize { rows, cols, pixel_width: 0, pixel_height: 0 }
}

impl Terminal {
    pub fn start(dir: &Path, ctx: egui::Context) -> Result<Terminal, String> {
        let size = (24, 80);
        let pair = native_pty_system().openpty(pty_size(size)).map_err(|e| e.to_string())?;
        // the login shell, so that it reads the user's PATH also when MPSDE was opened from Finder
        let mut c = CommandBuilder::new_default_prog();
        c.cwd(dir);
        c.env("PATH", crate::app::build_path());
        c.env("TERM", "xterm-256color");
        c.env("COLORTERM", "truecolor");
        c.env("TERM_PROGRAM", "mpsde");
        if ["LANG", "LC_ALL", "LC_CTYPE"].iter().all(|v| std::env::var_os(v).is_none()) {
            c.env("LANG", if cfg!(target_os = "macos") { "en_US.UTF-8" } else { "C.UTF-8" });
        }
        let child = pair.slave.spawn_command(c).map_err(|e| e.to_string())?;
        drop(pair.slave);
        let mut from = pair.master.try_clone_reader().map_err(|e| e.to_string())?;
        let writer: Writer = Arc::new(Mutex::new(pair.master.take_writer().map_err(|e| e.to_string())?));
        let parser = Arc::new(Mutex::new(Parser::new_with_callbacks(at_least_one(size.0), at_least_one(size.1), SCROLLBACK, Answers::default())));
        let alive = Arc::new(AtomicBool::new(true));
        let (p, w, a) = (parser.clone(), writer.clone(), alive.clone());
        std::thread::spawn(move || {
            let mut buf = [0u8; 16 * 1024];
            while let Ok(n) = from.read(&mut buf) {
                if n == 0 {
                    break;
                }
                let answer = {
                    let mut p = p.lock().unwrap();
                    p.process(&buf[..n]);
                    std::mem::take(&mut p.callbacks_mut().out)
                };
                if !answer.is_empty() {
                    let _ = w.lock().unwrap().write_all(&answer);
                }
                ctx.request_repaint();
            }
            a.store(false, Ordering::Relaxed);
            ctx.request_repaint();
        });
        Ok(Terminal { dir: dir.to_path_buf(), parser, writer, master: pair.master, child, alive, size, back: 0.0, selected: None })
    }

    pub fn alive(&self) -> bool {
        self.alive.load(Ordering::Relaxed)
    }

    pub fn send(&mut self, bytes: &[u8]) {
        self.back = 0.0;
        self.selected = None;
        let mut w = self.writer.lock().unwrap();
        let _ = w.write_all(bytes).and_then(|()| w.flush());
    }

    pub fn run(&mut self, command: &str) {
        self.send(format!("{command}\r").as_bytes());
    }

    // A program that uses the whole screen (an editor, less): Esc is for it.
    pub fn full_screen(&self) -> bool {
        self.alive() && self.parser.lock().unwrap().screen().alternate_screen()
    }

    fn resize(&mut self, size: (u16, u16)) {
        if size == self.size {
            return;
        }
        self.size = size;
        self.selected = None;
        let _ = self.master.resize(pty_size(size));
        self.parser.lock().unwrap().set_size(at_least_one(size.0), at_least_one(size.1));
    }

    // Everything, with what was scrolled away.
    pub fn text(&self) -> String {
        let mut p = self.parser.lock().unwrap();
        let s = p.screen_mut();
        let (at, cols) = (s.scrollback(), self.size.1);
        let mut lines = Vec::new();
        for n in (1..=s.scrollback_len()).rev() {
            s.set_scrollback(n);
            lines.extend(s.rows(0, cols).next());
        }
        s.set_scrollback(0);
        lines.extend(s.rows(0, cols));
        s.set_scrollback(at);
        let text: Vec<&str> = lines.iter().map(|l| l.trim_end()).collect();
        text.join("\n").trim_end().to_string()
    }

    pub fn clear(&mut self) {
        self.parser.lock().unwrap().screen_mut().clear_scrollback();
        // the shell draws its line again at the top
        self.send(b"\x0c");
    }

    fn selection(&self) -> Option<(Cell, Cell)> {
        self.selected.filter(|(a, b)| a != b).map(|(a, b)| (a.min(b), a.max(b)))
    }

    fn selected_text(&self) -> Option<String> {
        let (a, b) = self.selection()?;
        Some(self.parser.lock().unwrap().screen().contents_between(a.0, a.1, b.0, b.1))
    }

    // What was typed goes to the shell.
    fn keys(&mut self, ui: &Ui) {
        // Cmd+C is a copy; without a Command key Ctrl+C is one only while something is selected
        let mac = cfg!(target_os = "macos");
        let app_cursor = self.parser.lock().unwrap().screen().application_cursor();
        let events = ui.input_mut(|i| {
            let (mine, rest) = std::mem::take(&mut i.events).into_iter().partition(|e| matches!(e, Event::Key { .. } | Event::Text(_) | Event::Paste(_) | Event::Copy | Event::Cut | Event::Ime(_)));
            i.events = rest;
            mine
        });
        let mut out = Vec::new();
        let events: Vec<Event> = events;
        for e in events {
            match e {
                Event::Copy => match self.selected_text() {
                    Some(t) => ui.ctx().copy_text(t),
                    None if !mac => out.push(3),
                    None => {}
                },
                Event::Cut if !mac => out.push(0x18),
                Event::Paste(t) => {
                    let t = t.replace("\r\n", "\r").replace('\n', "\r");
                    // the end mark inside the text would let the rest run as commands
                    let t = t.replace("\x1b[201~", "");
                    if self.parser.lock().unwrap().screen().bracketed_paste() {
                        out.extend(format!("\x1b[200~{t}\x1b[201~").bytes());
                    } else {
                        out.extend(t.bytes());
                    }
                }
                Event::Text(t) | Event::Ime(egui::ImeEvent::Commit(t)) => out.extend(t.bytes()),
                Event::Key { key: Key::A, pressed: true, modifiers, .. } if mac && modifiers.command => {
                    ui.ctx().copy_text(self.text());
                }
                Event::Key { key: Key::K, pressed: true, modifiers, .. } if mac && modifiers.command => self.clear(),
                Event::Key { key, pressed: true, modifiers, .. } => out.extend(key_bytes(key, modifiers, app_cursor, mac).unwrap_or_default()),
                _ => {}
            }
        }
        if !out.is_empty() {
            self.send(&out);
        }
    }

    // Draws it in the room there is, and takes the keyboard. `height`: how high it may be.
    pub fn show(&mut self, ui: &mut Ui, width: f32, height: f32) {
        let c = theme::c();
        let font = theme::mono(FONT);
        let cw = ui.fonts_mut(|f| f.glyph_width(&font, 'M'));
        let (rows, cols) = (((height / LINE) as u16).max(5), (((width - 28.0) / cw) as u16).max(20));
        self.resize((rows, cols));
        let (area, _) = ui.allocate_exact_size(vec2(width, rows as f32 * LINE + 12.0), Sense::hover());
        let id = Id::unique("mpsde-terminal");
        let r = ui.interact(area, id, Sense::click_and_drag()).on_hover_cursor(egui::CursorIcon::Text);
        ui.memory_mut(|m| {
            m.request_focus(id);
            m.set_focus_lock_filter(id, EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, escape: true });
        });
        self.keys(ui);

        // the wheel looks back; in a full-screen program it moves the cursor there
        let wheel = if r.contains_pointer() { ui.input(|i| i.smooth_scroll_delta().y) } else { 0.0 };
        if wheel != 0.0 && self.full_screen() {
            self.back += wheel / LINE;
            let n = self.back.trunc();
            let rest = self.back - n;
            let app = self.parser.lock().unwrap().screen().application_cursor();
            if let Some(b) = key_bytes(if n > 0.0 { Key::ArrowUp } else { Key::ArrowDown }, Modifiers::NONE, app, false).filter(|_| n != 0.0) {
                self.send(&b.repeat(n.abs().min(20.0) as usize));
            }
            self.back = rest;
        } else if wheel != 0.0 {
            let most = self.parser.lock().unwrap().screen().scrollback_len() as f32;
            let before = self.back as usize;
            self.back = (self.back + wheel / LINE).clamp(0.0, most);
            if self.back as usize != before {
                self.selected = None;
            }
        }
        let origin = area.min + vec2(14.0, 6.0);
        let cell_at = |p: egui::Pos2| -> Cell {
            let v = p - origin;
            (((v.y / LINE).max(0.0) as u16).min(rows - 1), ((v.x / cw + 0.5).max(0.0) as u16).min(cols))
        };
        if let Some(p) = r.interact_pointer_pos() {
            if ui.input(|i| i.pointer.primary_pressed()) {
                self.selected = Some((cell_at(p), cell_at(p)));
            } else if r.dragged_by(egui::PointerButton::Primary)
                && let Some(s) = &mut self.selected
            {
                s.1 = cell_at(p);
            }
        }
        let picked = self.selected_text();
        r.context_menu(|ui| {
            if ui.add_enabled(picked.is_some(), egui::Button::new("Copy")).clicked()
                && let Some(t) = &picked
            {
                ui.ctx().copy_text(t.clone());
            }
            if ui.button("Copy all").clicked() {
                ui.ctx().copy_text(self.text());
            }
            if ui.button("Clear").clicked() {
                self.clear();
            }
        });

        let selected = self.selection();
        let mut parser = self.parser.lock().unwrap();
        let s = parser.screen_mut();
        s.set_scrollback(if s.alternate_screen() { 0 } else { self.back as usize });
        let p = ui.painter().with_clip_rect(area.intersect(ui.clip_rect()));
        p.rect_filled(area, 0.0, c.code);
        let bold = theme::mono_semibold(FONT);
        for row in 0..rows {
            let y = origin.y + row as f32 * LINE;
            let at = |col: u16| origin.x + col as f32 * cw;
            // neighbours that look the same are drawn as one text
            let mut run = Run::default();
            for col in 0..cols {
                let Some(cell) = s.cell(row, col).filter(|x| !x.is_wide_continuation()) else { continue };
                let (mut fg, mut bg) = (color(cell.fgcolor(), true), color(cell.bgcolor(), false));
                if cell.inverse() {
                    (fg, bg) = (Some(bg.unwrap_or(c.code)), Some(fg.unwrap_or(c.tx)));
                }
                if selected.is_some_and(|(a, b)| (row, col) >= a && (row, col) < b) {
                    bg = Some(c.sel);
                }
                let wide = if cell.is_wide() { 2.0 } else { 1.0 };
                if let Some(bg) = bg {
                    p.rect_filled(Rect::from_min_size(pos2(at(col), y), vec2(cw * wide + 0.5, LINE)), 0.0, bg);
                }
                let text = if cell.has_contents() { cell.contents() } else { " " };
                let fg = fg.unwrap_or(c.tx);
                let fg = if cell.dim() { fg.gamma_multiply(0.65) } else { fg };
                if cell.underline() {
                    p.hline(at(col)..=at(col) + cw * wide, y + LINE - 2.5, egui::Stroke::new(1.0, fg));
                }
                let look = (fg, cell.bold());
                // a character from another font has another width: it stands alone
                let alone = !text.is_ascii();
                if alone || run.look != look {
                    run.draw(&p, y, &font, &bold);
                    run = Run { x: at(col), look, text: String::new() };
                }
                run.text.push_str(text);
                if alone {
                    run.draw(&p, y, &font, &bold);
                    run = Run { x: at(col + wide as u16), look: Default::default(), text: String::new() };
                }
            }
            run.draw(&p, y, &font, &bold);
        }
        let live = self.alive.load(Ordering::Relaxed);
        if live && s.scrollback() == 0 && !s.hide_cursor() {
            let (row, col) = s.cursor_position();
            let r = Rect::from_min_size(pos2(origin.x + col as f32 * cw, origin.y + row as f32 * LINE + 1.0), vec2(cw, LINE - 2.0));
            p.rect_filled(r, 1.0, c.tx.gamma_multiply(0.55));
        }
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[derive(Default)]
struct Run {
    x: f32,
    look: (Color32, bool),
    text: String,
}

impl Run {
    fn draw(&self, p: &egui::Painter, y: f32, font: &egui::FontId, bold: &egui::FontId) {
        let t = self.text.trim_end();
        if !t.is_empty() {
            let f = if self.look.1 { bold } else { font };
            p.text(pos2(self.x, y + LINE / 2.0), egui::Align2::LEFT_CENTER, t, f.clone(), self.look.0);
        }
    }
}

// The 16 named colors come from the theme, so that they can be read on it.
fn color(c: vt100::Color, text: bool) -> Option<Color32> {
    let t = theme::c();
    Some(match c {
        vt100::Color::Default => return None,
        vt100::Color::Rgb(r, g, b) => Color32::from_rgb(r, g, b),
        vt100::Color::Idx(n) => match n {
            // black, and white: as text the quiet and the normal color
            0 => if text { t.tx3 } else { t.win },
            8 => t.tx3,
            1 | 9 => t.err,
            2 | 10 => t.run,
            3 | 11 => t.stop,
            4 | 12 => t.blue,
            5 | 13 => t.syn_macro,
            6 | 14 => t.syn_type,
            7 => if text { t.tx } else { t.press },
            15 => if text { t.tx } else { t.press },
            16..=231 => {
                let n = n - 16;
                let v = |x: u8| if x == 0 { 0 } else { 55 + 40 * x };
                Color32::from_rgb(v(n / 36), v(n / 6 % 6), v(n % 6))
            }
            _ => Color32::from_gray(8 + 10 * (n - 232)),
        },
    })
}

// What a terminal sends for a key that is not text.
fn key_bytes(key: Key, m: Modifiers, app_cursor: bool, mac: bool) -> Option<Vec<u8>> {
    let seq = |s: &str| Some(s.as_bytes().to_vec());
    let ctrl = if mac { m.ctrl } else { m.ctrl || m.command };
    if mac && m.command {
        // as in Terminal and iTerm: to the ends of the line, and delete it
        return match key {
            Key::ArrowLeft => Some(vec![1]),
            Key::ArrowRight => Some(vec![5]),
            Key::Backspace => Some(vec![21]),
            _ => None,
        };
    }
    // 1 + shift + 2 alt + 4 ctrl
    let with = 1 + m.shift as u8 + 2 * m.alt as u8 + 4 * ctrl as u8;
    let arrow = |c: char| match (key, m.alt && !ctrl && !m.shift) {
        // word by word
        (Key::ArrowLeft, true) => seq("\x1bb"),
        (Key::ArrowRight, true) => seq("\x1bf"),
        _ if with > 1 => seq(&format!("\x1b[1;{with}{c}")),
        _ if app_cursor => seq(&format!("\x1bO{c}")),
        _ => seq(&format!("\x1b[{c}")),
    };
    let tilde = |n: u8| if with > 1 { seq(&format!("\x1b[{n};{with}~")) } else { seq(&format!("\x1b[{n}~")) };
    match key {
        Key::Enter if m.alt => seq("\x1b\r"),
        Key::Enter => seq("\r"),
        Key::Tab if m.shift => seq("\x1b[Z"),
        Key::Tab => seq("\t"),
        Key::Backspace if m.alt => seq("\x1b\x7f"),
        Key::Backspace if ctrl => seq("\x17"),
        Key::Backspace => seq("\x7f"),
        Key::Escape => seq("\x1b"),
        Key::ArrowUp => arrow('A'),
        Key::ArrowDown => arrow('B'),
        Key::ArrowRight => arrow('C'),
        Key::ArrowLeft => arrow('D'),
        Key::Home => arrow('H'),
        Key::End => arrow('F'),
        Key::Insert => tilde(2),
        Key::Delete => tilde(3),
        Key::PageUp => tilde(5),
        Key::PageDown => tilde(6),
        Key::F1 => seq("\x1bOP"),
        Key::F2 => seq("\x1bOQ"),
        Key::F3 => seq("\x1bOR"),
        Key::F4 => seq("\x1bOS"),
        Key::F5 => tilde(15),
        Key::F6 => tilde(17),
        Key::F7 => tilde(18),
        Key::F8 => tilde(19),
        Key::F9 => tilde(20),
        Key::F10 => tilde(21),
        Key::F11 => tilde(23),
        Key::F12 => tilde(24),
        Key::Space if ctrl => Some(vec![0]),
        Key::OpenBracket if ctrl => Some(vec![27]),
        Key::Backslash if ctrl => Some(vec![28]),
        Key::CloseBracket if ctrl => Some(vec![29]),
        _ if ctrl => {
            let n = key.name().as_bytes();
            (n.len() == 1 && n[0].is_ascii_alphabetic()).then(|| vec![n[0] & 0x1f])
        }
        _ => None,
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn wait(t: &Terminal, what: &str) -> String {
        let start = Instant::now();
        loop {
            let text = t.text();
            if text.contains(what) {
                return text;
            }
            assert!(start.elapsed() < Duration::from_secs(10), "no {what:?} in {text:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn a_shell_keeps_its_folder_and_ctrl_c_stops_a_program() {
        let dir = std::env::temp_dir().canonicalize().unwrap();
        let mut t = Terminal::start(&dir, egui::Context::default()).unwrap();
        t.resize((10, 100));
        t.run("mkdir -p mpsde-term && cd mpsde-term && echo in-$(basename $PWD)");
        wait(&t, "in-mpsde-term");
        // the folder is still that one for the next command
        t.run("echo again-$(basename $PWD); tput cols");
        let text = wait(&t, "again-mpsde-term");
        assert!(text.contains("in-mpsde-term"));
        wait(&t, "\n100");
        t.run("sleep 60");
        std::thread::sleep(Duration::from_millis(300));
        t.send(&key_bytes(Key::C, Modifiers::CTRL, false, true).unwrap());
        t.run("echo sto''pped");
        wait(&t, "stopped");
        // more lines than fit: all of them are kept
        t.run("for i in $(seq 1 60); do echo line-$i; done; echo en''d");
        let text = wait(&t, "end");
        assert!(text.contains("\nline-1\n") && text.contains("\nline-60\n"), "{text}");
        // a program that asks where the cursor is gets an answer
        t.run("clear; printf '\\033[6n'; read -r -d R x; echo \"got${x#??}\"");
        assert!(wait(&t, "got1;1").len() < 400);
        t.run("exit");
        let start = Instant::now();
        while t.alive() {
            assert!(start.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = std::fs::remove_dir(dir.join("mpsde-term"));
    }

    #[test]
    fn keys_are_what_a_terminal_sends() {
        let k = |key, m, app, mac| key_bytes(key, m, app, mac).map(|b| String::from_utf8(b).unwrap());
        let none = Modifiers::NONE;
        assert_eq!(k(Key::ArrowUp, none, false, true).as_deref(), Some("\x1b[A"));
        assert_eq!(k(Key::ArrowUp, none, true, true).as_deref(), Some("\x1bOA"));
        assert_eq!(k(Key::ArrowLeft, Modifiers::ALT, false, true).as_deref(), Some("\x1bb"));
        assert_eq!(k(Key::ArrowLeft, Modifiers::COMMAND, false, true).as_deref(), Some("\x01"));
        assert_eq!(k(Key::ArrowLeft, Modifiers::CTRL, false, false).as_deref(), Some("\x1b[1;5D"));
        assert_eq!(k(Key::R, Modifiers::CTRL, false, true).as_deref(), Some("\x12"));
        assert_eq!(k(Key::R, Modifiers::COMMAND, false, true), None);
        assert_eq!(k(Key::R, none, false, true), None);
        assert_eq!(k(Key::Num1, Modifiers::CTRL, false, true), None);
    }
}
