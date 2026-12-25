//! egui front end. All Matrix work happens in the backend; the UI only sends `Cmd`s and renders
//! the state built from `Ev`s.

use std::collections::{HashMap, HashSet};

use eframe::egui::{self, Color32, RichText};
use matrix_sdk::ruma::OwnedRoomId;
use tokio::sync::mpsc::UnboundedSender;

use crate::types::{CallPhase, CallUi, Cmd, Ev, Msg, MsgKind, RoomEntry, RoomKind};

pub const DEFAULT_HOMESERVER: &str = "talk.kavahn.com";

#[derive(Default)]
struct Timeline {
    msgs: Vec<Msg>,
    seen: HashSet<String>,
    has_more: bool,
    loading_older: bool,
}

pub struct App {
    cmd: UnboundedSender<Cmd>,
    ev: std::sync::mpsc::Receiver<Ev>,

    // login form
    need_login: bool,
    login_hs: String,
    login_user: String,
    login_pw: String,
    login_error: Option<String>,
    logging_in: bool,

    // session
    me: Option<(String, String)>,
    verified: Option<bool>,
    recovery_key: String,
    show_security: bool,
    status: String,
    errors: Vec<String>,

    rooms: Vec<RoomEntry>,
    selected: Option<OwnedRoomId>,
    timelines: HashMap<OwnedRoomId, Timeline>,
    composer: String,

    call: CallUi,
}

impl App {
    pub fn new(_cc: &eframe::CreationContext, cmd: UnboundedSender<Cmd>, ev: std::sync::mpsc::Receiver<Ev>, _media: std::sync::Arc<crate::media::Media>) -> Self {
        Self {
            cmd,
            ev,
            need_login: false,
            login_hs: DEFAULT_HOMESERVER.into(),
            login_user: String::new(),
            login_pw: String::new(),
            login_error: None,
            logging_in: false,
            me: None,
            verified: None,
            recovery_key: String::new(),
            show_security: false,
            status: "Starting…".into(),
            errors: Vec::new(),
            rooms: Vec::new(),
            selected: None,
            timelines: HashMap::new(),
            composer: String::new(),
            call: CallUi::default(),
        }
    }

    fn send(&self, c: Cmd) {
        let _ = self.cmd.send(c);
    }

    fn handle(&mut self, ev: Ev) {
        match ev {
            Ev::Status(s) => self.status = s,
            Ev::Error(e) => {
                self.errors.push(e);
                if self.errors.len() > 5 {
                    self.errors.remove(0);
                }
            }
            Ev::NeedLogin { error } => {
                self.need_login = true;
                self.logging_in = false;
                self.login_error = error;
                self.me = None;
                self.rooms.clear();
                self.timelines.clear();
                self.selected = None;
                self.status = "Not logged in".into();
            }
            Ev::LoggedIn { user_id, device_id } => {
                self.need_login = false;
                self.logging_in = false;
                self.login_pw.clear();
                self.me = Some((user_id, device_id));
            }
            Ev::Verified(v) => self.verified = Some(v),
            Ev::Rooms(r) => self.rooms = r,
            Ev::History { room, msgs, older, has_more } => {
                let tl = self.timelines.entry(room).or_default();
                let fresh: Vec<Msg> = msgs
                    .into_iter()
                    .filter(|m| m.event_id.as_ref().is_none_or(|id| tl.seen.insert(id.clone())))
                    .collect();
                if older {
                    tl.msgs.splice(0..0, fresh);
                } else {
                    // First page: live events may have arrived meanwhile; merge by timestamp.
                    tl.msgs.extend(fresh);
                    tl.msgs.sort_by_key(|m| m.ts_ms);
                }
                tl.has_more = has_more;
                tl.loading_older = false;
            }
            Ev::NewMsg { room, msg } => {
                let tl = self.timelines.entry(room).or_default();
                if let Some(id) = &msg.event_id {
                    if !tl.seen.insert(id.clone()) {
                        // Already shown; replace (e.g. a late decryption of a UTD).
                        if let Some(old) = tl.msgs.iter_mut().find(|m| m.event_id.as_ref() == Some(id)) {
                            if old.kind == MsgKind::Utd {
                                *old = msg;
                            }
                        }
                        return;
                    }
                }
                tl.msgs.push(msg);
            }
            Ev::Call(c) => self.call = c,
        }
    }

    fn login_ui(&mut self, ui: &mut egui::Ui) {
        egui::CentralPanel::default().show(ui, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space(ui.available_height() * 0.2);
                ui.heading("Matrix login");
                ui.add_space(12.0);
                egui::Grid::new("login").num_columns(2).spacing([8.0, 8.0]).show(ui, |ui| {
                    ui.label("Homeserver");
                    ui.text_edit_singleline(&mut self.login_hs);
                    ui.end_row();
                    ui.label("Username");
                    ui.add(egui::TextEdit::singleline(&mut self.login_user).hint_text("alice"));
                    ui.end_row();
                    ui.label("Password");
                    let pw = ui.add(egui::TextEdit::singleline(&mut self.login_pw).password(true));
                    ui.end_row();
                    let enter = pw.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    ui.label("");
                    let clicked = ui
                        .add_enabled(!self.logging_in, egui::Button::new(if self.logging_in { "Logging in…" } else { "Log in" }))
                        .clicked();
                    if (clicked || enter) && !self.logging_in && !self.login_user.is_empty() {
                        self.logging_in = true;
                        self.login_error = None;
                        let password = std::mem::take(&mut self.login_pw);
                        self.send(Cmd::Login {
                            homeserver: self.login_hs.trim().to_owned(),
                            user: self.login_user.trim().to_owned(),
                            password,
                        });
                    }
                    ui.end_row();
                });
                if let Some(e) = &self.login_error {
                    ui.add_space(8.0);
                    ui.colored_label(Color32::LIGHT_RED, e);
                }
            });
        });
    }

    fn top_bar(&mut self, ui: &mut egui::Ui) {
        egui::Panel::top("top").show(ui, |ui| {
            ui.horizontal(|ui| {
                if let Some((u, d)) = &self.me {
                    ui.label(RichText::new(u).strong());
                    ui.label(RichText::new(format!("({d})")).weak());
                }
                match self.verified {
                    Some(true) => ui.label(RichText::new("✔ verified").color(Color32::LIGHT_GREEN)),
                    Some(false) => ui.label(RichText::new("⚠ unverified session").color(Color32::YELLOW)),
                    None => ui.label(""),
                };
                ui.separator();
                ui.label(RichText::new(&self.status).weak());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Log out").clicked() {
                        self.send(Cmd::Logout);
                    }
                    ui.toggle_value(&mut self.show_security, "🔑 Encryption");
                });
            });
            if self.show_security {
                ui.horizontal(|ui| {
                    ui.label("Recovery key:");
                    let r = ui.add(
                        egui::TextEdit::singleline(&mut self.recovery_key)
                            .password(true)
                            .desired_width(360.0)
                            .hint_text("EsT… (your Security Key from Element)"),
                    );
                    let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    if (ui.button("Verify with recovery key").clicked() || enter) && !self.recovery_key.is_empty() {
                        let key = std::mem::take(&mut self.recovery_key);
                        self.send(Cmd::Recover { key });
                        self.show_security = false;
                    }
                });
            }
            for e in &self.errors {
                ui.colored_label(Color32::LIGHT_RED, e);
            }
            if !self.errors.is_empty() && ui.small_button("dismiss errors").clicked() {
                self.errors.clear();
            }
        });
    }

    fn room_row(&mut self, ui: &mut egui::Ui, r: &RoomEntry, indent: f32) {
        ui.horizontal(|ui| {
            ui.add_space(indent);
            let icon = match r.kind {
                RoomKind::Video => "🎥 ",
                RoomKind::Space => "🗂 ",
                RoomKind::Normal => "# ",
            };
            let mut text = RichText::new(format!("{icon}{}", r.name));
            if r.unread > 0 {
                text = text.strong();
            }
            let sel = self.selected.as_ref() == Some(&r.id);
            if ui.selectable_label(sel, text).clicked() {
                self.selected = Some(r.id.clone());
                self.send(Cmd::OpenRoom(r.id.clone()));
            }
            if r.unread > 0 {
                ui.label(RichText::new(r.unread.to_string()).small().weak());
            }
        });
        if !r.in_call.is_empty() {
            ui.horizontal_wrapped(|ui| {
                ui.add_space(indent + 18.0);
                ui.label(RichText::new("🔊").color(Color32::LIGHT_GREEN));
                let names: Vec<&str> = r.in_call.iter().map(|m| m.name.as_str()).collect();
                ui.label(RichText::new(names.join(", ")).small().color(Color32::LIGHT_GREEN));
            });
        }
    }

    fn room_list(&mut self, ui: &mut egui::Ui) {
        egui::Panel::left("rooms").resizable(true).default_size(270.0).show(ui, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                let rooms = self.rooms.clone();
                let by_id: HashMap<&OwnedRoomId, &RoomEntry> = rooms.iter().map(|r| (&r.id, r)).collect();
                let mut in_space: HashSet<&OwnedRoomId> = HashSet::new();
                let spaces: Vec<&RoomEntry> = rooms.iter().filter(|r| r.kind == RoomKind::Space).collect();
                for s in &spaces {
                    let joined_children: Vec<&RoomEntry> =
                        s.children.iter().filter_map(|c| by_id.get(c).copied()).collect();
                    for c in &joined_children {
                        in_space.insert(&c.id);
                    }
                    let calls: usize = joined_children.iter().map(|c| c.in_call.len()).sum();
                    let title = if calls > 0 { format!("🗂 {}  🔊{calls}", s.name) } else { format!("🗂 {}", s.name) };
                    egui::CollapsingHeader::new(RichText::new(title).strong())
                        .id_salt(s.id.as_str())
                        .default_open(true)
                        .show(ui, |ui| {
                            for c in joined_children.iter().filter(|c| c.kind != RoomKind::Space) {
                                self.room_row(ui, c, 0.0);
                            }
                        });
                }
                let others: Vec<&RoomEntry> =
                    rooms.iter().filter(|r| r.kind != RoomKind::Space && !in_space.contains(&r.id)).collect();
                if !others.is_empty() {
                    egui::CollapsingHeader::new(RichText::new("Rooms").strong()).default_open(true).show(ui, |ui| {
                        for r in others {
                            self.room_row(ui, r, 0.0);
                        }
                    });
                }
                if rooms.is_empty() {
                    ui.label(RichText::new("No rooms yet (still syncing?)").weak());
                }
            });
        });
    }

    fn call_bar(&mut self, ui: &mut egui::Ui, room: &RoomEntry) {
        let in_this_call = self.call.room.as_ref() == Some(&room.id) && self.call.phase != CallPhase::Idle;
        ui.horizontal_wrapped(|ui| {
            if in_this_call {
                let label = match self.call.phase {
                    CallPhase::Joining => "Joining call…",
                    CallPhase::Connected => "In call",
                    CallPhase::Leaving => "Leaving…",
                    CallPhase::Idle => "",
                };
                ui.label(RichText::new(label).color(Color32::LIGHT_GREEN).strong());
                let mic = if self.call.muted { "🔇 Unmute" } else { "🎤 Mute" };
                if ui.button(mic).clicked() {
                    self.send(Cmd::SetMuted(!self.call.muted));
                }
                if self.call.sharing {
                    if ui.button("⏹ Stop sharing").clicked() {
                        self.send(Cmd::StopScreenShare);
                    }
                } else if ui
                    .add_enabled(self.call.phase == CallPhase::Connected, egui::Button::new("🖥 Share screen"))
                    .clicked()
                {
                    self.send(Cmd::StartScreenShare(Default::default()));
                }
                if ui.button(RichText::new("📞 Leave").color(Color32::LIGHT_RED)).clicked() {
                    self.send(Cmd::LeaveCall);
                }
            } else {
                let label = if room.in_call.is_empty() { "📞 Start call" } else { "📞 Join call" };
                let busy = self.call.phase != CallPhase::Idle;
                if ui.add_enabled(!busy, egui::Button::new(label)).clicked() {
                    self.send(Cmd::JoinCall(room.id.clone()));
                }
                if busy {
                    ui.label(RichText::new("(already in another call)").weak());
                }
            }
            if !room.in_call.is_empty() {
                let names: Vec<&str> = room.in_call.iter().map(|m| m.name.as_str()).collect();
                ui.label(RichText::new(format!("🔊 {}", names.join(", "))).color(Color32::LIGHT_GREEN));
            }
        });
        if in_this_call {
            if !self.call.detail.is_empty() {
                ui.label(RichText::new(&self.call.detail).small().weak());
            }
            if !self.call.participants.is_empty() {
                ui.horizontal_wrapped(|ui| {
                    for p in &self.call.participants {
                        let mut t = RichText::new(format!("{}{}", p.name, if p.sharing { " 🖥" } else { "" }));
                        if p.speaking {
                            t = t.color(Color32::LIGHT_GREEN).strong();
                        }
                        ui.label(t);
                    }
                });
            }
        }
        ui.separator();
    }

    fn room_view(&mut self, ui: &mut egui::Ui) {
        let Some(sel) = self.selected.clone() else {
            egui::CentralPanel::default().show(ui, |ui| {
                ui.centered_and_justified(|ui| ui.label(RichText::new("Pick a room").weak()));
            });
            return;
        };
        let room = self.rooms.iter().find(|r| r.id == sel).cloned();

        egui::Panel::bottom("composer").show(ui, |ui| {
            ui.add_space(4.0);
            let resp = ui.add(
                egui::TextEdit::multiline(&mut self.composer)
                    .desired_rows(1)
                    .desired_width(f32::INFINITY)
                    .hint_text("Message (Enter to send, Shift+Enter for newline)"),
            );
            let send = resp.has_focus()
                && ui.input(|i| i.key_pressed(egui::Key::Enter) && !i.modifiers.shift);
            if send {
                let body = self.composer.trim().to_owned();
                self.composer.clear();
                if !body.is_empty() {
                    self.send(Cmd::Send { room: sel.clone(), body });
                }
            }
            ui.add_space(4.0);
        });

        egui::CentralPanel::default().show(ui, |ui| {
            if let Some(room) = &room {
                ui.horizontal(|ui| {
                    ui.heading(&room.name);
                    if room.encrypted {
                        ui.label(RichText::new("🔒").weak());
                    }
                });
                self.call_bar(ui, room);
            }
            let tl = self.timelines.entry(sel.clone()).or_default();
            let mut load_older = false;
            egui::ScrollArea::vertical().stick_to_bottom(true).auto_shrink([false; 2]).show(ui, |ui| {
                if tl.has_more {
                    ui.vertical_centered(|ui| {
                        if ui.add_enabled(!tl.loading_older, egui::Button::new("Load older messages")).clicked() {
                            load_older = true;
                        }
                    });
                }
                let mut last_sender: Option<&str> = None;
                for m in &tl.msgs {
                    if last_sender != Some(m.sender.as_str()) {
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(&m.sender_name).strong().color(name_color(&m.sender)));
                            ui.label(RichText::new(fmt_time(m.ts_ms)).small().weak());
                        });
                        last_sender = Some(m.sender.as_str());
                    }
                    let text = match m.kind {
                        MsgKind::Emote => RichText::new(format!("* {} {}", m.sender_name, m.body)).italics(),
                        MsgKind::Notice => RichText::new(&m.body).weak(),
                        MsgKind::Utd => RichText::new(&m.body).weak().italics(),
                        MsgKind::Other => RichText::new(&m.body).italics(),
                        MsgKind::Text => RichText::new(&m.body),
                    };
                    ui.add(egui::Label::new(text).wrap().selectable(true));
                }
            });
            if load_older {
                tl.loading_older = true;
                self.send(Cmd::LoadOlder(sel.clone()));
            }
        });
    }
}

impl eframe::App for App {
    fn logic(&mut self, _ctx: &egui::Context, _frame: &mut eframe::Frame) {
        while let Ok(ev) = self.ev.try_recv() {
            self.handle(ev);
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        // `logic` isn't guaranteed to run before every `ui` on all backends; drain here too.
        while let Ok(ev) = self.ev.try_recv() {
            self.handle(ev);
        }
        if self.need_login {
            self.login_ui(ui);
            return;
        }
        if self.me.is_none() {
            egui::CentralPanel::default().show(ui, |ui| {
                ui.centered_and_justified(|ui| ui.label(&self.status));
            });
            return;
        }
        self.top_bar(ui);
        self.room_list(ui);
        self.room_view(ui);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        if self.call.phase != CallPhase::Idle {
            self.send(Cmd::LeaveCall);
            // Give the backend a moment to send the leave event; the delayed leave event on the
            // server covers us if this isn't enough.
            std::thread::sleep(std::time::Duration::from_millis(800));
        }
    }
}

fn name_color(user: &str) -> Color32 {
    let h = user.bytes().fold(0u32, |a, b| a.wrapping_mul(31).wrapping_add(b as u32));
    let palette = [
        Color32::from_rgb(0x6c, 0xb4, 0xee),
        Color32::from_rgb(0xe5, 0x8e, 0x73),
        Color32::from_rgb(0x9c, 0xd3, 0x8b),
        Color32::from_rgb(0xd8, 0xa6, 0xe8),
        Color32::from_rgb(0xf0, 0xc6, 0x74),
        Color32::from_rgb(0x7f, 0xd6, 0xc9),
    ];
    palette[(h as usize) % palette.len()]
}

fn fmt_time(ts_ms: u64) -> String {
    use chrono::{Local, TimeZone};
    match Local.timestamp_millis_opt(ts_ms as i64).single() {
        Some(t) => {
            let today = Local::now().date_naive();
            if t.date_naive() == today { t.format("%H:%M").to_string() } else { t.format("%b %d %H:%M").to_string() }
        }
        None => String::new(),
    }
}
