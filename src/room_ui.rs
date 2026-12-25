//! Sidebar sections for invites and direct messages, the room right-click menu, and the
//! create / join / new message / invite / leave dialogs.

use eframe::egui::{Align, Align2, Layout};

use super::*;
use crate::rooms::{NewRoom, NewRoomKind, UserHit};

#[derive(Debug, Clone)]
pub(super) enum RoomDialog {
    Create(NewRoom),
    Join(String),
    NewDm(String),
    Invite { room: OwnedRoomId, name: String, input: String },
    Leave { room: OwnedRoomId, name: String },
    Share { room: OwnedRoomId, name: String },
}

#[derive(Default)]
pub(super) struct RoomUi {
    pub dialog: Option<RoomDialog>,
    pub busy: bool,
    pub result: Option<Result<String, String>>,
    hits: Vec<UserHit>,
    hits_for: String,
    /// Search term waiting for the typing to settle, and when it last changed.
    pending: Option<(String, f64)>,
    pub link: Option<Result<crate::rooms::LinkInfo, String>>,
    /// Invite cards for room links in messages (None while loading).
    pub invites: HashMap<String, Option<Result<crate::rooms::InvitePreview, String>>>,
}

impl RoomUi {
    pub fn open(&mut self, d: RoomDialog) {
        let invites = std::mem::take(&mut self.invites);
        *self = RoomUi { dialog: Some(d), invites, ..Default::default() };
    }

    pub fn on_search(&mut self, term: String, hits: Vec<UserHit>) {
        self.hits_for = term;
        self.hits = hits;
    }

    pub fn on_done(&mut self, r: Result<String, String>) {
        self.busy = false;
        // Create/join/DM move to the new room, so their dialog can close; invites stay open
        // so several people can be invited in a row.
        let keep = matches!(self.dialog, Some(RoomDialog::Invite { .. })) || r.is_err();
        if keep {
            if let (Ok(_), Some(RoomDialog::Invite { input, .. })) = (&r, self.dialog.as_mut()) {
                input.clear();
            }
            self.result = Some(r);
        } else {
            self.dialog = None;
        }
    }
}

/// Section heading with an optional "+" on the right. Returns true when the "+" is clicked.
pub(super) fn section_header(ui: &mut egui::Ui, label: &str, plus: Option<&str>) -> bool {
    section_header_resp(ui, label, plus).is_some_and(|r| r.clicked())
}

/// Like [`section_header`], returning the "+" button's response (to hang a menu on).
pub(super) fn section_header_resp(ui: &mut egui::Ui, label: &str, plus: Option<&str>) -> Option<egui::Response> {
    let mut out = None;
    egui::Frame::new().inner_margin(Margin { left: 16, right: 10, top: 4, bottom: 4 }).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.set_min_height(20.0);
            theme::section_label(ui, label);
            if let Some(tip) = plus {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    out = Some(theme::icon_button_sized(ui, Icon::Plus, tip, false, false, 20.0));
                });
            }
        });
    });
    out
}

impl App {
    pub(super) fn room_modal_open(&self) -> bool {
        self.room_ui.dialog.is_some()
    }

    /// Pending invites, with accept / decline on each row.
    pub(super) fn invite_rows(&mut self, ui: &mut egui::Ui, invites: &[RoomEntry]) {
        if invites.is_empty() {
            return;
        }
        section_header(ui, "Invites", None);
        for r in invites {
            egui::Frame::new().inner_margin(Margin { left: 12, right: 10, top: 2, bottom: 2 }).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.set_min_height(36.0);
                    theme::avatar(ui, r.id.as_str(), &r.name, 26.0, false);
                    let w = ui.available_width() - 66.0;
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        theme::label_fit(ui, RichText::new(&r.name).strong().color(pal().text_strong), w);
                        let from = match r.invite.as_deref() {
                            Some(n) if !n.is_empty() => format!("Invited by {n}"),
                            _ => "Invitation".to_owned(),
                        };
                        theme::label_fit(ui, RichText::new(from).small().color(pal().text_muted), w);
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if theme::icon_button_sized(ui, Icon::Close, "Decline", false, false, 26.0).clicked() {
                            self.send(Cmd::AnswerInvite { room: r.id.clone(), accept: false });
                        }
                        if theme::icon_button_sized(ui, Icon::Check, "Accept", false, false, 26.0).clicked() {
                            self.send(Cmd::AnswerInvite { room: r.id.clone(), accept: true });
                        }
                    });
                });
            });
        }
        ui.add_space(12.0);
    }

    /// Right-click menu for a room row.
    pub(super) fn room_menu(&mut self, resp: &egui::Response, r: &RoomEntry) {
        resp.context_menu(|ui| {
            ui.set_min_width(180.0);
            if !r.dm && ui.button("Invite people…").clicked() {
                self.room_ui.open(RoomDialog::Invite { room: r.id.clone(), name: r.name.clone(), input: String::new() });
                ui.close();
            }
            if !r.dm && ui.button("Share invite link…").clicked() {
                self.open_share(&r.id, &r.name);
                ui.close();
            }
            if r.unread > 0 && ui.button("Mark as read").clicked() {
                self.send(Cmd::MarkRead { room: r.id.clone(), public: self.prefs.public_receipts });
                ui.close();
            }
            ui.separator();
            let label = if r.dm { "Close conversation" } else { "Leave room" };
            if ui.button(RichText::new(label).color(pal().red)).clicked() {
                self.room_ui.open(RoomDialog::Leave { room: r.id.clone(), name: r.name.clone() });
                ui.close();
            }
        });
    }

    pub(super) fn open_share(&mut self, room: &OwnedRoomId, name: &str) {
        self.room_ui.open(RoomDialog::Share { room: room.clone(), name: name.to_owned() });
        self.send(Cmd::LinkInfo(room.clone()));
    }

    /// Right-click menu for a space in the rail.
    pub(super) fn space_menu(&mut self, resp: &egui::Response, space: &RoomEntry) {
        resp.context_menu(|ui| {
            ui.set_min_width(190.0);
            if ui.button("Share invite link…").clicked() {
                self.open_share(&space.id, &space.name);
                ui.close();
            }
            if ui.button("Invite people…").clicked() {
                self.room_ui.open(RoomDialog::Invite { room: space.id.clone(), name: space.name.clone(), input: String::new() });
                ui.close();
            }
            if ui.button("Create a room here…").clicked() {
                self.room_ui.open(RoomDialog::Create(crate::rooms::NewRoom { space: Some(space.id.clone()), ..Default::default() }));
                ui.close();
            }
            ui.separator();
            if ui.button(RichText::new("Leave space").color(pal().red)).clicked() {
                self.room_ui.open(RoomDialog::Leave { room: space.id.clone(), name: space.name.clone() });
                ui.close();
            }
        });
    }

    /// Room links clicked in messages open here: the room if you're in it, else the join dialog.
    pub(super) fn handle_room_link(&mut self) {
        let Some(link) = crate::markdown::take_room_link() else { return };
        let known = crate::rooms::parse_room_link(&link).ok().and_then(|(id, _)| {
            let s = id.to_string();
            self.rooms.iter().find(|r| r.invite.is_none() && (r.id.as_str() == s)).map(|r| r.id.clone())
        });
        let joined = known.or_else(|| match self.room_ui.invites.get(&link) {
            Some(Some(Ok(p))) if p.joined => Some(p.room.clone()),
            _ => None,
        });
        match joined {
            Some(id) => {
                self.selected = Some(id.clone());
                if !self.visible_rooms().iter().any(|r| r.id == id) {
                    self.space_filter = None;
                }
                self.send(Cmd::OpenRoom(id));
            }
            None => self.room_ui.open(RoomDialog::Join(link)),
        }
    }

    /// Discord-style card under a message that links a room or space.
    pub(super) fn invite_card(&mut self, ui: &mut egui::Ui, link: &str) {
        let state = match self.room_ui.invites.get(link) {
            None => {
                self.room_ui.invites.insert(link.to_owned(), None);
                self.send(Cmd::InvitePreview(link.to_owned()));
                return;
            }
            Some(s) => s.clone(),
        };
        let Some(Ok(p)) = state else { return };
        ui.add_space(4.0);
        egui::Frame::new()
            .fill(pal().sidebar)
            .stroke(Stroke::new(1.0, pal().selected))
            .corner_radius(8)
            .inner_margin(Margin::same(12))
            .show(ui, |ui| {
                ui.set_width(380.0_f32.min(ui.available_width()));
                theme::section_label(ui, if p.is_space { "You're invited to a space" } else { "You're invited to a room" });
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    theme::avatar(ui, p.room.as_str(), &p.name, 40.0, false);
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 1.0;
                        let w = ui.available_width() - 80.0;
                        theme::label_fit(ui, RichText::new(&p.name).strong().size(15.0).color(pal().text_strong), w);
                        let members = if p.members == 1 { "1 member".to_owned() } else { format!("{} members", p.members) };
                        ui.label(RichText::new(members).small().color(pal().text_muted));
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if p.joined {
                            if ui.button("Open").clicked() {
                                crate::markdown::click_room_link(link);
                            }
                        } else if theme::pill(ui, "Join", pal().accent_strong).clicked() {
                            self.room_ui.busy = true;
                            self.send(Cmd::JoinRoom(link.to_owned()));
                            self.room_ui.invites.remove(link);
                        }
                    });
                });
                if let Some(t) = p.topic.as_deref().filter(|t| !t.is_empty()) {
                    ui.add_space(4.0);
                    ui.add(egui::Label::new(RichText::new(t).small().color(pal().text_muted)).wrap());
                }
            });
    }

    pub(super) fn room_dialogs(&mut self, ctx: &egui::Context) {
        let Some(dialog) = self.room_ui.dialog.clone() else { return };
        let title = match &dialog {
            RoomDialog::Create(_) => "Create a room".to_owned(),
            RoomDialog::Join(_) => "Join a room".to_owned(),
            RoomDialog::NewDm(_) => "New message".to_owned(),
            RoomDialog::Invite { name, .. } => format!("Invite people to {name}"),
            RoomDialog::Leave { name, .. } => format!("Leave {name}?"),
            RoomDialog::Share { name, .. } => format!("Invite link for {name}"),
        };
        let mut open = true;
        let mut next = dialog.clone();
        let mut submit = false;
        let mut close = false;
        egui::Window::new(RichText::new(title).strong().size(16.0))
            .id(egui::Id::unique("room-dialog"))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .pivot(Align2::CENTER_CENTER)
            .default_pos(ctx.content_rect().center())
            .constrain(true)
            .movable(true)
            .fixed_size(Vec2::new(420.0, 0.0))
            .frame(egui::Frame::window(&ctx.global_style()).inner_margin(Margin::same(20)))
            .show(ctx, |ui| {
                let enter = ui.input(|i| i.key_pressed(egui::Key::Enter));
                match &mut next {
                    RoomDialog::Create(spec) => {
                        field_label(ui, "Name");
                        let r = ui.add(text_field(&mut spec.name, "e.g. movie night"));
                        if spec.name.is_empty() && !r.has_focus() && self.room_ui.result.is_none() {
                            r.request_focus();
                        }
                        ui.add_space(8.0);
                        field_label(ui, "Topic (optional)");
                        ui.add(text_field(&mut spec.topic, "What's it for?"));
                        ui.add_space(10.0);
                        field_label(ui, "Type");
                        ui.horizontal(|ui| {
                            for (k, icon, label) in [(NewRoomKind::Text, Icon::Hash, "Text"), (NewRoomKind::Voice, Icon::Speaker, "Voice & video")] {
                                let sel = spec.kind == k;
                                let b = egui::Button::new(RichText::new(format!("{}  {label}", icon.glyph())).color(if sel { pal().text_strong } else { pal().text_muted }))
                                    .selected(sel)
                                    .min_size(Vec2::new(0.0, 30.0));
                                if ui.add(b).clicked() {
                                    spec.kind = k;
                                }
                            }
                        });
                        ui.add_space(10.0);
                        ui.checkbox(&mut spec.public, "Public: anyone can find and join it");
                        ui.label(
                            RichText::new(if spec.public {
                                "Public rooms aren't end-to-end encrypted."
                            } else {
                                "Invite only and end-to-end encrypted."
                            })
                            .small()
                            .color(pal().text_faint),
                        );
                        if let Some(space) = spec.space.as_ref().and_then(|s| self.room(s)) {
                            ui.add_space(6.0);
                            ui.label(RichText::new(format!("It will be added to {}.", space.name)).small().color(pal().text_muted));
                        }
                        submit = enter && !spec.name.trim().is_empty();
                    }
                    RoomDialog::Join(addr) => {
                        field_label(ui, "Room address or link");
                        let r = ui.add(text_field(addr, "#room:server or https://matrix.to/#/…"));
                        if addr.is_empty() && self.room_ui.result.is_none() {
                            r.request_focus();
                        }
                        submit = enter && !addr.trim().is_empty();
                    }
                    RoomDialog::NewDm(input) => {
                        field_label(ui, "To");
                        submit = self.user_picker(ui, input) || (enter && !input.trim().is_empty());
                    }
                    RoomDialog::Invite { input, .. } => {
                        field_label(ui, "Who");
                        submit = self.user_picker(ui, input) || (enter && !input.trim().is_empty());
                    }
                    RoomDialog::Leave { .. } => {
                        ui.label(RichText::new("You'll need a new invite to come back if the room is private.").color(pal().text_muted));
                        submit = enter;
                    }
                    RoomDialog::Share { room, .. } => match self.room_ui.link.clone() {
                        None => {
                            ui.spinner();
                        }
                        Some(Err(e)) => {
                            ui.label(RichText::new(e).color(pal().red));
                        }
                        Some(Ok(info)) => {
                            field_label(ui, "Link");
                            ui.horizontal(|ui| {
                                let mut l = info.link.clone();
                                ui.add(egui::TextEdit::singleline(&mut l).desired_width(ui.available_width() - 70.0).min_size(Vec2::new(0.0, 30.0)).align(egui::Align2::LEFT_CENTER));
                                if theme::pill(ui, "Copy", pal().accent_strong).clicked() {
                                    ui.ctx().copy_text(info.link.clone());
                                    self.room_ui.result = Some(Ok("Copied".into()));
                                }
                            });
                            ui.add_space(10.0);
                            let mut open_now = info.open;
                            let what = if info.is_space { "space" } else { "room" };
                            let r = ui.add_enabled(info.can_change && !self.room_ui.busy, egui::Checkbox::new(&mut open_now, "Anyone with the link can join"));
                            if r.changed() {
                                self.room_ui.busy = true;
                                self.room_ui.link = None;
                                self.send(Cmd::SetLinkOpen { room: room.clone(), open: open_now });
                            }
                            let note = match (info.open, info.can_change, info.is_space) {
                                (true, _, true) => "Anyone with the link can join the space, and members can join its rooms.".to_owned(),
                                (true, _, false) => "Anyone with the link can join. It isn't listed in your server's public directory.".to_owned(),
                                (false, true, _) => format!("Right now only people you invite can join; the link works for them. Turn this on to let anyone with it join the {what}."),
                                (false, false, _) => format!("Only invited people can join this {what}. Ask an admin to open it, or invite people directly."),
                            };
                            ui.label(RichText::new(note).small().color(pal().text_faint));
                        }
                    },
                }
                if let Some(r) = &self.room_ui.result {
                    ui.add_space(8.0);
                    match r {
                        Ok(t) => ui.label(RichText::new(t).color(pal().green)),
                        Err(e) => ui.label(RichText::new(e).color(pal().red)),
                    };
                }
                ui.add_space(14.0);
                ui.horizontal(|ui| {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let (label, color) = match &next {
                            RoomDialog::Create(_) => ("Create", pal().accent_strong),
                            RoomDialog::Join(_) => ("Join", pal().accent_strong),
                            RoomDialog::NewDm(_) => ("Message", pal().accent_strong),
                            RoomDialog::Invite { .. } => ("Invite", pal().accent_strong),
                            RoomDialog::Leave { .. } => ("Leave", pal().red),
                            RoomDialog::Share { .. } => ("Done", pal().accent_strong),
                        };
                        if self.room_ui.busy {
                            ui.spinner();
                        } else if theme::pill(ui, label, color).clicked() {
                            submit = true;
                        }
                        if !matches!(next, RoomDialog::Share { .. }) && ui.button("Cancel").clicked() {
                            close = true;
                        }
                    });
                });
            });
        if !open || close {
            self.room_ui.dialog = None;
            return;
        }
        if submit && !self.room_ui.busy {
            self.room_ui.result = None;
            self.room_ui.busy = true;
            match next.clone() {
                RoomDialog::Create(spec) => self.send(Cmd::CreateRoom(spec)),
                RoomDialog::Join(a) => self.send(Cmd::JoinRoom(a)),
                RoomDialog::NewDm(u) => self.send(Cmd::StartDm(u)),
                RoomDialog::Invite { room, input, .. } => self.send(Cmd::Invite { room, user: input }),
                RoomDialog::Share { .. } => {
                    self.room_ui.dialog = None;
                    self.room_ui.busy = false;
                    return;
                }
                RoomDialog::Leave { room, .. } => {
                    if self.selected.as_ref() == Some(&room) {
                        self.selected = None;
                    }
                    self.send(Cmd::LeaveRoom(room));
                    self.room_ui.dialog = None;
                    self.room_ui.busy = false;
                    return;
                }
            }
        }
        if let Some(d) = self.room_ui.dialog.as_mut() {
            *d = next;
        }
    }

    /// Matrix ID field with live search of the server's user directory. Returns true when a
    /// result was picked.
    fn user_picker(&mut self, ui: &mut egui::Ui, input: &mut String) -> bool {
        let r = ui.add(text_field(input, "@name:server, or search by name"));
        if input.is_empty() && self.room_ui.result.is_none() && !r.has_focus() {
            r.request_focus();
        }
        let now = ui.input(|i| i.time);
        if r.changed() {
            self.room_ui.pending = Some((input.trim().to_owned(), now));
        }
        if let Some((term, t)) = self.room_ui.pending.clone() {
            if now - t > 0.35 {
                self.room_ui.pending = None;
                if term.chars().count() >= 2 && term != self.room_ui.hits_for {
                    self.send(Cmd::SearchUsers(term));
                }
            } else {
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(120));
            }
        }
        let mut picked = false;
        if !input.trim().is_empty() && self.room_ui.hits_for == input.trim() && !self.room_ui.hits.is_empty() {
            ui.add_space(6.0);
            let hits = self.room_ui.hits.clone();
            for h in hits {
                let (rect, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 38.0), Sense::click());
                if resp.hovered() {
                    ui.painter().rect_filled(rect, CornerRadius::same(4), pal().hover);
                }
                theme::paint_avatar(ui, rect.left_center() + Vec2::new(20.0, 0.0), &h.user_id, &h.name, 26.0, false);
                let p = ui.painter();
                p.text(rect.left_center() + Vec2::new(42.0, -8.0), Align2::LEFT_CENTER, &h.name, egui::FontId::proportional(14.0), pal().text_strong);
                p.text(rect.left_center() + Vec2::new(42.0, 9.0), Align2::LEFT_CENTER, &h.user_id, egui::FontId::proportional(11.5), pal().text_muted);
                if resp.clicked() {
                    *input = h.user_id.clone();
                    picked = true;
                }
            }
        }
        picked
    }
}

fn field_label(ui: &mut egui::Ui, text: &str) {
    theme::section_label(ui, text);
    ui.add_space(2.0);
}

fn text_field<'a>(s: &'a mut String, hint: &'a str) -> egui::TextEdit<'a> {
    egui::TextEdit::singleline(s)
        .hint_text(hint)
        .desired_width(f32::INFINITY)
        .min_size(Vec2::new(0.0, 32.0))
        .align(egui::Align2::LEFT_CENTER)
        .margin(Margin::symmetric(10, 0))
}
