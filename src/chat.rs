//! Chat view: messages (markdown, images, files, link embeds, replies, reactions, edits), the
//! composer (attach, drag and drop, paste, reply/edit, typing) and the upload size check.

use std::path::PathBuf;

use eframe::egui::{Align, Align2, FontId, Key, Layout, Modifiers, Order};
use matrix_sdk::ruma::{OwnedMxcUri, events::room::MediaSource};

use super::*;
use crate::{
    files::{self, human_size},
    markdown,
    shared::{ImageState, PreviewState, TransferState},
    types::{Attachment, Body, Item, ReplyPreview, SendState, TextKind},
};

fn row_hover() -> Color32 {
    pal().main.lerp_to_gamma(pal().hover, 0.7)
}
const QUICK_REACTIONS: [&str; 16] =
    ["👍", "👎", "❤️", "😂", "😮", "😢", "😡", "🎉", "🔥", "👀", "✅", "❌", "🙏", "💯", "😎", "🤔"];

/// A file waiting for "Upload anyway" because it's over the upload limit.
pub(super) struct Oversize {
    room: OwnedRoomId,
    path: PathBuf,
    size: u64,
    reply_to: Option<String>,
}

/// UI-side state of one room's timeline.
#[derive(Default)]
pub(super) struct RoomTimeline {
    pub items: Vec<Item>,
    pub at_start: bool,
    pub paginating: bool,
}

/// Chat state kept on the `App`.
#[derive(Default)]
pub(super) struct ChatState {
    textures: HashMap<String, TextureHandle>,
    docs: HashMap<String, (String, Arc<markdown::Doc>)>,
    pub reply_to: Option<(OwnedRoomId, ReplyPreview)>,
    pub editing: Option<(OwnedRoomId, String)>,
    oversize: Vec<Oversize>,
    lightbox: Option<Attachment>,
    react_for: Option<(OwnedRoomId, String, Pos2)>,
    react_custom: String,
    confirm_delete: Option<(OwnedRoomId, String)>,
    typing_sent: Option<(OwnedRoomId, f64)>,
    read_marked: HashMap<OwnedRoomId, String>,
    toolbar: Option<(String, Rect)>,
    pub loading_older: HashSet<OwnedRoomId>,
    /// Colour emoji images (Twemoji), by emoji.
    emoji: HashMap<String, Option<TextureHandle>>,
}

fn twemoji(e: &str) -> Option<&'static [u8]> {
    use twemoji_assets::png::PngTwemojiAsset as P;
    let bare = e.trim_end_matches('\u{fe0f}');
    P::from_emoji(e).or_else(|| P::from_emoji(bare)).or_else(|| P::from_emoji(&format!("{bare}\u{fe0f}"))).map(|a| **a)
}

/// Split an emoji-only message into emoji (longest match first), or `None` if some part isn't one.
fn split_emoji(text: &str) -> Option<Vec<&str>> {
    let mut out = Vec::new();
    let mut rest = text.trim();
    while !rest.is_empty() {
        rest = rest.trim_start();
        let ends: Vec<usize> = rest.char_indices().map(|(i, c)| i + c.len_utf8()).take(12).collect();
        let hit = ends.iter().rev().find(|&&end| twemoji(&rest[..end]).is_some())?;
        out.push(&rest[..*hit]);
        rest = &rest[*hit..];
    }
    Some(out)
}

fn fmt_day(ts_ms: u64) -> String {
    use chrono::{Local, TimeZone};
    let Some(t) = Local.timestamp_millis_opt(ts_ms as i64).single() else { return String::new() };
    let today = Local::now().date_naive();
    let d = t.date_naive();
    if d == today {
        "Today".into()
    } else if Some(d) == today.pred_opt() {
        "Yesterday".into()
    } else {
        t.format("%A, %B %-d, %Y").to_string()
    }
}

impl App {
    fn upload_limit(&self) -> u64 {
        (self.prefs.upload_limit_gb.max(0.001) as f64 * 1e9) as u64
    }

    /// Largest single upload (server limit and Cloudflare's 100 MB), as `files::part_size` picks it.
    fn part_limit(&self) -> u64 {
        let server = self.shared.server_max_upload.lock().unwrap_or(50 * 1024 * 1024);
        server.saturating_sub(64 * 1024).clamp(1024 * 1024, 90 * 1024 * 1024)
    }

    pub(super) fn modal_open(&self) -> bool {
        self.chat.confirm_delete.is_some()
            || !self.chat.oversize.is_empty()
            || self.chat.lightbox.is_some()
            || self.go_live_open
            || self.settings_open
            || self.room_modal_open()
            || self.video_modal_open()
            || self.model_modal_open()
    }

    /// A video too big for one upload, when ffmpeg can shrink it.
    fn offer_compress(&self, path: &std::path::Path, size: u64) -> bool {
        let video = mime_guess::from_path(path).first().is_some_and(|m| m.type_() == mime::VIDEO);
        video && size > self.part_limit() && crate::video::ffmpeg().is_some()
    }

    /// Upload a file now, or ask first if it's over the limit.
    pub(super) fn queue_upload(&mut self, room: &OwnedRoomId, path: PathBuf) {
        let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        let reply_to = self.chat.reply_to.as_ref().filter(|(r, _)| r == room).map(|(_, p)| p.event_id.clone());
        if reply_to.is_some() {
            self.chat.reply_to = None;
        }
        if size > self.upload_limit() {
            self.chat.oversize.push(Oversize { room: room.clone(), path, size, reply_to });
        } else if self.offer_compress(&path, size) {
            self.video.big.push(video_ui::VideoBig { room: room.clone(), path, size, reply_to });
        } else {
            self.send(Cmd::Upload { room: room.clone(), path, reply_to, compress: false });
        }
    }

    /// Twemoji image for an emoji, if there is one (cached as a texture).
    fn emoji_tex(&mut self, ctx: &egui::Context, e: &str) -> Option<TextureHandle> {
        if let Some(t) = self.chat.emoji.get(e) {
            return t.clone();
        }
        let tex = twemoji(e).and_then(|bytes| image::load_from_memory_with_format(bytes, image::ImageFormat::Png).ok()).map(|img| {
            let rgba = img.to_rgba8();
            let ci = ColorImage::from_rgba_unmultiplied([rgba.width() as usize, rgba.height() as usize], rgba.as_raw());
            ctx.load_texture(format!("emoji-{e}"), ci, TextureOptions::LINEAR)
        });
        self.chat.emoji.insert(e.to_owned(), tex.clone());
        tex
    }

    fn doc_for(&mut self, id: &str, text: &str) -> Arc<markdown::Doc> {
        if let Some((t, d)) = self.chat.docs.get(id) {
            if t == text {
                return d.clone();
            }
        }
        let d = Arc::new(markdown::parse(text));
        self.chat.docs.insert(id.to_owned(), (text.to_owned(), d.clone()));
        d
    }

    /// Make sure an image is on its way into the texture cache.
    fn ensure_image(
        &mut self,
        ctx: &egui::Context,
        key: &str,
        source: &MediaSource,
        thumb: Option<&MediaSource>,
        size: Option<u64>,
        max_side: u32,
    ) {
        if self.chat.textures.contains_key(key) {
            return;
        }
        let mut images = self.shared.images.lock();
        match images.get_mut(key) {
            None => {
                images.insert(key.to_owned(), ImageState::Loading);
                drop(images);
                self.send(Cmd::FetchImage {
                    key: key.to_owned(),
                    source: source.clone(),
                    thumb: thumb.cloned(),
                    size,
                    max_side,
                });
            }
            Some(ImageState::Ready(img)) => {
                if let Some(img) = img.take() {
                    let tex = ctx.load_texture(key, img, TextureOptions::LINEAR);
                    self.chat.textures.insert(key.to_owned(), tex);
                }
            }
            _ => {}
        }
    }

    fn image_failed(&self, key: &str) -> Option<String> {
        match self.shared.images.lock().get(key) {
            Some(ImageState::Failed(e)) => Some(e.clone()),
            _ => None,
        }
    }

    /// An inline image that keeps its aspect ratio inside `max`.
    fn image_view(&mut self, ui: &mut egui::Ui, file: &Attachment, w: Option<u32>, h: Option<u32>, max: Vec2) -> egui::Response {
        let key = file.key();
        self.ensure_image(ui.ctx(), &key, &file.source, file.thumb.as_ref(), file.size, 1024);
        let tex = self.chat.textures.get(&key).cloned();
        let natural = tex
            .as_ref()
            .map(|t| t.resolution_vec2())
            .or(match (w, h) {
                (Some(w), Some(h)) if w > 0 && h > 0 => Some(Vec2::new(w as f32, h as f32)),
                _ => None,
            })
            .unwrap_or(Vec2::new(400.0, 300.0));
        let max = Vec2::new(max.x.min(ui.available_width()), max.y);
        let scale = (max.x / natural.x).min(max.y / natural.y).min(1.0);
        let size = (natural * scale).max(Vec2::splat(48.0));
        let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
        match tex {
            Some(t) => {
                egui::Image::new(&t).corner_radius(6).paint_at(ui, rect);
            }
            None => {
                ui.painter().rect_filled(rect, 6, pal().input);
                if let Some(e) = self.image_failed(&key) {
                    ui.painter().text(
                        rect.center(),
                        Align2::CENTER_CENTER,
                        "Couldn't load image",
                        FontId::proportional(12.0),
                        pal().text_faint,
                    );
                    return resp.on_hover_text(e);
                }
                ui.put(Rect::from_center_size(rect.center(), Vec2::splat(18.0)), egui::Spinner::new().color(pal().text_faint));
            }
        }
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
    }

    /// Inline player (poster first) plus the file row for saving it.
    fn video_message(&mut self, ui: &mut egui::Ui, id: &str, file: &Attachment) {
        let poster = if file.thumb.is_some() && !self.video_has_player(id) {
            Some(self.image_view(ui, file, None, None, Vec2::new(480.0, 300.0)))
        } else {
            None
        };
        self.video_view(ui, id, file, poster);
        ui.add_space(4.0);
        self.file_card(ui, file, Icon::Play);
    }

    fn file_card(&mut self, ui: &mut egui::Ui, file: &Attachment, icon: Icon) {
        egui::Frame::new()
            .fill(pal().sidebar)
            .stroke(Stroke::new(1.0, pal().selected))
            .corner_radius(8)
            .inner_margin(Margin::same(10))
            .show(ui, |ui| {
                ui.set_width(360.0_f32.min(ui.available_width()));
                ui.horizontal(|ui| {
                    theme::icon_label(ui, icon, 26.0, pal().text_muted);
                    ui.add_space(4.0);
                    ui.vertical(|ui| {
                        ui.set_max_width(230.0);
                        ui.add(egui::Label::new(RichText::new(&file.name).strong().color(pal().text_strong)).truncate())
                            .on_hover_text(&file.name);
                        let mut meta = file.size.map(human_size).unwrap_or_default();
                        if file.parts.len() > 1 {
                            meta = format!("{meta} · {} parts", file.parts.len());
                        }
                        ui.label(RichText::new(meta).small().color(pal().text_faint));
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if theme::icon_button_sized(ui, Icon::Download, "Save to Downloads", false, false, 28.0).clicked() {
                            self.send(Cmd::Download { file: file.clone(), open: false });
                        }
                        if files::safe_to_open(&file.name, file.mime.as_deref())
                            && theme::icon_button_sized(ui, Icon::External, "Open", false, false, 28.0).clicked()
                        {
                            self.send(Cmd::Download { file: file.clone(), open: true });
                        }
                    });
                });
            });
    }

    fn embed(&mut self, ui: &mut egui::Ui, url: &str) {
        let preview = {
            let mut p = self.shared.previews.lock();
            match p.get(url) {
                None => {
                    p.insert(url.to_owned(), PreviewState::Loading);
                    drop(p);
                    self.send(Cmd::FetchPreview(url.to_owned()));
                    return;
                }
                Some(PreviewState::Ready(pr)) => pr.clone(),
                _ => return,
            }
        };
        ui.add_space(4.0);
        let resp = egui::Frame::new()
            .fill(pal().sidebar)
            .corner_radius(6)
            .inner_margin(Margin { left: 14, right: 12, top: 8, bottom: 10 })
            .show(ui, |ui| {
                ui.set_max_width(440.0_f32.min(ui.available_width()));
                if let Some(site) = &preview.site {
                    ui.label(RichText::new(site).small().color(pal().text_faint));
                }
                if let Some(title) = &preview.title {
                    let r = ui.add(egui::Link::new(RichText::new(title).strong().color(pal().text_strong))).on_hover_text(url);
                    if r.clicked() && markdown::is_web_link(url) {
                        let _ = open::that_detached(url);
                    }
                }
                if let Some(d) = &preview.description {
                    ui.add(egui::Label::new(RichText::new(d).small().color(pal().text_muted)).wrap());
                }
                if let Some(img) = &preview.image {
                    ui.add_space(4.0);
                    let att = Attachment {
                        name: preview.title.clone().unwrap_or_default(),
                        mime: None,
                        size: None,
                        source: MediaSource::Plain(OwnedMxcUri::from(img.as_str())),
                        thumb: None,
                        parts: Vec::new(),
                    };
                    if self.image_view(ui, &att, preview.image_w, preview.image_h, Vec2::new(400.0, 220.0)).clicked()
                        && markdown::is_web_link(url)
                    {
                        let _ = open::that_detached(url);
                    }
                }
            })
            .response;
        let r = resp.rect;
        ui.painter().rect_filled(
            Rect::from_min_size(r.min, Vec2::new(3.0, r.height())),
            CornerRadius { nw: 6, sw: 6, ne: 0, se: 0 },
            pal().text_faint,
        );
    }

    pub(super) fn chat_view(&mut self, ui: &mut egui::Ui, sel: &OwnedRoomId, compact: bool) {
        let Some(room) = self.room(sel).cloned() else { return };
        self.room_header(ui, &room, compact);
        egui::Panel::bottom(format!("composer-{compact}"))
            .resizable(false)
            .frame(egui::Frame::new().inner_margin(Margin { left: 16, right: 16, top: 0, bottom: 14 }))
            .show(ui, |ui| self.composer(ui, &room, compact));
        egui::CentralPanel::default().frame(egui::Frame::new()).show(ui, |ui| self.message_list(ui, &room));
    }

    fn upload_rows(&mut self, ui: &mut egui::Ui, rid: &OwnedRoomId) {
        let rows: Vec<_> = {
            let mut t = self.shared.transfers.lock();
            t.retain(|t| !(t.upload && matches!(t.state, TransferState::Done | TransferState::Cancelled)));
            t.iter()
                .filter(|t| t.upload && t.room.as_ref() == Some(rid))
                .map(|t| (t.id, t.name.clone(), t.done, t.total, t.state.clone(), t.note.clone(), t.cancel.clone()))
                .collect()
        };
        let mut dismiss = Vec::new();
        for (id, name, done, total, state, note, cancel) in rows {
            egui::Frame::new()
                .fill(pal().sidebar)
                .corner_radius(8)
                .inner_margin(Margin::symmetric(10, 8))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        theme::icon_label(ui, Icon::File, 18.0, pal().text_muted);
                        ui.vertical(|ui| {
                            ui.set_max_width((ui.available_width() - 40.0).max(100.0));
                            ui.horizontal(|ui| {
                                ui.add(egui::Label::new(RichText::new(&name).color(pal().text_strong)).truncate());
                                let line = match &state {
                                    TransferState::Failed(e) => RichText::new(format!("Upload failed: {e}")).small().color(pal().red),
                                    _ => RichText::new(format!("{} of {}", human_size(done), human_size(total)))
                                        .small()
                                        .color(pal().text_faint),
                                };
                                ui.label(line);
                            });
                            if state == TransferState::Running {
                                let frac = if total > 0 { done as f32 / total as f32 } else { 0.0 };
                                ui.add(egui::ProgressBar::new(frac).desired_height(5.0).fill(pal().text_muted));
                            }
                            if let Some(n) = &note {
                                ui.label(RichText::new(n).small().color(pal().text_faint));
                            }
                        });
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let tip = if state == TransferState::Running { "Cancel upload" } else { "Dismiss" };
                            if theme::icon_button_sized(ui, Icon::Close, tip, false, false, 22.0).clicked() {
                                cancel.store(true, Ordering::Relaxed);
                                if state != TransferState::Running {
                                    dismiss.push(id);
                                }
                            }
                        });
                    });
                });
            ui.add_space(4.0);
        }
        if !dismiss.is_empty() {
            self.shared.transfers.lock().retain(|t| !dismiss.contains(&t.id));
        }
    }

    fn edit_last(&mut self, rid: &OwnedRoomId) {
        let Some(tl) = self.timelines.get(rid) else { return };
        let found = tl.items.iter().rev().find(|i| i.can_edit).and_then(|i| match (&i.body, &i.event_id) {
            (Body::Text { text, .. }, Some(eid)) => Some((eid.clone(), text.clone())),
            _ => None,
        });
        if let Some((eid, text)) = found {
            self.chat.editing = Some((rid.clone(), eid));
            self.chat.reply_to = None;
            self.composer = text;
        }
    }

    fn composer(&mut self, ui: &mut egui::Ui, room: &RoomEntry, compact: bool) {
        let rid = room.id.clone();
        // Who's typing.
        let typing = self.shared.typing.lock().get(&rid).cloned().unwrap_or_default();
        let (r, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 20.0), Sense::hover());
        if !typing.is_empty() {
            let t = match typing.len() {
                1 => format!("{} is typing…", typing[0]),
                2 => format!("{} and {} are typing…", typing[0], typing[1]),
                n => format!("{n} people are typing…"),
            };
            ui.painter().text(r.left_center(), Align2::LEFT_CENTER, t, FontId::proportional(12.0), pal().text_muted);
        }
        self.upload_rows(ui, &rid);

        let mut cancel_bar = false;
        let bar = self
            .chat
            .reply_to
            .as_ref()
            .filter(|(r, _)| r == &rid)
            .map(|(_, p)| (Icon::Reply, format!("Replying to {}", p.sender_name), p.text.clone()))
            .or_else(|| {
                self.chat
                    .editing
                    .as_ref()
                    .filter(|(r, _)| r == &rid)
                    .map(|_| (Icon::Edit, "Editing message".to_owned(), "Esc to cancel · Enter to save".to_owned()))
            });
        let has_bar = bar.is_some();
        if let Some((icon, title, sub)) = bar {
            egui::Frame::new()
                .fill(pal().sidebar)
                .corner_radius(CornerRadius { nw: 8, ne: 8, sw: 0, se: 0 })
                .inner_margin(Margin::symmetric(12, 6))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        theme::icon_label(ui, icon, 13.0, pal().text_muted);
                        ui.label(RichText::new(title).small().strong().color(pal().text));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if theme::icon_button_sized(ui, Icon::Close, "Cancel", false, false, 20.0).clicked() {
                                cancel_bar = true;
                            }
                            ui.add(egui::Label::new(RichText::new(sub).small().color(pal().text_faint)).truncate());
                        });
                    });
                });
        }

        let id = egui::Id::unique(("composer", compact, rid.as_str()));
        let focused = ui.memory(|m| m.has_focus(id));
        let mut submit = false;
        if focused && !self.modal_open() {
            submit = ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter));
            if ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
                cancel_bar = true;
            }
            if self.composer.is_empty()
                && self.chat.editing.is_none()
                && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::ArrowUp))
            {
                self.edit_last(&rid);
            }
        }
        let mut changed = false;
        let radius = if has_bar { CornerRadius { nw: 0, ne: 0, sw: 8, se: 8 } } else { CornerRadius::same(8) };
        egui::Frame::new().fill(pal().input).corner_radius(radius).inner_margin(Margin::symmetric(10, 8)).show(ui, |ui| {
            ui.horizontal(|ui| {
                if theme::icon_button_sized(ui, Icon::Attach, "Upload files (or drop / paste them)", false, false, 26.0).clicked() {
                    self.send(Cmd::PickFiles(rid.clone()));
                }
                ui.add_space(4.0);
                let hint = if self.chat.editing.is_some() { "Edit message".to_owned() } else { format!("Message {}", room.name) };
                let resp = ui.add(
                    egui::TextEdit::multiline(&mut self.composer)
                        .id(id)
                        .desired_rows(1)
                        .frame(egui::Frame::NONE)
                        .desired_width(f32::INFINITY)
                        // Same height as the attach button, text centred in it.
                        .min_size(Vec2::new(0.0, 26.0))
                        .align(egui::Align2::LEFT_CENTER)
                        .margin(Margin::symmetric(2, 0))
                        .hint_text(hint),
                );
                changed = resp.changed();
            });
        });

        if cancel_bar {
            if self.chat.editing.take().is_some() {
                self.composer.clear();
            }
            self.chat.reply_to = None;
        }
        if changed && self.prefs.typing_notices {
            let now = ui.input(|i| i.time);
            if self.composer.trim().is_empty() {
                if self.chat.typing_sent.take().is_some() {
                    self.send(Cmd::Typing { room: rid.clone(), typing: false });
                }
            } else if self.chat.typing_sent.as_ref().is_none_or(|(r, t)| r != &rid || now - t > 4.0) {
                self.chat.typing_sent = Some((rid.clone(), now));
                self.send(Cmd::Typing { room: rid.clone(), typing: true });
            }
        }
        if submit {
            let body = self.composer.trim().to_owned();
            if !body.is_empty() {
                match self.chat.editing.take() {
                    Some((_, eid)) => self.send(Cmd::Edit { room: rid.clone(), event_id: eid, body }),
                    None => {
                        let reply_to = self.chat.reply_to.take().filter(|(r, _)| r == &rid).map(|(_, p)| p.event_id);
                        self.send(Cmd::Send { room: rid.clone(), body, reply_to });
                    }
                }
                self.composer.clear();
                self.chat.typing_sent = None;
            }
        }
    }

    fn message_list(&mut self, ui: &mut egui::Ui, room: &RoomEntry) {
        let rid = room.id.clone();
        let tl = self.timelines.remove(&rid).unwrap_or_default();
        let mut want_older = false;
        let busy = tl.paginating || self.chat.loading_older.contains(&rid);
        let out = egui::ScrollArea::vertical()
            .id_salt(("messages", rid.as_str()))
            .stick_to_bottom(true)
            .auto_shrink([false; 2])
            .show(ui, |ui| {
                ui.add_space(8.0);
                if !tl.at_start {
                    ui.vertical_centered(|ui| {
                        if busy {
                            ui.add(egui::Spinner::new().color(pal().text_faint));
                        } else if ui.button("Load older messages").clicked() {
                            want_older = true;
                        }
                    });
                } else if !tl.items.is_empty() {
                    egui::Frame::new().inner_margin(Margin::symmetric(16, 12)).show(ui, |ui| {
                        ui.label(RichText::new(&room.name).size(20.0).strong().color(pal().text_strong));
                        ui.label(RichText::new("This is the start of the room.").color(pal().text_faint));
                    });
                }
                let mut prev: Option<(String, u64)> = None;
                for it in &tl.items {
                    if matches!(it.body, Body::DayDivider) {
                        day_divider(ui, it.ts_ms);
                        prev = None;
                        continue;
                    }
                    let is_msg = !matches!(it.body, Body::Info(_));
                    let grouped = is_msg
                        && it.reply.is_none()
                        && prev.as_ref().is_some_and(|(s, t)| s == &it.sender && it.ts_ms.saturating_sub(*t) < 7 * 60_000);
                    self.draw_item(ui, &rid, it, grouped);
                    prev = if is_msg { Some((it.sender.clone(), it.ts_ms)) } else { None };
                }
                ui.add_space(8.0);
            });
        // Scrolling up at the top loads older messages.
        let scrolling_up = ui.input(|i| i.smooth_scroll_delta.y > 0.0);
        if scrolling_up && out.state.clamped_offset().y < 40.0 && !tl.at_start && !busy {
            want_older = true;
        }
        if want_older {
            self.chat.loading_older.insert(rid.clone());
            self.send(Cmd::LoadOlder(rid.clone()));
        }
        if self.window_focused {
            if let Some(last) = tl.items.iter().rev().find_map(|i| i.event_id.clone()) {
                if self.chat.read_marked.get(&rid) != Some(&last) {
                    self.chat.read_marked.insert(rid.clone(), last);
                    self.send(Cmd::MarkRead { room: rid.clone(), public: self.prefs.public_receipts });
                }
            }
        }
        self.timelines.insert(rid, tl);
    }

    fn draw_item(&mut self, ui: &mut egui::Ui, rid: &OwnedRoomId, it: &Item, grouped: bool) {
        let top = if grouped { 2 } else { 12 };
        let inner = egui::Frame::new().inner_margin(Margin { left: 16, right: 16, top, bottom: 2 }).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            let bg = ui.painter().add(egui::Shape::Noop);
            ui.horizontal_top(|ui| {
                if grouped || matches!(it.body, Body::Info(_)) {
                    ui.add_space(44.0);
                } else {
                    theme::avatar(ui, &it.sender, &it.sender_name, 36.0, false);
                    ui.add_space(8.0);
                }
                ui.vertical(|ui| {
                    ui.set_max_width(ui.available_width());
                    if !grouped && !matches!(it.body, Body::Info(_)) {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(&it.sender_name).strong().color(pal().text_strong)).on_hover_text(&it.sender);
                            ui.label(RichText::new(fmt_time(it.ts_ms)).small().color(pal().text_faint));
                        });
                    }
                    if let Some(r) = &it.reply {
                        ui.horizontal(|ui| {
                            theme::icon_label(ui, Icon::Reply, 12.0, pal().text_faint);
                            ui.label(RichText::new(&r.sender_name).small().strong().color(pal().text_muted));
                            ui.add(egui::Label::new(RichText::new(&r.text).small().color(pal().text_faint)).truncate());
                        });
                    }
                    self.body(ui, it);
                    if it.thread_replies > 0 {
                        let n = it.thread_replies;
                        ui.label(
                            RichText::new(format!("{n} {} in a thread", if n == 1 { "reply" } else { "replies" }))
                                .small()
                                .color(pal().text_muted),
                        );
                    }
                    match &it.send {
                        SendState::Sent => {}
                        SendState::Sending => {
                            ui.label(RichText::new("Sending…").small().color(pal().text_faint));
                        }
                        SendState::Failed(e) => {
                            ui.label(RichText::new(format!("Not sent: {e}")).small().color(pal().red));
                        }
                    }
                    if !it.reactions.is_empty() {
                        self.reactions(ui, rid, it);
                    }
                });
            });
            bg
        });
        let rect = inner.response.rect;
        let pointer = ui.input(|i| i.pointer.hover_pos());
        let over_toolbar =
            self.chat.toolbar.as_ref().is_some_and(|(id, r)| id == &it.id && pointer.is_some_and(|p| r.contains(p)));
        let hovered = !self.modal_open()
            && (over_toolbar || pointer.is_some_and(|p| rect.contains(p) && ui.clip_rect().contains(p)));
        if hovered && !matches!(it.body, Body::Info(_)) {
            ui.painter().set(inner.inner, egui::Shape::rect_filled(rect, 0.0, row_hover()));
            if grouped {
                ui.painter().text(
                    Pos2::new(rect.left() + 16.0, rect.top() + 4.0),
                    Align2::LEFT_TOP,
                    fmt_time(it.ts_ms),
                    FontId::proportional(10.0),
                    pal().text_faint,
                );
            }
            self.row_toolbar(ui, rid, it, rect);
        } else if self.chat.toolbar.as_ref().is_some_and(|(id, _)| id == &it.id) {
            self.chat.toolbar = None;
        }
    }

    fn body(&mut self, ui: &mut egui::Ui, it: &Item) {
        let caption = |app: &mut App, ui: &mut egui::Ui, c: &Option<String>| {
            if let Some(c) = c {
                let d = app.doc_for(&format!("{}-cap", it.id), c);
                markdown::show(ui, &d, pal().text, 14.5, false);
            }
        };
        match &it.body {
            Body::Text { text, kind } => {
                let (color, italic) = match kind {
                    TextKind::Notice => (pal().text_muted, false),
                    TextKind::Emote => (pal().text, true),
                    TextKind::Text => (pal().text, false),
                };
                let shown = if *kind == TextKind::Emote { format!("{} {text}", it.sender_name) } else { text.clone() };
                if it.big_emoji && *kind == TextKind::Text {
                    if let Some(parts) = split_emoji(text) {
                        let texs: Option<Vec<_>> = parts.iter().map(|e| self.emoji_tex(ui.ctx(), e)).collect();
                        if let Some(texs) = texs {
                            ui.horizontal_wrapped(|ui| {
                                for t in texs {
                                    ui.add(egui::Image::new(&t).fit_to_exact_size(Vec2::splat(40.0)));
                                }
                            });
                            if it.edited {
                                ui.label(RichText::new("(edited)").small().color(pal().text_faint));
                            }
                            return;
                        }
                    }
                }
                let size = if it.big_emoji { 34.0 } else { 14.5 };
                let doc = self.doc_for(&it.id, &shown);
                markdown::show(ui, &doc, color, size, italic);
                if it.edited {
                    ui.label(RichText::new("(edited)").small().color(pal().text_faint));
                }
                if self.prefs.link_previews && !self.shared.previews_off.load(Ordering::Relaxed) {
                    for url in doc.links.iter().take(2) {
                        if markdown::is_room_link(url) {
                            self.invite_card(ui, url);
                        } else {
                            self.embed(ui, url);
                        }
                    }
                }
            }
            Body::Image { file, caption: cap, w, h } => {
                let r = self.image_view(ui, file, *w, *h, Vec2::new(420.0, 320.0)).on_hover_text(&file.name);
                if r.clicked() {
                    self.chat.lightbox = Some(file.clone());
                }
                caption(self, ui, cap);
            }
            Body::Sticker { file } => {
                self.image_view(ui, file, None, None, Vec2::splat(180.0));
            }
            Body::Video { file, caption: cap } => {
                self.video_message(ui, &it.id, file);
                caption(self, ui, cap);
            }
            Body::Audio { file, caption: cap } => {
                self.file_card(ui, file, Icon::Speaker);
                caption(self, ui, cap);
            }
            Body::File { file, caption: cap } if crate::model3d::is_model(&file.name) => {
                self.model_message(ui, &it.id, file);
                ui.add_space(4.0);
                self.file_card(ui, file, Icon::Cube);
                caption(self, ui, cap);
            }
            Body::File { file, caption: cap } if file.mime.as_deref().is_some_and(|m| m.starts_with("video/")) => {
                self.video_message(ui, &it.id, file);
                caption(self, ui, cap);
            }
            Body::File { file, caption: cap } => {
                self.file_card(ui, file, Icon::File);
                caption(self, ui, cap);
            }
            Body::Redacted => {
                ui.label(RichText::new("Message deleted").italics().color(pal().text_faint));
            }
            Body::Utd => {
                ui.label(
                    RichText::new("Can't decrypt this message yet. If it stays like this, enter your recovery key in Settings.")
                        .italics()
                        .color(pal().text_faint),
                );
            }
            Body::Info(t) => {
                ui.label(RichText::new(format!("{t} · {}", fmt_time(it.ts_ms))).small().color(pal().text_faint));
            }
            Body::DayDivider => {}
        }
    }

    fn reactions(&mut self, ui: &mut egui::Ui, rid: &OwnedRoomId, it: &Item) {
        let Some(eid) = it.event_id.clone() else { return };
        ui.add_space(2.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            for r in &it.reactions {
                let (fill, stroke) = if r.mine {
                    (pal().selected, Stroke::new(1.0, pal().text_muted))
                } else {
                    (pal().sidebar, Stroke::new(1.0, pal().selected))
                };
                let btn = match self.emoji_tex(ui.ctx(), &r.key) {
                    Some(t) => egui::Button::image_and_text(
                        egui::Image::new(&t).fit_to_exact_size(Vec2::splat(16.0)),
                        RichText::new(r.count.to_string()).size(13.0).color(pal().text),
                    ),
                    None => egui::Button::new(RichText::new(format!("{}  {}", r.key, r.count)).size(13.0).color(pal().text)),
                };
                let b = ui
                    .add(btn.fill(fill).stroke(stroke).corner_radius(8).min_size(Vec2::new(0.0, 24.0)))
                    .on_hover_text(format!("{} · {}", r.key, r.names.join(", ")));
                if b.clicked() {
                    self.send(Cmd::React { room: rid.clone(), event_id: eid.clone(), key: r.key.clone() });
                }
            }
            let b = theme::icon_button_sized(ui, Icon::Smile, "Add reaction", false, false, 24.0);
            if b.clicked() {
                self.chat.react_for = Some((rid.clone(), eid.clone(), b.rect.left_bottom()));
            }
        });
    }

    fn row_toolbar(&mut self, ui: &mut egui::Ui, rid: &OwnedRoomId, it: &Item, rect: Rect) {
        let Some(eid) = it.event_id.clone() else { return };
        let live = !matches!(it.body, Body::Redacted | Body::Utd | Body::Info(_) | Body::DayDivider);
        let can_delete = it.own && !matches!(it.body, Body::Redacted);
        let n = [live, it.can_reply, it.can_edit, can_delete].iter().filter(|x| **x).count();
        if n == 0 {
            return;
        }
        let w = n as f32 * 30.0 + 8.0;
        let pos = Pos2::new(rect.right() - w - 16.0, rect.top() - 12.0);
        let mut act: Option<u8> = None;
        let mut react_pos = pos;
        let area = egui::Area::new(egui::Id::unique(("row-tools", it.id.as_str())))
            .order(Order::Foreground)
            .fixed_pos(pos)
            .show(ui.ctx(), |ui| {
                egui::Frame::new()
                    .fill(pal().sidebar)
                    .stroke(Stroke::new(1.0, pal().selected))
                    .corner_radius(6)
                    .inner_margin(Margin::same(3))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 2.0;
                            if live {
                                let b = theme::icon_button_sized(ui, Icon::Smile, "Add reaction", false, false, 28.0);
                                if b.clicked() {
                                    act = Some(0);
                                    react_pos = b.rect.left_bottom();
                                }
                            }
                            if it.can_reply && theme::icon_button_sized(ui, Icon::Reply, "Reply", false, false, 28.0).clicked() {
                                act = Some(1);
                            }
                            if it.can_edit && theme::icon_button_sized(ui, Icon::Edit, "Edit", false, false, 28.0).clicked() {
                                act = Some(2);
                            }
                            if can_delete && theme::icon_button_sized(ui, Icon::Trash, "Delete", false, false, 28.0).clicked() {
                                act = Some(3);
                            }
                        });
                    });
            });
        self.chat.toolbar = Some((it.id.clone(), area.response.rect));
        match act {
            Some(0) => self.chat.react_for = Some((rid.clone(), eid, react_pos)),
            Some(1) => {
                let text = match &it.body {
                    Body::Text { text, .. } => text.lines().next().unwrap_or("").chars().take(120).collect(),
                    Body::Image { .. } => "Image".into(),
                    Body::Video { .. } => "Video".into(),
                    Body::Audio { .. } => "Audio".into(),
                    Body::File { file, .. } => format!("File: {}", file.name),
                    _ => String::new(),
                };
                self.chat.editing = None;
                self.chat.reply_to =
                    Some((rid.clone(), ReplyPreview { event_id: eid, sender_name: it.sender_name.clone(), text }));
                ui.ctx().memory_mut(|m| m.request_focus(egui::Id::unique(("composer", false, rid.as_str()))));
            }
            Some(2) => {
                if let Body::Text { text, .. } = &it.body {
                    self.chat.reply_to = None;
                    self.chat.editing = Some((rid.clone(), eid));
                    self.composer = text.clone();
                    ui.ctx().memory_mut(|m| m.request_focus(egui::Id::unique(("composer", false, rid.as_str()))));
                }
            }
            Some(3) => self.chat.confirm_delete = Some((rid.clone(), eid)),
            _ => {}
        }
    }

    // ───────────────────────────── overlays ─────────────────────────────

    /// Dialogs and overlays of the chat; call once per frame after the main area.
    pub(super) fn chat_overlays(&mut self, ctx: &egui::Context) {
        self.drops_and_paste(ctx);
        self.react_picker(ctx);
        self.delete_dialog(ctx);
        self.oversize_dialog(ctx);
        self.lightbox(ctx);
        self.download_toasts(ctx);
    }

    fn drops_and_paste(&mut self, ctx: &egui::Context) {
        let (dropped, hovering, pasted) = ctx.input(|i| {
            (
                i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).collect::<Vec<_>>(),
                !i.raw.hovered_files.is_empty(),
                i.events
                    .iter()
                    .filter_map(|e| match e {
                        egui::Event::PasteImage(img) => Some(img.clone()),
                        _ => None,
                    })
                    .collect::<Vec<_>>(),
            )
        });
        let Some(room) = self.selected.clone() else { return };
        if hovering {
            let name = self.room(&room).map(|r| r.name.clone()).unwrap_or_default();
            let screen = ctx.content_rect();
            egui::Area::new(egui::Id::unique("drop-overlay")).order(Order::Foreground).fixed_pos(screen.min).show(ctx, |ui| {
                let (r, _) = ui.allocate_exact_size(screen.size(), Sense::hover());
                ui.painter().rect_filled(r, 0.0, Color32::from_black_alpha(200));
                ui.painter().rect_stroke(r.shrink(24.0), 12, Stroke::new(2.0, pal().text_muted), egui::StrokeKind::Inside);
                ui.painter().text(
                    r.center(),
                    Align2::CENTER_CENTER,
                    format!("Drop to upload to {name}"),
                    FontId::proportional(22.0),
                    pal().text_strong,
                );
            });
        }
        for p in dropped {
            self.queue_upload(&room, p);
        }
        for img in pasted {
            match files::save_pasted_image(&img) {
                Ok(p) => self.queue_upload(&room, p),
                Err(e) => self.errors.push(format!("Couldn't paste the image: {e:#}")),
            }
        }
    }

    fn react_picker(&mut self, ctx: &egui::Context) {
        let Some((room, eid, pos)) = self.chat.react_for.clone() else { return };
        let mut pick: Option<String> = None;
        let area = egui::Area::new(egui::Id::unique("react-picker"))
            .order(Order::Foreground)
            .fixed_pos(pos)
            .pivot(Align2::RIGHT_TOP)
            .constrain(true)
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(pal().sidebar)
                    .stroke(Stroke::new(1.0, pal().selected))
                    .corner_radius(8)
                    .inner_margin(Margin::same(8))
                    .show(ui, |ui| {
                        egui::Grid::new("react-grid").spacing(Vec2::splat(2.0)).show(ui, |ui| {
                            for (i, e) in QUICK_REACTIONS.iter().enumerate() {
                                let b = match self.emoji_tex(ui.ctx(), e) {
                                    Some(t) => egui::Button::image(egui::Image::new(&t).fit_to_exact_size(Vec2::splat(24.0))),
                                    None => egui::Button::new(RichText::new(*e).size(20.0)),
                                };
                                if ui.add(b.frame(false).min_size(Vec2::splat(32.0))).clicked() {
                                    pick = Some((*e).to_owned());
                                }
                                if i % 8 == 7 {
                                    ui.end_row();
                                }
                            }
                        });
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            let r = ui.add(
                                egui::TextEdit::singleline(&mut self.chat.react_custom)
                                    .desired_width(150.0)
                                    .align(egui::Align2::LEFT_CENTER)
                                    .hint_text("Any emoji or text"),
                            );
                            let enter = r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                            if (ui.button("React").clicked() || enter) && !self.chat.react_custom.trim().is_empty() {
                                pick = Some(self.chat.react_custom.trim().chars().take(32).collect());
                            }
                        });
                    });
            });
        let pointer = ctx.input(|i| i.pointer.interact_pos());
        let clicked_outside = ctx.input(|i| i.pointer.any_pressed()) && pointer.is_some_and(|p| !area.response.rect.contains(p));
        if let Some(key) = pick {
            self.send(Cmd::React { room, event_id: eid, key });
            self.chat.react_for = None;
            self.chat.react_custom.clear();
        } else if clicked_outside || ctx.input(|i| i.key_pressed(Key::Escape)) {
            self.chat.react_for = None;
        }
    }

    fn delete_dialog(&mut self, ctx: &egui::Context) {
        let Some((room, eid)) = self.chat.confirm_delete.clone() else { return };
        let mut close = false;
        egui::Window::new(RichText::new("Delete message?").strong().size(16.0))
            .collapsible(false)
            .resizable(false)
            .pivot(egui::Align2::CENTER_CENTER).default_pos(ctx.content_rect().center()).constrain(true).movable(true)
            .fixed_size(Vec2::new(360.0, 0.0))
            .frame(egui::Frame::window(&ctx.global_style()).inner_margin(Margin::same(20)))
            .show(ctx, |ui| {
                ui.label(RichText::new("This removes the message for everyone. It can't be undone.").color(pal().text_muted));
                ui.add_space(12.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if theme::pill(ui, "Delete", pal().red).clicked() {
                        self.send(Cmd::Redact { room: room.clone(), event_id: eid.clone() });
                        close = true;
                    }
                    if ui.button("Cancel").clicked() {
                        close = true;
                    }
                });
            });
        if close || ctx.input(|i| i.key_pressed(Key::Escape)) {
            self.chat.confirm_delete = None;
        }
    }

    fn oversize_dialog(&mut self, ctx: &egui::Context) {
        let Some(o) = self.chat.oversize.first() else { return };
        let name = o.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let size = o.size;
        let waiting = self.chat.oversize.len() - 1;
        let limit = self.upload_limit();
        let part = self.part_limit();
        let mut choice: Option<bool> = None;
        egui::Window::new(RichText::new("This file is over the upload limit").strong().size(16.0))
            .collapsible(false)
            .resizable(false)
            .pivot(egui::Align2::CENTER_CENTER).default_pos(ctx.content_rect().center()).constrain(true).movable(true)
            .fixed_size(Vec2::new(440.0, 0.0))
            .frame(egui::Frame::window(&ctx.global_style()).inner_margin(Margin::same(20)))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    theme::icon_label(ui, Icon::File, 18.0, pal().text_muted);
                    ui.add(egui::Label::new(RichText::new(&name).strong().color(pal().text_strong)).truncate());
                    ui.label(RichText::new(human_size(size)).color(pal().text_muted));
                });
                ui.add_space(8.0);
                ui.label(
                    RichText::new(format!(
                        "It's beyond the {} default limit. You can still upload it: it will take a while and uses space on your server.",
                        human_size(limit)
                    ))
                    .color(pal().text),
                );
                ui.add_space(4.0);
                ui.label(
                    RichText::new(format!(
                        "Files over {} are sent in parts that only Kite can download; Element can't open them. You can change the limit in Settings.",
                        human_size(part)
                    ))
                    .small()
                    .color(pal().text_faint),
                );
                if waiting > 0 {
                    ui.label(RichText::new(format!("{waiting} more large file(s) waiting after this one.")).small().color(pal().text_faint));
                }
                ui.add_space(12.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if theme::pill(ui, "Upload anyway", pal().accent).clicked() {
                        choice = Some(true);
                    }
                    if ui.button("Cancel").clicked() {
                        choice = Some(false);
                    }
                });
            });
        if ctx.input(|i| i.key_pressed(Key::Escape)) {
            choice = Some(false);
        }
        if let Some(go) = choice {
            let o = self.chat.oversize.remove(0);
            if go {
                if self.offer_compress(&o.path, o.size) {
                    self.video.big.push(video_ui::VideoBig { room: o.room, path: o.path, size: o.size, reply_to: o.reply_to });
                } else {
                    self.send(Cmd::Upload { room: o.room, path: o.path, reply_to: o.reply_to, compress: false });
                }
            }
        }
    }

    fn lightbox(&mut self, ctx: &egui::Context) {
        let Some(file) = self.chat.lightbox.clone() else { return };
        let full = format!("full:{}", file.key());
        self.ensure_image(ctx, &full, &file.source, None, file.size, 4096);
        let tex = self.chat.textures.get(&full).or_else(|| self.chat.textures.get(&file.key())).cloned();
        let screen = ctx.content_rect();
        let mut close = ctx.input(|i| i.key_pressed(Key::Escape));
        egui::Area::new(egui::Id::unique("lightbox")).order(Order::Foreground).fixed_pos(screen.min).show(ctx, |ui| {
            let (rect, backdrop) = ui.allocate_exact_size(screen.size(), Sense::click());
            ui.painter().rect_filled(rect, 0.0, Color32::from_black_alpha(230));
            let area = rect.shrink2(Vec2::new(40.0, 64.0));
            match &tex {
                Some(t) => {
                    let s = t.resolution_vec2();
                    let k = (area.width() / s.x).min(area.height() / s.y).min(if self.chat.textures.contains_key(&full) { 1.0 } else { 8.0 });
                    let r = Rect::from_center_size(area.center(), s * k);
                    egui::Image::new(t).corner_radius(4).paint_at(ui, r);
                }
                None => {
                    ui.put(Rect::from_center_size(area.center(), Vec2::splat(28.0)), egui::Spinner::new().color(pal().text_muted));
                }
            }
            if let Some(e) = self.image_failed(&full) {
                ui.painter().text(area.center_bottom(), Align2::CENTER_BOTTOM, format!("Full size failed: {e}"), FontId::proportional(12.0), pal().text_faint);
            }
            ui.painter().text(
                Pos2::new(rect.left() + 20.0, rect.top() + 24.0),
                Align2::LEFT_CENTER,
                &file.name,
                FontId::proportional(14.0),
                pal().text_strong,
            );
            let bar = Rect::from_min_size(Pos2::new(rect.right() - 120.0, rect.top() + 8.0), Vec2::new(110.0, 32.0));
            ui.scope_builder(egui::UiBuilder::new().max_rect(bar).layout(Layout::right_to_left(Align::Center)), |ui| {
                if theme::icon_button_sized(ui, Icon::Close, "Close (Esc)", false, false, 30.0).clicked() {
                    close = true;
                }
                if files::safe_to_open(&file.name, file.mime.as_deref())
                    && theme::icon_button_sized(ui, Icon::External, "Open in your image viewer", false, false, 30.0).clicked()
                {
                    self.send(Cmd::Download { file: file.clone(), open: true });
                }
                if theme::icon_button_sized(ui, Icon::Download, "Save to Downloads", false, false, 30.0).clicked() {
                    self.send(Cmd::Download { file: file.clone(), open: false });
                }
            });
            if backdrop.clicked() {
                close = true;
            }
        });
        if close {
            self.chat.lightbox = None;
        }
    }

    fn download_toasts(&mut self, ctx: &egui::Context) {
        let rows: Vec<_> = {
            let mut t = self.shared.transfers.lock();
            t.retain(|t| t.upload || !(t.state == TransferState::Cancelled || (t.state == TransferState::Done && t.auto_dismiss)));
            t.iter()
                .filter(|t| !t.upload)
                .map(|t| (t.id, t.name.clone(), t.done, t.total, t.state.clone(), t.path.clone(), t.cancel.clone()))
                .collect()
        };
        if rows.is_empty() {
            return;
        }
        let mut dismiss = Vec::new();
        egui::Area::new(egui::Id::unique("downloads"))
            .order(Order::Foreground)
            .anchor(Align2::RIGHT_TOP, Vec2::new(-16.0, 64.0))
            .show(ctx, |ui| {
                for (id, name, done, total, state, path, cancel) in rows {
                    egui::Frame::new()
                        .fill(pal().sidebar)
                        .stroke(Stroke::new(1.0, pal().selected))
                        .corner_radius(8)
                        .inner_margin(Margin::same(10))
                        .show(ui, |ui| {
                            ui.set_width(320.0);
                            ui.horizontal(|ui| {
                                theme::icon_label(ui, Icon::Download, 16.0, pal().text_muted);
                                ui.add(egui::Label::new(RichText::new(&name).color(pal().text_strong)).truncate());
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    let tip = if state == TransferState::Running { "Cancel" } else { "Dismiss" };
                                    if theme::icon_button_sized(ui, Icon::Close, tip, false, false, 20.0).clicked() {
                                        cancel.store(true, Ordering::Relaxed);
                                        dismiss.push(id);
                                    }
                                });
                            });
                            match &state {
                                TransferState::Running => {
                                    let frac = if total > 0 { done as f32 / total as f32 } else { 0.0 };
                                    ui.add(egui::ProgressBar::new(frac).desired_height(5.0).fill(pal().text_muted));
                                    ui.label(RichText::new(format!("{} of {}", human_size(done), human_size(total))).small().color(pal().text_faint));
                                }
                                TransferState::Done => {
                                    ui.horizontal(|ui| {
                                        ui.label(RichText::new("Saved to Downloads").small().color(pal().green));
                                        if let Some(p) = &path {
                                            if ui.small_button("Show in folder").clicked() {
                                                if let Some(dir) = p.parent() {
                                                    let _ = open::that_detached(dir);
                                                }
                                            }
                                            if files::safe_to_open(&name, None) && ui.small_button("Open").clicked() {
                                                let _ = open::that_detached(p);
                                            }
                                        }
                                    });
                                }
                                TransferState::Failed(e) => {
                                    ui.add(egui::Label::new(RichText::new(format!("Download failed: {e}")).small().color(pal().red)).wrap());
                                }
                                TransferState::Cancelled => {}
                            }
                        });
                    ui.add_space(6.0);
                }
            });
        if !dismiss.is_empty() {
            self.shared.transfers.lock().retain(|t| !dismiss.contains(&t.id));
        }
    }
}

fn day_divider(ui: &mut egui::Ui, ts: u64) {
    let (r, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 30.0), Sense::hover());
    let p = ui.painter();
    let galley = p.layout_no_wrap(fmt_day(ts), FontId::proportional(11.5), pal().text_faint);
    let half = galley.size().x / 2.0 + 10.0;
    let y = r.center().y;
    let stroke = Stroke::new(1.0, pal().selected);
    p.hline((r.left() + 16.0)..=(r.center().x - half), y, stroke);
    p.hline((r.center().x + half)..=(r.right() - 16.0), y, stroke);
    p.galley(Pos2::new(r.center().x - galley.size().x / 2.0, y - galley.size().y / 2.0), galley, pal().text_faint);
}

/// Renders a mock chat screen offscreen (software rasteriser, no window) for eyeballing:
/// `CHAT_SHOT=/path/out.png cargo test chat_screenshot -- --ignored`
#[cfg(test)]
mod shot {
    use super::*;
    use crate::{
        shared::{Preview, Transfer},
        types::{Reaction, RoomKind},
    };
    use eframe::egui::{TextureId, epaint::Primitive};

    fn item(id: &str, sender: &str, name: &str, ts: u64, body: Body) -> Item {
        Item {
            id: id.into(),
            event_id: Some(format!("$ev{id}")),
            sender: sender.into(),
            sender_name: name.into(),
            ts_ms: ts,
            own: sender == "@me:x",
            body,
            edited: false,
            reply: None,
            reactions: Vec::new(),
            send: SendState::Sent,
            can_edit: sender == "@me:x",
            can_reply: true,
            thread_replies: 0,
            big_emoji: false,
        }
    }

    fn text(t: &str) -> Body {
        Body::Text { text: t.into(), kind: TextKind::Text }
    }

    fn att(name: &str, mxc: &str, size: u64, parts: usize) -> Attachment {
        Attachment {
            name: name.into(),
            mime: None,
            size: Some(size),
            source: MediaSource::Plain(OwnedMxcUri::from(mxc)),
            thumb: None,
            parts: (0..parts).map(|i| format!("mxc://x/p{i}")).collect(),
        }
    }

    fn rasterise(prims: Vec<egui::ClippedPrimitive>, tex: &HashMap<TextureId, (usize, usize, Vec<Color32>)>, w: usize, h: usize) -> Vec<[f32; 3]> {
        let bg = pal().rail;
        let mut px = vec![[bg.r() as f32, bg.g() as f32, bg.b() as f32]; w * h];
        for cp in prims {
            let Primitive::Mesh(m) = cp.primitive else { continue };
            let Some((tw, th, tpx)) = tex.get(&m.texture_id) else { continue };
            let clip = cp.clip_rect;
            for t in m.indices.chunks(3) {
                let v = [&m.vertices[t[0] as usize], &m.vertices[t[1] as usize], &m.vertices[t[2] as usize]];
                let (a, b, c) = (v[0].pos, v[1].pos, v[2].pos);
                let area = (b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x);
                if area.abs() < 1e-6 {
                    continue;
                }
                let minx = a.x.min(b.x).min(c.x).max(clip.min.x).floor().max(0.0) as usize;
                let maxx = (a.x.max(b.x).max(c.x).min(clip.max.x).ceil() as usize).min(w);
                let miny = a.y.min(b.y).min(c.y).max(clip.min.y).floor().max(0.0) as usize;
                let maxy = (a.y.max(b.y).max(c.y).min(clip.max.y).ceil() as usize).min(h);
                for y in miny..maxy {
                    for x in minx..maxx {
                        let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
                        let w0 = ((b.x - fx) * (c.y - fy) - (b.y - fy) * (c.x - fx)) / area;
                        let w1 = ((c.x - fx) * (a.y - fy) - (c.y - fy) * (a.x - fx)) / area;
                        let w2 = 1.0 - w0 - w1;
                        if w0 < 0.0 || w1 < 0.0 || w2 < 0.0 {
                            continue;
                        }
                        let col = |f: fn(&Color32) -> u8| {
                            w0 * f(&v[0].color) as f32 + w1 * f(&v[1].color) as f32 + w2 * f(&v[2].color) as f32
                        };
                        let u = w0 * v[0].uv.x + w1 * v[1].uv.x + w2 * v[2].uv.x;
                        let vv = w0 * v[0].uv.y + w1 * v[1].uv.y + w2 * v[2].uv.y;
                        let tx = ((u * *tw as f32) as usize).min(tw - 1);
                        let ty = ((vv * *th as f32) as usize).min(th - 1);
                        let s = tpx[ty * tw + tx];
                        let sr = col(Color32::r) * s.r() as f32 / 255.0;
                        let sg = col(Color32::g) * s.g() as f32 / 255.0;
                        let sb = col(Color32::b) * s.b() as f32 / 255.0;
                        let sa = col(Color32::a) * s.a() as f32 / 255.0 / 255.0;
                        let d = &mut px[y * w + x];
                        d[0] = sr + d[0] * (1.0 - sa);
                        d[1] = sg + d[1] * (1.0 - sa);
                        d[2] = sb + d[2] * (1.0 - sa);
                    }
                }
            }
        }
        px
    }

    #[test]
    #[ignore]
    fn chat_screenshot() {
        let (w, h) = (1280usize, std::env::var("SHOT_H").ok().and_then(|v| v.parse().ok()).unwrap_or(860usize));
        let ctx = egui::Context::default();
        let (cmd, _cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let (_ev_tx, ev) = std::sync::mpsc::channel();
        let shared = Shared::new();
        let mut prefs = Prefs::default();
        if let Ok(t) = std::env::var("THEME") {
            prefs.theme.name = t;
        }
        if let Some(w) = std::env::var("SIDEBAR_W").ok().and_then(|v| v.parse().ok()) {
            prefs.sidebar_width = w;
        }
        let mut app = App::build(&ctx, cmd, ev, Media::new(), shared.clone(), prefs);
        let login = std::env::var("LOGIN").is_ok();
        let rid = OwnedRoomId::try_from("!r:x").unwrap();
        app.me = Some(("@me:x".into(), "DEV".into()));
        app.rooms = vec![RoomEntry {
            id: rid.clone(),
            name: "general".into(),
            kind: RoomKind::Normal,
            children: vec![],
            unread: 0,
            encrypted: true,
            in_call: vec![],
            bridge: None,
            dm: false,
            invite: None,
            topic: Some("Anything goes".into()),
        }];
        let mk = |id: &str, name: &str, bridge: Option<&str>, unread: u64| RoomEntry {
            id: OwnedRoomId::try_from(id).unwrap(),
            name: name.into(),
            kind: RoomKind::Normal,
            children: vec![],
            unread,
            encrypted: true,
            in_call: vec![],
            bridge: bridge.map(Into::into),
            dm: false,
            invite: None,
            topic: None,
        };
        app.rooms.push(mk("!b:x", "memes", None, 3));
        app.rooms.push(mk("!c:x", "Alex (Discord)", Some("Discord"), 1));
        app.rooms.push(mk("!d:x", "Family", Some("WhatsApp"), 0));
        app.rooms.push(mk("!e:x", "Jordan", Some("Signal"), 0));
        app.rooms.push(RoomEntry { dm: true, ..mk("!dm1:x", "Ana", None, 2) });
        app.rooms.push(RoomEntry { dm: true, ..mk("!dm2:x", "Sam", None, 0) });
        app.rooms.push(RoomEntry { invite: Some("Riley".into()), ..mk("!i:x", "Book club", None, 0) });
        if let Ok(clip) = std::env::var("VIDEO") {
            let path = std::path::PathBuf::from(clip);
            let probe = crate::video::probe(&path).expect("probe");
            app.on_video_ready("6".into(), Ok((path, probe)));
            std::thread::sleep(std::time::Duration::from_millis(1500));
            if std::env::var("VIDEO_PAUSE").is_ok() {
                app.pause_videos();
            }
        }
        if let Ok(d) = std::env::var("ROOM_DIALOG") {
            app.room_ui.open(match d.as_str() {
                "join" => room_ui::RoomDialog::Join(String::new()),
                "dm" => room_ui::RoomDialog::NewDm("ana".into()),
                "invite" => room_ui::RoomDialog::Invite { room: rid.clone(), name: "general".into(), input: String::new() },
                "share" => room_ui::RoomDialog::Share { room: rid.clone(), name: "Game Night".into() },
                _ => room_ui::RoomDialog::Create(crate::rooms::NewRoom { name: "movie night".into(), ..Default::default() }),
            });
            if d == "share" {
                app.room_ui.link = Some(Ok(crate::rooms::LinkInfo {
                    link: "https://matrix.to/#/%23game-night:talk.example?via=talk.example".into(),
                    open: true,
                    is_space: true,
                    can_change: true,
                }));
            }
            if d == "dm" {
                app.room_ui.on_search(
                    "ana".into(),
                    vec![crate::rooms::UserHit { user_id: "@ana:talk.example".into(), name: "Ana".into() }],
                );
            }
        }
        app.rooms.push(RoomEntry { kind: RoomKind::Space, name: "Game Night".into(), ..mk("!s:x", "", None, 0) });
        app.rooms.push(mk("!f:x", "Weekend plans and other very long room names", None, 12));
        let vid = OwnedRoomId::try_from("!v:x").unwrap();
        app.rooms.push(RoomEntry {
            kind: RoomKind::Video,
            in_call: vec![crate::types::CallMember { user_id: "@sam:x".into(), device_id: "A".into(), name: "Sam".into() }],
            ..mk("!v:x", "Hangout lounge", None, 0)
        });
        if std::env::var("UPDATE").is_ok() {
            app.update = Some(crate::types::UpdateState::Available(crate::update::UpdateInfo {
                version: "0.3.0".into(),
                page: "https://github.com/kavahn/kite/releases".into(),
                asset: None,
                sums_url: None,
            }));
        }
        if std::env::var("CALL").is_ok() {
            app.call.room = Some(vid.clone());
            app.call.phase = CallPhase::Connected;
            let part = |id: &str, name: &str, speaking: bool, muted: bool, sharing: bool, local: bool| crate::types::CallParticipant {
                identity: id.into(),
                name: name.into(),
                speaking,
                muted,
                sharing,
                has_screen_audio: false,
                has_camera: false,
                screen_stopped: false,
                camera_stopped: false,
                is_local: local,
            };
            app.call.participants = vec![
                part("me", "kavahn", false, false, false, true),
                part("sam", "Sam", true, false, true, false),
                part("al", "Alexandria the Great", false, true, false, false),
            ];
        }
        app.selected = Some(rid.clone());
        let t0 = chrono::Local::now().timestamp_millis() as u64 - 3_600_000;
        let mut items = vec![
            Item { body: Body::DayDivider, ..item("d", "", "", t0, Body::DayDivider) },
            item("1", "@sam:x", "Sam", t0, text("anyone up for **games** tonight? check https://example.com/patch-notes")),
            item("2", "@sam:x", "Sam", t0 + 20_000, text("- new map\n- `ranked` fixes\n> also the servers were down")),
            Item {
                reply: Some(ReplyPreview { event_id: "$ev1".into(), sender_name: "Sam".into(), text: "anyone up for games tonight?".into() }),
                reactions: vec![
                    Reaction { key: "👍".into(), count: 3, mine: true, names: vec!["me".into()] },
                    Reaction { key: "🔥".into(), count: 1, mine: false, names: vec!["sam".into()] },
                ],
                edited: true,
                ..item("3", "@me:x", "kavahn", t0 + 60_000, text("I'm in, after 8"))
            },
            item(
                "4",
                "@ana:x",
                "Ana",
                t0 + 120_000,
                Body::Image { file: att("clip.png", "mxc://x/img", 2_400_000, 0), caption: Some("look at this".into()), w: Some(1600), h: Some(900) },
            ),
            item("5", "@ana:x", "Ana", t0 + 125_000, Body::File { file: att("match-recording.mkv", "mxc://x/f", 3_400_000_000, 38), caption: None }),
            item("6", "@ana:x", "Ana", t0 + 130_000, Body::Video { file: att("short.mp4", "mxc://x/v", 18_000_000, 0), caption: None }),
            item("7", "@sam:x", "Sam", t0 + 200_000, Body::Info("Sam started a call".into())),
            item("8", "@sam:x", "Sam", t0 + 260_000, Body::Redacted),
            Item { send: SendState::Sending, ..item("9", "@me:x", "kavahn", t0 + 300_000, text("brb")) },
            Item { big_emoji: true, ..item("10", "@ana:x", "Ana", t0 + 310_000, text("🔥🎉👀")) },
        ];
        items[0].event_id = None;
        if let Ok(model) = std::env::var("MODEL") {
            items.retain(|i| ["1", "3", "10"].contains(&i.id.as_str()));
            let link = "https://matrix.to/#/%23lan-party:example.org?via=example.org";
            items.push(item("11", "@sam:x", "Sam", t0 + 320_000, Body::File { file: att("bracket.obj", "mxc://x/m", 240_000, 0), caption: None }));
            items.push(item("12", "@ana:x", "Ana", t0 + 330_000, text(&format!("come join {link}"))));
            let bytes = std::fs::read(&model).expect("model file");
            app.on_model_ready("11".into(), crate::model3d::load(&model, &bytes).map(std::sync::Arc::new).map_err(|e| e.to_string()));
            app.room_ui.invites.insert(
                link.into(),
                Some(Ok(crate::rooms::InvitePreview {
                    name: "LAN Party".into(),
                    topic: Some("Friday games, voice and screen shares".into()),
                    members: 14,
                    is_space: true,
                    joined: false,
                    room: OwnedRoomId::try_from("!lan:example.org").unwrap(),
                })),
            );
        }
        app.timelines.insert(rid.clone(), RoomTimeline { items, at_start: true, paginating: false });
        // A decoded image and a link preview, as if fetched.
        let mut img = ColorImage::filled([320, 180], Color32::from_gray(90));
        for y in 0..180 {
            for x in 0..320 {
                if (x / 20 + y / 20) % 2 == 0 {
                    img.pixels_mut()[y * 320 + x] = Color32::from_gray(140);
                }
            }
        }
        shared.images.lock().insert("mxc://x/img".into(), ImageState::Ready(Some(img)));
        shared.previews.lock().insert(
            "https://example.com/patch-notes".into(),
            PreviewState::Ready(Preview {
                site: Some("Example".into()),
                title: Some("Patch notes 4.2".into()),
                description: Some("New map, ranked fixes and server stability improvements.".into()),
                ..Default::default()
            }),
        );
        shared.typing.lock().insert(rid.clone(), vec!["Ana".into()]);
        let (id, _) = shared.add_transfer(true, Some(rid.clone()), "raid-footage.mp4".into(), 1_800_000_000);
        shared.update_transfer(id, |t: &mut Transfer| {
            t.done = 700_000_000;
            t.note = Some("Sent in 20 parts. Only Kite can download it; Element can't.".into());
        });
        let (id, _) = shared.add_transfer(false, None, "notes.pdf".into(), 1_000_000);
        shared.update_transfer(id, |t| {
            t.done = 1_000_000;
            t.state = TransferState::Done;
            t.path = Some("/tmp/notes.pdf".into());
        });
        app.composer = String::new();

        let settings_tab = std::env::var("SETTINGS").ok();
        if let Some(t) = &settings_tab {
            app.settings_open = true;
            app.settings.tab = match t.as_str() {
                "video" => settings::Tab::Video,
                "keybinds" => settings::Tab::Keybinds,
                "general" => settings::Tab::General,
                "appearance" => settings::Tab::Appearance,
                "connections" => settings::Tab::Connections,
                _ => settings::Tab::Voice,
            };
            let bots = ["discordbot", "whatsappbot", "signalbot"];
            app.settings.bridges = Some(
                crate::bridges::BRIDGES
                    .iter()
                    .map(|b| crate::bridges::Status {
                        bot: b.bot.into(),
                        available: bots.contains(&b.bot),
                        chat: (b.bot == "discordbot").then(|| rid.clone()),
                    })
                    .collect(),
            );
            app.call.phase = CallPhase::Connected;
            let mut v = app.prefs.voice.clone();
            crate::dsp::apply_preset(&mut v, "Broadcast");
            app.prefs.voice = v;
        }
        let hover = Pos2::new(700.0, std::env::var("HOVER_Y").ok().and_then(|v| v.parse().ok()).unwrap_or(330.0));
        let mut textures: HashMap<TextureId, (usize, usize, Vec<Color32>)> = HashMap::new();
        let mut last = None;
        let passes = if settings_tab.is_some() || login || std::env::var("ROOM_DIALOG").is_ok() { 16 } else { 4 };
        for pass in 0..passes {
            let mut input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(w as f32, h as f32))),
                ..Default::default()
            };
            input.events.push(egui::Event::PointerMoved(hover));
            if settings_tab.is_some() {
                *app.media.meter.lock() = crate::media::MicMeter {
                    frame: crate::dsp::FrameMeter {
                        input_db: -27.0,
                        output_db: -18.0,
                        output_peak_db: -7.0,
                        gate_open: true,
                        comp_db: -4.5,
                        limit_db: -0.4,
                        noise_floor_db: -63.0,
                    },
                    vad: 0.9,
                    transmitting: true,
                    updated: Some(std::time::Instant::now()),
                };
                let mut sc = app.media.scope.lock();
                sc.clear();
                let mut seed = 1u32;
                for i in 0..4096 {
                    let t = i as f32 / 48_000.0;
                    let mut x = 0.0;
                    for h in 1..30 {
                        x += (2.0 * std::f32::consts::PI * 140.0 * h as f32 * t).sin() * 0.25 / h as f32;
                    }
                    seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
                    x += ((seed >> 16) as f32 / 32768.0 - 1.0) * 0.004;
                    sc.push_back(x);
                }
                drop(sc);
                if pass == 8
                    && let Ok(px) = std::env::var("SETTINGS_SCROLL")
                {
                    input.events.push(egui::Event::PointerMoved(Pos2::new(800.0, 400.0)));
                    input.events.push(egui::Event::MouseWheel {
                        unit: egui::MouseWheelUnit::Point,
                        delta: Vec2::new(0.0, -px.parse::<f32>().unwrap_or(0.0)),
                        modifiers: egui::Modifiers::NONE,
                        phase: egui::TouchPhase::Move,
                        source: egui::MouseWheelSource::Wheel,
                    });
                }
            }
            if pass == 2 && std::env::var("PICKER").is_ok() {
                app.chat.react_for = Some((rid.clone(), "$ev3".into(), Pos2::new(1100.0, 200.0)));
            }
            if pass == 1 && std::env::var("OVERSIZE").is_ok() {
                app.chat.oversize.push(Oversize { room: rid.clone(), path: "/tmp/movie-night-4k.mkv".into(), size: 4_200_000_000, reply_to: None });
            }
            let out = ctx.run_ui(input, |ui| {
                if login {
                    app.login_ui(ui);
                    return;
                }
                app.update_bar(ui);
                app.rail(ui);
                app.sidebar(ui);
                app.main_area(ui);
                app.chat_overlays(ui.ctx());
                app.settings_dialog(ui.ctx());
                app.room_dialogs(ui.ctx());
            });
            let mut out = out;
            for (id, delta) in std::mem::take(&mut out.textures_delta.set).into_iter().flat_map(|(id, ds)| ds.into_iter().map(move |d| (id, d))) {
                let egui::ImageData::Color(img) = &delta.image;
                let [iw, ih] = img.resolution();
                match delta.pos {
                    None => {
                        textures.insert(id, (iw, ih, img.pixels().to_vec()));
                    }
                    Some([px, py]) => {
                        if let Some((tw, _, buf)) = textures.get_mut(&id) {
                            for y in 0..ih {
                                for x in 0..iw {
                                    buf[(py + y) * *tw + px + x] = img.pixels()[y * iw + x];
                                }
                            }
                        }
                    }
                }
            }
            out.textures_delta.clear();
            last = Some(out.shapes);
        }
        let prims = ctx.tessellate(last.unwrap(), 1.0);
        let px = rasterise(prims, &textures, w, h);
        let mut rgb = Vec::with_capacity(w * h * 3);
        for p in px {
            rgb.extend(p.iter().map(|c| c.clamp(0.0, 255.0) as u8));
        }
        let path = std::env::var("CHAT_SHOT").unwrap_or_else(|_| "chat.png".into());
        image::RgbImage::from_raw(w as u32, h as u32, rgb).unwrap().save(path).unwrap();
    }
}
