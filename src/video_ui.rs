//! Videos in the chat: an inline player (ffmpeg-decoded, see `video.rs`) with play/pause,
//! seeking and volume, and the "compress to fit?" question for clips too big for one upload.

use eframe::egui::{Align, Layout};

use super::*;
use crate::types::Attachment;
use crate::video::{self, Player};

pub(super) struct VideoBig {
    pub room: OwnedRoomId,
    pub path: std::path::PathBuf,
    pub size: u64,
    pub reply_to: Option<String>,
}

#[derive(Default)]
pub(super) struct VideoUi {
    players: HashMap<String, Player>,
    /// Being fetched, or failed (with the reason).
    loading: HashMap<String, Option<String>>,
    textures: HashMap<String, (u64, TextureHandle)>,
    pub big: Vec<VideoBig>,
    volume: f32,
}

impl VideoUi {
    pub fn new() -> Self {
        VideoUi { volume: 0.8, ..Default::default() }
    }
}

const PLAYER_MAX: Vec2 = Vec2::new(480.0, 300.0);

impl App {
    pub(super) fn on_video_ready(&mut self, key: String, result: Result<(std::path::PathBuf, video::Probe), String>) {
        match result {
            Ok((path, probe)) => {
                self.video.loading.remove(&key);
                for p in self.video.players.values_mut() {
                    p.pause();
                }
                let m = self.media.clone();
                let mut player = Player::new(path, probe, 960, Arc::new(move || m.repaint()));
                player.set_volume(self.video.volume);
                player.play();
                self.video.players.insert(key, player);
            }
            Err(e) => {
                self.video.loading.insert(key, Some(e));
            }
        }
    }

    pub(super) fn pause_videos(&mut self) {
        for p in self.video.players.values_mut() {
            p.pause();
        }
    }

    pub(super) fn video_has_player(&self, key: &str) -> bool {
        self.video.players.contains_key(key)
    }

    pub(super) fn video_modal_open(&self) -> bool {
        !self.video.big.is_empty()
    }

    /// Video message: poster or live picture, with controls. `poster` draws the thumbnail
    /// (from the chat image cache) and returns its rect.
    pub(super) fn video_view(&mut self, ui: &mut egui::Ui, key: &str, file: &Attachment, poster: Option<egui::Response>) {
        let can_play = video::ffmpeg().is_some();
        let player_size = self.video.players.get(key).map(|p| Vec2::new(p.size.0 as f32, p.size.1 as f32));
        let rect = match (&poster, player_size) {
            (_, Some(s)) => {
                let scale = (PLAYER_MAX.x / s.x).min(PLAYER_MAX.y / s.y).min(1.0);
                let size = s * scale;
                let w = size.x.min(ui.available_width());
                ui.allocate_exact_size(Vec2::new(w, size.y * w / size.x), Sense::click()).0
            }
            (Some(r), None) => r.rect,
            (None, None) => {
                let w = PLAYER_MAX.x.min(ui.available_width());
                ui.allocate_exact_size(Vec2::new(w, w * 9.0 / 16.0), Sense::click()).0
            }
        };
        let id = egui::Id::unique(("video", key));
        let resp = ui.interact(rect, id, Sense::click());
        let p = ui.painter_at(rect);
        let loading = self.video.loading.get(key).cloned();

        // Picture: live frame, else the poster already drawn, else a dark box.
        let mut have_frame = false;
        if let Some(player) = self.video.players.get(key) {
            let frame = player.frame.lock();
            if let Some(f) = frame.as_ref() {
                let stale = self.video.textures.get(key).is_none_or(|(g, _)| *g != f.generation);
                if stale {
                    let img = ColorImage::from_rgba_unmultiplied([f.width as usize, f.height as usize], &f.rgba);
                    match self.video.textures.get_mut(key) {
                        Some((g, t)) => {
                            t.set(img, TextureOptions::LINEAR);
                            *g = f.generation;
                        }
                        None => {
                            let t = ui.ctx().load_texture(format!("video-{key}"), img, TextureOptions::LINEAR);
                            self.video.textures.insert(key.to_owned(), (f.generation, t));
                        }
                    }
                }
                have_frame = true;
            }
        }
        if have_frame {
            if let Some((_, t)) = self.video.textures.get(key) {
                p.rect_filled(rect, CornerRadius::same(8), Color32::BLACK);
                p.image(t.id(), rect, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
            }
        } else if poster.is_none() {
            p.rect_filled(rect, CornerRadius::same(8), pal().sidebar);
        }

        let playing = self.video.players.get(key).is_some_and(|p| p.playing() && !p.finished());
        let hovered = resp.hovered() || ui.rect_contains_pointer(rect);
        // Big play button until it's playing.
        if !playing {
            let c = rect.center();
            p.circle_filled(c, 26.0, Color32::from_black_alpha(170));
            match &loading {
                Some(None) => {
                    let t = ui.input(|i| i.time) as f32;
                    p.circle_stroke(c, 14.0, Stroke::new(2.0, Color32::from_white_alpha(60)));
                    let a = t * 5.0;
                    p.line_segment([c + Vec2::angled(a) * 14.0, c + Vec2::angled(a + 1.2) * 14.0], Stroke::new(3.0, Color32::WHITE));
                    ui.ctx().request_repaint();
                }
                _ => crate::icons::paint(&p, crate::icons::square(c + Vec2::new(2.0, 0.0), 22.0), Icon::Play, Color32::WHITE),
            }
        }
        if let Some(Some(err)) = &loading {
            p.text(rect.center_bottom() - Vec2::new(0.0, 14.0), egui::Align2::CENTER_CENTER, err, egui::FontId::proportional(12.0), pal().red);
        }

        // Controls bar.
        let mut seek_to = None;
        if let Some(player) = self.video.players.get(key) {
            if hovered || !playing {
                let bar = Rect::from_min_max(Pos2::new(rect.left(), rect.bottom() - 34.0), rect.max);
                p.rect_filled(bar, CornerRadius { nw: 0, ne: 0, sw: 8, se: 8 }, Color32::from_black_alpha(160));
                let pos = player.position_ms();
                let dur = player.probe.duration_ms.max(1);
                let time = format!("{} / {}", video::fmt_time(pos), video::fmt_time(dur));
                let g = p.layout_no_wrap(time, egui::FontId::proportional(11.5), Color32::WHITE);
                let tx = bar.left() + 36.0;
                p.galley(Pos2::new(tx, bar.center().y - g.size().y / 2.0), g.clone(), Color32::WHITE);
                // Play/pause.
                let pp = Rect::from_center_size(Pos2::new(bar.left() + 18.0, bar.center().y), Vec2::splat(24.0));
                crate::icons::paint(&p, crate::icons::square(pp.center(), 16.0), if playing { Icon::Stop } else { Icon::Play }, Color32::WHITE);
                // Volume.
                let vol_rect = Rect::from_min_size(Pos2::new(bar.right() - 76.0, bar.center().y - 8.0), Vec2::new(60.0, 16.0));
                let vol = player.volume();
                let spk = Rect::from_center_size(Pos2::new(vol_rect.left() - 14.0, bar.center().y), Vec2::splat(20.0));
                crate::icons::paint(&p, crate::icons::square(spk.center(), 15.0), if vol <= 0.0 { Icon::SpeakerOff } else { Icon::Speaker }, Color32::WHITE);
                let vy = vol_rect.center().y;
                p.line_segment([Pos2::new(vol_rect.left(), vy), Pos2::new(vol_rect.right(), vy)], Stroke::new(3.0, Color32::from_white_alpha(70)));
                p.line_segment([Pos2::new(vol_rect.left(), vy), Pos2::new(vol_rect.left() + vol_rect.width() * vol, vy)], Stroke::new(3.0, Color32::WHITE));
                // Seek bar between the time and the speaker.
                let sx0 = tx + g.size().x + 12.0;
                let seek = Rect::from_min_max(Pos2::new(sx0, bar.center().y - 8.0), Pos2::new(spk.left() - 10.0, bar.center().y + 8.0));
                if seek.width() > 20.0 {
                    let sy = seek.center().y;
                    let frac = pos as f32 / dur as f32;
                    p.line_segment([Pos2::new(seek.left(), sy), Pos2::new(seek.right(), sy)], Stroke::new(3.0, Color32::from_white_alpha(70)));
                    p.line_segment([Pos2::new(seek.left(), sy), Pos2::new(seek.left() + seek.width() * frac, sy)], Stroke::new(3.0, Color32::WHITE));
                    p.circle_filled(Pos2::new(seek.left() + seek.width() * frac, sy), 5.0, Color32::WHITE);
                }
                let input = |r: Rect, salt: &str| ui.interact(r, id.with(salt), Sense::click_and_drag());
                let pp_r = input(pp, "pp");
                let seek_r = (seek.width() > 20.0).then(|| input(seek, "seek"));
                let vol_r = input(vol_rect.expand(4.0), "vol");
                let spk_r = input(spk, "spk");
                if pp_r.clicked() {
                    seek_to = Some(None);
                }
                if let Some(sr) = seek_r {
                    if sr.drag_stopped() || sr.clicked() {
                        if let Some(pt) = sr.interact_pointer_pos() {
                            let f = ((pt.x - seek.left()) / seek.width()).clamp(0.0, 1.0);
                            seek_to = Some(Some((f as f64 * dur as f64) as u64));
                        }
                    }
                }
                if vol_r.clicked() || vol_r.dragged() {
                    if let Some(pt) = vol_r.interact_pointer_pos() {
                        let v = ((pt.x - vol_rect.left()) / vol_rect.width()).clamp(0.0, 1.0);
                        player.set_volume(v);
                        self.video.volume = v;
                    }
                }
                if spk_r.clicked() {
                    let v = if vol > 0.0 { 0.0 } else { self.video.volume.max(0.3) };
                    player.set_volume(v);
                }
                if playing {
                    ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
                }
                // Clicks on the bar itself don't toggle playback.
                if bar.contains(ui.input(|i| i.pointer.interact_pos().unwrap_or_default())) && resp.clicked() {
                    return;
                }
            }
        }
        match seek_to {
            Some(Some(ms)) => {
                if let Some(pl) = self.video.players.get_mut(key) {
                    pl.seek(ms);
                }
                return;
            }
            Some(None) => {
                self.toggle_video(key, file);
                return;
            }
            None => {}
        }
        if resp.clicked() {
            if can_play {
                self.toggle_video(key, file);
            } else {
                self.send(Cmd::Download { file: file.clone(), open: true });
            }
        }
        let tip = if can_play { "" } else { "Play in your video player" };
        if !tip.is_empty() {
            resp.on_hover_text(tip);
        }
    }

    fn toggle_video(&mut self, key: &str, file: &Attachment) {
        if let Some(pl) = self.video.players.get_mut(key) {
            if pl.playing() && !pl.finished() {
                pl.pause();
            } else {
                pl.play();
                let k = key.to_owned();
                for (other, p) in self.video.players.iter_mut() {
                    if *other != k {
                        p.pause();
                    }
                }
            }
            return;
        }
        if matches!(self.video.loading.get(key), Some(None)) {
            return;
        }
        self.video.loading.insert(key.to_owned(), None);
        self.send(Cmd::PrepareVideo { key: key.to_owned(), file: file.clone() });
    }

    /// Ask what to do with a video too big for one upload.
    pub(super) fn compress_dialog(&mut self, ctx: &egui::Context) {
        let Some(v) = self.video.big.first() else { return };
        let name = v.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let size = v.size;
        let part = self.shared.server_max_upload.lock().unwrap_or(90 * 1024 * 1024).min(90 * 1024 * 1024);
        let parts = size.div_ceil(part.max(1));
        let mut choice: Option<Option<bool>> = None;
        egui::Window::new(RichText::new("This video is too big for one upload").strong().size(16.0))
            .collapsible(false)
            .resizable(false)
            .pivot(egui::Align2::CENTER_CENTER)
            .default_pos(ctx.content_rect().center())
            .constrain(true)
            .movable(true)
            .fixed_size(Vec2::new(460.0, 0.0))
            .frame(egui::Frame::window(&ctx.global_style()).inner_margin(Margin::same(20)))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    theme::icon_label(ui, Icon::Play, 18.0, pal().text_muted);
                    ui.add(egui::Label::new(RichText::new(&name).strong().color(pal().text_strong)).truncate());
                    ui.label(RichText::new(crate::files::human_size(size)).color(pal().text_muted));
                });
                ui.add_space(8.0);
                ui.label(
                    RichText::new(format!(
                        "Your server takes {} per upload. Compress it to fit and it plays everywhere, Element included. \
                         Or send the original in {parts} parts: full quality, but only Kite can play it.",
                        crate::files::human_size(part)
                    ))
                    .color(pal().text),
                );
                ui.add_space(14.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if theme::pill(ui, "Compress", pal().accent_strong).clicked() {
                        choice = Some(Some(true));
                    }
                    if ui.button("Send original").clicked() {
                        choice = Some(Some(false));
                    }
                    if ui.button("Cancel").clicked() {
                        choice = Some(None);
                    }
                });
            });
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            choice = Some(None);
        }
        if let Some(c) = choice {
            let v = self.video.big.remove(0);
            if let Some(compress) = c {
                self.send(Cmd::Upload { room: v.room, path: v.path, reply_to: v.reply_to, compress });
            }
        }
    }
}
