//! 3D models in the chat: an inline preview you can spin, and a big viewer window.

use std::collections::HashMap;
use std::sync::Arc;

use eframe::egui::{self, Color32, CornerRadius, Margin, RichText, Sense, Stroke, Vec2};

use super::App;
use crate::model3d::{self, Model, View};
use crate::theme::pal;
use crate::types::{Attachment, Cmd};

/// Models up to this size load on their own; bigger ones wait for a click.
const AUTO_LOAD: u64 = 40 * 1024 * 1024;

pub(super) struct Shown {
    model: Arc<Model>,
    view: View,
    tex: Option<(egui::TextureHandle, View, [u32; 2], [u8; 3])>,
}

#[derive(Default)]
pub(super) struct ModelUi {
    /// Loaded models by message id.
    shown: HashMap<String, Shown>,
    /// Loading (None) or failed (Some(error)).
    loading: HashMap<String, Option<String>>,
    /// Message id and file name of the model open in the big viewer.
    big: Option<(String, String)>,
    big_view: View,
    big_tex: Option<(egui::TextureHandle, View, [u32; 2], [u8; 3])>,
}

fn colour(c: Color32) -> [u8; 3] {
    [c.r(), c.g(), c.b()]
}

/// Re-renders into `slot` only when the view, size or colours changed.
fn texture(
    ctx: &egui::Context,
    slot: &mut Option<(egui::TextureHandle, View, [u32; 2], [u8; 3])>,
    name: &str,
    model: &Model,
    view: View,
    size: [u32; 2],
) -> egui::TextureId {
    let base = colour(pal().text_muted);
    let fresh = slot.as_ref().is_some_and(|(_, v, s, b)| *v == view && *s == size && *b == base);
    if !fresh {
        let bg = pal().rail;
        let rgba = model3d::render(model, view, size[0], size[1], base, [bg.r(), bg.g(), bg.b(), 255]);
        let img = egui::ColorImage::from_rgba_unmultiplied([size[0] as usize, size[1] as usize], &rgba);
        match slot {
            Some((t, ..)) => t.set(img, egui::TextureOptions::LINEAR),
            None => *slot = Some((ctx.load_texture(name, img, egui::TextureOptions::LINEAR), view, size, base)),
        }
        if let Some(s) = slot.as_mut() {
            s.1 = view;
            s.2 = size;
            s.3 = base;
        }
    }
    slot.as_ref().map(|(t, ..)| t.id()).unwrap()
}

/// Drag to orbit, optional scroll to zoom; returns the changed view.
fn orbit(resp: &egui::Response, view: &mut View, zoom_on_scroll: bool) {
    if resp.dragged() {
        let d = resp.drag_delta();
        view.yaw -= d.x * 0.01;
        view.pitch = (view.pitch - d.y * 0.01).clamp(-std::f32::consts::PI, 0.0);
    }
    if zoom_on_scroll && resp.hovered() {
        let s = resp.ctx.input(|i| i.smooth_scroll_delta.y);
        if s != 0.0 {
            view.zoom = (view.zoom * (1.0 + s * 0.002)).clamp(0.3, 12.0);
        }
    }
    if resp.double_clicked() {
        *view = View::default();
    }
}

fn dims(m: &Model) -> String {
    let [x, y, z] = m.size;
    let f = |v: f32| if v >= 100.0 { format!("{v:.0}") } else { format!("{v:.1}") };
    format!("{} × {} × {}", f(x), f(y), f(z))
}

fn tris(m: &Model) -> String {
    let n = m.triangles.len();
    if n >= 1_000_000 {
        format!("{:.1}M triangles", n as f32 / 1e6)
    } else if n >= 1000 {
        format!("{:.0}k triangles", n as f32 / 1e3)
    } else {
        format!("{n} triangles")
    }
}

impl App {
    pub(super) fn on_model_ready(&mut self, key: String, result: Result<Arc<Model>, String>) {
        match result {
            Ok(model) => {
                self.models.loading.remove(&key);
                self.models.shown.insert(key, Shown { model, view: View::default(), tex: None });
            }
            Err(e) => {
                self.models.loading.insert(key, Some(e));
            }
        }
    }

    pub(super) fn model_modal_open(&self) -> bool {
        self.models.big.is_some()
    }

    fn load_model(&mut self, key: &str, file: &Attachment) {
        self.models.loading.insert(key.to_owned(), None);
        self.send(Cmd::PrepareModel { key: key.to_owned(), file: file.clone() });
    }

    /// The inline card for a 3D file: a spinnable preview, or a button to load it.
    pub(super) fn model_message(&mut self, ui: &mut egui::Ui, key: &str, file: &Attachment) {
        let w = 420.0_f32.min(ui.available_width());
        let size = Vec2::new(w, w * 0.62);
        let too_big = file.size.is_some_and(|s| s > model3d::MAX_BYTES);
        if !self.models.shown.contains_key(key) && !self.models.loading.contains_key(key) && !too_big && file.size.unwrap_or(0) <= AUTO_LOAD {
            self.load_model(key, file);
        }
        egui::Frame::new()
            .fill(pal().rail)
            .stroke(Stroke::new(1.0, pal().selected))
            .corner_radius(8)
            .show(ui, |ui| {
                ui.set_width(w);
                let ppp = ui.ctx().pixels_per_point();
                let px = [(size.x * ppp) as u32, (size.y * ppp) as u32];
                let ctx = ui.ctx().clone();
                if let Some(s) = self.models.shown.get_mut(key) {
                    let id = texture(&ctx, &mut s.tex, &format!("model-{key}"), &s.model, s.view, px);
                    let (rect, resp) = ui.allocate_exact_size(size, Sense::click_and_drag());
                    ui.painter().image(id, rect, egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), Color32::WHITE);
                    orbit(&resp, &mut s.view, false);
                    let resp = resp.on_hover_text("Drag to turn · double-click to reset");
                    if resp.hovered() {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
                    }
                    // Expand button, top right.
                    let b = egui::Rect::from_min_size(rect.right_top() + Vec2::new(-36.0, 8.0), Vec2::splat(28.0));
                    let br = ui.interact(b, egui::Id::unique(("model-big", key)), Sense::click());
                    ui.painter().rect_filled(b, CornerRadius::same(6), Color32::from_black_alpha(if br.hovered() { 200 } else { 140 }));
                    crate::icons::paint(ui.painter(), crate::icons::square(b.center(), 16.0), crate::icons::Icon::Fullscreen, pal().text_strong);
                    if br.on_hover_text("Open viewer").clicked() {
                        self.models.big = Some((key.to_owned(), file.name.clone()));
                        self.models.big_view = s.view;
                        self.models.big_tex = None;
                    }
                } else {
                    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
                    let c = rect.center();
                    match self.models.loading.get(key) {
                        Some(None) => {
                            egui::Spinner::new().size(28.0).paint_at(ui, egui::Rect::from_center_size(c, Vec2::splat(28.0)));
                        }
                        Some(Some(e)) => {
                            ui.painter().text(c, egui::Align2::CENTER_CENTER, format!("Couldn't show this model: {e}"), egui::FontId::proportional(13.0), pal().text_muted);
                        }
                        None if too_big => {
                            ui.painter().text(c, egui::Align2::CENTER_CENTER, "Too big to preview — download it to open", egui::FontId::proportional(13.0), pal().text_muted);
                        }
                        None => {
                            crate::icons::paint(ui.painter(), crate::icons::square(c - Vec2::new(0.0, 14.0), 34.0), crate::icons::Icon::Cube, pal().text_muted);
                            ui.painter().text(c + Vec2::new(0.0, 18.0), egui::Align2::CENTER_CENTER, "Click to load the 3D preview", egui::FontId::proportional(13.0), pal().text_muted);
                            if resp.clicked() {
                                self.load_model(key, file);
                            }
                        }
                    }
                }
                // Footer: kind and size.
                egui::Frame::new().inner_margin(Margin::symmetric(10, 6)).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let ext = std::path::Path::new(&file.name).extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_uppercase();
                        ui.label(RichText::new(format!("3D · {ext}")).small().strong().color(pal().text_muted));
                        if let Some(s) = self.models.shown.get(key) {
                            ui.label(RichText::new(format!("{} · {}", dims(&s.model), tris(&s.model))).small().color(pal().text_faint));
                        }
                    });
                });
            });
    }

    /// The big viewer: drag to turn, scroll to zoom.
    pub(super) fn model_viewer(&mut self, ctx: &egui::Context) {
        let Some((key, name)) = self.models.big.clone() else { return };
        let Some(model) = self.models.shown.get(&key).map(|s| s.model.clone()) else {
            self.models.big = None;
            return;
        };
        let screen = ctx.content_rect();
        let mut open = true;
        egui::Window::new(RichText::new(&name).strong())
            .id(egui::Id::unique("model-viewer"))
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_size(Vec2::new(screen.width() * 0.7, screen.height() * 0.75))
            .pivot(egui::Align2::CENTER_CENTER)
            .default_pos(screen.center())
            .constrain(true)
            .frame(egui::Frame::window(&ctx.global_style()).inner_margin(Margin::same(14)))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(format!("{} · {}", dims(&model), tris(&model))).small().color(pal().text_muted));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("Reset view").clicked() {
                            self.models.big_view = View::default();
                        }
                        ui.label(RichText::new("Drag to turn · scroll to zoom").small().color(pal().text_faint));
                    });
                });
                ui.add_space(6.0);
                let size = ui.available_size().max(Vec2::splat(120.0));
                let ppp = ui.ctx().pixels_per_point();
                // Render a little under full resolution while dragging keeps it smooth on big models.
                let px = [(size.x * ppp) as u32, (size.y * ppp) as u32];
                let (rect, resp) = ui.allocate_exact_size(size, Sense::click_and_drag());
                orbit(&resp, &mut self.models.big_view, true);
                let id = texture(ui.ctx(), &mut self.models.big_tex, "model-viewer", &model, self.models.big_view, px);
                ui.painter().image(id, rect, egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), Color32::WHITE);
            });
        if !open || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.models.big = None;
            self.models.big_tex = None;
        }
    }
}
