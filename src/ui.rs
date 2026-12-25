//! egui front end: minimal black/grey, laid out like a voice-chat app (space rail, room list with
//! voice rooms and their members, call stage, zoomable stream viewer). All Matrix work happens in
//! the backend; the UI sends `Cmd`s, renders state built from `Ev`s, and reads video frames /
//! writes volumes through the shared [`Media`].

use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use eframe::egui::{
    self, Color32, ColorImage, CornerRadius, Margin, Pos2, Rect, RichText, Sense, Stroke, TextureHandle, TextureOptions,
    Vec2,
};
use matrix_sdk::ruma::OwnedRoomId;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc::UnboundedSender;

use crate::{
    icons::Icon,
    media::{Media, gain_key},
    screen::{self as screen_mod, Codec, Resolution, ShareSettings, SourceChoice, SourceEntry, SourceKind},
    theme::{self, *},
    types::{CallParticipant, CallPhase, CallUi, Cmd, Ev, Msg, MsgKind, RoomEntry, RoomKind},
};

/// Background enumeration of screens/windows with thumbnails for the Go Live dialog.
struct Picker {
    entries: Arc<parking_lot::Mutex<Vec<SourceEntry>>>,
    done: Arc<AtomicBool>,
    cancel: Arc<AtomicBool>,
    tab: SourceKind,
    selected: Option<SourceChoice>,
    textures: HashMap<(SourceKind, u64), TextureHandle>,
}

impl Picker {
    fn start(ctx: &egui::Context, tab: SourceKind, selected: Option<SourceChoice>) -> Self {
        let entries: Arc<parking_lot::Mutex<Vec<SourceEntry>>> = Default::default();
        let done = Arc::new(AtomicBool::new(false));
        let cancel = Arc::new(AtomicBool::new(false));
        let (e, d, c, ctx) = (entries.clone(), done.clone(), cancel.clone(), ctx.clone());
        let _ = std::thread::Builder::new().name("source-picker".into()).spawn(move || {
            screen_mod::enumerate_sources(&c, |entry| {
                e.lock().push(entry);
                ctx.request_repaint();
            });
            d.store(true, Ordering::Relaxed);
            ctx.request_repaint();
        });
        Self { entries, done, cancel, tab, selected, textures: HashMap::new() }
    }
}

impl Drop for Picker {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

pub const DEFAULT_HOMESERVER: &str = "talk.kavahn.com";

#[derive(Default)]
struct Timeline {
    msgs: Vec<Msg>,
    seen: HashSet<String>,
    has_more: bool,
    loading_older: bool,
}

/// Persisted UI preferences (`prefs.json` next to the session).
#[derive(Serialize, Deserialize)]
#[serde(default)]
struct Prefs {
    share: ShareSettings,
    gains: HashMap<String, f32>,
    master: f32,
    notifications: bool,
}

impl Default for Prefs {
    fn default() -> Self {
        Self { share: ShareSettings::default(), gains: HashMap::new(), master: 1.0, notifications: true }
    }
}

fn prefs_path() -> std::path::PathBuf {
    crate::session::data_dir().join("prefs.json")
}

/// Zoom/pan state of the focused stream.
struct Viewer {
    zoom: f32,
    /// Centre of the visible region in UV space.
    center: Vec2,
}

impl Default for Viewer {
    fn default() -> Self {
        Self { zoom: 1.0, center: Vec2::splat(0.5) }
    }
}

impl Viewer {
    fn clamp(&mut self) {
        self.zoom = self.zoom.clamp(1.0, 8.0);
        let half = 0.5 / self.zoom;
        self.center.x = self.center.x.clamp(half, 1.0 - half);
        self.center.y = self.center.y.clamp(half, 1.0 - half);
    }
    fn uv(&self) -> Rect {
        Rect::from_center_size(self.center.to_pos2(), Vec2::splat(1.0 / self.zoom))
    }
}

struct Tex {
    handle: TextureHandle,
    generation: u64,
    size: [u32; 2],
    label: String,
    participant: String,
    is_screen: bool,
    is_local: bool,
    fps: f32,
}

pub struct App {
    cmd: UnboundedSender<Cmd>,
    ev: std::sync::mpsc::Receiver<Ev>,
    media: Arc<Media>,

    need_login: bool,
    login_hs: String,
    login_user: String,
    login_pw: String,
    login_error: Option<String>,
    logging_in: bool,

    me: Option<(String, String)>,
    verified: Option<bool>,
    recovery_key: String,
    status: String,
    errors: Vec<String>,

    rooms: Vec<RoomEntry>,
    space_filter: Option<OwnedRoomId>,
    selected: Option<OwnedRoomId>,
    timelines: HashMap<OwnedRoomId, Timeline>,
    composer: String,

    call: CallUi,
    textures: HashMap<String, Tex>,
    focused_tile: Option<String>,
    viewer: Viewer,
    call_chat: bool,
    theater: bool,

    go_live_open: bool,
    /// App-side screen/window picker (not used when the OS portal picks).
    picker: Option<Picker>,
    settings_open: bool,
    prefs: Prefs,
    window_focused: bool,
}

impl App {
    pub fn new(
        cc: &eframe::CreationContext,
        cmd: UnboundedSender<Cmd>,
        ev: std::sync::mpsc::Receiver<Ev>,
        media: Arc<Media>,
    ) -> Self {
        theme::apply(&cc.egui_ctx);
        let prefs: Prefs =
            std::fs::read(prefs_path()).ok().and_then(|d| serde_json::from_slice(&d).ok()).unwrap_or_default();
        *media.gains.lock() = prefs.gains.clone();
        *media.master.lock() = prefs.master;
        Self {
            cmd,
            ev,
            media,
            need_login: false,
            login_hs: DEFAULT_HOMESERVER.into(),
            login_user: String::new(),
            login_pw: String::new(),
            login_error: None,
            logging_in: false,
            me: None,
            verified: None,
            recovery_key: String::new(),
            status: "Starting…".into(),
            errors: Vec::new(),
            rooms: Vec::new(),
            space_filter: None,
            selected: None,
            timelines: HashMap::new(),
            composer: String::new(),
            call: CallUi::default(),
            textures: HashMap::new(),
            focused_tile: None,
            viewer: Viewer::default(),
            call_chat: false,
            theater: false,
            go_live_open: false,
            picker: None,
            settings_open: false,
            prefs,
            window_focused: true,
        }
    }

    fn send(&self, c: Cmd) {
        let _ = self.cmd.send(c);
    }

    fn save_prefs(&mut self) {
        self.prefs.gains = self.media.gains.lock().clone();
        self.prefs.master = *self.media.master.lock();
        let _ = std::fs::create_dir_all(crate::session::data_dir());
        if let Ok(d) = serde_json::to_vec_pretty(&self.prefs) {
            let _ = std::fs::write(prefs_path(), d);
        }
    }

    fn in_call(&self) -> bool {
        self.call.phase != CallPhase::Idle
    }

    fn room(&self, id: &OwnedRoomId) -> Option<&RoomEntry> {
        self.rooms.iter().find(|r| &r.id == id)
    }

    fn handle(&mut self, ev: Ev) {
        match ev {
            Ev::Status(s) => self.status = s,
            Ev::Error(e) => {
                self.errors.push(e);
                if self.errors.len() > 4 {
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
                    tl.msgs.extend(fresh);
                    tl.msgs.sort_by_key(|m| m.ts_ms);
                }
                tl.has_more = has_more;
                tl.loading_older = false;
            }
            Ev::NewMsg { room, msg } => {
                let notify = self.prefs.notifications
                    && self.me.as_ref().is_some_and(|(me, _)| me != &msg.sender)
                    && (!self.window_focused || self.selected.as_ref() != Some(&room))
                    && recent(msg.ts_ms);
                let room_name = self.room(&room).map(|r| r.name.clone()).unwrap_or_default();
                let tl = self.timelines.entry(room).or_default();
                if let Some(id) = &msg.event_id {
                    if !tl.seen.insert(id.clone()) {
                        if let Some(old) = tl.msgs.iter_mut().find(|m| m.event_id.as_ref() == Some(id)) {
                            if old.kind == MsgKind::Utd {
                                *old = msg;
                            }
                        }
                        return;
                    }
                }
                if notify {
                    desktop_notify(&room_name, &msg);
                }
                tl.msgs.push(msg);
            }
            Ev::Call(c) => {
                if c.phase == CallPhase::Idle && self.theater {
                    self.theater = false;
                }
                self.call = c;
            }
        }
    }

    /// Upload new video frames to GPU textures.
    fn sync_textures(&mut self, ctx: &egui::Context) {
        let mut pending = Vec::new();
        {
            let mut tiles = self.media.tiles.lock();
            self.textures.retain(|k, _| tiles.contains_key(k));
            for (key, t) in tiles.iter_mut() {
                let stale = self.textures.get(key).is_none_or(|x| x.generation != t.generation);
                if stale && !t.rgba.is_empty() {
                    pending.push((
                        key.clone(),
                        std::mem::take(&mut t.rgba),
                        [t.width, t.height],
                        t.generation,
                        t.label.clone(),
                        t.participant.clone(),
                        t.is_screen,
                        t.is_local,
                        t.fps,
                    ));
                } else if let Some(x) = self.textures.get_mut(key) {
                    x.label = t.label.clone();
                    x.fps = t.fps;
                }
            }
        }
        for (key, rgba, size, generation, label, participant, is_screen, is_local, fps) in pending {
            let pixels: Vec<Color32> =
                rgba.chunks_exact(4).map(|p| Color32::from_rgba_premultiplied(p[0], p[1], p[2], 255)).collect();
            let img = ColorImage::new([size[0] as usize, size[1] as usize], pixels);
            match self.textures.get_mut(&key) {
                Some(t) => {
                    t.handle.set(img, TextureOptions::LINEAR);
                    t.generation = generation;
                    t.size = size;
                    t.fps = fps;
                }
                None => {
                    let handle = ctx.load_texture(format!("video-{key}"), img, TextureOptions::LINEAR);
                    self.textures.insert(key, Tex { handle, generation, size, label, participant, is_screen, is_local, fps });
                }
            }
        }
        if let Some(f) = &self.focused_tile {
            if !self.textures.contains_key(f) {
                self.focused_tile = None;
            }
        }
    }

    // ───────────────────────────── login ─────────────────────────────

    fn login_ui(&mut self, ui: &mut egui::Ui) {
        egui::CentralPanel::default().frame(panel_frame(BG_RAIL, 0)).show(ui, |ui| {
            let card = Vec2::new(400.0, 360.0);
            let rect = Rect::from_center_size(ui.max_rect().center(), card);
            ui.scope_builder(egui::UiBuilder::new().max_rect(rect), |ui| {
                egui::Frame::new()
                    .fill(BG_SIDEBAR)
                    .stroke(Stroke::new(1.0, BG_SELECTED))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::same(28))
                    .show(ui, |ui| {
                        ui.set_width(card.x - 56.0);
                        ui.label(RichText::new("Sign in").size(22.0).strong().color(TEXT_STRONG));
                        ui.label(RichText::new("Matrix account").color(TEXT_MUTED));
                        ui.add_space(16.0);
                        let field = |ui: &mut egui::Ui, label: &str, val: &mut String, pw: bool| {
                            theme::section_label(ui, label);
                            ui.add(
                                egui::TextEdit::singleline(val)
                                    .password(pw)
                                    .desired_width(f32::INFINITY)
                                    .margin(Margin::symmetric(10, 8)),
                            )
                        };
                        field(ui, "Homeserver", &mut self.login_hs, false);
                        ui.add_space(6.0);
                        field(ui, "Username", &mut self.login_user, false);
                        ui.add_space(6.0);
                        let pw = field(ui, "Password", &mut self.login_pw, true);
                        ui.add_space(16.0);
                        let enter = pw.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                        let btn = ui.add_enabled(
                            !self.logging_in,
                            egui::Button::new(
                                RichText::new(if self.logging_in { "Signing in…" } else { "Sign in" })
                                    .color(Color32::BLACK)
                                    .strong(),
                            )
                            .fill(ACCENT_STRONG)
                            .min_size(Vec2::new(ui.available_width(), 38.0)),
                        );
                        if (btn.clicked() || enter) && !self.logging_in && !self.login_user.is_empty() {
                            self.logging_in = true;
                            self.login_error = None;
                            let password = std::mem::take(&mut self.login_pw);
                            self.send(Cmd::Login {
                                homeserver: self.login_hs.trim().to_owned(),
                                user: self.login_user.trim().to_owned(),
                                password,
                            });
                        }
                        if let Some(e) = &self.login_error {
                            ui.add_space(8.0);
                            ui.label(RichText::new(e).color(RED).small());
                        }
                    });
            });
        });
    }

    // ───────────────────────────── space rail ─────────────────────────────

    fn rail(&mut self, ui: &mut egui::Ui) {
        egui::Panel::left("rail").exact_size(68.0).resizable(false).frame(panel_frame(BG_RAIL, 0)).show(ui, |ui| {
            egui::ScrollArea::vertical()
                .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                .show(ui, |ui| {
                    ui.add_space(12.0);
                    ui.vertical_centered(|ui| {
                        let home_sel = self.space_filter.is_none();
                        if self.rail_icon(ui, "", "Home (rooms outside spaces)", home_sel, false, false).clicked() {
                            self.space_filter = None;
                        }
                        ui.add_space(4.0);
                        let (r, _) = ui.allocate_exact_size(Vec2::new(28.0, 1.0), Sense::hover());
                        ui.painter().rect_filled(r, 0.0, BG_SELECTED);
                        ui.add_space(4.0);
                        let spaces: Vec<RoomEntry> =
                            self.rooms.iter().filter(|r| r.kind == RoomKind::Space).cloned().collect();
                        for s in spaces {
                            let children: Vec<&RoomEntry> = s.children.iter().filter_map(|c| self.room(c)).collect();
                            let unread = children.iter().any(|c| c.unread > 0);
                            let call = children.iter().any(|c| !c.in_call.is_empty());
                            let sel = self.space_filter.as_ref() == Some(&s.id);
                            let label = theme::initials(&s.name);
                            if self.rail_icon(ui, &label, &s.name, sel, unread, call).clicked() {
                                self.space_filter = Some(s.id.clone());
                            }
                            ui.add_space(4.0);
                        }
                    });
                });
        });
    }

    fn rail_icon(&self, ui: &mut egui::Ui, label: &str, tooltip: &str, selected: bool, unread: bool, call: bool) -> egui::Response {
        let size = 44.0;
        let (rect, resp) = ui.allocate_exact_size(Vec2::new(68.0, size), Sense::click());
        let icon = Rect::from_center_size(rect.center(), Vec2::splat(size));
        let hovered = resp.hovered();
        let radius = if selected || hovered { 12 } else { 22 };
        let fill = if selected { BG_SELECTED } else if hovered { BG_HOVER } else { BG_SIDEBAR };
        let p = ui.painter();
        p.rect_filled(icon, CornerRadius::same(radius), fill);
        let font = egui::FontId::proportional(if label.chars().count() > 2 { 13.0 } else { 16.0 });
        let fg = if selected { TEXT_STRONG } else { TEXT_MUTED };
        if label.is_empty() {
            crate::icons::paint(p, crate::icons::square(icon.center(), 20.0), Icon::Home, fg);
        } else {
            p.text(icon.center(), egui::Align2::CENTER_CENTER, label, font, fg);
        }
        let pill_h = if selected { 32.0 } else if hovered { 16.0 } else if unread { 6.0 } else { 0.0 };
        if pill_h > 0.0 {
            let pr = Rect::from_min_size(Pos2::new(rect.left(), rect.center().y - pill_h / 2.0), Vec2::new(3.0, pill_h));
            p.rect_filled(pr, CornerRadius { nw: 0, sw: 0, ne: 3, se: 3 }, TEXT_STRONG);
        }
        if call {
            let c = icon.right_bottom() - Vec2::splat(5.0);
            p.circle_filled(c, 6.0, BG_RAIL);
            p.circle_filled(c, 4.0, GREEN);
        }
        resp.on_hover_text(tooltip)
    }

    // ───────────────────────────── room sidebar ─────────────────────────────

    fn visible_rooms(&self) -> Vec<RoomEntry> {
        match &self.space_filter {
            Some(space) => {
                let ids = self.room(space).map(|s| s.children.clone()).unwrap_or_default();
                self.rooms.iter().filter(|r| ids.contains(&r.id) && r.kind != RoomKind::Space).cloned().collect()
            }
            None => {
                let in_space: HashSet<&OwnedRoomId> =
                    self.rooms.iter().filter(|r| r.kind == RoomKind::Space).flat_map(|s| s.children.iter()).collect();
                self.rooms.iter().filter(|r| r.kind != RoomKind::Space && !in_space.contains(&r.id)).cloned().collect()
            }
        }
    }

    fn sidebar(&mut self, ui: &mut egui::Ui) {
        egui::Panel::left("channels").exact_size(248.0).resizable(false).frame(panel_frame(BG_SIDEBAR, 0)).show(ui, |ui| {
            let title = self
                .space_filter
                .as_ref()
                .and_then(|s| self.room(s))
                .map(|s| s.name.clone())
                .unwrap_or_else(|| "Home".into());
            egui::Frame::new().inner_margin(Margin::symmetric(16, 12)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(RichText::new(title).strong().size(15.0).color(TEXT_STRONG));
            });
            let (r, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.0), Sense::hover());
            ui.painter().rect_filled(r, 0.0, BG_RAIL);

            self.user_panel(ui);

            egui::ScrollArea::vertical().auto_shrink([false; 2]).show(ui, |ui| {
                ui.add_space(8.0);
                let rooms = self.visible_rooms();
                let (voice, text): (Vec<RoomEntry>, Vec<RoomEntry>) =
                    rooms.into_iter().partition(|r| r.kind == RoomKind::Video || !r.in_call.is_empty());
                if !text.is_empty() {
                    egui::Frame::new().inner_margin(Margin::symmetric(16, 4)).show(ui, |ui| theme::section_label(ui, "Rooms"));
                    for r in &text {
                        self.channel_row(ui, r);
                    }
                    ui.add_space(10.0);
                }
                if !voice.is_empty() {
                    egui::Frame::new().inner_margin(Margin::symmetric(16, 4)).show(ui, |ui| theme::section_label(ui, "Voice & video"));
                    for r in &voice {
                        self.channel_row(ui, r);
                        self.voice_members(ui, r);
                    }
                }
                if self.rooms.is_empty() {
                    ui.add_space(20.0);
                    ui.vertical_centered(|ui| ui.label(RichText::new("Syncing rooms…").color(TEXT_MUTED)));
                }
            });
        });
    }

    fn channel_row(&mut self, ui: &mut egui::Ui, r: &RoomEntry) {
        let sel = self.selected.as_ref() == Some(&r.id);
        let width = ui.available_width() - 16.0;
        let (rect, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 30.0), Sense::click());
        let row = Rect::from_min_size(rect.min + Vec2::new(8.0, 1.0), Vec2::new(width, 28.0));
        let p = ui.painter();
        if sel {
            p.rect_filled(row, CornerRadius::same(4), BG_SELECTED);
        } else if resp.hovered() {
            p.rect_filled(row, CornerRadius::same(4), BG_HOVER);
        }
        let voice = r.kind == RoomKind::Video || !r.in_call.is_empty();
        let icon = if voice { Icon::Speaker } else { Icon::Hash };
        let color = if sel || r.unread > 0 { TEXT_STRONG } else { TEXT_MUTED };
        crate::icons::paint(p, crate::icons::square(row.left_center() + Vec2::new(16.0, 0.0), 13.0), icon, TEXT_FAINT);
        let mut x_right = row.right() - 8.0;
        if r.unread > 0 && !sel {
            let txt = if r.unread > 99 { "99+".to_string() } else { r.unread.to_string() };
            let g = p.layout_no_wrap(txt, egui::FontId::proportional(11.0), Color32::BLACK);
            let w = g.size().x.max(8.0) + 10.0;
            let br = Rect::from_center_size(Pos2::new(x_right - w / 2.0, row.center().y), Vec2::new(w, 16.0));
            p.rect_filled(br, CornerRadius::same(8), ACCENT_STRONG);
            p.galley(br.center() - g.size() / 2.0, g, Color32::BLACK);
            x_right -= w + 6.0;
        }
        if let Some(b) = &r.bridge {
            let g = p.layout_no_wrap(b.clone(), egui::FontId::proportional(10.0), TEXT);
            let w = g.size().x + 10.0;
            let br = Rect::from_center_size(Pos2::new(x_right - w / 2.0, row.center().y), Vec2::new(w, 16.0));
            p.rect_stroke(br, CornerRadius::same(4), Stroke::new(1.0, TEXT_FAINT), egui::StrokeKind::Inside);
            p.galley(br.center() - g.size() / 2.0, g, TEXT);
            x_right -= w + 6.0;
        }
        let name_rect = Rect::from_min_max(row.min + Vec2::new(30.0, 0.0), Pos2::new(x_right, row.max.y));
        let galley = p.layout(r.name.clone(), egui::FontId::proportional(14.0), color, f32::INFINITY);
        let painter = p.with_clip_rect(name_rect);
        painter.galley(Pos2::new(name_rect.left(), row.center().y - galley.size().y / 2.0), galley, color);
        if resp.clicked() {
            self.selected = Some(r.id.clone());
            self.send(Cmd::OpenRoom(r.id.clone()));
            // Clicking a video room joins its call, like a voice channel.
            if r.kind == RoomKind::Video && !self.in_call() {
                self.send(Cmd::JoinCall(r.id.clone()));
            }
        }
        resp.on_hover_text(&r.name);
    }

    fn voice_members(&mut self, ui: &mut egui::Ui, r: &RoomEntry) {
        let ours = self.call.room.as_ref() == Some(&r.id) && self.in_call();
        let entries: Vec<(String, String, bool, bool, bool)> = if ours {
            self.call
                .participants
                .iter()
                .map(|p| {
                    let speaking = if p.is_local { *self.media.mic_level.lock() > 0.08 } else { p.speaking };
                    (p.identity.clone(), p.name.clone(), speaking, p.muted, p.sharing)
                })
                .collect()
        } else {
            r.in_call.iter().map(|m| (m.user_id.clone(), m.name.clone(), false, false, false)).collect()
        };
        for (seed, name, speaking, muted, sharing) in entries {
            ui.horizontal(|ui| {
                ui.add_space(38.0);
                theme::avatar(ui, &seed, &name, 20.0, speaking);
                ui.label(RichText::new(&name).color(if speaking { TEXT_STRONG } else { TEXT_MUTED }));
                if sharing {
                    theme::live_badge(ui);
                }
                if muted {
                    theme::icon_label(ui, Icon::MicOff, 13.0, TEXT_FAINT);
                }
            });
        }
    }

    fn user_panel(&mut self, ui: &mut egui::Ui) {
        egui::Panel::bottom("user_panel").resizable(false).frame(panel_frame(BG_PANEL, 8)).show(ui, |ui| {
            if self.in_call() {
                let room_name =
                    self.call.room.as_ref().and_then(|r| self.room(r)).map(|r| r.name.clone()).unwrap_or_default();
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        let (txt, col) = match self.call.phase {
                            CallPhase::Joining => ("Connecting", YELLOW),
                            CallPhase::Leaving => ("Disconnecting", YELLOW),
                            _ => ("Voice connected", GREEN),
                        };
                        ui.label(RichText::new(txt).strong().color(col));
                        if ui.link(RichText::new(&room_name).small().color(TEXT_MUTED)).clicked() {
                            self.selected = self.call.room.clone();
                        }
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if theme::icon_button(ui, Icon::Phone, "Disconnect", false, true).clicked() {
                            self.send(Cmd::LeaveCall);
                        }
                    });
                });
                ui.horizontal(|ui| {
                    let w = (ui.available_width() - 8.0) / 2.0;
                    let (share_icon, share_txt) =
                        if self.call.sharing { (Icon::Stop, "Stop stream") } else { (Icon::Screen, "Share screen") };
                    let share = theme::icon_text_button(
                        ui,
                        share_icon,
                        share_txt,
                        Vec2::new(w, 28.0),
                        self.call.phase == CallPhase::Connected,
                        None,
                    );
                    if share.clicked() {
                        if self.call.sharing {
                            self.send(Cmd::StopScreenShare);
                        } else {
                            self.go_live_open = true;
                        }
                    }
                    if theme::icon_text_button(ui, Icon::Chat, "Chat", Vec2::new(w, 28.0), true, None).clicked() {
                        self.selected = self.call.room.clone();
                        self.call_chat = !self.call_chat;
                    }
                });
                if !self.call.detail.is_empty() {
                    ui.label(RichText::new(&self.call.detail).small().color(TEXT_FAINT));
                }
                ui.add_space(4.0);
                let (r, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.0), Sense::hover());
                ui.painter().rect_filled(r, 0.0, BG_SELECTED);
                ui.add_space(4.0);
            }
            ui.horizontal(|ui| {
                let (uid, dev) = self.me.clone().unwrap_or_default();
                let local = uid.trim_start_matches('@').split(':').next().unwrap_or("").to_owned();
                let speaking = self.in_call() && *self.media.mic_level.lock() > 0.08;
                theme::avatar(ui, &uid, &local, 30.0, speaking);
                ui.vertical(|ui| {
                    ui.label(RichText::new(&local).strong().color(TEXT_STRONG));
                    let (icon, txt, col) = match self.verified {
                        Some(true) => (Some(Icon::Check), dev.clone(), TEXT_FAINT),
                        Some(false) => (Some(Icon::Warn), "unverified".to_string(), YELLOW),
                        None => (None, dev.clone(), TEXT_FAINT),
                    };
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        if let Some(i) = icon {
                            theme::icon_label(ui, i, 11.0, col);
                        }
                        ui.label(RichText::new(txt).small().color(col));
                    });
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if theme::icon_button(ui, Icon::Gear, "Settings", false, false).clicked() {
                        self.settings_open = true;
                    }
                    let deaf = self.media.deafened.load(Ordering::Relaxed);
                    if theme::icon_button(ui, if deaf { Icon::HeadphonesOff } else { Icon::Headphones }, if deaf { "Undeafen" } else { "Deafen" }, deaf, false).clicked() {
                        self.media.deafened.store(!deaf, Ordering::Relaxed);
                        if self.in_call() && !self.call.muted && !deaf {
                            self.send(Cmd::SetMuted(true));
                        }
                    }
                    let muted = self.call.muted;
                    if theme::icon_button(ui, if muted { Icon::MicOff } else { Icon::Mic }, if muted { "Unmute" } else { "Mute" }, muted, false).clicked()
                        && self.in_call()
                    {
                        self.send(Cmd::SetMuted(!muted));
                    }
                });
            });
        });
    }

    // ───────────────────────────── main area ─────────────────────────────

    fn main_area(&mut self, ui: &mut egui::Ui) {
        let Some(sel) = self.selected.clone() else {
            egui::CentralPanel::default().frame(panel_frame(BG_MAIN, 0)).show(ui, |ui| {
                ui.centered_and_justified(|ui| ui.label(RichText::new("Select a room").size(16.0).color(TEXT_FAINT)));
            });
            return;
        };
        let is_call_room = self.call.room.as_ref() == Some(&sel) && self.in_call();
        if is_call_room {
            if self.call_chat && !self.theater {
                egui::Panel::right("call_chat")
                    .default_size(360.0)
                    .resizable(true)
                    .frame(panel_frame(BG_MAIN, 0))
                    .show(ui, |ui| self.chat_view(ui, &sel, true));
            }
            egui::CentralPanel::default().frame(panel_frame(BG_STAGE, 0)).show(ui, |ui| self.call_stage(ui, &sel));
        } else {
            egui::CentralPanel::default().frame(panel_frame(BG_MAIN, 0)).show(ui, |ui| self.chat_view(ui, &sel, false));
        }
    }

    fn room_header(&mut self, ui: &mut egui::Ui, room: &RoomEntry, compact: bool) {
        egui::Frame::new().inner_margin(Margin::symmetric(16, 10)).show(ui, |ui| {
            ui.horizontal(|ui| {
                let icon = if room.kind == RoomKind::Video { Icon::Speaker } else { Icon::Hash };
                theme::icon_label(ui, icon, 16.0, TEXT_FAINT);
                ui.label(RichText::new(&room.name).strong().size(15.0).color(TEXT_STRONG));
                if room.encrypted {
                    theme::icon_label(ui, Icon::Lock, 13.0, TEXT_FAINT).on_hover_text("End-to-end encrypted");
                }
                if let Some(b) = &room.bridge {
                    ui.label(RichText::new(format!("bridged · {b}")).small().color(TEXT_MUTED));
                }
                if compact {
                    return;
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if !self.in_call() {
                        let txt = if room.in_call.is_empty() { "Start call" } else { "Join call" };
                        if theme::icon_text_button(ui, Icon::Phone, txt, Vec2::new(0.0, 32.0), true, Some(ACCENT)).clicked() {
                            self.send(Cmd::JoinCall(room.id.clone()));
                        }
                    }
                    if !room.in_call.is_empty() {
                        for m in room.in_call.iter().take(6) {
                            theme::avatar(ui, &m.user_id, &m.name, 22.0, false).on_hover_text(&m.name);
                        }
                        ui.label(RichText::new("in call").small().color(GREEN));
                    }
                });
            });
        });
        let (r, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.0), Sense::hover());
        ui.painter().rect_filled(r, 0.0, BG_RAIL);
    }

    fn chat_view(&mut self, ui: &mut egui::Ui, sel: &OwnedRoomId, compact: bool) {
        let Some(room) = self.room(sel).cloned() else { return };
        self.room_header(ui, &room, compact);

        egui::Panel::bottom(format!("composer-{compact}"))
            .resizable(false)
            .frame(egui::Frame::new().inner_margin(Margin { left: 16, right: 16, top: 4, bottom: 16 }))
            .show(ui, |ui| {
                egui::Frame::new()
                    .fill(BG_INPUT)
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::symmetric(14, 10))
                    .show(ui, |ui| {
                        let resp = ui.add(
                            egui::TextEdit::multiline(&mut self.composer)
                                .desired_rows(1)
                                .frame(egui::Frame::NONE)
                                .desired_width(f32::INFINITY)
                                .hint_text(format!("Message {}", room.name)),
                        );
                        let send = resp.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter) && !i.modifiers.shift);
                        if send {
                            let body = self.composer.trim().to_owned();
                            self.composer.clear();
                            if !body.is_empty() {
                                self.send(Cmd::Send { room: sel.clone(), body });
                            }
                        }
                    });
            });

        egui::CentralPanel::default().frame(egui::Frame::new()).show(ui, |ui| {
            let tl = self.timelines.entry(sel.clone()).or_default();
            let mut load_older = false;
            egui::ScrollArea::vertical().stick_to_bottom(true).auto_shrink([false; 2]).show(ui, |ui| {
                ui.add_space(8.0);
                if tl.has_more {
                    ui.vertical_centered(|ui| {
                        if ui.add_enabled(!tl.loading_older, egui::Button::new("Load older messages")).clicked() {
                            load_older = true;
                        }
                    });
                } else if !tl.msgs.is_empty() {
                    egui::Frame::new().inner_margin(Margin::symmetric(16, 12)).show(ui, |ui| {
                        ui.label(RichText::new(&room.name).size(20.0).strong().color(TEXT_STRONG));
                        ui.label(RichText::new("Start of the room.").color(TEXT_FAINT));
                    });
                }
                let mut prev: Option<(&str, u64)> = None;
                for m in &tl.msgs {
                    let grouped = prev.is_some_and(|(s, t)| s == m.sender && m.ts_ms.saturating_sub(t) < 7 * 60_000);
                    let top = if grouped { 0 } else { 10 };
                    egui::Frame::new().inner_margin(Margin { left: 16, right: 16, top, bottom: 1 }).show(ui, |ui| {
                        ui.horizontal_top(|ui| {
                            if grouped {
                                ui.add_space(44.0);
                            } else {
                                theme::avatar(ui, &m.sender, &m.sender_name, 36.0, false);
                                ui.add_space(8.0);
                            }
                            ui.vertical(|ui| {
                                if !grouped {
                                    ui.horizontal(|ui| {
                                        ui.label(RichText::new(&m.sender_name).strong().color(TEXT_STRONG)).on_hover_text(&m.sender);
                                        ui.label(RichText::new(fmt_time(m.ts_ms)).small().color(TEXT_FAINT));
                                    });
                                }
                                let text = match m.kind {
                                    MsgKind::Emote => RichText::new(format!("* {} {}", m.sender_name, m.body)).italics(),
                                    MsgKind::Notice => RichText::new(&m.body).color(TEXT_MUTED),
                                    MsgKind::Utd => RichText::new(&m.body).italics().color(TEXT_FAINT),
                                    MsgKind::Other => RichText::new(&m.body).italics().color(TEXT_MUTED),
                                    MsgKind::Text => RichText::new(&m.body).color(TEXT),
                                };
                                ui.add(egui::Label::new(text).wrap().selectable(true));
                            });
                        });
                    });
                    prev = Some((m.sender.as_str(), m.ts_ms));
                }
                ui.add_space(8.0);
            });
            if load_older {
                tl.loading_older = true;
                self.send(Cmd::LoadOlder(sel.clone()));
            }
        });
    }

    // ───────────────────────────── call stage ─────────────────────────────

    fn call_stage(&mut self, ui: &mut egui::Ui, sel: &OwnedRoomId) {
        let room_name = self.room(sel).map(|r| r.name.clone()).unwrap_or_default();
        egui::Panel::top("stage_top")
            .resizable(false)
            .frame(egui::Frame::new().inner_margin(Margin::symmetric(16, 10)))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(&room_name).strong().color(TEXT_STRONG));
                    ui.label(RichText::new(format!("{} connected", self.call.participants.len())).color(TEXT_FAINT));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let t = if self.theater { "Exit fullscreen" } else { "Fullscreen" };
                        if theme::icon_button(ui, if self.theater { Icon::ExitFullscreen } else { Icon::Fullscreen }, t, false, false).clicked() {
                            self.theater = !self.theater;
                            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Fullscreen(self.theater));
                        }
                        if theme::icon_button(ui, Icon::Chat, "Chat", self.call_chat, false).clicked() {
                            self.call_chat = !self.call_chat;
                        }
                    });
                });
            });
        egui::Panel::bottom("stage_controls")
            .resizable(false)
            .frame(egui::Frame::new().inner_margin(Margin::symmetric(16, 12)))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let total = 4.0 * 52.0 + 64.0;
                    ui.add_space(((ui.available_width() - total) / 2.0).max(0.0));
                    let muted = self.call.muted;
                    if stage_button(ui, if muted { Icon::MicOff } else { Icon::Mic }, if muted { "Unmute" } else { "Mute" }, muted).clicked() {
                        self.send(Cmd::SetMuted(!muted));
                    }
                    let deaf = self.media.deafened.load(Ordering::Relaxed);
                    if stage_button(ui, if deaf { Icon::HeadphonesOff } else { Icon::Headphones }, if deaf { "Undeafen" } else { "Deafen" }, deaf).clicked() {
                        self.media.deafened.store(!deaf, Ordering::Relaxed);
                    }
                    let sharing = self.call.sharing;
                    let share = stage_button(ui, Icon::Screen, if sharing { "Stop streaming" } else { "Share your screen" }, sharing);
                    if share.clicked() && self.call.phase == CallPhase::Connected {
                        if sharing { self.send(Cmd::StopScreenShare) } else { self.go_live_open = true }
                    }
                    if stage_button(ui, Icon::Gear, "Settings", false).clicked() {
                        self.settings_open = true;
                    }
                    let (rect, resp) = ui.allocate_exact_size(Vec2::new(64.0, 44.0), Sense::click());
                    let fill = if resp.hovered() { Color32::from_rgb(0xc8, 0x3c, 0x3c) } else { RED };
                    ui.painter().rect_filled(rect, CornerRadius::same(22), fill);
                    crate::icons::paint(ui.painter(), crate::icons::square(rect.center(), 22.0), Icon::Phone, Color32::WHITE);
                    if resp.on_hover_text("Disconnect").clicked() {
                        self.send(Cmd::LeaveCall);
                    }
                });
            });

        egui::CentralPanel::default().frame(egui::Frame::new().inner_margin(Margin::same(8))).show(ui, |ui| {
            if self.call.phase == CallPhase::Joining {
                ui.centered_and_justified(|ui| ui.label(RichText::new("Connecting…").size(16.0).color(TEXT_MUTED)));
                return;
            }
            // The focused stream went away (stopped watching, or they stopped sharing).
            if self.focused_tile.as_ref().is_some_and(|k| !self.textures.contains_key(k)) {
                self.focused_tile = None;
            }
            match self.focused_tile.clone() {
                Some(key) => self.focused_view(ui, &key),
                None => self.grid_view(ui),
            }
        });
    }

    /// Tiles: video streams first (screens before cameras), then one avatar tile per participant.
    fn tiles(&self) -> Vec<TileKind> {
        let mut out = Vec::new();
        let mut keys: Vec<&String> = self.textures.keys().collect();
        keys.sort_by_key(|k| (!self.textures[*k].is_screen, (*k).clone()));
        for k in keys {
            out.push(TileKind::Video(k.clone()));
        }
        for p in &self.call.participants {
            if p.sharing && p.screen_stopped {
                out.push(TileKind::Stopped { identity: p.identity.clone(), name: p.name.clone(), screen: true });
            }
            if p.has_camera && p.camera_stopped {
                out.push(TileKind::Stopped { identity: p.identity.clone(), name: p.name.clone(), screen: false });
            }
        }
        for p in &self.call.participants {
            out.push(TileKind::Person(p.clone()));
        }
        out
    }

    fn grid_view(&mut self, ui: &mut egui::Ui) {
        let tiles = self.tiles();
        let n = tiles.len().max(1);
        let area = ui.available_rect_before_wrap();
        let gap = 8.0;
        // Column count that gives the largest 16:9 tiles.
        let mut best = (1usize, 0.0f32);
        for cols in 1..=n {
            let rows = n.div_ceil(cols);
            let w = (area.width() - gap * (cols as f32 - 1.0)) / cols as f32;
            let h = (area.height() - gap * (rows as f32 - 1.0)) / rows as f32;
            let tw = w.min(h * 16.0 / 9.0);
            if tw > best.1 {
                best = (cols, tw);
            }
        }
        let (cols, tw) = best;
        let rows = n.div_ceil(cols);
        let th = tw * 9.0 / 16.0;
        let total_h = rows as f32 * th + (rows as f32 - 1.0) * gap;
        let y0 = area.top() + (area.height() - total_h) / 2.0;
        for (i, tile) in tiles.iter().enumerate() {
            let (row, col) = (i / cols, i % cols);
            let in_row = if row == rows - 1 { n - row * cols } else { cols };
            let row_w = in_row as f32 * tw + (in_row as f32 - 1.0) * gap;
            let x0 = area.left() + (area.width() - row_w) / 2.0;
            let rect = Rect::from_min_size(Pos2::new(x0 + col as f32 * (tw + gap), y0 + row as f32 * (th + gap)), Vec2::new(tw, th));
            self.draw_tile(ui, rect, tile, true);
        }
        ui.allocate_rect(area, Sense::hover());
    }

    fn draw_tile(&mut self, ui: &mut egui::Ui, rect: Rect, tile: &TileKind, clickable: bool) {
        let id = ui.scope_id().with(("tile", tile.key()));
        let resp = ui.interact(rect, id, Sense::click());
        let p = ui.painter_at(rect);
        p.rect_filled(rect, CornerRadius::same(8), BG_SIDEBAR);
        let label_box = |p: &egui::Painter, text: String, muted: bool| {
            let g = p.layout_no_wrap(text, egui::FontId::proportional(12.5), Color32::WHITE);
            let extra = if muted { 18.0 } else { 0.0 };
            let lr = Rect::from_min_size(rect.left_bottom() + Vec2::new(8.0, -28.0), g.size() + Vec2::new(12.0 + extra, 8.0));
            p.rect_filled(lr, CornerRadius::same(4), Color32::from_black_alpha(170));
            let gw = g.size().x;
            p.galley(lr.min + Vec2::new(6.0, 4.0), g, Color32::WHITE);
            if muted {
                let c = Pos2::new(lr.min.x + 6.0 + gw + 10.0, lr.center().y);
                crate::icons::paint(p, crate::icons::square(c, 12.0), Icon::MicOff, RED);
            }
        };
        match tile {
            TileKind::Video(key) => {
                let Some(t) = self.textures.get(key) else { return };
                let img = theme::fit_rect(rect, t.size[0] as f32, t.size[1] as f32);
                p.rect_filled(rect, CornerRadius::same(8), Color32::BLACK);
                p.image(t.handle.id(), img, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
                label_box(&p, t.label.clone(), false);
                if t.is_screen {
                    let lb = Rect::from_min_size(rect.right_top() + Vec2::new(-46.0, 8.0), Vec2::new(38.0, 18.0));
                    p.rect_filled(lb, CornerRadius::same(4), RED);
                    p.text(lb.center(), egui::Align2::CENTER_CENTER, "LIVE", egui::FontId::proportional(10.5), Color32::WHITE);
                }
                if resp.hovered() && clickable {
                    p.rect_stroke(rect, CornerRadius::same(8), Stroke::new(1.5, TEXT_MUTED), egui::StrokeKind::Inside);
                }
                let (participant, is_screen, is_local) = (t.participant.clone(), t.is_screen, t.is_local);
                let mut stop = false;
                if !is_local && ui.rect_contains_pointer(rect) {
                    // Hover button, top-left: stop receiving this video.
                    let br = Rect::from_min_size(rect.left_top() + Vec2::new(8.0, 8.0), Vec2::new(118.0, 26.0));
                    let bresp = ui.interact(br, id.with("stop"), Sense::click());
                    let fill = if bresp.hovered() { Color32::from_black_alpha(230) } else { Color32::from_black_alpha(170) };
                    p.rect_filled(br, CornerRadius::same(4), fill);
                    crate::icons::paint(&p, crate::icons::square(br.left_center() + Vec2::new(14.0, 0.0), 12.0), Icon::Close, Color32::WHITE);
                    p.text(br.left_center() + Vec2::new(26.0, 0.0), egui::Align2::LEFT_CENTER, "Stop watching", egui::FontId::proportional(12.5), Color32::WHITE);
                    stop = bresp.on_hover_text("Stop receiving this video (saves bandwidth)").clicked();
                }
                if !stop && clickable && resp.clicked() {
                    self.focused_tile = Some(key.clone());
                    self.viewer = Viewer::default();
                }
                if !is_local {
                    resp.context_menu(|ui| {
                        if ui.button(if is_screen { "Stop watching stream" } else { "Turn off video" }).clicked() {
                            stop = true;
                            ui.close();
                        }
                        ui.separator();
                        self.volume_menu(ui, &participant, is_screen);
                    });
                }
                if stop {
                    self.send(Cmd::SetWatching { identity: participant, screen: is_screen, watching: false });
                }
            }
            TileKind::Stopped { identity, name, screen } => {
                let hovered = resp.hovered();
                p.rect_filled(rect, CornerRadius::same(8), if hovered { BG_HOVER } else { BG_PANEL });
                p.rect_stroke(rect, CornerRadius::same(8), Stroke::new(1.0, BG_SELECTED), egui::StrokeKind::Inside);
                let c = rect.center();
                let icon = if *screen { Icon::Screen } else { Icon::Camera };
                crate::icons::paint(&p, crate::icons::square(c - Vec2::new(0.0, 26.0), 28.0), icon, TEXT_MUTED);
                let what = if *screen { format!("{name} is streaming") } else { format!("{name}'s camera") };
                p.text(c + Vec2::new(0.0, 6.0), egui::Align2::CENTER_CENTER, what, egui::FontId::proportional(13.5), TEXT_STRONG);
                let br = Rect::from_center_size(c + Vec2::new(0.0, 36.0), Vec2::new(124.0, 28.0));
                p.rect_filled(br, CornerRadius::same(6), if hovered { ACCENT_STRONG } else { BG_SELECTED });
                let txt_col = if hovered { Color32::BLACK } else { TEXT_STRONG };
                p.text(br.center(), egui::Align2::CENTER_CENTER, if *screen { "Watch stream" } else { "Turn on video" }, egui::FontId::proportional(13.0), txt_col);
                if resp.on_hover_text("Start receiving this video again").clicked() {
                    self.send(Cmd::SetWatching { identity: identity.clone(), screen: *screen, watching: true });
                }
            }
            TileKind::Person(part) => {
                let speaking = if part.is_local { *self.media.mic_level.lock() > 0.08 } else { part.speaking };
                let size = (rect.height() * 0.38).clamp(32.0, 96.0);
                theme::paint_avatar(ui, rect.center(), &part.identity, &part.name, size, speaking);
                if speaking {
                    p.rect_stroke(rect, CornerRadius::same(8), Stroke::new(2.0, GREEN), egui::StrokeKind::Inside);
                }
                label_box(&p, part.name.clone(), part.muted);
                if !part.is_local {
                    let (ident, has_sa) = (part.identity.clone(), part.has_screen_audio);
                    resp.context_menu(|ui| {
                        self.volume_menu(ui, &ident, false);
                        if has_sa {
                            ui.separator();
                            self.volume_menu(ui, &ident, true);
                        }
                    });
                }
            }
        }
    }

    fn volume_menu(&mut self, ui: &mut egui::Ui, identity: &str, screen: bool) {
        ui.set_min_width(220.0);
        theme::section_label(ui, if screen { "Stream volume" } else { "User volume" });
        let key = gain_key(identity, screen);
        let mut v = self.media.gain(&key) * 100.0;
        if ui.add(egui::Slider::new(&mut v, 0.0..=200.0).suffix("%")).changed() {
            self.media.gains.lock().insert(key.clone(), v / 100.0);
        }
        if ui.button(if v == 0.0 { "Unmute" } else { "Mute" }).clicked() {
            self.media.gains.lock().insert(key, if v == 0.0 { 1.0 } else { 0.0 });
        }
    }

    /// Focused stream with zoom (wheel / pinch / double-click) and pan (drag).
    fn focused_view(&mut self, ui: &mut egui::Ui, key: &str) {
        let Some(t) = self.textures.get(key) else { return };
        let (tex_id, size, label, participant, is_screen, is_local, fps) =
            (t.handle.id(), t.size, t.label.clone(), t.participant.clone(), t.is_screen, t.is_local, t.fps);
        let full = ui.available_rect_before_wrap();
        let strip_h = if self.theater { 0.0 } else { (full.height() * 0.16).clamp(70.0, 130.0) };
        let area = Rect::from_min_max(full.min, Pos2::new(full.max.x, full.max.y - strip_h - if strip_h > 0.0 { 8.0 } else { 0.0 }));

        let rect = theme::fit_rect(area, size[0] as f32, size[1] as f32);
        let resp = ui.interact(area, ui.scope_id().with(("viewer", key)), Sense::click_and_drag());
        let p = ui.painter_at(area);
        p.rect_filled(area, CornerRadius::same(8), Color32::BLACK);

        if resp.hovered() {
            let (scroll, pinch) = ui.input(|i| (i.smooth_scroll_delta.y, i.zoom_delta()));
            let factor = pinch * (scroll * 0.0025).exp();
            if (factor - 1.0).abs() > 1e-4 {
                if let Some(pos) = resp.hover_pos().filter(|p| rect.contains(*p)) {
                    // Keep the point under the cursor fixed while zooming.
                    let uv = self.viewer.uv();
                    let rel = (pos - rect.min) / rect.size();
                    let anchor = uv.min.to_vec2() + rel * uv.size();
                    self.viewer.zoom = (self.viewer.zoom * factor).clamp(1.0, 8.0);
                    let new_size = 1.0 / self.viewer.zoom;
                    self.viewer.center = anchor - rel * new_size + Vec2::splat(new_size / 2.0);
                } else {
                    self.viewer.zoom *= factor;
                }
                self.viewer.clamp();
            }
        }
        if resp.dragged() {
            self.viewer.center -= resp.drag_delta() / rect.size() / self.viewer.zoom;
            self.viewer.clamp();
        }
        if resp.double_clicked() {
            if self.viewer.zoom > 1.01 {
                self.viewer = Viewer::default();
            } else if let Some(pos) = resp.interact_pointer_pos().filter(|p| rect.contains(*p)) {
                self.viewer.zoom = 2.0;
                self.viewer.center = (pos - rect.min) / rect.size();
                self.viewer.clamp();
            }
        }
        if resp.hovered() && self.viewer.zoom > 1.0 {
            ui.ctx().set_cursor_icon(if resp.dragged() { egui::CursorIcon::Grabbing } else { egui::CursorIcon::Grab });
        }
        p.image(tex_id, rect, self.viewer.uv(), Color32::WHITE);

        let info = format!("{label}  ·  {}×{}  ·  {:.0} fps", size[0], size[1], fps);
        let g = p.layout_no_wrap(info, egui::FontId::proportional(12.0), Color32::WHITE);
        let ir = Rect::from_min_size(area.min + Vec2::new(10.0, 10.0), g.size() + Vec2::new(14.0, 8.0));
        p.rect_filled(ir, CornerRadius::same(6), Color32::from_black_alpha(170));
        p.galley(ir.min + Vec2::new(7.0, 4.0), g, Color32::WHITE);

        if ui.rect_contains_pointer(area) || self.viewer.zoom > 1.0 {
            let bar = Rect::from_center_size(
                Pos2::new(area.center().x, area.bottom() - 30.0),
                Vec2::new(520.0_f32.min(area.width() - 20.0), 44.0),
            );
            ui.scope_builder(egui::UiBuilder::new().max_rect(bar), |ui| {
                egui::Frame::new()
                    .fill(Color32::from_black_alpha(200))
                    .corner_radius(CornerRadius::same(22))
                    .inner_margin(Margin::symmetric(14, 6))
                    .show(ui, |ui| {
                        ui.horizontal_centered(|ui| {
                            if theme::icon_text_button(ui, Icon::Back, "Grid", Vec2::new(0.0, 26.0), true, None).on_hover_text("Back to everyone (Esc)").clicked() {
                                self.focused_tile = None;
                            }
                            if !is_local {
                                let txt = if is_screen { "Stop watching" } else { "Turn off video" };
                                if theme::icon_text_button(ui, Icon::Close, txt, Vec2::new(0.0, 26.0), true, None)
                                    .on_hover_text("Stop receiving this video (saves bandwidth)")
                                    .clicked()
                                {
                                    self.send(Cmd::SetWatching { identity: participant.clone(), screen: is_screen, watching: false });
                                    self.focused_tile = None;
                                }
                            }
                            ui.separator();
                            if theme::icon_button_sized(ui, Icon::Minus, "Zoom out", false, false, 26.0).clicked() {
                                self.viewer.zoom /= 1.25;
                                self.viewer.clamp();
                            }
                            ui.label(RichText::new(format!("{:.0}%", self.viewer.zoom * 100.0)).color(Color32::WHITE).monospace());
                            if theme::icon_button_sized(ui, Icon::Plus, "Zoom in (scroll wheel, double-click)", false, false, 26.0).clicked() {
                                self.viewer.zoom *= 1.25;
                                self.viewer.clamp();
                            }
                            if ui.button("Fit").clicked() {
                                self.viewer = Viewer::default();
                            }
                            if is_screen && !is_local {
                                ui.separator();
                                theme::icon_label(ui, Icon::Speaker, 16.0, Color32::WHITE);
                                let k = gain_key(&participant, true);
                                let mut v = self.media.gain(&k) * 100.0;
                                if ui.add(egui::Slider::new(&mut v, 0.0..=200.0).show_value(false)).on_hover_text("Stream volume").changed() {
                                    self.media.gains.lock().insert(k, v / 100.0);
                                }
                            }
                            ui.separator();
                            if theme::icon_button_sized(ui, if self.theater { Icon::ExitFullscreen } else { Icon::Fullscreen }, "Fullscreen", false, false, 26.0).clicked() {
                                self.theater = !self.theater;
                                ui.ctx().send_viewport_cmd(egui::ViewportCommand::Fullscreen(self.theater));
                            }
                        });
                    });
            });
        }
        if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            if self.theater {
                self.theater = false;
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
            } else {
                self.focused_tile = None;
            }
        }

        if strip_h > 0.0 {
            let others: Vec<TileKind> = self.tiles().into_iter().filter(|t| t.key() != key).collect();
            let tw = strip_h * 16.0 / 9.0;
            let total = others.len() as f32 * (tw + 8.0) - 8.0;
            let mut x = full.center().x - total / 2.0;
            for t in &others {
                let r = Rect::from_min_size(Pos2::new(x, full.max.y - strip_h), Vec2::new(tw, strip_h));
                self.draw_tile(ui, r, t, true);
                x += tw + 8.0;
            }
        }
        ui.allocate_rect(full, Sense::hover());
    }

    // ───────────────────────────── dialogs ─────────────────────────────

    fn go_live_dialog(&mut self, ctx: &egui::Context) {
        if !self.go_live_open {
            return;
        }
        let mut open = true;
        let mut go = false;
        let system_picker = screen_mod::uses_system_picker();
        if !system_picker && self.picker.is_none() {
            self.picker = Some(Picker::start(ctx, SourceKind::Screen, None));
        }
        let mut refresh = false;
        let width = if system_picker { 440.0 } else { 640.0 };
        egui::Window::new(RichText::new("Share screen").strong().size(17.0))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .fixed_size(Vec2::new(width, 0.0))
            .frame(egui::Frame::window(&ctx.global_style()).inner_margin(Margin::same(20)))
            .show(ctx, |ui| {
                match self.picker.as_mut() {
                    Some(picker) => refresh = source_picker_ui(ui, picker),
                    None => {
                        ui.label(
                            RichText::new("Your desktop will ask which screen or window to share after you press Go live.")
                                .color(TEXT_MUTED),
                        );
                    }
                }
                let s = &mut self.prefs.share;
                ui.add_space(12.0);
                theme::section_label(ui, "Resolution");
                ui.horizontal(|ui| {
                    for r in Resolution::ALL {
                        if theme::chip(ui, s.resolution == r, r.label()).clicked() {
                            s.resolution = r;
                        }
                    }
                });
                ui.add_space(8.0);
                theme::section_label(ui, "Frame rate");
                ui.horizontal(|ui| {
                    for f in [15u32, 30, 60] {
                        if theme::chip(ui, s.fps == f, &format!("{f} fps")).clicked() {
                            s.fps = f;
                        }
                    }
                });
                ui.add_space(8.0);
                theme::section_label(ui, "Codec");
                ui.horizontal(|ui| {
                    for c in Codec::ALL {
                        if theme::chip(ui, s.codec == c, c.label()).clicked() {
                            s.codec = c;
                        }
                    }
                });
                ui.label(RichText::new(s.codec.hint()).small().color(TEXT_FAINT));
                ui.add_space(8.0);
                theme::section_label(ui, "Bitrate");
                let mut mbps = s.bitrate_kbps as f32 / 1000.0;
                if ui.add(egui::Slider::new(&mut mbps, 1.0..=50.0).suffix(" Mbps").step_by(0.5)).changed() {
                    s.bitrate_kbps = (mbps * 1000.0) as u32;
                }
                ui.add_space(8.0);
                ui.checkbox(&mut s.cursor, "Show mouse cursor");
                ui.checkbox(&mut s.preview, "Show a preview of my stream");
                ui.add_space(4.0);
                ui.label(RichText::new("Single layer (no simulcast): viewers get exactly these settings.").small().color(TEXT_FAINT));
                ui.add_space(14.0);
                let ready = self.picker.as_ref().is_none_or(|p| p.selected.is_some());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let b = egui::Button::new(RichText::new("Go live").color(Color32::BLACK).strong())
                        .fill(ACCENT_STRONG)
                        .min_size(Vec2::new(110.0, 32.0));
                    if ui.add_enabled(ready, b).on_disabled_hover_text("Pick a screen or window first").clicked() {
                        go = true;
                    }
                    if let Some(sel) = self.picker.as_ref().and_then(|p| p.selected.as_ref()) {
                        ui.label(RichText::new(&sel.title).color(TEXT_MUTED));
                    }
                });
            });
        if refresh {
            let (tab, sel) = self.picker.as_ref().map(|p| (p.tab, p.selected.clone())).unwrap_or((SourceKind::Screen, None));
            self.picker = Some(Picker::start(ctx, tab, sel));
        }
        if go {
            let choice = self.picker.as_ref().and_then(|p| p.selected.clone());
            self.send(Cmd::StartScreenShare(self.prefs.share.clone(), choice));
            self.go_live_open = false;
            self.picker = None;
            self.save_prefs();
        } else if !open {
            self.go_live_open = false;
            self.picker = None;
            self.save_prefs();
        }
    }

    fn settings_dialog(&mut self, ctx: &egui::Context) {
        if !self.settings_open {
            return;
        }
        let mut open = true;
        egui::Window::new(RichText::new("Settings").strong().size(17.0))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .fixed_size(Vec2::new(460.0, 0.0))
            .frame(egui::Frame::window(&ctx.global_style()).inner_margin(Margin::same(20)))
            .show(ctx, |ui| {
                theme::section_label(ui, "Voice");
                let mut m = *self.media.master.lock() * 100.0;
                ui.horizontal(|ui| {
                    ui.label("Output volume");
                    if ui.add(egui::Slider::new(&mut m, 0.0..=200.0).suffix("%")).changed() {
                        *self.media.master.lock() = m / 100.0;
                    }
                });
                ui.label(
                    RichText::new("Echo cancellation, noise suppression and auto gain are always on. Right-click someone in a call to set their volume.")
                        .small()
                        .color(TEXT_FAINT),
                );
                ui.add_space(12.0);
                theme::section_label(ui, "Notifications");
                ui.checkbox(&mut self.prefs.notifications, "Desktop notifications for new messages");
                ui.add_space(12.0);
                theme::section_label(ui, "Encryption");
                match self.verified {
                    Some(true) => ui.horizontal(|ui| {
                        theme::icon_label(ui, Icon::Check, 14.0, GREEN);
                        ui.label(RichText::new("This session is verified").color(GREEN))
                    }).inner,
                    Some(false) => ui.horizontal(|ui| {
                        theme::icon_label(ui, Icon::Warn, 14.0, YELLOW);
                        ui.label(RichText::new("This session is not verified").color(YELLOW))
                    }).inner,
                    None => ui.label(""),
                };
                ui.label(
                    RichText::new("Enter your recovery key to verify this session and read older encrypted history.")
                        .small()
                        .color(TEXT_MUTED),
                );
                ui.horizontal(|ui| {
                    let r = ui.add(egui::TextEdit::singleline(&mut self.recovery_key).password(true).desired_width(300.0).hint_text("Recovery key"));
                    let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    if (ui.button("Verify").clicked() || enter) && !self.recovery_key.is_empty() {
                        let key = std::mem::take(&mut self.recovery_key);
                        self.send(Cmd::Recover { key });
                    }
                });
                ui.add_space(12.0);
                theme::section_label(ui, "Account");
                if let Some((u, d)) = &self.me {
                    ui.label(RichText::new(format!("{u} · device {d}")).color(TEXT_MUTED));
                }
                ui.label(RichText::new(&self.status).small().color(TEXT_FAINT));
                ui.add_space(6.0);
                if theme::pill(ui, "Log out", RED).clicked() {
                    self.send(Cmd::Logout);
                    self.settings_open = false;
                }
            });
        if !open {
            self.settings_open = false;
            self.save_prefs();
        }
    }

    fn error_toasts(&mut self, ctx: &egui::Context) {
        if self.errors.is_empty() {
            return;
        }
        egui::Area::new(egui::Id::unique("errors")).anchor(egui::Align2::RIGHT_TOP, Vec2::new(-16.0, 16.0)).show(ctx, |ui| {
            let mut dismiss = None;
            for (i, e) in self.errors.iter().enumerate() {
                egui::Frame::new()
                    .fill(BG_SIDEBAR)
                    .stroke(Stroke::new(1.0, RED))
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::same(10))
                    .show(ui, |ui| {
                        ui.set_max_width(380.0);
                        ui.horizontal(|ui| {
                            ui.add(egui::Label::new(RichText::new(e).color(TEXT_STRONG)).wrap());
                            if theme::icon_button_sized(ui, Icon::Close, "Dismiss", false, false, 20.0).clicked() {
                                dismiss = Some(i);
                            }
                        });
                    });
                ui.add_space(6.0);
            }
            if let Some(i) = dismiss {
                self.errors.remove(i);
            }
        });
    }
}

#[derive(Clone)]
enum TileKind {
    Video(String),
    Person(CallParticipant),
    /// A stream the user turned off; click to watch again.
    Stopped { identity: String, name: String, screen: bool },
}

impl TileKind {
    fn key(&self) -> String {
        match self {
            TileKind::Video(k) => k.clone(),
            TileKind::Person(p) => format!("person-{}", p.identity),
            TileKind::Stopped { identity, screen, .. } => format!("stopped-{identity}-{screen}"),
        }
    }
}

fn stage_button(ui: &mut egui::Ui, icon: Icon, tip: &str, active: bool) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(44.0, 44.0), Sense::click());
    let fill = if active { ACCENT_STRONG } else if resp.hovered() { BG_SELECTED } else { BG_SIDEBAR };
    ui.painter().circle_filled(rect.center(), 22.0, fill);
    let fg = if active { Color32::BLACK } else { TEXT_STRONG };
    crate::icons::paint(ui.painter(), crate::icons::square(rect.center(), 20.0), icon, fg);
    ui.add_space(8.0);
    resp.on_hover_text(tip)
}

/// Only notify for messages from the last couple of minutes (not for catch-up after being offline).
fn recent(ts_ms: u64) -> bool {
    crate::rtc::now_ms().saturating_sub(ts_ms) < 120_000
}

fn desktop_notify(room: &str, msg: &Msg) {
    let summary = if room.is_empty() || room == msg.sender_name {
        msg.sender_name.clone()
    } else {
        format!("{} in {}", msg.sender_name, room)
    };
    let body: String = msg.body.chars().take(200).collect();
    std::thread::spawn(move || {
        let _ = notify_rust::Notification::new().appname("matrix-client").summary(&summary).body(&body).show();
    });
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        while let Ok(ev) = self.ev.try_recv() {
            self.handle(ev);
        }
        self.window_focused = ctx.input(|i| i.viewport().focused.unwrap_or(true));
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        while let Ok(ev) = self.ev.try_recv() {
            self.handle(ev);
        }
        let ctx = ui.ctx().clone();
        if self.need_login {
            self.login_ui(ui);
            return;
        }
        if self.me.is_none() {
            egui::CentralPanel::default().frame(panel_frame(BG_RAIL, 0)).show(ui, |ui| {
                ui.centered_and_justified(|ui| ui.label(RichText::new(&self.status).size(15.0).color(TEXT_MUTED)));
            });
            return;
        }
        self.sync_textures(&ctx);
        if !self.theater {
            self.rail(ui);
            self.sidebar(ui);
        }
        self.main_area(ui);
        self.go_live_dialog(&ctx);
        self.settings_dialog(&ctx);
        self.error_toasts(&ctx);
        if self.in_call() {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.save_prefs();
        if self.in_call() {
            self.send(Cmd::LeaveCall);
            // Give the backend a moment; the server-side delayed leave covers us otherwise.
            std::thread::sleep(std::time::Duration::from_millis(800));
        }
    }
}

fn fmt_time(ts_ms: u64) -> String {
    use chrono::{Local, TimeZone};
    match Local.timestamp_millis_opt(ts_ms as i64).single() {
        Some(t) => {
            if t.date_naive() == Local::now().date_naive() {
                format!("Today {}", t.format("%H:%M"))
            } else {
                t.format("%d/%m/%Y %H:%M").to_string()
            }
        }
        None => String::new(),
    }
}

/// Screens/Windows tabs with thumbnail cards. Returns true when the user asked to refresh.
fn source_picker_ui(ui: &mut egui::Ui, picker: &mut Picker) -> bool {
    // Upload any new thumbnails.
    {
        let mut entries = picker.entries.lock();
        for e in entries.iter_mut() {
            if let Some((w, h, rgba)) = e.thumb.take() {
                let img = ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &rgba);
                let tex = ui.ctx().load_texture(format!("src-{:?}-{}", e.choice.kind, e.choice.id), img, TextureOptions::LINEAR);
                picker.textures.insert((e.choice.kind, e.choice.id), tex);
            }
        }
        // Default to the first screen.
        if picker.selected.is_none() {
            picker.selected = entries.iter().find(|e| e.choice.kind == SourceKind::Screen).map(|e| e.choice.clone());
        }
    }
    let done = picker.done.load(Ordering::Relaxed);
    let items: Vec<SourceChoice> =
        picker.entries.lock().iter().filter(|e| e.choice.kind == picker.tab).map(|e| e.choice.clone()).collect();

    let mut refresh = false;
    ui.horizontal(|ui| {
        for (kind, label) in [(SourceKind::Screen, "Screens"), (SourceKind::Window, "Windows")] {
            if theme::chip(ui, picker.tab == kind, label).clicked() {
                picker.tab = kind;
            }
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if done {
                if ui.small_button("Refresh").on_hover_text("Look for screens and windows again").clicked() {
                    refresh = true;
                }
            } else {
                ui.spinner();
            }
        });
    });
    ui.add_space(8.0);

    let (card_w, thumb_h, title_h) = (192.0, 108.0, 24.0);
    egui::ScrollArea::vertical().max_height(300.0).auto_shrink([false, true]).show(ui, |ui| {
        if items.is_empty() {
            ui.add_space(30.0);
            ui.vertical_centered(|ui| {
                let msg = if !done {
                    "Looking for screens and windows…"
                } else if cfg!(target_os = "macos") {
                    "Nothing found. Allow Screen Recording for matrix-client in System Settings → Privacy & Security, then Refresh."
                } else if picker.tab == SourceKind::Window {
                    "No windows found."
                } else {
                    "No screens found."
                };
                ui.label(RichText::new(msg).color(TEXT_MUTED));
            });
            ui.add_space(30.0);
            return;
        }
        for row in items.chunks(3) {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                for choice in row {
                    let (rect, resp) = ui.allocate_exact_size(Vec2::new(card_w, thumb_h + title_h), Sense::click());
                    let selected = picker.selected.as_ref() == Some(choice);
                    let p = ui.painter();
                    p.rect_filled(rect, CornerRadius::same(6), if resp.hovered() { BG_HOVER } else { BG_INPUT });
                    let thumb_area = Rect::from_min_size(rect.min, Vec2::new(card_w, thumb_h)).shrink(4.0);
                    match picker.textures.get(&(choice.kind, choice.id)) {
                        Some(tex) => {
                            let [w, h] = tex.resolution();
                            let img = theme::fit_rect(thumb_area, w as f32, h as f32);
                            p.rect_filled(thumb_area, CornerRadius::same(4), Color32::BLACK);
                            p.image(tex.id(), img, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
                        }
                        None => {
                            p.rect_filled(thumb_area, CornerRadius::same(4), BG_PANEL);
                            let icon = if choice.kind == SourceKind::Screen { Icon::Screen } else { Icon::Chat };
                            crate::icons::paint(p, crate::icons::square(thumb_area.center(), 28.0), icon, TEXT_FAINT);
                        }
                    }
                    let title: String = if choice.title.chars().count() > 26 {
                        choice.title.chars().take(25).collect::<String>() + "…"
                    } else {
                        choice.title.clone()
                    };
                    p.text(
                        Pos2::new(rect.left() + 8.0, rect.bottom() - title_h / 2.0),
                        egui::Align2::LEFT_CENTER,
                        title,
                        egui::FontId::proportional(12.5),
                        if selected { TEXT_STRONG } else { TEXT_MUTED },
                    );
                    if selected {
                        p.rect_stroke(rect, CornerRadius::same(6), Stroke::new(2.0, ACCENT_STRONG), egui::StrokeKind::Inside);
                    }
                    if resp.on_hover_text(&choice.title).clicked() {
                        picker.selected = Some(choice.clone());
                    }
                }
            });
            ui.add_space(10.0);
        }
    });
    refresh
}
