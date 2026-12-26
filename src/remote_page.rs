// The start page's list of remote projects, and the question about a certificate nobody vouches for.

use crate::egui::{self, Frame, Margin, RichText, Ui, vec2};
use crate::gui::{Gui, start_note, start_row};
use crate::icons::Icon;
use crate::remote::api::Me;
use crate::remote::client::Trouble;
use crate::remote::servers::{Fingerprint, Server};
use crate::theme;
use crate::widgets::{self, Btn};

// What was pressed in the list.
enum Act {
    Settings,
    Again(Server),
    Certificate(Server, Fingerprint),
}

impl Gui {
    pub fn remote_list(&mut self, ui: &mut Ui) {
        self.servers.refresh();
        self.looks.follow(&self.ctx, &self.servers.list);
        if let Some(e) = &self.servers.error {
            start_note(ui, e);
        } else if self.servers.list.is_empty() {
            start_note(ui, "Projects on a server your team runs. No server is added yet.");
        }
        let mut act = None;
        for (i, s) in self.servers.list.iter().enumerate() {
            let look = self.looks.of(s);
            let (mut show, mut again) = (false, false);
            ui.push_id(i, |ui| {
                widgets::bar(
                    ui,
                    34.0,
                    (12.0, 12.0),
                    |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        let r = ui.add(egui::Label::new(RichText::new(s.address.to_string()).font(theme::mono(12.0)).color(theme::c().tx2)).truncate().sense(egui::Sense::click()));
                        show = r.on_hover_text("Show it in Settings").on_hover_cursor(egui::CursorIcon::PointingHand).clicked();
                        if let Some(Ok(me)) = look.and_then(|l| l.said.as_ref()) {
                            ui.add(egui::Label::new(widgets::faint(&me.person.display_name)).truncate()).on_hover_text(format!("Signed in as {}", me.person.username));
                        }
                    },
                    |ui| {
                        let busy = look.is_some_and(|l| l.busy());
                        again = Btn::icon_only(Icon::Rescan, "Ask the server again").quiet().busy(busy).enabled(!busy).show(ui).on_hover_text("Ask the server again").clicked();
                    },
                );
                match look.and_then(|l| l.said.as_ref()) {
                    None => start_note(ui, "Asking the server…"),
                    Some(Err(e)) => {
                        start_note(ui, &e.to_string());
                        if let Trouble::NewCertificate(f) = e {
                            confirm_button(ui, s, f, &mut act);
                        }
                    }
                    Some(Ok(me)) if me.projects.is_empty() => start_note(ui, "You have no role in a project there yet. Ask who runs the server."),
                    Some(Ok(me)) => {
                        for p in &me.projects {
                            start_row(ui, &p.name, p.role.name(), "");
                        }
                    }
                }
                ui.add_space(8.0);
            });
            if show {
                act = Some(Act::Settings);
            } else if again {
                act = Some(Act::Again(s.clone()));
            }
        }
        self.remote_act(act);
    }

    fn remote_act(&mut self, act: Option<Act>) {
        match act {
            None => {}
            Some(Act::Settings) => {
                self.page.open = true;
                self.page.tab = crate::settings_page::Tab::Servers;
            }
            Some(Act::Again(s)) => self.looks.ask(&self.ctx, &s),
            Some(Act::Certificate(s, f)) => self.certificate = Some((s, f)),
        }
    }

    // In Settings, below a server: did it answer, and as whom?
    pub fn server_state(&mut self, ui: &mut Ui, s: &Server) {
        let mut act = None;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let look = self.looks.of(s);
            let busy = look.is_some_and(|l| l.busy());
            if Btn::new("Check").small().line().busy(busy).enabled(!busy).show(ui).on_hover_text("Connect, and ask which projects this PAT opens").clicked() {
                act = Some(Act::Again(s.clone()));
            }
            match look.and_then(|l| l.said.as_ref()) {
                None => {
                    ui.label(widgets::small("Asking the server…"));
                }
                Some(Ok(me)) => {
                    ui.add(egui::Label::new(widgets::small(works(me))).wrap());
                }
                Some(Err(e)) => {
                    if let Trouble::NewCertificate(f) = e {
                        confirm_button(ui, s, f, &mut act);
                    }
                    ui.add(egui::Label::new(RichText::new(e.to_string()).font(theme::ui(12.0)).color(theme::c().err)).wrap());
                }
            }
        });
        self.remote_act(act);
    }

    // Shown once for a certificate the server made itself. From then on only this one is accepted.
    pub fn certificate_window(&mut self, ui: &mut Ui) {
        let Some((s, f)) = self.certificate.clone() else { return };
        let c = theme::c();
        let (mut yes, mut no) = (false, false);
        egui::Modal::new(egui::Id::unique("certificate")).frame(Frame::new().fill(c.panel).stroke(egui::Stroke::new(1.0, c.line2)).corner_radius(10.0).shadow(ui.visuals().window_shadow).inner_margin(Margin::same(24))).show(ui.ctx(), |ui| {
            ui.set_width(560.0);
            ui.spacing_mut().item_spacing.y = 0.0;
            ui.label(RichText::new(format!("Is this the certificate of {}?", s.address)).font(theme::semibold(15.0)));
            ui.add_space(10.0);
            ui.add(egui::Label::new(RichText::new("The server made its certificate itself, so nobody else vouches for it. Compare this SHA-256 fingerprint with the one that who runs the server gives you. Your PAT has not been sent yet.").color(c.tx2)).wrap());
            ui.add_space(14.0);
            // in two lines, so that it can be compared
            let text = f.to_string();
            for half in [&text[..47], &text[48..]] {
                ui.label(RichText::new(half).font(theme::mono(14.0)).color(c.tx));
                ui.add_space(4.0);
            }
            ui.add_space(12.0);
            ui.add(egui::Label::new(RichText::new("MPSDE remembers it. If the server shows another one later, MPSDE does not connect.").color(c.tx2)).wrap());
            ui.add_space(18.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing = vec2(8.0, 0.0);
                yes = Btn::new("It is the same").ink().show(ui).clicked();
                no = Btn::new("Cancel").line().show(ui).clicked();
            });
        });
        if yes {
            // what the list has now: its other fields may have changed meanwhile
            let new = Server { fingerprint: Some(f), ..s.clone() };
            if let Err(e) = self.servers.put(Some(&s), new) {
                self.error = Some(e);
            }
        }
        if yes || no || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.certificate = None;
        }
    }
}

fn confirm_button(ui: &mut Ui, s: &Server, f: &Fingerprint, act: &mut Option<Act>) {
    ui.horizontal(|ui| {
        ui.add_space(12.0);
        if Btn::new("Look at the certificate…").small().line().show(ui).clicked() {
            *act = Some(Act::Certificate(s.clone(), f.clone()));
        }
    });
}

fn works(me: &Me) -> String {
    let n = me.projects.len();
    format!("It works. Signed in as {}, with {n} project{}.", me.person.display_name, if n == 1 { "" } else { "s" })
}
