// What somebody typed and the server does not have: kept in the settings folder until it has, for
// when MPSDE is closed or crashes, and offered when it did not take it. The person decides: it never
// goes away on its own.

use crate::app::App;
use crate::egui::{self, Frame, Margin, RichText, Ui, vec2};
use crate::gui::Gui;
use crate::remote::api::Uuid;
use crate::remote::doc;
use crate::remote::live::Offer;
use crate::remote::store::Goal;
use crate::remote_page::window;
use crate::unsaved::{self, Slot};
use crate::widgets::Btn;
use crate::{dialog, git, theme, widgets};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

// Its file in the settings folder: one for each window, like the unsaved changes of files.
pub struct Kept {
    slot: Slot,
}

impl Kept {
    // And what earlier windows left, which is in the new file before it goes from theirs.
    pub fn open(dir: &Path, of: &Goal) -> Result<(Kept, Vec<Offer>), String> {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        // a branch has its own: the ids of its files are those of main
        let key = if of.branch.main { format!("live-{}", of.project.id) } else { format!("live-{}-{}", of.project.id, of.branch.id) };
        Kept::take(dir, &key)
    }

    fn take(dir: &Path, key: &str) -> Result<(Kept, Vec<Offer>), String> {
        let mut all = Vec::new();
        let mut left = Vec::new();
        for s in unsaved::left_over(dir, key)? {
            let read = std::fs::read(&s.file).map_err(|e| e.to_string()).and_then(|b| serde_json::from_slice::<Vec<Offer>>(&b).map_err(|e| e.to_string()));
            match read {
                Ok(o) => {
                    all.extend(o);
                    left.push(s);
                }
                // it stays: it may be from a newer MPSDE
                Err(e) => eprintln!("text that was not sent: {}: {e}", s.file.display()),
            }
        }
        all.sort_by_key(|o| o.when);
        let slot = if left.first().is_some_and(Slot::can_stay) { left.remove(0) } else { unsaved::free(dir, key)? };
        let k = Kept { slot };
        k.write(&all)?;
        for s in left {
            std::fs::remove_file(&s.file).map_err(|e| format!("{}: {e}", s.file.display()))?;
        }
        Ok((k, all))
    }

    pub fn write(&self, all: &[Offer]) -> Result<(), String> {
        let f = &self.slot.file;
        let done = if all.is_empty() {
            std::fs::remove_file(f).or_else(|e| if e.kind() == std::io::ErrorKind::NotFound { Ok(()) } else { Err(e) })
        } else {
            serde_json::to_vec(all).map_err(Into::into).and_then(|t| crate::settings::write_whole(f, &t, 0o600, false))
        };
        done.map_err(|e| format!("{}: {e}", f.display()))
    }
}

// What is being done with the first offer. It stays in the list until that is certain.
pub enum Trying {
    // its text is being opened
    PutIn(Instant),
    // the file is being made again
    Make(PathBuf),
}

// The first offer as the window shows it, for one state of the text it goes into.
pub struct Look {
    of: (std::time::SystemTime, usize),
    now: Option<String>,
    lines: Vec<(char, String)>,
    // there are more
    cut: usize,
}

const LINES: usize = 400;

// Whole lines that go (-) and come (+).
fn changed_lines(old: &str, new: &str) -> Vec<(char, String)> {
    let start = |t: &str, at: usize| t[..at].rfind('\n').map_or(0, |i| i + 1);
    let end = |t: &str, at: usize| t[at..].find('\n').map_or(t.len(), |i| at + i);
    let mut parts: Vec<[usize; 4]> = Vec::new();
    let mut by = 0isize;
    for h in doc::hunks(old, new, None) {
        let at = (h.at as isize + by) as usize;
        let p = [start(old, h.at), end(old, h.at + h.gone), start(new, at), end(new, at + h.with.len())];
        by += h.with.len() as isize - h.gone as isize;
        match parts.last_mut().filter(|l| p[0] <= l[1] || p[2] <= l[3]) {
            Some(l) => (l[1], l[3]) = (l[1].max(p[1]), l[3].max(p[3])),
            None => parts.push(p),
        }
    }
    let mut out = Vec::new();
    for [a, b, c, d] in parts {
        let (was, is): (Vec<&str>, Vec<&str>) = (old[a..b].split('\n').collect(), new[c..d].split('\n').collect());
        // whole lines that came or went pull their neighbour along
        let first = was.iter().zip(&is).take_while(|(a, b)| a == b).count();
        let last = was[first..].iter().rev().zip(is[first..].iter().rev()).take_while(|(a, b)| a == b).count();
        out.extend(was[first..was.len() - last].iter().map(|l| ('-', l.to_string())));
        out.extend(is[first..is.len() - last].iter().map(|l| ('+', l.to_string())));
    }
    out
}

fn save_id() -> egui::Id {
    egui::Id::unique("save-offer")
}

impl App {
    // Text an earlier session could not send. `dir`: the folder for unsaved changes.
    pub fn restore_kept(&mut self, dir: &Path) {
        let Some(r) = &mut self.remote else { return };
        match Kept::open(dir, &r.store.goal) {
            Ok((k, offers)) => {
                r.typing.kept_in = Some(dir.into());
                r.typing.asked = !offers.is_empty();
                r.typing.offers = offers;
                r.typing.keep = Some(k);
            }
            Err(e) => self.cannot("What you type is not kept safe", format!("MPSDE keeps what a server does not have yet for the next start, but something is wrong with that: {e}")),
        }
    }

    // Text for a branch that does not exist any more is offered in main.
    pub(crate) fn offers_of_deleted_branches(&mut self) {
        let Some(r) = self.remote.as_mut().filter(|r| r.store.goal.branch.main) else { return };
        let (Some(dir), true) = (r.typing.kept_in.clone(), r.typing.keep.is_some()) else { return };
        let start = format!("live-{}-", r.store.goal.project.id);
        let mut gone: Vec<String> = Vec::new();
        for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            // live-<project>-<branch>-1.json
            let Some(branch) = name.strip_prefix(&start).filter(|_| name.ends_with(".json")).and_then(|n| n.get(..36)) else { continue };
            if Uuid::try_from(branch.to_string()).is_ok() && !r.branches.iter().any(|b| b.id.to_string() == branch) && !gone.iter().any(|g| g == branch) {
                gone.push(branch.into());
            }
        }
        for b in gone {
            let Ok((k, offers)) = Kept::take(&dir, &format!("{start}{b}")) else { continue };
            r.typing.offers.extend(offers.into_iter().map(|o| Offer { why: "You typed it in a branch that was deleted".into(), ..o }));
            r.typing.asked |= !r.typing.offers.is_empty();
            r.typing.offers_changed();
            // first in this window's own file
            if r.typing.keep_now().is_ok() {
                let _ = k.write(&[]);
            }
        }
    }

    // Go on with the first offer.
    pub(crate) fn poll_offer(&mut self) {
        let Some(r) = &mut self.remote else { return };
        let t = &mut r.typing;
        let Some(o) = t.offers.first() else { return t.trying = None };
        match &t.trying {
            None => {}
            Some(Trying::PutIn(since)) => {
                let Ok(id) = Uuid::try_from(o.file.clone()) else { return t.trying = None };
                if t.live.texts.get(&id).is_some_and(|x| x.doc.is_some()) && t.live.no_typing(&id).is_none() {
                    let done = t.live.put_in(&id, o);
                    t.trying = None;
                    if done {
                        self.status = format!("what you typed is in {} again", o.path);
                        self.drop_offer();
                    } else {
                        self.cannot("Not put in", "The text would be longer than 1 MB, the most a server takes. You can copy your text or save it as a file.".into());
                    }
                } else if since.elapsed() > Duration::from_secs(10) {
                    t.trying = None;
                    self.cannot("Not put in", "The text does not come from the server now. Try it again when there is a connection.".into());
                }
            }
            Some(Trying::Make(p)) => {
                if r.store.text(p).is_some() {
                    self.status = format!("{} is there again", o.path);
                    let p = p.clone();
                    self.drop_offer();
                    self.source.open(&p);
                } else if !r.store.has_unsent() {
                    // it was refused, and that is said already
                    t.trying = None;
                }
            }
        }
    }

    fn drop_offer(&mut self) {
        if let Some(r) = &mut self.remote {
            r.typing.offers.remove(0);
            r.typing.offers_changed();
        }
    }

    // The first offer beside the text as it is now.
    fn look_at_offer(&mut self) {
        let Some(r) = &mut self.remote else { return };
        let t = &mut r.typing;
        let Some(o) = t.offers.first() else { return t.look = None };
        let id = Uuid::try_from(o.file.clone()).ok();
        // not let in any more: the text here has what was typed, and the server does not
        let over = t.live.over().is_some();
        let live = if over { o.bases.first().map(String::as_str) } else { id.as_ref().and_then(|id| t.live.texts.get(id)).and_then(|x| x.doc.as_ref()).map(|d| d.text()) };
        let of = (o.when, o.mine.len());
        if live.is_some() && t.look.as_ref().is_some_and(|l| l.of == of && l.now.as_deref() == live) {
            return;
        }
        let now = live.map(str::to_string).or_else(|| {
            let p = r.store.path_of(id.as_ref()?)?;
            self.files.read(&p).ok().map(|b| String::from_utf8_lossy(&b).replace("\r\n", "\n"))
        });
        if t.look.as_ref().is_some_and(|l| l.of == of && l.now == now) {
            return;
        }
        let mut lines = match &now {
            Some(n) => changed_lines(n, &o.onto(n)),
            None => o.mine.lines().map(|l| ('+', l.to_string())).collect(),
        };
        let cut = lines.len().saturating_sub(LINES);
        lines.truncate(LINES);
        t.look = Some(Look { of, now, lines, cut });
    }
}

impl Gui {
    pub(crate) fn offer_window(&mut self, ui: &mut Ui) {
        let Some(app) = &mut self.app else { return };
        app.look_at_offer();
        let busy = app.debugging();
        let Some(r) = &mut app.remote else { return };
        let no = r.store.no_typing().map(str::to_string).or_else(|| busy.then(|| "Not while debugging: stop that first".into())).or_else(|| r.typing.live.over().map(str::to_string));
        let t = &mut r.typing;
        if !t.asked {
            return;
        }
        let (Some(o), Some(look)) = (t.offers.first(), &t.look) else { return };
        // it is in the text already
        if look.now.is_some() && look.lines.is_empty() && t.live.over().is_none() {
            app.status = format!("what you typed in {} is there", o.path);
            return app.drop_offer();
        }
        let c = theme::c();
        let (mut put, mut later, mut gone, mut save) = (false, false, false, false);
        let trying = t.trying.is_some();
        let when = o.when.duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
        window(ui, "offer", |ui| {
            ui.label(RichText::new("What you typed is not on the server").font(theme::semibold(15.0)));
            ui.add_space(10.0);
            let more = if t.offers.len() > 1 { format!(" It is the first of {}.", t.offers.len()) } else { String::new() };
            let what = if look.now.is_some() { "This is what putting it in changes in the text as it is now:" } else { "The file is not in the project any more. This is its text as you had it:" };
            ui.add(egui::Label::new(RichText::new(format!("{}, {}. {}.{more} {what}", o.path, git::since(when), o.why.trim_end_matches('.'))).color(c.tx2)).wrap());
            ui.add_space(12.0);
            Frame::new().fill(c.code).corner_radius(6.0).inner_margin(Margin::same(10)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                egui::ScrollArea::both().max_height(320.0).show(ui, |ui| {
                    for (kind, l) in &look.lines {
                        ui.add(egui::Label::new(RichText::new(format!("{kind} {l}")).font(theme::mono(12.0)).color(if *kind == '-' { c.tx3 } else { c.tx })).extend());
                    }
                    if look.cut > 0 {
                        ui.label(widgets::faint(format!("and {} more lines", look.cut)));
                    }
                });
            });
            ui.add_space(18.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                let b = Btn::new(if look.now.is_some() { "Put it in" } else { "Make the file again" }).ink().busy(trying).enabled(no.is_none() && !trying).show(ui);
                put = b.clicked();
                if let Some(why) = &no {
                    b.on_disabled_hover_text(why);
                }
                if Btn::new("Copy").line().show(ui).on_hover_text("The whole text as you had it").clicked() {
                    ui.ctx().copy_text(o.mine.clone());
                }
                save = Btn::new("Save as a file…").line().show(ui).on_hover_text("The whole text as you had it, on this PC").clicked();
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    later = Btn::new("Later").line().show(ui).on_hover_text("It is kept. The status bar shows it").clicked();
                    // the second press does it
                    let sure = egui::Id::unique("discard-offer");
                    let asked = ui.data(|d| d.get_temp(sure) == Some(look.of));
                    let r = Btn::new(if asked { "Discard for good" } else { "Discard" }).line().show(ui);
                    if r.clicked() {
                        ui.data_mut(|d| {
                            d.insert_temp(sure, look.of);
                        });
                        gone = asked;
                    }
                });
            });
            ui.allocate_space(vec2(0.0, 0.0));
        });
        if save {
            let name = Path::new(&o.path).file_name().map_or("text.txt".into(), |n| n.to_string_lossy().into_owned());
            dialog::open(ui.ctx(), save_id(), dialog::Kind::Save, rfd::AsyncFileDialog::new().set_file_name(name));
        }
        if let Some(p) = dialog::picked(ui.ctx(), save_id()) {
            app.status = match std::fs::write(&p, &o.mine) {
                Ok(()) => format!("saved as {}", p.display()),
                Err(e) => format!("not saved: {}: {e}", p.display()),
            };
        }
        if put {
            match look.now.is_some().then(|| Uuid::try_from(o.file.clone()).ok().and_then(|id| r.store.path_of(&id))).flatten() {
                Some(p) => {
                    t.trying = Some(Trying::PutIn(Instant::now()));
                    app.source.open(&p);
                }
                None => {
                    let p = app.cfg.dir.join(&o.path);
                    match r.store.put(&p, o.mine.clone().into_bytes(), false) {
                        Ok(()) => t.trying = Some(Trying::Make(p)),
                        Err(e) => app.cannot("The file was not made", format!("{e}. You can copy your text or save it as a file.")),
                    }
                }
            }
        } else if gone {
            app.drop_offer();
        } else if later {
            t.asked = false;
        }
    }
}
