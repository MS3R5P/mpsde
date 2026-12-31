// Merging branches and pull requests in the window: what a branch changed with the lines of each
// file, the merge itself, the conflicts that a person has to decide, and the list of requests.
// The window and its requests run as in branch_page.rs.

use crate::app::App;
use crate::branch_page::{Ask, Done, First, Win, text, title};
use crate::egui::{self, Align2, Frame, Margin, RichText, ScrollArea, Sense, Ui, pos2, vec2};
use crate::gui::{Gui, Leave};
use crate::icons::Icon;
use crate::lock_page::{error, forget};
use crate::panes::{git_item, section};
use crate::remote::api::{Content, FileKind, Place, Project, Role, Sha, Uuid};
use crate::remote::branches::{Branch, Compared, DESCRIPTION, How, Kind, Lock, Pull, PullState, TITLE, Whole};
use crate::remote::client::{Client, Trouble};
use crate::remote::doc;
use crate::remote::lock::{Pick, describe};
use crate::remote_page::{wide, window};
use crate::theme;
use crate::widgets::{self, Btn, Tab};
use std::collections::HashMap;
use std::time::Instant;

// Texts longer than this, and those after so much in all, are listed without their lines.
const TEXT: u64 = 1_000_000;
const TEXTS: u64 = 8_000_000;
// Lines that are shown of one file.
const LINES: usize = 1000;
// Lines around a change that did not change.
const AROUND: usize = 3;

// One file of what a branch changed.
pub struct Row {
    path: String,
    how: &'static str,
    // or why there are none
    lines: Result<Vec<(char, String)>, &'static str>,
    cut: usize,
}

// What a merge would do, as the person looks at it. That is exactly what is merged then.
pub struct Look {
    from: Branch,
    into: Branch,
    version: Uuid,
    pull: Option<Pull>,
    what: Compared,
    rows: Vec<Row>,
    at: usize,
    // it is another one than the person saw a moment ago
    again: bool,
}

#[derive(Default)]
pub struct NewPull {
    branch: Option<Branch>,
    title: String,
    description: String,
}

impl NewPull {
    #[cfg(test)]
    pub fn set(&mut self, title: &str, description: &str) {
        (self.title, self.description) = (title.into(), description.into());
    }
}

pub struct Pulls {
    open: bool,
    list: Vec<Pull>,
    more: bool,
}

// ---- lines that changed

// Differences beyond this many are shown as one.
const STEPS: usize = 2000;

// Whole lines that went (-) and came (+) with some around them, and where they are (@).
fn diff(old: &str, new: &str) -> Vec<(char, String)> {
    let (a, b): (Vec<&str>, Vec<&str>) = (old.lines().collect(), new.lines().collect());
    let start = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let end = a[start..].iter().rev().zip(b[start..].iter().rev()).take_while(|(x, y)| x == y).count();
    let (x, y) = (&a[start..a.len() - end], &b[start..b.len() - end]);
    if x.is_empty() && y.is_empty() {
        return Vec::new();
    }
    // [first, end) in the old lines and in the new ones
    let parts = doc::differences(x, y, STEPS).unwrap_or_else(|| vec![[0, x.len(), 0, y.len()]]);
    let parts: Vec<[usize; 4]> = parts.into_iter().map(|p| p.map(|n| n + start)).collect();
    let mut out = Vec::new();
    let mut shown = 0;
    for (i, p) in parts.iter().enumerate() {
        let from = p[2].saturating_sub(AROUND).max(shown);
        if from > shown || i == 0 {
            out.push(('@', format!("line {}", from + 1)));
        }
        let until = (p[3] + AROUND).min(parts.get(i + 1).map_or(b.len(), |n| n[2])).max(p[3]);
        out.extend(b[from..p[2]].iter().map(|l| (' ', l.to_string())));
        out.extend(a[p[0]..p[1]].iter().map(|l| ('-', l.to_string())));
        out.extend(b[p[2]..p[3]].iter().map(|l| ('+', l.to_string())));
        out.extend(b[p[3]..until].iter().map(|l| (' ', l.to_string())));
        shown = until;
    }
    out
}

// ---- requests

// Everything a person needs to decide about it. For the thread.
impl Look {
    fn of_branches(c: &Client, project: &Uuid, from: Branch, into: Branch) -> Result<Look, Trouble> {
        let newest = |b: &Branch| c.version(&Place { project: project.clone(), branch: b.id.clone() }).map(|v| v.0.id);
        let (v, w) = (newest(&from)?, newest(&into)?);
        Look::read(c, project, from, into, v, &w, None)
    }

    fn of_pull(c: &Client, project: &Project, number: u32) -> Result<Look, Trouble> {
        let (pull, from, into) = c.pull(&project.id, number)?;
        // a closed one may have no branch any more
        let there = c.branches(&project.id)?.into_iter().find(|b| b.id == pull.branch_id);
        let branch = there.unwrap_or_else(|| Branch { id: pull.branch_id.clone(), name: pull.branch.clone(), main: false, created_by: Some(pull.author.clone()), ..Branch::main(&project.main) });
        Look::read(c, &project.id, branch, Branch::main(&project.main), from, &into, Some(pull))
    }

    fn read(c: &Client, project: &Uuid, from: Branch, into: Branch, version: Uuid, with: &Uuid, pull: Option<Pull>) -> Result<Look, Trouble> {
        let what = c.compare(project, &version, with)?;
        let mut size = 0;
        let mut wanted: Vec<Sha> = Vec::new();
        for f in &what.changes {
            let sides: Vec<_> = [&f.old, &f.new].into_iter().flatten().collect();
            let here: u64 = sides.iter().map(|s| s.size).sum();
            if sides.iter().all(|s| s.kind != FileKind::Binary && s.size <= TEXT) && size + here <= TEXTS {
                size += here;
                wanted.extend(sides.iter().map(|s| s.sha256.clone()));
            }
        }
        wanted.sort();
        wanted.dedup();
        let texts: HashMap<Sha, Content> = if wanted.is_empty() { HashMap::new() } else { c.fetch(project, &wanted, |_| ())? };
        let rows = what.changes.iter().map(|f| {
            let of = |s: &Option<crate::remote::branches::Side>| match s {
                None => Some(String::new()),
                Some(s) => texts.get(&s.sha256).map(|t| String::from_utf8_lossy(t).into_owned()),
            };
            let binary = [&f.old, &f.new].into_iter().flatten().any(|s| s.kind == FileKind::Binary);
            let mut lines = match (of(&f.old), of(&f.new)) {
                (Some(a), Some(b)) => Ok(diff(&a, &b)),
                _ if binary => Err("It is no text, so there are no lines to show."),
                _ => Err("It is too long to be shown here."),
            };
            let cut = lines.as_ref().map_or(0, |l| l.len().saturating_sub(LINES));
            if let Ok(l) = &mut lines {
                l.truncate(LINES);
            }
            let how = match f.change {
                How::Added => "new",
                How::Changed => "changed",
                How::Renamed => "renamed",
                How::Deleted => "deleted",
            };
            Row { path: f.old_path.as_ref().map_or(f.path.clone(), |o| format!("{o} → {}", f.path)), how, lines, cut }
        });
        let rows = rows.collect();
        Ok(Look { from, into, version, pull, what, rows, at: 0, again: false })
    }

    // Is all of it there already?
    fn is_nothing(&self) -> bool {
        self.what.merge.merged.is_empty() && self.what.merge.conflicts.is_empty() && !self.what.merge.more
    }

    // True: the branch has edits that are newer than the version that was merged.
    fn merge(&self, c: &Client, project: &Uuid) -> Result<bool, Trouble> {
        let once = || match &self.pull {
            Some(p) => c.merge_pull(project, p.number, &self.version),
            None => c.merge(&Place { project: project.clone(), branch: self.into.id.clone() }, &self.from.id, &self.version),
        };
        match once() {
            // the answer was lost. Merging it again changes nothing when it is done
            Err(e) if e.is_lost() => match once() {
                Err(e) if e.code() == "nothing_to_merge" => Ok(false),
                r => r,
            },
            r => r,
        }
    }
}

// What is there now, for somebody who looked at something older.
pub(crate) fn look_again(c: &Client, project: &Project, from: Branch, into: Branch, pull: Option<u32>) -> Result<Done, Trouble> {
    let l = match pull {
        Some(n) => Look::of_pull(c, project, n)?,
        None => Look::of_branches(c, &project.id, from, into)?,
    };
    Ok(Done::Look(Box::new(Look { again: true, ..l })))
}

fn open_pull(c: &Client, project: &Project, new: &NewPull) -> Result<Look, Trouble> {
    let Some(b) = &new.branch else { return Err(Trouble::Here("no branch".into())) };
    let at = Place { project: project.id.clone(), branch: b.id.clone() };
    let pull = match c.open_pull(&at, new.title.trim(), new.description.trim()) {
        Ok(p) => p,
        Err(e) if e.code() == "nothing_to_merge" => return Err(Trouble::Here(format!("main has everything of {} already", b.name))),
        // it has one: from here, with an answer that was lost, or from somebody else
        Err(e) if e.is_lost() || e.code() == "conflict" => c.pulls(&project.id, Some(PullState::Open))?.0.into_iter().find(|p| p.branch_id == b.id).ok_or(e)?,
        Err(e) => return Err(e),
    };
    Look::of_pull(c, project, pull.number)
}

// ---- the toolbar

impl App {
    // Below the branches in their menu: what can be done with the one that is open.
    pub(crate) fn merge_items(&self, ui: &mut Ui, ask: &mut Option<Ask>) {
        let Some(r) = &self.remote else { return };
        let here = r.store.branch();
        let main = Branch::main(&r.store.goal.project.main);
        let mut item = |ui: &mut Ui, label: String, tip: &str, a: Ask| {
            if ui.button(label).on_hover_text(tip).clicked() {
                *ask = Some(a);
                ui.close();
            }
        };
        ui.separator();
        if !here.main {
            if r.store.role() != Role::Contributor {
                item(ui, "Merge into main…".into(), "Shows first what that changes", Ask::Merge(Box::new(here.clone()), Box::new(main.clone())));
            }
            match here.open_pull {
                Some(n) => item(ui, format!("Pull request {n}…"), "The request to merge this branch", Ask::Pull(n)),
                None => item(ui, "Open pull request…".into(), "Ask the maintainers to merge this branch into main", Ask::NewPull(Box::new(here.clone()))),
            }
            item(ui, "Take in what is new in main…".into(), "Merges main into this branch", Ask::Merge(Box::new(main), Box::new(here)));
            ui.separator();
        }
        let n = r.pulls.len();
        item(ui, if n == 0 { "Pull requests…".into() } else { format!("Pull requests ({n} open)…") }, "What others want to have in main", Ask::Pulls(true));
        item(ui, "Your locks…".into(), "Copies you work on alone, on this PC and others", Ask::Locks);
    }

    // For a lock that is there to solve a merge.
    pub(crate) fn conflicts_button(&mut self, ui: &mut Ui) {
        let Some(h) = self.locked.as_ref().filter(|h| !h.note.conflicts.is_empty()) else { return };
        let n = h.undecided(&h.marked());
        let label = if n == 0 { "Conflicts".into() } else { format!("Conflicts: {n}") };
        if Btn::new(&label).icon(if n == 0 { Icon::Check } else { Icon::Warning }).line().show(ui).on_hover_text("The places that both branches changed").clicked() {
            self.request = Some(crate::app::Request::Branch(Ask::Conflicts));
        }
    }
}

// ---- the windows

fn stretch(p: &Pull) -> String {
    let end = match (p.state, &p.ended_by, &p.ended_at) {
        (PullState::Open, ..) => return format!("{} opened it {}", p.author.display_name, p.opened_at.since()),
        (s, Some(who), Some(at)) => format!("{} by {} {}", s.name(), who.display_name, at.since()),
        (s, ..) => s.name().into(),
    };
    format!("{} opened it {}, {end}", p.author.display_name, p.opened_at.since())
}

// Why somebody who is no admin cannot merge this, and what helps.
pub(crate) fn admins_only(from: &Branch, into: &Branch, role: Role) -> String {
    if !from.main {
        return "It changes the .mpsde file, and only an admin of the project may merge that".into();
    }
    let other = if role == Role::Contributor { format!("ask a maintainer to merge {} into main", into.name) } else { format!("merge {} into main", into.name) };
    format!("An admin changed the .mpsde file in main, and only admins may bring that into another branch. Ask an admin to do it, or {other}: that leaves the .mpsde file of main as it is")
}

// The end of a long name says whose it is.
fn short(name: &str) -> String {
    let n = name.chars().count();
    if n > 26 { format!("…{}", name.chars().skip(n - 20).collect::<String>()) } else { name.into() }
}

// One line of the list at the left; the whole row can be clicked.
fn file_row(ui: &mut Ui, on: bool, r: &Row) -> bool {
    let c = theme::c();
    let (row, a) = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::click());
    a.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, on, &r.path));
    if on || a.hovered() {
        ui.painter().rect_filled(row, 4.0, if on { c.sel } else { c.hover });
    }
    let (font, small) = (theme::mono(12.0), theme::ui(10.5));
    let how = widgets::text_w(ui, r.how, &small);
    let name = widgets::elided(ui, &r.path, &font, row.width() - how - 24.0);
    ui.painter().text(pos2(row.left() + 8.0, row.center().y), Align2::LEFT_CENTER, name, font, c.tx);
    ui.painter().text(pos2(row.right() - 8.0, row.center().y), Align2::RIGHT_CENTER, r.how, small, c.tx3);
    a.on_hover_text(&r.path).clicked()
}

impl Gui {
    fn project(&self) -> Option<(crate::remote::store::Goal, Role)> {
        let r = self.app.as_ref()?.remote.as_ref()?;
        let goal = r.goal_now();
        let role = goal.project.role;
        Some((goal, role))
    }

    pub(crate) fn merge_asked(&mut self, a: Ask) {
        let Some((goal, _)) = self.project() else { return };
        let p = goal.project.clone();
        match a {
            // what was typed a moment ago belongs to it
            Ask::Merge(from, into) => self.branches.first = Some((Instant::now(), First::Merge(from, into))),
            Ask::Pull(n) => self.branches.first = Some((Instant::now(), First::Pull(n))),
            Ask::NewPull(b) => self.branches.win = Some(Win::NewPull(Box::new(NewPull { branch: Some(*b), ..Default::default() }))),
            Ask::Pulls(open) => self.begin(&goal.server, "reading the pull requests", "The pull requests are not here", move |c, _| {
                let (list, more) = c.pulls(&p.id, open.then_some(PullState::Open))?;
                Ok(Done::Pulls(Box::new(Pulls { open, list, more })))
            }),
            Ask::Locks => self.begin(&goal.server, "reading the list of locks", "Your locks are not here", move |c, _| Ok(Done::Locks(c.locks(&p.id)?))),
            _ => {}
        }
    }

    pub(crate) fn look_at_merge(&mut self, from: Branch, into: Branch, again: bool) {
        let Some((goal, _)) = self.project() else { return };
        self.begin(&goal.server, "comparing the branches", "The branches were not compared", move |c, _| Look::of_branches(c, &goal.project.id, from, into).map(|l| Done::Look(Box::new(Look { again, ..l }))));
    }

    pub(crate) fn look_at_pull(&mut self, number: u32, again: bool) {
        let Some((goal, _)) = self.project() else { return };
        self.begin(&goal.server, "reading the pull request", "The pull request is not here", move |c, _| Look::of_pull(c, &goal.project, number).map(|l| Done::Look(Box::new(Look { again, ..l }))));
    }

    pub(crate) fn merge_window(&mut self, ui: &mut Ui) {
        let wrong = self.branches.wrong.clone();
        let Some((goal, role)) = self.project() else { return self.branches.win = None };
        let Some(Win::Merge(l)) = &mut self.branches.win else { return };
        let c = theme::c();
        let (mut merge, mut solve, mut close, mut shut, mut show) = (false, false, false, false, false);
        let open = l.pull.as_ref().is_none_or(|p| p.state == PullState::Open);
        let nothing = l.is_nothing();
        let result = &l.what.merge;
        let may = !l.into.main || role != Role::Contributor;
        // why it is not possible, for the person who looks
        let why = match () {
            _ if !open => None,
            _ if nothing => Some(format!("{} has all of this already.", l.into.name)),
            _ if result.changes_mpsde && role != Role::Admin => Some(format!("{}.", admins_only(&l.from, &l.into, role))),
            _ if !result.clean => Some(format!("Both branches changed the same places in {} file{}. Somebody has to decide what stays: Solve conflicts makes a copy for that, with the places marked.", result.conflicts.len(), if result.conflicts.len() == 1 { "" } else { "s" })),
            _ if !may => Some("Maintainers and admins merge it.".into()),
            _ => None,
        };
        wide(ui, "merge", 860.0, |ui| {
            match &l.pull {
                Some(p) => {
                    title(ui, &format!("{} ({})", p.title, p.number));
                    text(ui, &format!("{}. Branch {}.", stretch(p), p.branch));
                    if !p.description.is_empty() {
                        ui.add_space(10.0);
                        ScrollArea::vertical().id_salt("description").max_height(110.0).show(ui, |ui| {
                            ui.add(egui::Label::new(RichText::new(&p.description).color(c.tx)).wrap());
                        });
                    }
                }
                None => {
                    title(ui, &format!("Merge {} into {}?", l.from.name, l.into.name));
                    if l.into.main {
                        text(ui, "Everybody gets it at once, also in the texts that are open.");
                    }
                }
            }
            if l.again {
                ui.add_space(10.0);
                ui.add(egui::Label::new(RichText::new("Somebody changed it since you looked. This is what it is now.").color(c.warn)).wrap());
            }
            ui.add_space(14.0);
            if l.rows.is_empty() {
                ui.label(widgets::small("No file is changed."));
            } else {
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = 12.0;
                    ui.allocate_ui_with_layout(vec2(270.0, 340.0), egui::Layout::top_down(egui::Align::Min), |ui| {
                        ui.set_min_size(vec2(270.0, 340.0));
                        ui.spacing_mut().item_spacing.y = 0.0;
                        ScrollArea::vertical().id_salt("files").auto_shrink(false).show(ui, |ui| {
                            for (i, r) in l.rows.iter().enumerate() {
                                if file_row(ui, i == l.at, r) {
                                    l.at = i;
                                }
                            }
                            if l.what.more {
                                ui.label(widgets::faint("and more files"));
                            }
                        });
                    });
                    Frame::new().fill(c.code).corner_radius(6.0).inner_margin(Margin::same(10)).show(ui, |ui| {
                        let r = &l.rows[l.at.min(l.rows.len() - 1)];
                        let size = vec2(ui.available_width(), 320.0);
                        let lines = |ui: &mut Ui| match &r.lines {
                            Err(e) => {
                                ui.label(widgets::small(*e));
                            }
                            Ok(lines) if lines.is_empty() => {
                                ui.label(widgets::small("No line is another one."));
                            }
                            Ok(lines) => {
                                for (kind, line) in lines {
                                    let color = match kind {
                                        '+' => c.run,
                                        '-' => c.err,
                                        '@' => c.tx3,
                                        _ => c.tx2,
                                    };
                                    ui.add(egui::Label::new(RichText::new(if *kind == '@' { line.clone() } else { format!("{kind} {line}") }).font(theme::mono(12.0)).color(color)).extend());
                                }
                                if r.cut > 0 {
                                    ui.label(widgets::faint(format!("and {} more lines", r.cut)));
                                }
                            }
                        };
                        ui.allocate_ui_with_layout(size, egui::Layout::top_down(egui::Align::Min), |ui| ScrollArea::both().id_salt(("lines", l.at)).max_height(size.y).auto_shrink(false).show(ui, lines));
                    });
                });
            }
            if let Some(w) = &why {
                ui.add_space(12.0);
                text(ui, w);
            }
            error(ui, &wrong);
            ui.add_space(18.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                if open && (may || l.pull.is_none()) {
                    merge = Btn::new("Merge").ink().enabled(why.is_none()).show(ui).clicked();
                }
                if open && !nothing && !result.clean {
                    solve = Btn::new("Solve conflicts").line().enabled(!result.changes_mpsde || role == Role::Admin).show(ui).on_hover_text("Makes a locked copy with the places marked").clicked();
                }
                if let Some(p) = &l.pull {
                    if open && (role != Role::Contributor || p.author.username == goal.me) {
                        close = Btn::new("Close the request").line().show(ui).on_hover_text("Without merging it. The branch stays").clicked();
                    }
                    if goal.branch.id != p.branch_id && open {
                        show = Btn::new("Open the branch").line().show(ui).clicked();
                    }
                }
                shut = Btn::new(if open { "Not now" } else { "Close" }).line().show(ui).clicked();
            });
        });
        if shut || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.branches.win = None;
        } else if show {
            let b = l.from.clone();
            self.branches.win = None;
            self.open_branch(Some(Box::new(b)));
        } else if merge {
            let Some(Win::Merge(l)) = self.branches.win.take() else { return };
            self.begin(&goal.server, "merging", "It was not merged", move |c, _| match l.merge(c, &goal.project.id) {
                Ok(newer) => Ok(Done::Merged(Box::new(l.from), Box::new(l.into), newer)),
                Err(e) if e.code() == "mpsde_admin_only" => {
                    let why = format!("It was not merged. {}.", admins_only(&l.from, &l.into, role));
                    Ok(Done::NotMerged(l, why))
                }
                // look at it again: that is what is merged then
                // or the target went on, or somebody else merged or closed the request
                Err(e) if matches!(e.code(), "moved_on" | "not_clean" | "nothing_to_merge") || e.code() == "conflict" && l.pull.is_some() => look_again(c, &goal.project, l.from, l.into, l.pull.map(|p| p.number)),
                Err(e) if e.is_lost() => Ok(Done::NotMerged(l, format!("Nobody knows whether it was merged: {e}. Merge again is safe: it is merged only once."))),
                Err(e) => Ok(Done::NotMerged(l, format!("It was not merged. {e}."))),
            });
        } else if solve {
            let (version, from, into, pull) = (l.version.clone(), l.from.clone(), l.into.clone(), l.pull.as_ref().map(|p| p.number));
            if self.app.as_mut().is_some_and(|a| a.is_debugged("The conflicts cannot be solved now")) {
                return self.branches.win = None;
            }
            let known = self.app.as_ref().and_then(|a| a.remote.as_ref()).map(|r| r.store.contents()).unwrap_or_default();
            self.make_lock(crate::remote::store::Goal { branch: into, ..goal }, Some((version, from, pull)), known);
        } else if close && let Some(p) = &l.pull {
            let n = p.number;
            self.begin(&goal.server, "closing the request", "The request was not closed", move |c, _| {
                match c.close_pull(&goal.project.id, n) {
                    // somebody was faster, or the answer was lost: what is it now?
                    Err(e) if !e.is_lost() && e.code() != "conflict" => return Err(e),
                    _ => {}
                }
                Look::of_pull(c, &goal.project, n).map(|l| Done::Look(Box::new(l)))
            });
        }
    }

    pub(crate) fn not_merged(&mut self, l: Box<Look>, why: String) {
        self.branches.win = Some(Win::Merge(l));
        self.branches.wrong = Some(why);
    }

    // `newer`: the branch has edits that are not in it.
    pub(crate) fn merged(&mut self, from: Branch, into: Branch, newer: bool) {
        self.branches.win = None;
        // whoever was in the branch goes on in main; somebody else's request changes nothing here
        let here = self.project().is_some_and(|(g, _)| g.branch.id == from.id);
        if newer {
            self.say("Some changes are not merged", format!("{} is merged into {} as you saw it. It was changed after that, and those changes are not merged yet: merge it again to bring them in.", from.name, into.name));
        } else if here && into.main && self.may_leave(Leave::Branch(None)) {
            self.open_branch(None);
        }
        if let Some(app) = &mut self.app {
            app.status = format!("{} is merged into {}", from.name, into.name);
        }
    }

    // Right after publishing, once the branch is open.
    pub(crate) fn published_window(&mut self, ui: &mut Ui, b: &Branch) {
        let Some((_, role)) = self.project() else { return };
        let maintains = role != Role::Contributor;
        let (mut merge, mut pull, mut later) = (false, false, false);
        window(ui, "published", |ui| {
            title(ui, "The branch is published");
            text(ui, &format!("{} is open now, and everyone in the project can open and change it. {}", b.name, if maintains { "It can be merged into main at once, or later from the branch menu." } else { "To get it into main, open a pull request: the maintainers look at it and merge it. That is possible later too, from the branch menu." }));
            ui.add_space(18.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                if maintains {
                    merge = Btn::new("Merge into main").ink().show(ui).clicked();
                    pull = Btn::new("Open pull request").line().show(ui).clicked();
                } else {
                    pull = Btn::new("Open pull request").ink().show(ui).clicked();
                }
                later = Btn::new("Later").line().show(ui).clicked();
            });
        });
        let main = self.project().map(|(g, _)| Branch::main(&g.project.main));
        if later || merge || pull || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.branches.win = None;
        }
        if merge && let Some(main) = main {
            self.merge_asked(Ask::Merge(Box::new(b.clone()), Box::new(main)));
        } else if pull {
            self.merge_asked(Ask::NewPull(Box::new(b.clone())));
        }
    }

    pub(crate) fn new_pull_window(&mut self, ui: &mut Ui) {
        let wrong = self.branches.wrong.clone();
        let Some((goal, _)) = self.project() else { return self.branches.win = None };
        let Some(Win::NewPull(n)) = &mut self.branches.win else { return };
        let c = theme::c();
        let (mut yes, mut no) = (false, false);
        let (long, letters) = (n.title.trim().chars().count(), n.description.trim().chars().count());
        let ok = (1..=TITLE).contains(&long) && letters <= DESCRIPTION;
        window(ui, "new-pull", |ui| {
            title(ui, "Open a pull request");
            text(ui, &format!("It asks the maintainers to merge {} into main. What you still change in the branch belongs to it too.", n.branch.as_ref().map_or("", |b| &b.name)));
            ui.add_space(14.0);
            ui.add(widgets::field(&mut n.title, "What it changes, in a few words", f32::INFINITY));
            ui.add_space(8.0);
            ScrollArea::vertical().max_height(200.0).show(ui, |ui| {
                ui.add(egui::TextEdit::multiline(&mut n.description).hint_text(RichText::new("Why, and what to look at (may stay empty)").font(theme::ui(12.0)).color(c.tx3)).font(theme::ui(12.0)).margin(Margin::symmetric(8, 6)).desired_rows(6).desired_width(f32::INFINITY));
            });
            if long > TITLE || letters > DESCRIPTION {
                ui.add_space(8.0);
                text(ui, &if long > TITLE { format!("The first line has {long} letters, and a server takes {TITLE}.") } else { format!("The text has {letters} letters, and a server takes {DESCRIPTION}.") });
            }
            error(ui, &wrong);
            ui.add_space(18.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                yes = Btn::new("Open it").ink().enabled(ok).show(ui).clicked();
                no = Btn::new("Cancel").line().show(ui).clicked();
            });
        });
        if no || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.branches.win = None;
        } else if yes {
            let new = NewPull { branch: n.branch.clone(), title: n.title.clone(), description: n.description.clone() };
            self.begin(&goal.server, "opening the pull request", "The pull request was not opened", move |c, _| open_pull(c, &goal.project, &new).map(|l| Done::Look(Box::new(l))));
        }
    }

    pub(crate) fn pulls_window(&mut self, ui: &mut Ui) {
        let Some(Win::Pulls(p)) = &self.branches.win else { return };
        let mut ask = None;
        let mut shut = false;
        let mut open = p.open;
        window(ui, "pulls", |ui| {
            title(ui, "Pull requests");
            ui.horizontal(|ui| widgets::tabs(ui, "pulls-tabs", &mut open, &[Tab::new(true, "Open"), Tab::new(false, "All")], 30.0));
            ui.add_space(8.0);
            ScrollArea::vertical().max_height(380.0).show(ui, |ui| {
                if p.list.is_empty() {
                    ui.label(widgets::small(if p.open { "None is open." } else { "There was none yet." }));
                }
                for x in &p.list {
                    let state = if x.state == PullState::Open { String::new() } else { x.state.name().into() };
                    ui.push_id(x.number, |ui| {
                        if git_item(ui, false, true, &format!("{} ({})", x.title, x.number), &state, &format!("{}, {}", stretch(x), x.branch), 0.0).clicked() {
                            ask = Some(Ask::Pull(x.number));
                        }
                    });
                }
                if p.more {
                    ui.label(widgets::faint("Older ones are not shown."));
                }
            });
            ui.add_space(18.0);
            shut = Btn::new("Close").line().show(ui).clicked();
        });
        if open != p.open {
            ask = Some(Ask::Pulls(open));
        }
        if shut || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.branches.win = None;
        } else if let Some(a) = ask {
            self.merge_asked(a);
        }
    }

    // One's own locks: those of this PC can go on, the others only be forgotten.
    pub(crate) fn locks_window(&mut self, ui: &mut Ui) {
        self.has_locks();
        let Some((goal, _)) = self.project() else { return self.branches.win = None };
        let wrong = self.branches.wrong.clone();
        let Some(Win::Locks(there)) = &self.branches.win else { return };
        let here: Vec<_> = self.branches.locks.list.iter().filter(|f| f.note.project.id == goal.project.id).collect();
        let (mut ask, mut gone, mut shut) = (None, None, false);
        window(ui, "locks", |ui| {
            title(ui, "Your locks");
            let others: Vec<&Lock> = there.iter().filter(|l| !here.iter().any(|f| f.note.lock.id == l.id)).collect();
            if here.is_empty() && others.is_empty() {
                text(ui, "You have none in this project.");
            }
            ScrollArea::vertical().max_height(380.0).show(ui, |ui| {
                if !here.is_empty() {
                    section(ui, "On this PC");
                }
                for f in &here {
                    ui.push_id(&f.note.lock.id, |ui| {
                        let files = if f.changed == 1 { "1 changed file".into() } else { format!("{} changed files", f.changed) };
                        let state = if f.free { "Continue" } else { "open in another window" };
                        if git_item(ui, false, f.free, &f.note.lock.name, state, &format!("{}, locked {}, {files}", f.note.lock.branch, f.note.lock.created_at.since()), 0.0).clicked() {
                            ask = Some(Ask::Continue(f.note.lock.id.clone()));
                        }
                    });
                }
                if !others.is_empty() {
                    ui.add_space(8.0);
                    section(ui, "On another PC");
                    ui.add_space(4.0);
                    text(ui, "What was changed in them is there. Forget only those that you do not need any more: they cannot be published then.");
                }
                for l in others {
                    ui.push_id(&l.id, |ui| {
                        ui.horizontal(|ui| {
                            let row = vec2(ui.available_width() - 130.0, 36.0);
                            ui.allocate_ui(row, |ui| {
                                git_item(ui, false, false, &l.name, "", &format!("{}, locked {}", l.branch, l.created_at.since()), 0.0);
                            });
                            // the second press does it
                            let sure = egui::Id::unique(("forget-lock", l.id.to_string()));
                            let asked = ui.data(|d| d.get_temp(sure) == Some(true));
                            if Btn::new(if asked { "Forget for good" } else { "Forget" }).small().line().show(ui).clicked() {
                                ui.data_mut(|d| d.insert_temp(sure, true));
                                if asked {
                                    gone = Some(l.id.clone());
                                }
                            }
                        });
                    });
                }
            });
            error(ui, &wrong);
            ui.add_space(18.0);
            shut = Btn::new("Close").line().show(ui).clicked();
        });
        if shut || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.branches.win = None;
        } else if let Some(a) = ask {
            self.branches.win = None;
            self.branch_asked(a);
        } else if let Some(id) = gone {
            self.begin(&goal.server, "forgetting the lock", "The lock is still there", move |c, _| {
                forget(c, &goal.project.id, &id)?;
                Ok(Done::Locks(c.locks(&goal.project.id)?))
            });
        }
    }

    pub(crate) fn conflicts_window(&mut self, ui: &mut Ui) {
        let wrong = self.branches.wrong.clone();
        let Some(h) = self.app.as_ref().and_then(|a| a.locked.as_ref()) else { return self.branches.win = None };
        let marked = h.marked();
        let (into, from) = (h.note.lock.branch.clone(), h.note.merges.clone().unwrap_or_default());
        let c = theme::c();
        let (mut pick, mut show, mut shut) = (None, None, false);
        window(ui, "conflicts", |ui| {
            title(ui, "What both branches changed");
            text(ui, &format!("This is {into} with {from} merged into it. In the files below both changed the same places. In a text they are marked: above ======= is what {into} has, below it what {from} has. Leave what is right and delete the three lines with the marks, or take one side as a whole. Then unlock it."));
            ui.add_space(10.0);
            ScrollArea::vertical().max_height(380.0).show(ui, |ui| {
                for (i, o) in h.note.conflicts.iter().enumerate() {
                    let k = &o.conflict;
                    let left = o.is_left(&marked);
                    ui.push_id(i, |ui| {
                        ui.add_space(10.0);
                        ui.horizontal(|ui| {
                            let (r, _) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
                            crate::icons::paint(ui.painter(), r, if left { Icon::Warning } else { Icon::Check }, if left { c.warn } else { c.run });
                            ui.add(egui::Label::new(RichText::new(&k.path).font(theme::mono(12.0)).color(c.tx)).truncate());
                        });
                        ui.add_space(2.0);
                        text(ui, &describe(k, &into, &from));
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            if k.marked.is_some() && Btn::new("Show it").small().line().show(ui).clicked() {
                                show = Some(k.path.clone());
                            }
                            let side = |s: &Option<Whole>, b: &str| match s {
                                Some(_) => format!("Take that of {}", short(b)),
                                None if k.kind == Kind::Folder => format!("Take the folder of {}", short(b)),
                                None => format!("Delete it, as in {}", short(b)),
                            };
                            for (s, b, p) in [(&k.ours, &into, Pick::Ours), (&k.theirs, &from, Pick::Theirs)] {
                                let label = side(s, b);
                                if Btn::new(&label).small().line().show(ui).on_hover_text(b).clicked() {
                                    pick = Some((i, p));
                                }
                            }
                            let tip = if k.marked.is_some() { "The marks belong into this file" } else { "The file is as you want it now" };
                            if left && Btn::new("Right as it is").small().line().show(ui).on_hover_text(tip).clicked() {
                                pick = Some((i, Pick::Mine));
                            }
                        });
                    });
                }
            });
            error(ui, &wrong);
            ui.add_space(18.0);
            shut = Btn::new("Close").ink().show(ui).clicked();
        });
        let Some(app) = &mut self.app else { return };
        if shut || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.branches.win = None;
        } else if let Some(p) = show {
            let p = app.cfg.dir.join(p);
            let line = std::fs::read_to_string(&p).unwrap_or_default().lines().position(|l| l.starts_with("<<<<<<<"));
            app.source.show_line(&p, line.map_or(1, |n| n as u32 + 1));
            self.branches.win = None;
        } else if let Some((i, p)) = pick {
            let done = match &mut app.locked {
                Some(h) => h.pick(i, p),
                None => Ok(()),
            };
            self.branches.wrong = done.err();
            // the editor and the list of files show it
            app.source.refresh();
            app.scan_files();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gui::tests::click;
    use crate::remote::team::{MAIN, Team};
    use crate::remote_page::tests::{PROJECT, Window};

    const FILES: [(&str, &str); 4] = [("motor.mpsde", PROJECT), ("main.c", "one\n"), ("src/a.c", "two\n"), ("data.bin", "\0one")];

    fn joined(d: Vec<(char, String)>) -> String {
        d.into_iter().map(|(k, l)| format!("{k}{l}")).collect::<Vec<_>>().join("|")
    }

    #[test]
    fn a_diff_shows_whole_lines_with_some_around_them() {
        let old: String = (1..=20).map(|n| format!("l{n}\n")).collect();
        for (new, shown) in [
            (old.clone(), ""),
            (old.replace("l2\n", "new\n"), "@line 1| l1|-l2|+new| l3| l4| l5"),
            (old.replace("l10\n", ""), "@line 7| l7| l8| l9|-l10| l11| l12| l13"),
            (old.replace("l10\n", "l10\nx\n"), "@line 8| l8| l9| l10|+x| l11| l12| l13"),
            // two that are close share what is between them
            (old.replace("l10\n", "a\n").replace("l12\n", "b\n"), "@line 7| l7| l8| l9|-l10|+a| l11|-l12|+b| l13| l14| l15"),
            (old.replace("l1\n", "a\n").replace("l20\n", "b\n"), "@line 1|-l1|+a| l2| l3| l4|@line 17| l17| l18| l19|-l20|+b"),
            (format!("{old}end"), "@line 18| l18| l19| l20|+end"),
        ] {
            assert_eq!(joined(diff(&old, &new)), shown, "{new}");
        }
        assert_eq!(joined(diff("", "a\nb\n")), "@line 1|+a|+b");
        assert_eq!(joined(diff("a\nb\n", "")), "@line 1|-a|-b");
        assert_eq!(joined(diff("a", "a\nb")), "@line 1| a|+b");
        assert_eq!(joined(diff("a\nb", "a\n")), "@line 1| a|-b");
        assert_eq!(joined(diff("a\r\nb\r\n", "a\r\nc\r\n")), "@line 1| a|-b|+c");
        assert_eq!(joined(diff("\u{e9}\n", "\u{e8}\n")), "@line 1|-\u{e9}|+\u{e8}");
    }

    #[test]
    fn a_maintainer_publishes_and_merges_into_main() {
        let t = Team::new("maintainer", &FILES);
        let mut w = Window::person("merge-own", &t, "ana");
        w.lock();
        w.change("main.c", "anas\n");
        w.change("src/b.c", "new\n");
        click(&mut w.g, "Unlock…");
        w.wait_for("changed");
        click(&mut w.g, "Publish branch");
        w.wait_for("The branch is published");
        click(&mut w.g, "Merge into main");
        w.wait_for("into main?");
        // the files are below each other at the left, and so are the lines beside them
        let all = crate::gui::tests::draw(&mut w.g, vec![]);
        let at = |t: &str| all.iter().rfind(|(s, _)| s == t).unwrap_or_else(|| panic!("no `{t}`: {all:?}")).1;
        assert!(at("- one").bottom() <= at("+ anas").top() && (at("- one").left() - at("+ anas").left()).abs() < 3.0, "{all:?}");
        assert!(at("main.c").bottom() <= at("src/b.c").top() && at("src/b.c").right() < at("- one").left(), "{all:?}");
        // the answer is lost, and it is not merged twice
        t.state().lose.push("merge".into());
        w.click_last("Merge");
        w.until("main", |g| g.app.as_ref().is_some_and(|a| a.remote.as_ref().is_some_and(|r| r.store.branch().main) && a.source.path.is_some()));
        assert_eq!(t.state().text("main.c").unwrap(), "anas\n");
        w.file("main.c");
        assert_eq!(w.app().source.buf.text, "anas\n");
    }

    #[test]
    fn exactly_what_was_looked_at_is_merged() {
        let t = Team::new("maintainer", &FILES);
        let one = t.state().publish_as("eva", &[("main.c", "evas\n")]);
        let mut w = Window::person("merge-moved", &t, "ana");
        let (hers, main) = (w.branch(one), w.branch(MAIN));
        w.ask(Ask::Merge(hers, main));
        w.wait_for("+ evas");
        t.state().with(one, |s| s.put("src/a.c", b"more\n"));
        // what is typed after that does not slip in, and MPSDE says so
        w.click_last("Merge");
        w.wait_for("Some changes are not merged");
        assert_eq!(t.state().text("main.c").unwrap(), "evas\n");
        assert_eq!(t.state().text("src/a.c").unwrap(), "two\n");
        w.app().message = None;
        w.app().status.clear();
        // a newer version is looked at first
        let (hers, main) = (w.branch(one), w.branch(MAIN));
        w.ask(Ask::Merge(hers, main));
        w.wait_for("+ more");
        t.state().with(one, |s| {
            s.put("src/a.c", b"even more\n");
            s.version(&[]);
        });
        w.click_last("Merge");
        w.wait_for("Somebody changed it since you looked");
        assert_eq!(t.state().text("src/a.c").unwrap(), "two\n");
        w.click_last("Merge");
        w.until("merged", |g| g.app.as_ref().unwrap().status.contains("is merged into main"));
        assert_eq!(t.state().text("src/a.c").unwrap(), "even more\n");
        // again: there is nothing left
        let (hers, main) = (w.branch(one), w.branch(MAIN));
        w.ask(Ask::Merge(hers, main));
        w.wait_for("main has all of this already");
        click(&mut w.g, "Not now");
        let hers = w.branch(one);
        w.ask(Ask::NewPull(hers));
        let Some(Win::NewPull(n)) = &mut w.g.branches.win else { panic!() };
        n.title = "Nothing".into();
        w.wait_for("Open it");
        click(&mut w.g, "Open it");
        w.wait_for("main has everything of");
    }

    #[test]
    fn whoever_may_not_bring_the_project_file_of_main_into_a_branch_is_told_what_helps() {
        let t = Team::new("contributor", &FILES);
        t.state().roles.insert("max".into(), "maintainer".into());
        let one = t.state().publish_as("bob", &[("main.c", "bobs\n")]);
        t.state().put("motor.mpsde", PROJECT.replace("\"Motor\"", "\"Other\"").as_bytes());
        for (who, helps) in [("bob", "or ask a maintainer to merge mpsde-lock/"), ("max", "or merge mpsde-lock/")] {
            let mut w = Window::person(&format!("rule-{who}"), &t, who);
            w.go(one);
            let (own, main) = (w.branch(one), w.branch(MAIN));
            w.ask(Ask::Merge(main, own));
            w.wait_for("only admins may bring that into another branch");
            // what the admin changed can be seen
            w.wait_for("+ name = \"Other\"");
            let all = w.turn();
            assert!(all.iter().any(|s| s.contains(helps) && s.contains("leaves the .mpsde file of main as it is")), "{all:?}");
            w.click_last("Merge");
            w.turn();
        }
        assert_eq!(t.state().with(one, |s| s.text("motor.mpsde")).unwrap().unwrap(), PROJECT);
    }

    #[test]
    fn a_solved_merge_goes_straight_into_the_locked_branch() {
        let t = Team::new("maintainer", &FILES);
        let one = t.state().publish_as("eva", &[("main.c", "evas\n")]);
        t.state().put("main.c", b"mains\n");
        let mut w = Window::person("merge-into", &t, "ana");
        let hers = w.branch(one);
        w.ask(Ask::NewPull(hers));
        let Some(Win::NewPull(n)) = &mut w.g.branches.win else { panic!() };
        n.title = "Hers".into();
        w.wait_for("Open it");
        click(&mut w.g, "Open it");
        w.wait_for("Hers (1)");
        click(&mut w.g, "Solve conflicts");
        w.wait_for("What both branches changed");
        click(&mut w.g, "Close");
        w.change("main.c", "both\n");
        // main went on: the lock stays, and nothing is merged
        t.state().put("src/a.c", b"newer\n");
        let ready = |g: &Gui| matches!(&g.branches.win, Some(Win::Unlock(u)) if u.is_ready());
        click(&mut w.g, "Unlock…");
        w.until("looked", ready);
        click(&mut w.g, "Merge into main");
        w.wait_for("main was changed after you locked it");
        assert_eq!(t.state().text("main.c").unwrap(), "mains\n");
        assert_eq!(t.state().locks.len(), 1);
        t.state().put("src/a.c", b"two\n");
        t.state().lose.push("publish".into());
        click(&mut w.g, "Merge into main");
        w.until("merged", |g| g.app.as_ref().is_some_and(|a| a.remote.is_some() && a.status.contains("is merged into main")));
        assert!(w.here() == "main" && w.g.branches.win.is_none() && !w.g.has_locks());
        let s = t.state();
        assert_eq!((s.text("main.c").unwrap(), s.twigs.len(), s.pulls[0].state), ("both\n".into(), 1, "merged"));
    }

    #[test]
    fn a_branch_that_went_on_is_looked_at_again_before_its_conflicts_are_solved() {
        let t = Team::new("maintainer", &FILES);
        let one = t.state().publish_as("eva", &[("main.c", "evas\n")]);
        t.state().put("main.c", b"mains\n");
        let mut w = Window::person("solve-moved", &t, "ana");
        let (hers, main) = (w.branch(one), w.branch(MAIN));
        w.ask(Ask::Merge(hers, main));
        w.wait_for("Solve conflicts");
        t.state().with(one, |s| {
            s.put("src/a.c", b"more\n");
            s.version(&[]);
        });
        click(&mut w.g, "Solve conflicts");
        w.wait_for("Somebody changed it since you looked");
        assert!(w.app().locked.is_none() && t.state().locks.is_empty());
        click(&mut w.g, "Solve conflicts");
        w.wait_for("What both branches changed");
        assert_eq!(w.on_disk("src/a.c").unwrap(), "more\n");
    }

    #[test]
    fn a_contributor_does_not_merge_a_solved_copy_into_main() {
        let t = Team::new("contributor", &FILES);
        let one = t.state().publish_as("bob", &[("main.c", "bobs\n")]);
        t.state().put("main.c", b"mains\n");
        let mut w = Window::person("merge-may", &t, "bob");
        for (from, into, may) in [(one, MAIN, false), (MAIN, one, true)] {
            let (a, b) = (w.branch(from), w.branch(into));
            w.ask(Ask::Merge(a, b));
            w.wait_for("Solve conflicts");
            click(&mut w.g, "Solve conflicts");
            w.wait_for("What both branches changed");
            // a text may have such marks for good
            w.wait_for("Right as it is");
            click(&mut w.g, "Right as it is");
            click(&mut w.g, "Close");
            click(&mut w.g, "Unlock…");
            w.wait_for("still has the marks of a merge");
            let all = w.turn();
            assert_eq!((all.iter().any(|s| s == "Merge into the branch"), all.iter().any(|s| s == "Merge into main")), (may, false), "{all:?}");
            if may {
                click(&mut w.g, "Merge into the branch");
                w.until("merged", |g| g.app.as_ref().is_some_and(|a| a.status.contains("main is merged into")));
                assert!(t.state().with(one, |s| s.text("main.c")).unwrap().unwrap().contains("<<<<<<<"));
            } else {
                click(&mut w.g, "Delete branch");
                w.wait_for("Delete what you changed?");
                click(&mut w.g, "Delete them");
                w.until("live", |g| g.opening.is_none() && g.app.as_ref().is_some_and(|a| a.remote.as_ref().is_some_and(|r| !r.branches.is_empty())));
            }
        }
    }

    #[test]
    fn a_target_that_went_on_shows_the_conflicts_it_has_now() {
        let t = Team::new("maintainer", &FILES);
        let one = t.state().publish_as("eva", &[("main.c", "evas\n")]);
        let mut w = Window::person("merge-target", &t, "ana");
        let (hers, main) = (w.branch(one), w.branch(MAIN));
        w.ask(Ask::Merge(hers, main));
        w.wait_for("+ evas");
        t.state().put("main.c", b"mains\n");
        w.click_last("Merge");
        w.wait_for("Both branches changed the same places in 1 file.");
        assert!(w.turn().iter().any(|s| s.contains("since you looked")));
        assert_eq!(t.state().text("main.c").unwrap(), "mains\n");
    }

    #[test]
    fn only_an_admin_merges_another_project_file() {
        let t = Team::new("maintainer", &FILES);
        let other = PROJECT.replace("\"Motor\"", "\"Other\"");
        let one = t.state().publish_as("eva", &[("motor.mpsde", &other)]);
        let mut w = Window::person("merge-mpsde", &t, "ana");
        let (hers, main) = (w.branch(one), w.branch(MAIN));
        w.ask(Ask::Merge(hers.clone(), main.clone()));
        w.wait_for("only an admin of the project may merge that");
        w.click_last("Merge");
        w.turn();
        assert_eq!(t.state().text("motor.mpsde").unwrap(), PROJECT);
        // the server's own reason, when the role changed while they looked
        click(&mut w.g, "Not now");
        t.state().roles.insert("ana".into(), "admin".into());
        w.until("admin", |g| g.app.as_ref().unwrap().remote.as_ref().unwrap().store.role() == Role::Admin);
        w.ask(Ask::Merge(hers, main));
        w.wait_for("into main?");
        w.turn();
        t.state().instead.push(("merge".into(), crate::remote::fake::error(403, "mpsde_admin_only", serde_json::json!({}))));
        w.click_last("Merge");
        w.wait_for("It was not merged");
        w.click_last("Merge");
        w.until("merged", |g| g.app.as_ref().unwrap().status.contains("is merged into main"));
        assert_eq!(t.state().text("motor.mpsde").unwrap(), other);
    }

    #[test]
    fn conflicts_are_solved_in_a_locked_copy_and_the_result_merges() {
        let t = Team::new("maintainer", &FILES);
        let one = t.state().publish_as("eva", &[("main.c", "evas\n"), ("data.bin", "\0evas"), ("new.c", "hers\n")]);
        t.state().put("main.c", b"mains\n");
        t.state().put("data.bin", b"\0mains");
        let mut w = Window::person("merge-conflict", &t, "ana");
        let (hers, main) = (w.branch(one), w.branch(MAIN));
        w.ask(Ask::Merge(hers, main));
        w.wait_for("Both branches changed the same places in 2 files");
        click(&mut w.g, "Solve conflicts");
        w.wait_for("What both branches changed");
        assert_eq!((w.on_disk("main.c").unwrap(), w.on_disk("new.c").unwrap()), ("<<<<<<< ours\nmains\n=======\nevas\n>>>>>>> theirs\n".into(), "hers\n".into()));
        // closed and opened again: the conflicts are still to be solved
        click(&mut w.g, "Close");
        w.close();
        w.wait_for("changed files");
        click(&mut w.g, "Motor control");
        w.wait_for("What both branches changed");
        click(&mut w.g, "Close");
        click(&mut w.g, "Unlock…");
        w.wait_for("Some conflicts are not solved yet");
        click(&mut w.g, "Publish branch");
        w.turn();
        assert_eq!(t.state().twigs.len(), 1);
        click(&mut w.g, "Stay locked");
        w.change("main.c", "both\n");
        w.until("one left", |g| g.app.as_ref().unwrap().locked.as_ref().is_some_and(|h| h.undecided(&h.marked()) == 1));
        w.ask(Ask::Conflicts);
        // the last file is the binary one or the text, by path
        let i = w.app().locked.as_ref().unwrap().note.conflicts.iter().position(|c| c.conflict.path == "data.bin").unwrap();
        w.app().locked.as_mut().unwrap().pick(i, Pick::Theirs).unwrap();
        assert_eq!(w.on_disk("data.bin").unwrap(), "\0evas");
        click(&mut w.g, "Close");
        click(&mut w.g, "Unlock…");
        w.wait_for("that has both main and");
        w.wait_for("Publish branch");
        w.until("looked", |g| matches!(&g.branches.win, Some(Win::Unlock(u)) if u.is_ready()));
        click(&mut w.g, "Publish branch");
        w.wait_for("The branch is published");
        click(&mut w.g, "Merge into main");
        w.wait_for("into main?");
        w.click_last("Merge");
        w.until("merged", |g| g.app.as_ref().is_some_and(|a| a.status.contains("is merged into main") || a.remote.as_ref().is_some_and(|r| r.store.branch().main)));
        let s = t.state();
        assert_eq!((s.text("main.c").unwrap(), s.text("data.bin").unwrap(), s.text("new.c").unwrap()), ("both\n".into(), "\0evas".into(), "hers\n".into()));
    }

    #[test]
    fn a_contributor_opens_a_pull_request_and_a_maintainer_merges_it() {
        let t = Team::new("maintainer", &FILES);
        t.state().roles.insert("cora".into(), "contributor".into());
        let one = t.state().publish_as("cora", &[("main.c", "coras\n")]);
        let (mut c, mut m) = (Window::person("pull-c", &t, "cora"), Window::person("pull-m", &t, "ana"));
        c.go(one);
        let b = c.branch(one);
        c.ask(Ask::NewPull(b));
        c.wait_for("Open a pull request");
        click(&mut c.g, "Open it");
        c.turn();
        assert!(t.state().pulls.is_empty(), "it needs a title");
        let Some(Win::NewPull(n)) = &mut c.g.branches.win else { panic!() };
        (n.title, n.description) = ("Faster start".into(), "It waits less.\nPlease look at main.c".into());
        t.state().lose.push("pulls".into());
        click(&mut c.g, "Open it");
        c.wait_for("Faster start (1)");
        assert_eq!(t.state().pulls.len(), 1);
        // the contributor closes it or waits, but does not merge
        let all = c.turn();
        assert!(all.iter().any(|s| s == "Close the request") && !all.iter().any(|s| s == "Merge") && all.iter().any(|s| s.contains("Maintainers and admins merge it")), "{all:?}");
        // the maintainer heard of it
        m.until("heard of", |g| g.app.as_ref().unwrap().remote.as_ref().unwrap().pulls.len() == 1);
        m.ask(Ask::Pulls(true));
        m.wait_for("Pull requests");
        click(&mut m.g, "Faster start");
        m.wait_for("+ coras");
        assert!(m.turn().iter().any(|s| s.contains("It waits less.")));
        m.click_last("Merge");
        m.until("merged", |g| g.app.as_ref().unwrap().status.contains("is merged into main"));
        assert_eq!(t.state().text("main.c").unwrap(), "coras\n");
        assert_eq!(t.state().pulls[0].state, "merged");
        m.until("none open", |g| g.app.as_ref().unwrap().remote.as_ref().unwrap().pulls.is_empty());
        // looked at now, it only tells
        c.ask(Ask::Pulls(false));
        c.wait_for("merged");
        click(&mut c.g, "Faster start");
        c.wait_for("It waits less.");
        let all = c.turn();
        assert!(!all.iter().any(|s| s == "Close the request" || s == "Merge"));
    }

    #[test]
    fn a_request_is_closed_by_its_author_or_a_maintainer() {
        let t = Team::new("contributor", &FILES);
        let one = t.state().publish_as("eva", &[("main.c", "evas\n")]);
        let mut e = Window::person("close-e", &t, "eva");
        let b = e.branch(one);
        e.ask(Ask::NewPull(b));
        let Some(Win::NewPull(n)) = &mut e.g.branches.win else { panic!() };
        n.title = "Mine".into();
        e.wait_for("Open it");
        click(&mut e.g, "Open it");
        e.wait_for("Mine (1)");
        let mut w = Window::person("close-w", &t, "bob");
        w.ask(Ask::Pull(1));
        w.wait_for("Mine (1)");
        assert!(!w.turn().iter().any(|s| s == "Close the request"));
        click(&mut e.g, "Close the request");
        e.wait_for("closed");
        assert_eq!(t.state().pulls[0].state, "closed");
        assert_eq!(t.state().twigs.len(), 1);
    }

    #[test]
    fn main_goes_into_a_branch_and_locks_of_other_pcs_can_be_forgotten() {
        let t = Team::new("contributor", &FILES);
        let one = t.state().publish_as("bob", &[("main.c", "bobs\n")]);
        t.state().put("src/a.c", b"newer\n");
        let mut w = Window::person("merge-main", &t, "bob");
        w.go(one);
        w.file("src/a.c");
        let (own, main) = (w.branch(one), w.branch(MAIN));
        w.ask(Ask::Merge(main, own));
        w.wait_for("+ newer");
        w.click_last("Merge");
        w.until("there", |g| g.app.as_ref().unwrap().source.buf.text == "newer\n");
        assert_eq!(w.here(), t.state().twigs[0].name);
        // a lock whose answer was lost, or of another PC
        let (c, at) = (Client::new(&t.server_of("bob")), w.app().remote.as_ref().unwrap().store.place());
        c.lock(&at, &Uuid::random(), None).unwrap();
        w.ask(Ask::Locks);
        w.wait_for("On another PC");
        click(&mut w.g, "Forget");
        w.wait_for("Forget for good");
        click(&mut w.g, "Forget for good");
        w.wait_for("You have none in this project");
        assert!(t.state().locks.is_empty());
    }

    #[test]
    fn a_merge_into_the_open_branch_keeps_what_is_being_typed() {
        let t = Team::new("maintainer", &[("motor.mpsde", PROJECT), ("main.c", "one\ntwo\nthree\n")]);
        let one = t.state().publish_as("eva", &[("main.c", "one\ntwo\nevas\n")]);
        let (mut a, mut b) = (Window::person("under-a", &t, "ana"), Window::person("under-b", &t, "bob"));
        t.state().roles.insert("bob".into(), "maintainer".into());
        b.file("main.c");
        let (hers, main) = (a.branch(one), a.branch(MAIN));
        a.ask(Ask::Merge(hers, main));
        a.wait_for("+ evas");
        // typed, and the merge comes before it is sent
        b.write("bobs one\ntwo\nthree\n");
        a.click_last("Merge");
        a.until("merged or looked at again", |g| g.app.as_ref().unwrap().status.contains("is merged into main") || matches!(&g.branches.win, Some(Win::Merge(l)) if l.again));
        b.until("both", |g| g.app.as_ref().unwrap().source.buf.text == "bobs one\ntwo\nevas\n");
        b.until("sent", |g| g.app.as_ref().unwrap().remote.as_ref().unwrap().typing.live.unsent() == (0, 0));
        assert_eq!(t.state().text("main.c").unwrap(), "bobs one\ntwo\nevas\n");
    }

    #[test]
    fn a_locked_copy_outlives_a_deleted_branch_and_another_role() {
        let t = Team::new("maintainer", &FILES);
        let one = t.state().publish_as("ana", &[("main.c", "branch\n")]);
        let mut w = Window::person("outlives", &t, "ana");
        w.go(one);
        w.lock();
        w.change("main.c", "locked\n");
        t.state().roles.insert("ana".into(), "contributor".into());
        let c = Client::new(&t.server_of("ana"));
        c.delete_branch(&Place { project: Uuid::try_from(crate::remote::team::uuid(900)).unwrap(), branch: Uuid::try_from(crate::remote::team::uuid(one)).unwrap() }).unwrap();
        assert_eq!(w.on_disk("main.c").unwrap(), "locked\n");
        click(&mut w.g, "Unlock…");
        w.until("looked", |g| matches!(&g.branches.win, Some(Win::Unlock(u)) if u.is_ready()));
        click(&mut w.g, "Publish branch");
        w.wait_for("The branch is published");
        // what a contributor is offered, once the server told the role
        w.until("contributor", |g| g.app.as_ref().unwrap().remote.as_ref().unwrap().store.role() == Role::Contributor);
        let all = w.turn();
        assert!(all.iter().any(|s| s == "Open pull request") && !all.iter().any(|s| s == "Merge into main"), "{all:?}");
        w.file("main.c");
        assert_eq!(w.app().source.buf.text, "locked\n");
    }
}
