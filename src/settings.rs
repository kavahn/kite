//! Settings window: Voice & audio (devices, mic test, input mode, presets, processing, EQ,
//! compressor, gate, limiter, sounds), Video, Keybinds and General.

use eframe::egui::{Align, Align2, FontId, Layout, Mesh, Shape};

use super::*;
use crate::{
    audio::{self, AudioEngine, DeviceInfo},
    dsp::{self, Band, BandKind, InputMode, NoiseSuppression, VoiceSettings},
    hotkeys::{self, Action, Keybind},
    media::{ReceiveQuality, Sound},
};

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum Tab {
    #[default]
    Voice,
    Video,
    Keybinds,
    Appearance,
    Connections,
    General,
}

#[derive(Default)]
pub(super) struct SettingsState {
    pub tab: Tab,
    devices: Option<(Vec<DeviceInfo>, Vec<DeviceInfo>)>,
    /// Mic test outside a call.
    test_engine: Option<AudioEngine>,
    pub testing: bool,
    eq_sel: Option<usize>,
    eq_drag: Option<usize>,
    eq_menu: Option<usize>,
    pub recording: Option<Action>,
    spectrum: Vec<f32>,
    test_error: Option<String>,
    cameras: Option<Vec<crate::camera::CameraInfo>>,
    camera_asked: bool,
    pub bridges: Option<Vec<crate::bridges::Status>>,
    bridges_asked: bool,
    theme_paste_error: Option<String>,
}

const EQ_DB: f32 = 18.0;
const F_MIN: f32 = 20.0;
const F_MAX: f32 = 20_000.0;
const MAX_BANDS: usize = 8;

/// Video options that aren't per-stream.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct VideoPrefs {
    /// Resolution, frame rate, bitrate and loss on each stream.
    pub show_stats: bool,
    /// Ping and connection bars in the voice panel.
    pub show_ping: bool,
    /// Preferred quality for cameras (screen shares are always sent at one quality).
    pub camera_quality: ReceiveQuality,
    /// GPU for hardware encoding on Linux: "auto" or a render node like "renderD129".
    pub encode_gpu: String,
}

impl Default for VideoPrefs {
    fn default() -> Self {
        Self { show_stats: false, show_ping: true, camera_quality: ReceiveQuality::Auto, encode_gpu: "auto".into() }
    }
}

// ───────────────────────────── small widgets ─────────────────────────────

/// iOS-style switch.
fn switch(ui: &mut egui::Ui, on: &mut bool) -> egui::Response {
    let size = Vec2::new(34.0, 18.0);
    let (rect, mut resp) = ui.allocate_exact_size(size, Sense::click());
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    let t = ui.ctx().animate_bool_responsive(resp.id, *on);
    let fill = pal().border.lerp_to_gamma(pal().accent_strong, t);
    ui.painter().rect_filled(rect, CornerRadius::same(9), fill);
    let x = egui::lerp(rect.left() + 9.0..=rect.right() - 9.0, t);
    let knob = if *on { pal().on_accent } else { pal().text_muted };
    ui.painter().circle_filled(Pos2::new(x, rect.center().y), 6.5, knob);
    resp
}

/// Label on the left, switch on the right.
fn switch_row(ui: &mut egui::Ui, on: &mut bool, label: &str, hint: &str) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.vertical(|ui| {
            ui.label(RichText::new(label).color(pal().text_strong));
            if !hint.is_empty() {
                ui.label(RichText::new(hint).small().color(pal().text_faint));
            }
        });
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            changed = switch(ui, on).changed();
        });
    });
    changed
}

/// A section card with a title and an optional switch.
fn card<R>(ui: &mut egui::Ui, title: &str, on: Option<&mut bool>, body: impl FnOnce(&mut egui::Ui) -> R) -> (bool, R) {
    let mut changed = false;
    let r = egui::Frame::new()
        .fill(pal().panel)
        .stroke(Stroke::new(1.0, pal().border))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(14))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(RichText::new(title).strong().size(14.5).color(pal().text_strong));
                if let Some(on) = on {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        changed = switch(ui, on).changed();
                    });
                }
            });
            ui.add_space(6.0);
            body(ui)
        })
        .inner;
    ui.add_space(10.0);
    (changed, r)
}

fn slider_row(ui: &mut egui::Ui, label: &str, v: &mut f32, range: std::ops::RangeInclusive<f32>, suffix: &str, step: f64) -> bool {
    ui.horizontal(|ui| {
        ui.add_sized(Vec2::new(96.0, 18.0), egui::Label::new(RichText::new(label).color(pal().text_muted)));
        ui.add(egui::Slider::new(v, range).suffix(suffix).step_by(step).trailing_fill(true)).changed()
    })
    .inner
}

fn hz_label(f: f32) -> String {
    if f >= 1000.0 {
        let k = f / 1000.0;
        if (k - k.round()).abs() < 0.05 { format!("{:.0}k", k) } else { format!("{:.1}k", k) }
    } else {
        format!("{:.0}", f)
    }
}

/// Level meter from -80 to 0 dBFS. Returns the threshold if it was dragged.
fn level_meter(ui: &mut egui::Ui, level_db: f32, open: bool, threshold: Option<f32>, floor: Option<f32>, active: bool) -> Option<f32> {
    let (full, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 40.0), Sense::click_and_drag());
    let rect = Rect::from_min_size(full.min, Vec2::new(full.width(), 26.0));
    let p = ui.painter_at(full.expand(2.0));
    let to_x = |db: f32| rect.left() + rect.width() * ((db + 80.0) / 80.0).clamp(0.0, 1.0);
    let from_x = |x: f32| ((x - rect.left()) / rect.width()).clamp(0.0, 1.0) * 80.0 - 80.0;
    p.rect_filled(rect, CornerRadius::same(6), pal().input);
    if let Some(t) = threshold {
        // Below the threshold you're not sent.
        let r = Rect::from_min_max(rect.min, Pos2::new(to_x(t), rect.max.y));
        p.rect_filled(r, CornerRadius::same(6), pal().panel);
    }
    if active {
        // Segmented bar, like hardware meters.
        let lx = to_x(level_db);
        let seg = 4.0;
        let mut x = rect.left() + 3.0;
        while x + seg <= lx && x + seg <= rect.right() - 3.0 {
            let db = from_x(x);
            let col = if db > -3.0 {
                pal().red
            } else if open {
                pal().green
            } else {
                pal().text_muted
            };
            p.rect_filled(Rect::from_min_size(Pos2::new(x, rect.top() + 6.0), Vec2::new(seg - 1.5, rect.height() - 12.0)), 1.0, col);
            x += seg;
        }
    }
    if let Some(f) = floor {
        let x = to_x(f);
        p.line_segment([Pos2::new(x, rect.top() + 4.0), Pos2::new(x, rect.bottom() - 4.0)], Stroke::new(1.0, pal().text_faint));
    }
    let mut out = None;
    if let Some(t) = threshold {
        let x = to_x(t);
        p.line_segment([Pos2::new(x, rect.top()), Pos2::new(x, rect.bottom())], Stroke::new(2.0, pal().accent_strong));
        p.circle_filled(Pos2::new(x, rect.top() + 2.0), 4.0, pal().accent_strong);
        if (resp.dragged() || resp.clicked())
            && let Some(pos) = resp.interact_pointer_pos()
        {
            out = Some((from_x(pos.x) * 2.0).round() / 2.0);
        }
        if resp.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
        }
    }
    for db in [-60.0, -40.0, -20.0, -6.0] {
        let x = to_x(db);
        p.text(Pos2::new(x, rect.bottom() + 2.0), Align2::CENTER_TOP, format!("{db:.0} dB"), FontId::proportional(9.0), pal().text_faint);
    }
    out
}

fn gr_meter(ui: &mut egui::Ui, label: &str, gr_db: f32) {
    ui.horizontal(|ui| {
        ui.add_sized(Vec2::new(96.0, 14.0), egui::Label::new(RichText::new(label).small().color(pal().text_muted)));
        let (rect, _) = ui.allocate_exact_size(Vec2::new((ui.available_width() - 54.0).max(60.0), 8.0), Sense::hover());
        ui.painter().rect_filled(rect, CornerRadius::same(3), pal().input);
        let frac = (-gr_db / 20.0).clamp(0.0, 1.0);
        let r = Rect::from_min_max(Pos2::new(rect.right() - rect.width() * frac, rect.top()), rect.max);
        ui.painter().rect_filled(r, CornerRadius::same(3), pal().yellow);
        ui.label(RichText::new(format!("{:.1} dB", gr_db)).small().color(pal().text_muted));
    });
}

// ───────────────────────────── EQ graph ─────────────────────────────

struct EqView {
    rect: Rect,
}

impl EqView {
    fn x(&self, f: f32) -> f32 {
        self.rect.left() + self.rect.width() * ((f / F_MIN).ln() / (F_MAX / F_MIN).ln()).clamp(0.0, 1.0)
    }
    fn f(&self, x: f32) -> f32 {
        F_MIN * (F_MAX / F_MIN).powf(((x - self.rect.left()) / self.rect.width()).clamp(0.0, 1.0))
    }
    fn y(&self, db: f32) -> f32 {
        self.rect.center().y - (db / EQ_DB).clamp(-1.2, 1.2) * self.rect.height() / 2.0
    }
    fn db(&self, y: f32) -> f32 {
        ((self.rect.center().y - y) / (self.rect.height() / 2.0) * EQ_DB).clamp(-EQ_DB, EQ_DB)
    }
}

fn band_point(v: &EqView, eq: &dsp::Eq, b: &Band) -> Pos2 {
    let db = if b.kind.has_gain() { b.gain_db } else { dsp::eq_response_db(eq, b.freq as f64) as f32 };
    Pos2::new(v.x(b.freq), v.y(db))
}

fn nearest_band(v: &EqView, eq: &dsp::Eq, pos: Pos2) -> Option<usize> {
    eq.bands
        .iter()
        .enumerate()
        .map(|(i, b)| (i, band_point(v, eq, b).distance(pos)))
        .filter(|(_, d)| *d < 12.0)
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(i, _)| i)
}

/// ReaEQ-style graph: drag points to set frequency and gain, scroll for width (Q), double-click
/// to add a band or switch one off, right-click for the band type. Returns whether `eq` changed.
fn eq_graph(ui: &mut egui::Ui, st: &mut SettingsState, eq: &mut dsp::Eq, spectrum: Option<&[f32]>) -> bool {
    let mut changed = false;
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 230.0), Sense::click_and_drag());
    let v = EqView { rect: rect.shrink2(Vec2::new(28.0, 14.0)) };
    let p = ui.painter_at(rect);
    p.rect_filled(rect, CornerRadius::same(8), pal().panel);

    // Grid.
    let grid = Stroke::new(1.0, pal().hover);
    for f in [30.0, 50.0, 100.0, 200.0, 500.0, 1000.0, 2000.0, 5000.0, 10000.0] {
        let x = v.x(f);
        p.line_segment([Pos2::new(x, v.rect.top()), Pos2::new(x, v.rect.bottom())], grid);
        p.text(Pos2::new(x, rect.bottom() - 2.0), Align2::CENTER_BOTTOM, hz_label(f), FontId::proportional(9.0), pal().text_faint);
    }
    for db in [-12.0f32, -6.0, 0.0, 6.0, 12.0] {
        let y = v.y(db);
        let s = if db == 0.0 { Stroke::new(1.0, pal().border) } else { grid };
        p.line_segment([Pos2::new(v.rect.left(), y), Pos2::new(v.rect.right(), y)], s);
        p.text(Pos2::new(rect.left() + 4.0, y), Align2::LEFT_CENTER, format!("{db:+.0}"), FontId::proportional(9.0), pal().text_faint);
    }

    // Live spectrum of what you send (-90..0 dBFS over the full height).
    if let Some(spec) = spectrum.filter(|s| !s.is_empty()) {
        let bins = spec.len();
        let bin_hz = (dsp::RATE as f32 / 2.0) / bins as f32;
        let mut mesh = Mesh::default();
        let col = Color32::from_white_alpha(22);
        let mut last_x = f32::MIN;
        for (k, db) in spec.iter().enumerate().skip(1) {
            let f = k as f32 * bin_hz;
            if !(F_MIN..=F_MAX).contains(&f) {
                continue;
            }
            let x = v.x(f);
            if x - last_x < 1.5 {
                continue;
            }
            last_x = x;
            let y = v.rect.bottom() - ((db + 90.0) / 90.0).clamp(0.0, 1.0) * v.rect.height();
            let i = mesh.vertices.len() as u32;
            mesh.colored_vertex(Pos2::new(x, v.rect.bottom()), col);
            mesh.colored_vertex(Pos2::new(x, y), col);
            if i >= 2 {
                mesh.add_triangle(i - 2, i - 1, i);
                mesh.add_triangle(i - 1, i, i + 1);
            }
        }
        p.add(Shape::mesh(mesh));
    }

    // Response curve.
    let n = 260;
    let pts: Vec<Pos2> = (0..=n)
        .map(|i| {
            let x = v.rect.left() + v.rect.width() * i as f32 / n as f32;
            let db = if eq.enabled { dsp::eq_response_db(eq, v.f(x) as f64) as f32 } else { 0.0 };
            Pos2::new(x, v.y(db))
        })
        .collect();
    let zero = v.y(0.0);
    let mut fill = Mesh::default();
    let fc = Color32::from_white_alpha(14);
    for (i, pt) in pts.iter().enumerate() {
        fill.colored_vertex(Pos2::new(pt.x, zero), fc);
        fill.colored_vertex(*pt, fc);
        if i > 0 {
            let j = (i * 2) as u32;
            fill.add_triangle(j - 2, j - 1, j);
            fill.add_triangle(j - 1, j, j + 1);
        }
    }
    p.add(Shape::mesh(fill));
    let curve_col = if eq.enabled { pal().accent_strong } else { pal().text_faint };
    p.add(Shape::line(pts, Stroke::new(2.0, curve_col)));

    // Points.
    let hover = resp.hover_pos();
    let hovered = hover.and_then(|p| nearest_band(&v, eq, p));
    for (i, b) in eq.bands.iter().enumerate() {
        let c = band_point(&v, eq, b);
        let sel = st.eq_sel == Some(i);
        let r = if sel || hovered == Some(i) { 8.0 } else { 7.0 };
        if b.enabled {
            p.circle_filled(c, r, if sel { pal().accent_strong } else { pal().text_muted });
            p.text(c, Align2::CENTER_CENTER, (i + 1).to_string(), FontId::proportional(9.5), contrast_on(if sel { pal().accent_strong } else { pal().text_muted }));
        } else {
            p.circle_stroke(c, r, Stroke::new(1.5, pal().text_faint));
            p.text(c, Align2::CENTER_CENTER, (i + 1).to_string(), FontId::proportional(9.5), pal().text_faint);
        }
    }

    // Interaction.
    if resp.drag_started() {
        st.eq_drag = resp.interact_pointer_pos().and_then(|p| nearest_band(&v, eq, p));
        if st.eq_drag.is_some() {
            st.eq_sel = st.eq_drag;
        }
    }
    if resp.dragged()
        && let (Some(i), Some(pos)) = (st.eq_drag, resp.interact_pointer_pos())
    {
        let b = &mut eq.bands[i];
        b.freq = (v.f(pos.x)).clamp(F_MIN, F_MAX).round();
        if b.kind.has_gain() {
            b.gain_db = (v.db(pos.y) * 10.0).round() / 10.0;
        }
        changed = true;
    }
    if resp.drag_stopped() {
        st.eq_drag = None;
    }
    if resp.clicked() {
        st.eq_sel = resp.interact_pointer_pos().and_then(|p| nearest_band(&v, eq, p)).or(st.eq_sel);
    }
    if resp.double_clicked()
        && let Some(pos) = resp.interact_pointer_pos()
    {
        match nearest_band(&v, eq, pos) {
            Some(i) => {
                eq.bands[i].enabled = !eq.bands[i].enabled;
            }
            None if eq.bands.len() < MAX_BANDS => {
                eq.bands.push(Band::new(BandKind::Peak, v.f(pos.x).round(), (v.db(pos.y) * 10.0).round() / 10.0, 1.0));
                st.eq_sel = Some(eq.bands.len() - 1);
            }
            None => {}
        }
        changed = true;
    }
    // Scroll over a point (or the selected one) changes its width.
    if let Some(pos) = hover {
        let target = nearest_band(&v, eq, pos).or(st.eq_sel);
        let scroll = ui.input(|i| i.smooth_scroll_delta.y);
        if scroll != 0.0
            && let Some(i) = target
        {
            let b = &mut eq.bands[i];
            b.q = (b.q * 1.15f32.powf(scroll / 40.0)).clamp(0.1, 12.0);
            changed = true;
            ui.input_mut(|i| i.smooth_scroll_delta = Vec2::ZERO);
        }
        if let Some(i) = hovered {
            let b = &eq.bands[i];
            let gain = if b.kind.has_gain() { format!(" · {:+.1} dB", b.gain_db) } else { String::new() };
            resp.clone().on_hover_text_at_pointer(format!(
                "{} {} · {} Hz{gain} · Q {:.2}\nDrag to move, scroll for width, double-click to switch off, right-click for type",
                b.kind.label(),
                i + 1,
                hz_label(b.freq),
                b.q
            ));
        }
    }
    if resp.secondary_clicked() {
        st.eq_menu = resp.interact_pointer_pos().and_then(|p| nearest_band(&v, eq, p));
        if st.eq_menu.is_some() {
            st.eq_sel = st.eq_menu;
        }
    }
    resp.context_menu(|ui| match st.eq_menu {
        Some(i) if i < eq.bands.len() => {
            for k in BandKind::ALL {
                if ui.selectable_label(eq.bands[i].kind == k, k.label()).clicked() {
                    eq.bands[i].kind = k;
                    changed = true;
                    ui.close();
                }
            }
            ui.separator();
            let on = eq.bands[i].enabled;
            if ui.button(if on { "Switch off" } else { "Switch on" }).clicked() {
                eq.bands[i].enabled = !on;
                changed = true;
                ui.close();
            }
            if ui.button("Remove band").clicked() {
                eq.bands.remove(i);
                st.eq_sel = None;
                changed = true;
                ui.close();
            }
        }
        _ => {
            ui.label(RichText::new("Double-click the graph to add a band").small().color(pal().text_muted));
        }
    });
    changed
}

/// Compressor transfer curve (input → output, -60..0 dB) with the live input level.
fn comp_graph(ui: &mut egui::Ui, c: &dsp::Compressor, input_db: Option<f32>) {
    let side = 150.0;
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(side), Sense::hover());
    let p = ui.painter_at(rect);
    p.rect_filled(rect, CornerRadius::same(8), pal().panel);
    let inner = rect.shrink(8.0);
    let to = |db_in: f32, db_out: f32| {
        Pos2::new(
            inner.left() + inner.width() * ((db_in + 60.0) / 60.0).clamp(0.0, 1.0),
            inner.bottom() - inner.height() * ((db_out + 60.0) / 60.0).clamp(0.0, 1.0),
        )
    };
    let grid = Stroke::new(1.0, pal().hover);
    for db in [-48.0, -36.0, -24.0, -12.0] {
        p.line_segment([to(db, -60.0), to(db, 0.0)], grid);
        p.line_segment([to(-60.0, db), to(0.0, db)], grid);
    }
    p.line_segment([to(-60.0, -60.0), to(0.0, 0.0)], Stroke::new(1.0, pal().border));
    let t = c.threshold_db;
    p.extend(Shape::dashed_line(&[to(t, -60.0), to(t, 0.0)], Stroke::new(1.0, pal().text_faint), 3.0, 3.0));
    let pts: Vec<Pos2> = (0..=120)
        .map(|i| {
            let x = -60.0 + 60.0 * i as f32 / 120.0;
            to(x, x + dsp::comp_curve(c, x) + c.makeup_db)
        })
        .collect();
    p.add(Shape::line(pts, Stroke::new(2.0, if c.enabled { pal().accent_strong } else { pal().text_faint })));
    if let Some(x) = input_db.filter(|x| *x > -60.0) {
        p.circle_filled(to(x, x + dsp::comp_curve(c, x) + c.makeup_db), 4.0, pal().green);
    }
    p.text(rect.left_bottom() + Vec2::new(4.0, -2.0), Align2::LEFT_BOTTOM, "in", FontId::proportional(9.0), pal().text_faint);
    p.text(rect.left_top() + Vec2::new(4.0, 2.0), Align2::LEFT_TOP, "out", FontId::proportional(9.0), pal().text_faint);
}

// ───────────────────────────── App ─────────────────────────────

impl App {
    pub(super) fn toggle_mute(&mut self) {
        if !self.in_call() {
            return;
        }
        let muted = !self.call.muted;
        self.send(Cmd::SetMuted(muted));
        self.media.play_sound(if muted { Sound::Mute } else { Sound::Unmute });
    }

    pub(super) fn toggle_camera(&mut self) {
        if !self.settings.camera_asked {
            self.settings.camera_asked = true;
            crate::camera::request_permission();
        }
        self.send(Cmd::SetCamera { on: !self.call.camera, settings: self.prefs.camera.clone() });
    }

    pub(super) fn toggle_deafen(&mut self) {
        let deaf = !self.media.deafened.load(Ordering::Relaxed);
        self.media.deafened.store(deaf, Ordering::Relaxed);
        // Deafening also mutes; undeafening leaves the mic as it was.
        if deaf && self.in_call() && !self.call.muted {
            self.send(Cmd::SetMuted(true));
        }
        if !deaf {
            self.media.play_sound(Sound::Unmute);
        }
    }

    /// Keybinds in this window, toggles from global shortcuts, and starting global shortcuts.
    pub(super) fn keybinds_frame(&mut self, ctx: &egui::Context) {
        if self.settings.recording.is_some() {
            self.media.ptt_window.store(false, Ordering::Relaxed);
            return;
        }
        let kb = self.prefs.keybinds.clone();
        let (ptt, mute, deaf) = ctx.input(|i| {
            (
                kb.ptt.as_ref().is_some_and(|k| k.held(i)),
                kb.mute.as_ref().is_some_and(|k| k.pressed(i)),
                kb.deafen.as_ref().is_some_and(|k| k.pressed(i)),
            )
        });
        self.media.ptt_window.store(ptt, Ordering::Relaxed);
        // When the desktop also owns these keys it reports them itself; don't toggle twice.
        let global_has = self.hotkeys.as_ref().is_some_and(|g| g.active.load(Ordering::Relaxed));
        if !global_has {
            if mute {
                self.toggle_mute();
            }
            if deaf {
                self.toggle_deafen();
            }
        }
        let pending: Vec<Action> = self.hotkeys.as_ref().map(|g| std::mem::take(&mut *g.pending.lock())).unwrap_or_default();
        for a in pending {
            match a {
                Action::Mute => self.toggle_mute(),
                Action::Deafen => self.toggle_deafen(),
                Action::Ptt => {}
            }
        }
        // System-wide shortcuts start with the first call, so the desktop's dialog has context.
        if kb.global && self.hotkeys.is_none() && self.call.phase == CallPhase::Connected && !self.hotkeys_tried {
            self.hotkeys_tried = true;
            self.hotkeys = Some(hotkeys::start(&kb, self.media.clone()));
        }
        if self.prefs.voice.mode == InputMode::PushToTalk && self.in_call() {
            ctx.request_repaint_after(std::time::Duration::from_millis(50));
        }
    }

    fn restart_hotkeys(&mut self) {
        let was = self.hotkeys.take();
        drop(was);
        if self.prefs.keybinds.global && (self.hotkeys_tried || self.in_call()) {
            self.hotkeys_tried = true;
            self.hotkeys = Some(hotkeys::start(&self.prefs.keybinds, self.media.clone()));
        }
    }

    fn stop_mic_test(&mut self) {
        self.settings.testing = false;
        self.media.loopback.store(false, Ordering::Relaxed);
        self.settings.test_engine = None;
    }

    fn start_mic_test(&mut self) {
        self.settings.test_error = None;
        if !self.in_call() && self.settings.test_engine.is_none() {
            let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
            match AudioEngine::start(self.media.clone(), tx) {
                Ok(e) => self.settings.test_engine = Some(e),
                Err(e) => {
                    self.settings.test_error = Some(format!("Couldn't open your mic: {e:#}"));
                    return;
                }
            }
        }
        self.settings.testing = true;
        self.media.loopback.store(true, Ordering::Relaxed);
    }

    pub(super) fn settings_dialog(&mut self, ctx: &egui::Context) {
        // A call has its own audio engine; the test's would open the mic a second time.
        if self.in_call() && self.settings.test_engine.is_some() {
            self.settings.test_engine = None;
        }
        if !self.settings_open {
            if self.settings.testing || self.settings.test_engine.is_some() {
                self.stop_mic_test();
            }
            return;
        }
        let mut open = true;
        let screen = ctx.content_rect();
        let size = Vec2::new(900.0f32.min(screen.width() - 40.0), 640.0f32.min(screen.height() - 60.0));
        egui::Window::new(RichText::new("Settings").strong().size(17.0))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .pivot(egui::Align2::CENTER_CENTER).default_pos(ctx.content_rect().center()).constrain(true).movable(true)
            .fixed_size(size)
            .frame(egui::Frame::window(&ctx.global_style()).inner_margin(Margin::same(16)))
            .show(ctx, |ui| {
                ui.horizontal_top(|ui| {
                    ui.allocate_ui_with_layout(Vec2::new(150.0, size.y - 40.0), Layout::top_down(Align::Min), |ui| {
                        ui.set_width(150.0);
                        for (tab, icon, label) in [
                            (Tab::Voice, Icon::Mic, "Voice & audio"),
                            (Tab::Video, Icon::Camera, "Video"),
                            (Tab::Keybinds, Icon::Keyboard, "Keybinds"),
                            (Tab::Appearance, Icon::Palette, "Appearance"),
                            (Tab::Connections, Icon::Plug, "Connections"),
                            (Tab::General, Icon::Gear, "General"),
                        ] {
                            if nav_item(ui, icon, label, self.settings.tab == tab).clicked() {
                                self.settings.tab = tab;
                            }
                        }
                    });
                    ui.add_space(12.0);
                    ui.separator();
                    ui.add_space(8.0);
                    let page_w = ui.available_width();
                    ui.allocate_ui_with_layout(Vec2::new(page_w, size.y - 40.0), Layout::top_down(Align::Min), |ui| {
                        egui::ScrollArea::vertical().id_salt("settings-page").auto_shrink([false, false]).show(ui, |ui| {
                            ui.set_width(page_w - 14.0);
                            match self.settings.tab {
                                Tab::Voice => self.voice_page(ui),
                                Tab::Video => self.video_page(ui),
                                Tab::Keybinds => self.keybinds_page(ui),
                                Tab::Appearance => self.appearance_page(ui),
                                Tab::Connections => self.connections_page(ui),
                                Tab::General => self.general_page(ui),
                            }
                        });
                    });
                });
            });
        if !open {
            self.settings_open = false;
            self.stop_mic_test();
            self.save_prefs();
        }
    }

    fn voice_page(&mut self, ui: &mut egui::Ui) {
        let before = self.prefs.voice.clone();
        let mut preset_applied = false;
        let engine_live = self.in_call() || self.settings.test_engine.is_some();
        if engine_live {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(33));
        }
        let meter = *self.media.meter.lock();
        let fresh = engine_live && meter.updated.is_some_and(|t| t.elapsed().as_millis() < 500);

        // ---- devices ----
        if self.settings.devices.is_none() {
            self.settings.devices = Some(audio::list_devices());
        }
        let (inputs, outputs) = self.settings.devices.clone().unwrap_or_default();
        card(ui, "Devices", None, |ui| {
            let v = &mut self.prefs.voice;
            let name_of = |list: &[DeviceInfo], id: &Option<String>| match id {
                None => "System default".to_owned(),
                Some(id) => list.iter().find(|d| &d.id == id).map(|d| d.name.clone()).unwrap_or_else(|| "Not connected".into()),
            };
            egui::Grid::new("devices").num_columns(2).spacing(Vec2::new(12.0, 8.0)).show(ui, |ui| {
                ui.label(RichText::new("Microphone").color(pal().text_muted));
                egui::ComboBox::from_id_salt("in-dev").width(380.0).selected_text(name_of(&inputs, &v.input_device)).show_ui(ui, |ui| {
                    ui.selectable_value(&mut v.input_device, None, "System default");
                    for d in &inputs {
                        ui.selectable_value(&mut v.input_device, Some(d.id.clone()), &d.name);
                    }
                });
                ui.end_row();
                ui.label(RichText::new("Speakers").color(pal().text_muted));
                egui::ComboBox::from_id_salt("out-dev").width(380.0).selected_text(name_of(&outputs, &v.output_device)).show_ui(ui, |ui| {
                    ui.selectable_value(&mut v.output_device, None, "System default");
                    for d in &outputs {
                        ui.selectable_value(&mut v.output_device, Some(d.id.clone()), &d.name);
                    }
                });
                ui.end_row();
                ui.label(RichText::new("Input volume").color(pal().text_muted));
                ui.add(egui::Slider::new(&mut v.input_gain_db, -20.0..=20.0).suffix(" dB").step_by(0.5).trailing_fill(true));
                ui.end_row();
                ui.label(RichText::new("Output volume").color(pal().text_muted));
                let mut m = *self.media.master.lock() * 100.0;
                if ui.add(egui::Slider::new(&mut m, 0.0..=200.0).suffix(" %").trailing_fill(true)).changed() {
                    *self.media.master.lock() = m / 100.0;
                }
                ui.end_row();
            });
            ui.horizontal(|ui| {
                if ui.small_button("Refresh devices").clicked() {
                    self.settings.devices = Some(audio::list_devices());
                }
                let (i, o) = self.media.devices_in_use.lock().clone();
                if engine_live && !i.is_empty() {
                    ui.label(RichText::new(format!("In use: {i} → {o}")).small().color(pal().text_faint));
                }
            });
            if let Some(e) = self.media.audio_error.lock().clone() {
                ui.label(RichText::new(e).small().color(pal().red));
            }
        });

        // ---- mic test & input mode ----
        card(ui, "Mic test", None, |ui| {
            ui.horizontal(|ui| {
                let label = if self.settings.testing { "Stop" } else { "Let's check" };
                if theme::pill(ui, label, if self.settings.testing { pal().red } else { pal().accent }).clicked() {
                    if self.settings.testing { self.stop_mic_test() } else { self.start_mic_test() }
                }
                let msg = if !engine_live {
                    "Talk and hear yourself back, with all the processing below.".to_owned()
                } else if !fresh {
                    "Waiting for the mic…".to_owned()
                } else if meter.frame.output_peak_db > -1.0 {
                    "Too loud: you're clipping. Turn the input volume down.".to_owned()
                } else if meter.transmitting {
                    "You're coming through.".to_owned()
                } else if self.call.muted && self.in_call() {
                    "You're muted.".to_owned()
                } else if self.prefs.voice.mode == InputMode::PushToTalk && !self.media.ptt_window.load(Ordering::Relaxed) && !self.media.ptt_down.load(Ordering::Relaxed) {
                    "Hold your push-to-talk key to talk.".to_owned()
                } else {
                    "Quiet: the gate is closed.".to_owned()
                };
                ui.label(RichText::new(msg).color(pal().text_muted));
            });
            if let Some(e) = &self.settings.test_error {
                ui.label(RichText::new(e).small().color(pal().red));
            }
            ui.add_space(8.0);
            let v = &mut self.prefs.voice;
            ui.horizontal(|ui| {
                ui.label(RichText::new("Input mode").color(pal().text_muted));
                if theme::chip(ui, v.mode == InputMode::VoiceActivity, "Voice activity").clicked() {
                    v.mode = InputMode::VoiceActivity;
                }
                if theme::chip(ui, v.mode == InputMode::PushToTalk, "Push to talk").clicked() {
                    v.mode = InputMode::PushToTalk;
                }
            });
            ui.add_space(6.0);
            match v.mode {
                InputMode::VoiceActivity => {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Sensitivity").color(pal().text_muted));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let mut auto = v.gate.auto;
                            if switch(ui, &mut auto).changed() {
                                v.gate.auto = auto;
                                v.gate.enabled = true;
                            }
                            ui.label(RichText::new("Automatic").small().color(pal().text_muted));
                        });
                    });
                    let thr = (!v.gate.auto && v.gate.enabled).then_some(v.gate.threshold_db);
                    let floor = (v.gate.auto && fresh && v.noise != NoiseSuppression::Rnnoise).then_some(meter.frame.noise_floor_db + 12.0);
                    if let Some(t) = level_meter(ui, meter.frame.input_db, meter.frame.gate_open, thr, floor, fresh) {
                        v.gate.threshold_db = t.clamp(-80.0, 0.0);
                    }
                    let vad_hint;
                    let hint = if v.gate.auto && v.noise == NoiseSuppression::Rnnoise {
                        vad_hint = if fresh {
                            format!("RNNoise's voice detector decides when you're talking (voice: {:.0}%).", meter.vad * 100.0)
                        } else {
                            "RNNoise's voice detector decides when you're talking.".to_owned()
                        };
                        vad_hint.as_str()
                    } else if v.gate.auto {
                        "Opens about 12 dB above the background noise (the faint line)."
                    } else {
                        "Drag the line: sounds quieter than it aren't sent."
                    };
                    ui.label(RichText::new(hint).small().color(pal().text_faint));
                }
                InputMode::PushToTalk => {
                    let _ = level_meter(ui, meter.frame.input_db, meter.transmitting, None, None, fresh);
                    let key = self.prefs.keybinds.ptt.as_ref().map(|k| k.label());
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Key").color(pal().text_muted));
                        let rec = self.settings.recording == Some(Action::Ptt);
                        let txt = if rec { "Press a key…".to_owned() } else { key.clone().unwrap_or_else(|| "Choose a key".into()) };
                        if ui.add(egui::Button::new(RichText::new(txt).color(pal().text_strong)).min_size(Vec2::new(150.0, 28.0))).clicked() {
                            self.settings.recording = Some(Action::Ptt);
                        }
                    });
                    slider_row(ui, "Release delay", &mut self.prefs.voice.ptt_release_ms, 0.0..=1000.0, " ms", 10.0);
                }
            }
        });

        // ---- presets ----
        card(ui, "Presets", None, |ui| {
            ui.horizontal_wrapped(|ui| {
                for p in dsp::PRESETS {
                    if theme::chip(ui, self.prefs.voice.preset == p, p).clicked() {
                        dsp::apply_preset(&mut self.prefs.voice, p);
                        preset_applied = true;
                    }
                }
                if !dsp::PRESETS.contains(&self.prefs.voice.preset.as_str()) {
                    let _ = theme::chip(ui, true, "Custom");
                }
            });
            let hint = dsp::preset_hint(&self.prefs.voice.preset);
            ui.label(RichText::new(if hint.is_empty() { "Your own settings." } else { hint }).small().color(pal().text_faint));
        });

        // ---- processing ----
        card(ui, "Processing", None, |ui| {
            let v = &mut self.prefs.voice;
            switch_row(ui, &mut v.echo_cancel, "Echo cancellation", "Stops others hearing themselves through your speakers.");
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(RichText::new("Noise suppression").color(pal().text_strong));
                    let hint = match v.noise {
                        NoiseSuppression::Off => "Off: everything your mic hears is sent.",
                        NoiseSuppression::Standard => "WebRTC's suppressor: steady noise like fans and hum.",
                        NoiseSuppression::Rnnoise => "RNNoise (AI): also keyboards, clicks and background chatter.",
                    };
                    ui.label(RichText::new(hint).small().color(pal().text_faint));
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    for (n, l) in [(NoiseSuppression::Rnnoise, "RNNoise"), (NoiseSuppression::Standard, "Standard"), (NoiseSuppression::Off, "Off")] {
                        if theme::chip(ui, v.noise == n, l).clicked() {
                            v.noise = n;
                        }
                    }
                });
            });
            ui.add_space(4.0);
            switch_row(ui, &mut v.auto_gain, "Automatic gain", "Evens out your volume. Turn off if you use the compressor.");
            ui.add_space(4.0);
            switch_row(ui, &mut v.high_pass, "Low-cut filter", "Removes rumble below ~80 Hz (desk bumps, AC).");
        });

        // ---- EQ ----
        let spec = if fresh { Some(self.update_spectrum()) } else { None };
        let mut eq = self.prefs.voice.eq.clone();
        let mut eq_on = eq.enabled;
        let (sw, ch) = card(ui, "Equalizer", Some(&mut eq_on), |ui| {
            let mut changed = eq_graph(ui, &mut self.settings, &mut eq, spec.as_deref());
            ui.add_space(6.0);
            if let Some(i) = self.settings.eq_sel.filter(|i| *i < eq.bands.len()) {
                let mut remove = false;
                let b = &mut eq.bands[i];
                let speed = (b.freq * 0.01) as f64;
                ui.horizontal(|ui| {
                    ui.label(RichText::new(format!("Band {}", i + 1)).strong().color(pal().text_strong));
                    egui::ComboBox::from_id_salt("band-kind").width(100.0).selected_text(b.kind.label()).show_ui(ui, |ui| {
                        for k in BandKind::ALL {
                            changed |= ui.selectable_value(&mut b.kind, k, k.label()).changed();
                        }
                    });
                    changed |= ui.add(egui::DragValue::new(&mut b.freq).range(F_MIN..=F_MAX).speed(speed).suffix(" Hz")).changed();
                    ui.add_enabled_ui(b.kind.has_gain(), |ui| {
                        changed |= ui.add(egui::DragValue::new(&mut b.gain_db).range(-EQ_DB..=EQ_DB).speed(0.1).suffix(" dB")).changed();
                    });
                    changed |= ui.add(egui::DragValue::new(&mut b.q).range(0.1..=12.0).speed(0.01).prefix("Q ")).changed();
                    changed |= ui.checkbox(&mut b.enabled, "On").changed();
                    remove = theme::icon_button_sized(ui, Icon::Trash, "Remove band", false, false, 24.0).clicked();
                });
                if remove {
                    eq.bands.remove(i);
                    self.settings.eq_sel = None;
                    changed = true;
                }
            } else {
                ui.label(RichText::new("Click a point to edit it. Double-click empty space to add a band.").small().color(pal().text_faint));
            }
            ui.horizontal(|ui| {
                if ui.add_enabled(eq.bands.len() < MAX_BANDS, egui::Button::new("Add band")).clicked() {
                    eq.bands.push(Band::new(BandKind::Peak, 1000.0, 0.0, 1.0));
                    self.settings.eq_sel = Some(eq.bands.len() - 1);
                    changed = true;
                }
                if ui.button("Flatten").clicked() {
                    for b in &mut eq.bands {
                        b.gain_db = 0.0;
                    }
                    changed = true;
                }
                if ui.button("Reset").clicked() {
                    let on = eq.enabled;
                    eq = dsp::Eq { enabled: on, ..Default::default() };
                    self.settings.eq_sel = None;
                    changed = true;
                }
            });
            changed
        });
        if sw || ch {
            eq.enabled = eq_on;
            self.prefs.voice.eq = eq;
        }

        // ---- compressor ----
        let mut comp = self.prefs.voice.comp.clone();
        let mut on = comp.enabled;
        let (sw, ch) = card(ui, "Compressor", Some(&mut on), |ui| {
            let mut changed = false;
            ui.horizontal_top(|ui| {
                comp_graph(ui, &comp, fresh.then_some(meter.frame.input_db));
                ui.add_space(10.0);
                ui.vertical(|ui| {
                    changed |= slider_row(ui, "Threshold", &mut comp.threshold_db, -60.0..=0.0, " dB", 0.5);
                    changed |= slider_row(ui, "Ratio", &mut comp.ratio, 1.0..=20.0, ":1", 0.1);
                    changed |= slider_row(ui, "Knee", &mut comp.knee_db, 0.0..=24.0, " dB", 0.5);
                    changed |= slider_row(ui, "Attack", &mut comp.attack_ms, 0.1..=100.0, " ms", 0.1);
                    changed |= slider_row(ui, "Release", &mut comp.release_ms, 10.0..=1000.0, " ms", 5.0);
                    changed |= slider_row(ui, "Makeup", &mut comp.makeup_db, 0.0..=24.0, " dB", 0.5);
                    gr_meter(ui, "Reduction", if fresh { meter.frame.comp_db } else { 0.0 });
                });
            });
            changed
        });
        if sw || ch {
            comp.enabled = on;
            self.prefs.voice.comp = comp;
        }

        // ---- gate & limiter ----
        let v = &mut self.prefs.voice;
        let mut gate_on = v.gate.enabled;
        let (sw, _) = card(ui, "Noise gate", Some(&mut gate_on), |ui| {
            ui.label(RichText::new("Mutes you between sentences. Its threshold is the sensitivity under Mic test.").small().color(pal().text_faint));
            slider_row(ui, "Attack", &mut v.gate.attack_ms, 0.1..=50.0, " ms", 0.1);
            slider_row(ui, "Hold", &mut v.gate.hold_ms, 0.0..=1000.0, " ms", 10.0);
            slider_row(ui, "Release", &mut v.gate.release_ms, 5.0..=1000.0, " ms", 5.0);
            slider_row(ui, "Range", &mut v.gate.range_db, -80.0..=0.0, " dB", 1.0);
        });
        if sw {
            v.gate.enabled = gate_on;
        }
        let mut lim_on = v.limiter.enabled;
        let (sw, _) = card(ui, "Limiter", Some(&mut lim_on), |ui| {
            ui.label(RichText::new("A hard ceiling so shouting and laughing never distort.").small().color(pal().text_faint));
            slider_row(ui, "Ceiling", &mut v.limiter.ceiling_db, -12.0..=0.0, " dB", 0.1);
            slider_row(ui, "Release", &mut v.limiter.release_ms, 10.0..=500.0, " ms", 5.0);
            gr_meter(ui, "Reduction", if fresh { meter.frame.limit_db } else { 0.0 });
        });
        if sw {
            v.limiter.enabled = lim_on;
        }

        // ---- sounds ----
        let mut snd = self.prefs.voice.sounds;
        let (sw, play) = card(ui, "Sounds", Some(&mut snd), |ui| {
            ui.label(RichText::new("Join, leave, mute and stream sounds.").small().color(pal().text_faint));
            let mut vol = self.prefs.voice.sounds_volume * 100.0;
            let ch = slider_row(ui, "Volume", &mut vol, 0.0..=100.0, " %", 1.0);
            self.prefs.voice.sounds_volume = vol / 100.0;
            let _ = ch;
            ui.small_button("Play").clicked()
        });
        if sw {
            self.prefs.voice.sounds = snd;
        }

        // ---- apply ----
        let v = &mut self.prefs.voice;
        if *v != before {
            let processing_changed = {
                let strip = |s: &VoiceSettings| {
                    let mut s = s.clone();
                    s.input_device = None;
                    s.output_device = None;
                    s.mode = InputMode::VoiceActivity;
                    s.ptt_release_ms = 0.0;
                    s.sounds = false;
                    s.sounds_volume = 0.0;
                    s.preset.clear();
                    s.gate.threshold_db = 0.0;
                    s.gate.auto = false;
                    s
                };
                strip(v) != strip(&before)
            };
            if processing_changed && !preset_applied {
                v.preset = "Custom".into();
            }
            let v = v.clone();
            self.media.set_voice(&v);
        }
        if play {
            if !self.in_call() && self.settings.test_engine.is_none() {
                // Briefly open the output so the sound can be heard.
                self.start_mic_test();
                self.media.loopback.store(false, Ordering::Relaxed);
                self.settings.testing = false;
            }
            self.media.play_sound(Sound::Join);
        }
        self.capture_keybind(ui.ctx());
    }

    /// Smoothed spectrum of the last 2048 processed samples (peaks fall ~40 dB/s).
    fn update_spectrum(&mut self) -> Vec<f32> {
        let samples: Vec<f32> = {
            let sc = self.media.scope.lock();
            if sc.len() < 2048 {
                return self.settings.spectrum.clone();
            }
            sc.iter().skip(sc.len() - 2048).copied().collect()
        };
        let new = dsp::spectrum(&samples);
        let s = &mut self.settings.spectrum;
        if s.len() != new.len() {
            *s = new;
        } else {
            for (o, n) in s.iter_mut().zip(new) {
                *o = n.max(*o - 1.3);
            }
        }
        s.clone()
    }

    /// While a keybind button is waiting, take the next key press.
    fn capture_keybind(&mut self, ctx: &egui::Context) {
        let Some(action) = self.settings.recording else { return };
        let got = ctx.input(|i| {
            i.events.iter().find_map(|e| match e {
                egui::Event::Key { key, pressed: true, modifiers, .. } => Some((*key, *modifiers)),
                _ => None,
            })
        });
        let Some((key, mods)) = got else { return };
        self.settings.recording = None;
        if key == egui::Key::Escape {
            return;
        }
        let kb = Keybind::from_event(key, mods);
        let slot = match action {
            Action::Ptt => &mut self.prefs.keybinds.ptt,
            Action::Mute => &mut self.prefs.keybinds.mute,
            Action::Deafen => &mut self.prefs.keybinds.deafen,
        };
        *slot = Some(kb);
        self.restart_hotkeys();
        self.save_prefs();
    }

    fn keybinds_page(&mut self, ui: &mut egui::Ui) {
        card(ui, "Keybinds", None, |ui| {
            egui::Grid::new("binds").num_columns(3).spacing(Vec2::new(16.0, 10.0)).show(ui, |ui| {
                for (action, label) in [(Action::Ptt, "Push to talk"), (Action::Mute, "Toggle mute"), (Action::Deafen, "Toggle deafen")] {
                    let cur = match action {
                        Action::Ptt => self.prefs.keybinds.ptt.clone(),
                        Action::Mute => self.prefs.keybinds.mute.clone(),
                        Action::Deafen => self.prefs.keybinds.deafen.clone(),
                    };
                    ui.label(RichText::new(label).color(pal().text_strong));
                    let rec = self.settings.recording == Some(action);
                    let txt = if rec { "Press a key… (Esc cancels)".to_owned() } else { cur.as_ref().map(|k| k.label()).unwrap_or_else(|| "Not set".into()) };
                    if ui.add(egui::Button::new(RichText::new(txt).color(pal().text_strong)).min_size(Vec2::new(220.0, 30.0))).clicked() {
                        self.settings.recording = Some(action);
                    }
                    if cur.is_some() && theme::icon_button_sized(ui, Icon::Close, "Clear", false, false, 24.0).clicked() {
                        match action {
                            Action::Ptt => self.prefs.keybinds.ptt = None,
                            Action::Mute => self.prefs.keybinds.mute = None,
                            Action::Deafen => self.prefs.keybinds.deafen = None,
                        }
                        self.restart_hotkeys();
                    } else if cur.is_none() {
                        ui.label("");
                    }
                    ui.end_row();
                }
            });
            ui.add_space(8.0);
            let mut g = self.prefs.keybinds.global;
            if switch_row(ui, &mut g, "Work in other apps", "Keybinds also work while a game or another window is focused.") {
                self.prefs.keybinds.global = g;
                self.restart_hotkeys();
            }
            let status = self.hotkeys.as_ref().map(|h| h.status.lock().clone()).unwrap_or_else(|| {
                if self.prefs.keybinds.global {
                    "System-wide shortcuts are set up when you join your first call.".into()
                } else {
                    "Keybinds only work while this window is focused.".into()
                }
            });
            ui.label(RichText::new(status).small().color(pal().text_faint));
            if cfg!(target_os = "linux") {
                ui.label(
                    RichText::new("On Linux your desktop owns system-wide keys: it asks once, and you can change them later in its shortcut settings.")
                        .small()
                        .color(pal().text_faint),
                );
            }
        });
        self.capture_keybind(ui.ctx());
    }

    fn video_page(&mut self, ui: &mut egui::Ui) {
        let vp = &mut self.prefs.video;
        card(ui, "While watching", None, |ui| {
            switch_row(ui, &mut vp.show_stats, "Stream stats", "Resolution, frame rate, bitrate, codec and packet loss on each stream.");
            ui.add_space(4.0);
            switch_row(ui, &mut vp.show_ping, "Connection info", "Ping and connection bars in the voice panel.");
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new("Camera quality").color(pal().text_strong));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    for q in ReceiveQuality::ALL.iter().rev() {
                        if theme::chip(ui, vp.camera_quality == *q, q.label()).clicked() {
                            vp.camera_quality = *q;
                            *self.media.camera_quality.lock() = *q;
                        }
                    }
                });
            });
            ui.label(
                RichText::new("Lower quality saves bandwidth when someone sends several layers. Right-click a stream to change just that one.")
                    .small()
                    .color(pal().text_faint),
            );
        });
        if self.settings.cameras.is_none() {
            self.settings.cameras = Some(crate::camera::list());
        }
        let cams = self.settings.cameras.clone().unwrap_or_default();
        let before = self.prefs.camera.clone();
        card(ui, "Camera", None, |ui| {
            let c = &mut self.prefs.camera;
            let name = match &c.device {
                None => cams.first().map(|d| d.name.clone()).unwrap_or_else(|| "No camera found".into()),
                Some(id) => cams.iter().find(|d| &d.id == id).map(|d| d.name.clone()).unwrap_or_else(|| "Not connected".into()),
            };
            egui::Grid::new("cam").num_columns(2).spacing(Vec2::new(12.0, 8.0)).show(ui, |ui| {
                ui.label(RichText::new("Device").color(pal().text_muted));
                ui.horizontal(|ui| {
                    egui::ComboBox::from_id_salt("cam-dev").width(320.0).selected_text(name).show_ui(ui, |ui| {
                        ui.selectable_value(&mut c.device, None, "First camera");
                        for d in &cams {
                            ui.selectable_value(&mut c.device, Some(d.id.clone()), &d.name);
                        }
                    });
                    if ui.small_button("Refresh").clicked() {
                        self.settings.cameras = Some(crate::camera::list());
                    }
                });
                ui.end_row();
                ui.label(RichText::new("Resolution").color(pal().text_muted));
                ui.horizontal(|ui| {
                    for r in crate::camera::CamResolution::ALL {
                        if theme::chip(ui, c.resolution == r, r.label()).clicked() {
                            c.resolution = r;
                        }
                    }
                });
                ui.end_row();
                ui.label(RichText::new("Frame rate").color(pal().text_muted));
                ui.horizontal(|ui| {
                    for f in [15, 30, 60] {
                        if theme::chip(ui, c.fps == f, &format!("{f} fps")).clicked() {
                            c.fps = f;
                        }
                    }
                });
                ui.end_row();
            });
            ui.add_space(4.0);
            switch_row(ui, &mut c.mirror, "Mirror my preview", "Only your own view is flipped; others see you the right way round.");
            ui.label(
                RichText::new("Sent in three layers (simulcast) so people on slow connections get a smaller one. Changing these restarts your camera.")
                    .small()
                    .color(pal().text_faint),
            );
        });
        if self.prefs.camera != before && self.call.camera {
            // Turning it "on" again restarts it with the new settings.
            self.send(Cmd::SetCamera { on: true, settings: self.prefs.camera.clone() });
        }
        card(ui, "Video encoding", None, |ui| {
            let s = &mut self.prefs.share;
            ui.horizontal_wrapped(|ui| {
                for e in crate::screen::Encoder::available() {
                    if theme::chip(ui, s.encoder == *e, e.label()).clicked() {
                        s.encoder = *e;
                    }
                }
            });
            ui.label(RichText::new(s.encoder.hint()).small().color(pal().text_faint));
            if let Some(t) = self.media.stats.lock().tracks.get("local-screen").filter(|t| !t.encoder.is_empty()) {
                ui.add_space(4.0);
                let limit = if t.limited_by.is_empty() { String::new() } else { format!(" · limited by {}", t.limited_by) };
                ui.label(
                    RichText::new(format!(
                        "In use: {} on the {} · {}×{}{limit}",
                        t.encoder,
                        if t.hardware { "GPU" } else { "CPU" },
                        t.width,
                        t.height
                    ))
                    .color(pal().text),
                );
            }
            let gpus = crate::gpu::list();
            let usable: Vec<&crate::gpu::Gpu> = gpus.iter().filter(|g| g.va_driver().is_some()).collect();
            if usable.len() > 1 {
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("GPU").color(pal().text_strong));
                    let vp = &mut self.prefs.video;
                    let current = if vp.encode_gpu == "auto" {
                        "Automatic (graphics card first)".to_string()
                    } else {
                        gpus.iter().find(|g| g.node == vp.encode_gpu).map(|g| g.label()).unwrap_or_else(|| vp.encode_gpu.clone())
                    };
                    egui::ComboBox::from_id_salt("encode_gpu").selected_text(current).show_ui(ui, |ui| {
                        ui.selectable_value(&mut vp.encode_gpu, "auto".to_string(), "Automatic (graphics card first)");
                        for g in &usable {
                            ui.selectable_value(&mut vp.encode_gpu, g.node.clone(), g.label());
                        }
                    });
                });
                ui.label(RichText::new("Takes effect next time Kite starts.").small().color(pal().text_faint));
            }
        });
        let s = self.prefs.share.clone();
        card(ui, "Going live", None, |ui| {
            ui.label(
                RichText::new(format!(
                    "{} · {} fps · {} · {:.0} Mbps",
                    s.resolution.label(),
                    s.fps,
                    s.codec.label(),
                    s.bitrate_kbps as f32 / 1000.0
                ))
                .color(pal().text),
            );
            ui.label(RichText::new("Changed in the Go Live dialog each time you share.").small().color(pal().text_faint));
        });
    }
}

// ───────────────────────────── call overlays ─────────────────────────────

pub(super) fn quality_color(q: u8) -> Color32 {
    match q {
        3 | 2 => pal().green,
        1 => pal().yellow,
        _ => pal().red,
    }
}

pub(super) fn ping_color(ms: f64) -> Color32 {
    if ms < 100.0 {
        pal().green
    } else if ms < 250.0 {
        pal().yellow
    } else {
        pal().red
    }
}

/// Three little signal bars, right edge at `right_center`.
pub(super) fn paint_bars(p: &egui::Painter, right_center: Pos2, q: u8) {
    let col = quality_color(q);
    for i in 0..3u8 {
        let h = 4.0 + i as f32 * 3.0;
        let x = right_center.x - (2 - i) as f32 * 4.5;
        let r = Rect::from_min_max(Pos2::new(x - 3.0, right_center.y + 5.0 - h), Pos2::new(x, right_center.y + 5.0));
        p.rect_filled(r, 1.0, if i < q.max(1) { col } else { Color32::from_white_alpha(40) });
    }
}

pub(super) fn fmt_kbps(k: f64) -> String {
    if k >= 1000.0 { format!("{:.1} Mbps", k / 1000.0) } else { format!("{:.0} kbps", k) }
}

impl App {
    /// "Stats for nerds" lines for one video tile.
    pub(super) fn stats_lines(&self, key: &str) -> Vec<String> {
        let st = self.media.stats.lock();
        let Some(t) = st.tracks.get(key) else { return Vec::new() };
        let mut v = vec![format!("{}×{} · {:.0} fps", t.width, t.height, t.fps)];
        let codec = if t.codec.is_empty() { String::new() } else { format!("{} · ", t.codec.to_uppercase()) };
        v.push(format!("{codec}{}", fmt_kbps(t.kbps)));
        if key != "local-screen" {
            v.push(format!("lost {} · jitter {:.0} ms · dropped {}", t.packets_lost, t.jitter_ms, t.frames_dropped));
        } else {
            if !t.encoder.is_empty() {
                v.push(format!("encoder {} ({})", t.encoder, if t.hardware { "GPU" } else { "CPU" }));
            }
            if !t.limited_by.is_empty() {
                v.push(format!("limited by {}", t.limited_by));
            }
        }
        v
    }

    pub(super) fn paint_stats_box(&self, p: &egui::Painter, rect: Rect, key: &str) {
        if !self.prefs.video.show_stats {
            return;
        }
        let lines = self.stats_lines(key);
        if lines.is_empty() {
            return;
        }
        let text = lines.join("\n");
        let g = p.layout(text, FontId::monospace(10.5), Color32::WHITE, 400.0);
        let r = Rect::from_min_size(rect.right_bottom() - g.size() - Vec2::new(18.0, 16.0), g.size() + Vec2::new(10.0, 8.0));
        p.rect_filled(r, CornerRadius::same(4), Color32::from_black_alpha(190));
        p.galley(r.min + Vec2::new(5.0, 4.0), g, Color32::WHITE);
    }

    /// Ping and connection bars under "Voice connected".
    pub(super) fn connection_line(&self, ui: &mut egui::Ui) {
        if !self.prefs.video.show_ping {
            return;
        }
        let st = self.media.stats.lock().clone();
        let Some(ms) = st.ping_ms else { return };
        let own = self.call.participants.iter().find(|p| p.is_local).and_then(|p| st.quality.get(&p.identity)).copied();
        let resp = ui
            .horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                let (r, _) = ui.allocate_exact_size(Vec2::new(14.0, 12.0), Sense::hover());
                paint_bars(ui.painter(), r.right_center(), own.unwrap_or(if ms < 100.0 { 3 } else if ms < 250.0 { 2 } else { 1 }));
                ui.label(RichText::new(format!("{:.0} ms", ms)).small().color(ping_color(ms)));
            })
            .response;
        resp.on_hover_text(format!(
            "Round trip to the call server: {:.0} ms\nSending {} · receiving {}",
            ms,
            fmt_kbps(st.out_kbps),
            fmt_kbps(st.in_kbps)
        ));
    }

    /// Streams popped out into their own windows.
    pub(super) fn popout_windows(&mut self, ctx: &egui::Context) {
        let mut close = Vec::new();
        for key in self.popouts.clone() {
            let Some(t) = self.textures.get(&key) else {
                close.push(key);
                continue;
            };
            let (tex, size, label) = (t.handle.id(), t.size, t.label.clone());
            let stats = if self.prefs.video.show_stats { self.stats_lines(&key) } else { Vec::new() };
            let vid = egui::ViewportId::from_hash_of(("popout", &key));
            let closed = ctx.show_viewport_immediate(
                vid,
                egui::ViewportBuilder::default().with_title(format!("{label} — Kite")).with_inner_size([960.0, 540.0]).with_min_inner_size([320.0, 180.0]),
                |ui, _class| {
                    let rect = ui.max_rect();
                    let resp = ui.interact(rect, egui::Id::unique(("popout-area", vid)), Sense::click());
                    let p = ui.painter();
                    p.rect_filled(rect, 0.0, Color32::BLACK);
                    let img = theme::fit_rect(rect, size[0] as f32, size[1] as f32);
                    p.image(tex, img, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
                    if !stats.is_empty() {
                        let g = p.layout(stats.join("\n"), FontId::monospace(11.0), Color32::WHITE, 400.0);
                        let r = Rect::from_min_size(rect.min + Vec2::new(10.0, 10.0), g.size() + Vec2::new(10.0, 8.0));
                        p.rect_filled(r, CornerRadius::same(4), Color32::from_black_alpha(190));
                        p.galley(r.min + Vec2::new(5.0, 4.0), g, Color32::WHITE);
                    }
                    if resp.double_clicked() {
                        let fs = ui.input(|i| i.viewport().fullscreen.unwrap_or(false));
                        ui.ctx().send_viewport_cmd(egui::ViewportCommand::Fullscreen(!fs));
                    }
                    if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                        ui.ctx().send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
                    }
                    ui.input(|i| i.viewport().close_requested())
                },
            );
            if closed {
                close.push(key);
            }
        }
        self.popouts.retain(|k| !close.contains(k));
    }

    /// Right-click extras on a video tile: quality (cameras) and pop out.
    pub(super) fn video_menu(&mut self, ui: &mut egui::Ui, key: &str, is_screen: bool) {
        if !self.popouts.iter().any(|k| k == key) && ui.button("Pop out").clicked() {
            self.popouts.push(key.to_owned());
            ui.close();
        }
        if !is_screen {
            ui.separator();
            theme::section_label(ui, "Video quality");
            let cur = self.video_quality.get(key).copied().unwrap_or(self.prefs.video.camera_quality);
            ui.horizontal(|ui| {
                for q in ReceiveQuality::ALL {
                    if theme::chip(ui, cur == q, q.label()).clicked() {
                        self.video_quality.insert(key.to_owned(), q);
                        self.send(Cmd::SetVideoQuality { sid: key.to_owned(), quality: q });
                    }
                }
            });
        }
    }
}

fn nav_item(ui: &mut egui::Ui, icon: Icon, label: &str, sel: bool) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(150.0, 34.0), Sense::click());
    let p = ui.painter();
    let fill = if sel {
        pal().selected
    } else if resp.hovered() {
        pal().hover
    } else {
        Color32::TRANSPARENT
    };
    p.rect_filled(rect, CornerRadius::same(6), fill);
    let fg = if sel || resp.hovered() { pal().text_strong } else { pal().text_muted };
    crate::icons::paint(p, crate::icons::square(rect.left_center() + Vec2::new(18.0, 0.0), 16.0), icon, fg);
    p.text(rect.left_center() + Vec2::new(34.0, 0.0), Align2::LEFT_CENTER, label, FontId::proportional(14.0), fg);
    resp
}

/// Small picture of a theme: rail, sidebar with rows, chat with lines, accent chip.
fn theme_preview(ui: &mut egui::Ui, name: &str, c: &crate::themes::Palette, selected: bool) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(150.0, 112.0), Sense::click());
    let p = ui.painter();
    let pic = Rect::from_min_size(rect.min, Vec2::new(150.0, 84.0));
    p.rect_filled(pic, CornerRadius::same(8), c.main);
    let rail = Rect::from_min_size(pic.min, Vec2::new(18.0, pic.height()));
    p.rect_filled(rail, CornerRadius { nw: 8, sw: 8, ne: 0, se: 0 }, c.rail);
    for i in 0..3 {
        p.circle_filled(rail.center_top() + Vec2::new(0.0, 12.0 + i as f32 * 16.0), 5.0, c.sidebar.lerp_to_gamma(c.text_faint, 0.4));
    }
    let side = Rect::from_min_size(pic.min + Vec2::new(18.0, 0.0), Vec2::new(40.0, pic.height()));
    p.rect_filled(side, 0.0, c.sidebar);
    p.rect_filled(Rect::from_min_size(side.min + Vec2::new(4.0, 10.0), Vec2::new(32.0, 10.0)), CornerRadius::same(3), c.selected);
    for i in 0..3 {
        let y = side.top() + 30.0 + i as f32 * 13.0;
        p.rect_filled(Rect::from_min_size(Pos2::new(side.left() + 6.0, y), Vec2::new(24.0 - i as f32 * 4.0, 4.0)), CornerRadius::same(2), c.text_muted);
    }
    for (i, (w, col)) in [(56.0, c.text_strong), (76.0, c.text), (44.0, c.text), (64.0, c.text_muted)].iter().enumerate() {
        let y = pic.top() + 12.0 + i as f32 * 12.0;
        p.rect_filled(Rect::from_min_size(Pos2::new(side.right() + 10.0, y), Vec2::new(*w, 4.0)), CornerRadius::same(2), *col);
    }
    let input = Rect::from_min_max(Pos2::new(side.right() + 8.0, pic.bottom() - 18.0), Pos2::new(pic.right() - 8.0, pic.bottom() - 6.0));
    p.rect_filled(input, CornerRadius::same(4), c.input);
    p.circle_filled(Pos2::new(input.right() - 7.0, input.center().y), 3.5, c.accent_strong);
    let stroke = if selected {
        Stroke::new(2.0, pal().accent_strong)
    } else if resp.hovered() {
        Stroke::new(1.0, pal().text_muted)
    } else {
        Stroke::new(1.0, pal().border)
    };
    p.rect_stroke(pic, CornerRadius::same(8), stroke, egui::StrokeKind::Outside);
    let col = if selected { pal().text_strong } else { pal().text_muted };
    p.text(Pos2::new(rect.left() + 2.0, pic.bottom() + 15.0), Align2::LEFT_CENTER, name, FontId::proportional(13.0), col);
    resp
}

impl App {
    fn general_page(&mut self, ui: &mut egui::Ui) {
        card(ui, "Notifications", None, |ui| {
            switch_row(ui, &mut self.prefs.notifications, "Desktop notifications", "For new messages while the window isn't focused.");
            switch_row(ui, &mut self.prefs.notify_preview, "Show message text", "Off shows just \"New message\", so nothing private appears on screen.");
        });
        card(ui, "Privacy", None, |ui| {
            switch_row(ui, &mut self.prefs.typing_notices, "Typing indicator", "Let people see when you're typing.");
            switch_row(
                ui,
                &mut self.prefs.public_receipts,
                "Read receipts",
                "Let people see what you've read. Off still keeps your other devices in sync.",
            );
            switch_row(ui, &mut self.prefs.link_previews, "Link previews", "Fetched by your server, so linked sites never see your IP address.");
            if self.shared.previews_off.load(Ordering::Relaxed) {
                ui.label(RichText::new("Your server has link previews turned off.").small().color(pal().yellow));
            }
        });
        card(ui, "Encryption", None, |ui| {
            match self.verified {
                Some(true) => {
                    ui.horizontal(|ui| {
                        theme::icon_label(ui, Icon::Shield, 16.0, pal().green);
                        ui.label(RichText::new("This session is verified").color(pal().green));
                    });
                }
                Some(false) => {
                    ui.horizontal(|ui| {
                        theme::icon_label(ui, Icon::Warn, 16.0, pal().yellow);
                        ui.label(RichText::new("This session is not verified").color(pal().yellow));
                    });
                }
                None => {}
            }
            ui.label(
                RichText::new("Enter your recovery key to verify this session and read older encrypted messages.")
                    .small()
                    .color(pal().text_muted),
            );
            ui.horizontal(|ui| {
                let r = ui.add(
                    egui::TextEdit::singleline(&mut self.recovery_key)
                        .password(true)
                        .desired_width(320.0)
                        .align(egui::Align2::LEFT_CENTER)
                        .min_size(Vec2::new(0.0, 30.0))
                        .hint_text("Recovery key"),
                );
                let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if (ui.button("Verify").clicked() || enter) && !self.recovery_key.is_empty() {
                    let key = std::mem::take(&mut self.recovery_key);
                    self.send(Cmd::Recover { key });
                }
            });
        });
        card(ui, "Files", None, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("Ask before uploading files over").color(pal().text_muted));
                ui.add(egui::DragValue::new(&mut self.prefs.upload_limit_gb).range(0.01..=1000.0).speed(0.05).suffix(" GB"));
            });
            if let Some(max) = *self.shared.server_max_upload.lock() {
                let part = max.saturating_sub(64 * 1024).clamp(1024 * 1024, 90 * 1024 * 1024);
                ui.label(
                    RichText::new(format!(
                        "Your server takes up to {} per upload. Bigger files are sent in {} parts that only this app can put back together.",
                        crate::files::human_size(max),
                        crate::files::human_size(part)
                    ))
                    .small()
                    .color(pal().text_faint),
                );
            }
        });
        card(ui, "Account", None, |ui| {
            if let Some((u, d)) = &self.me {
                ui.label(RichText::new(u).strong().color(pal().text_strong));
                ui.label(RichText::new(format!("Device {d}")).small().color(pal().text_muted));
            }
            if !self.status.is_empty() {
                ui.label(RichText::new(&self.status).small().color(pal().text_faint));
            }
            ui.add_space(4.0);
            if theme::pill(ui, "Log out", pal().red).clicked() {
                self.send(Cmd::Logout);
                self.settings_open = false;
            }
        });
        card(ui, "About", None, |ui| {
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(Vec2::splat(40.0), Sense::hover());
                theme::paint_logo(ui.painter(), &self.logo.mark, r, pal().text_strong);
                ui.vertical(|ui| {
                    ui.label(RichText::new(theme::APP_NAME).strong().color(pal().text_strong));
                    ui.label(RichText::new(format!("Version {}", env!("CARGO_PKG_VERSION"))).small().color(pal().text_muted));
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let busy = matches!(self.update, Some(crate::types::UpdateState::Checking | crate::types::UpdateState::Downloading { .. }));
                    if ui.add_enabled(!busy, egui::Button::new("Check for updates")).clicked() {
                        self.update_hidden = false;
                        self.update_checked = Some(std::time::Instant::now());
                        self.send(Cmd::CheckUpdate { manual: true });
                    }
                });
            });
            {
                use crate::types::UpdateState as U;
                let status = match &self.update {
                    Some(U::Checking) => Some(("Checking…".to_string(), pal().text_muted)),
                    Some(U::UpToDate) => Some(("You're on the latest version.".to_string(), pal().green)),
                    Some(U::Available(i)) => Some((format!("Kite {} is available: use the bar at the top.", i.version), pal().text)),
                    Some(U::Downloading { version, progress }) => Some((format!("Downloading {version}… {:.0}%", progress * 100.0), pal().text_muted)),
                    Some(U::Restart(_)) => Some(("Update installed: restart Kite to use it.".to_string(), pal().green)),
                    Some(U::OpenedPage) => Some(("Opened the download page in your browser.".to_string(), pal().text_muted)),
                    Some(U::Failed(e)) => Some((format!("Couldn't check: {e}"), pal().yellow)),
                    _ => None,
                };
                if let Some((t, c)) = status {
                    ui.label(RichText::new(t).small().color(c));
                }
            }
            ui.add_space(4.0);
            if switch_row(ui, &mut self.prefs.check_updates, "Check for updates", "When Kite starts, and every few hours. Updates are verified against their published checksums before installing.") {
                self.save_prefs();
            }
            ui.add_space(4.0);
            ui.label(
                RichText::new(
                    "Built on matrix-rust-sdk, LiveKit and egui. Icons by Phosphor (MIT), emoji by Twemoji (CC-BY 4.0), \
                     noise suppression by RNNoise (BSD).",
                )
                .small()
                .color(pal().text_faint),
            );
        });
    }

    fn set_theme(&mut self, ctx: &egui::Context) {
        theme::apply(ctx, &self.prefs.theme);
        self.save_prefs();
    }

    fn appearance_page(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        card(ui, "Theme", None, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(12.0, 12.0);
                for t in crate::themes::THEMES {
                    if theme_preview(ui, t.name, &t.palette, self.prefs.theme.name == t.name).clicked() {
                        self.prefs.theme.name = t.name.into();
                        self.set_theme(&ctx);
                    }
                }
                let custom = self.prefs.theme.custom.unwrap_or_else(|| self.prefs.theme.palette());
                if theme_preview(ui, "Custom", &custom, self.prefs.theme.name == "Custom").clicked() {
                    self.prefs.theme.custom = Some(custom);
                    self.prefs.theme.name = "Custom".into();
                    self.set_theme(&ctx);
                }
            });
        });

        card(ui, "Custom theme", None, |ui| {
            if self.prefs.theme.name != "Custom" {
                ui.label(RichText::new("Start from the theme you're using, then change any colour.").color(pal().text_muted));
                ui.add_space(4.0);
                if theme::pill(ui, "Customize this theme", pal().accent).clicked() {
                    self.prefs.theme.custom = Some(self.prefs.theme.palette());
                    self.prefs.theme.name = "Custom".into();
                    self.set_theme(&ctx);
                }
            } else {
                let mut c = self.prefs.theme.custom.unwrap_or(crate::themes::DEFAULT);
                let before = c;
                egui::Grid::new("custom-theme").num_columns(4).spacing(Vec2::new(14.0, 8.0)).show(ui, |ui| {
                    for (i, (field, label)) in crate::themes::FIELDS.iter().enumerate() {
                        if let Some(col) = c.field_mut(field) {
                            ui.color_edit_button_srgba(col);
                            ui.label(RichText::new(*label).color(pal().text_muted));
                        }
                        if i % 2 == 1 {
                            ui.end_row();
                        }
                    }
                });
                ui.add_space(6.0);
                switch_row(ui, &mut c.dark, "Dark theme", "Tells the system (scrollbars, pickers) which way round your colours are.");
                if c != before {
                    self.prefs.theme.custom = Some(c);
                    theme::apply(&ctx, &self.prefs.theme);
                }
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui.button("Copy theme").on_hover_text("Copies the colours as text you can share").clicked() {
                        if let Ok(j) = serde_json::to_string(&c) {
                            ctx.copy_text(j);
                        }
                    }
                    if ui.button("Paste theme").on_hover_text("Paste colours someone shared").clicked() {
                        self.settings.theme_paste_error = None;
                        ctx.send_viewport_cmd(egui::ViewportCommand::RequestPaste);
                    }
                });
                // A paste lands as an input event on the next frame.
                let pasted = ui.input(|i| {
                    i.events.iter().find_map(|e| match e {
                        egui::Event::Paste(t) if t.trim_start().starts_with('{') => Some(t.clone()),
                        _ => None,
                    })
                });
                if let Some(t) = pasted {
                    match serde_json::from_str::<crate::themes::Palette>(t.trim()) {
                        Ok(p) => {
                            self.prefs.theme.custom = Some(p);
                            self.set_theme(&ctx);
                        }
                        Err(_) => self.settings.theme_paste_error = Some("That isn't a theme.".into()),
                    }
                }
                if let Some(e) = &self.settings.theme_paste_error {
                    ui.label(RichText::new(e).small().color(pal().red));
                }
            }
        });

        card(ui, "Size", None, |ui| {
            let mut pct = (self.prefs.theme.scale * 100.0).round();
            if slider_row(ui, "Interface size", &mut pct, 80.0..=150.0, "%", 5.0) {
                self.prefs.theme.scale = pct / 100.0;
            }
            if ui.input(|i| i.pointer.any_released()) && (ctx.zoom_factor() - self.prefs.theme.scale).abs() > 0.001 {
                self.set_theme(&ctx);
            }
            ui.label(RichText::new("Ctrl + and Ctrl − also work.").small().color(pal().text_faint));
        });
    }

    fn connections_page(&mut self, ui: &mut egui::Ui) {
        if !self.settings.bridges_asked {
            self.settings.bridges_asked = true;
            self.send(Cmd::CheckBridges);
        }
        card(ui, "Other networks", None, |ui| {
            ui.label(
                RichText::new(
                    "Bridges bring Discord, WhatsApp and other chats into this app as normal rooms. \
                     They run on your server; once one is set up there, connect your account here.",
                )
                .color(pal().text_muted),
            );
            ui.add_space(4.0);
            if ui.small_button("Check again").clicked() {
                self.settings.bridges = None;
                self.send(Cmd::CheckBridges);
            }
        });
        let statuses = self.settings.bridges.clone();
        for b in crate::bridges::BRIDGES {
            let st = statuses.as_ref().and_then(|v| v.iter().find(|s| s.bot == b.bot).cloned());
            egui::Frame::new()
                .fill(pal().panel)
                .stroke(Stroke::new(1.0, pal().border))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::same(14))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        theme::icon_label(ui, b.icon, 26.0, pal().text_strong);
                        ui.add_space(4.0);
                        ui.vertical(|ui| {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(b.name).strong().color(pal().text_strong));
                                let (txt, col) = match &st {
                                    None if statuses.is_none() => ("Checking…", pal().text_faint),
                                    Some(s) if s.available && s.chat.is_some() => ("Chat open", pal().green),
                                    Some(s) if s.available => ("Ready to connect", pal().green),
                                    _ => ("Not set up on your server", pal().text_faint),
                                };
                                ui.label(RichText::new(txt).small().color(col));
                            });
                            ui.label(RichText::new(b.how).small().color(pal().text_muted));
                        });
                    });
                    if let Some(s) = st.filter(|s| s.available) {
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            if theme::pill(ui, "Connect", pal().accent).clicked() {
                                self.send(Cmd::BridgeCommand { bot: b.bot.into(), text: b.login.into() });
                            }
                            if let Some(room) = s.chat {
                                if ui.button("Open chat").clicked() {
                                    self.selected = Some(room.clone());
                                    self.space_filter = None;
                                    self.settings_open = false;
                                    self.send(Cmd::OpenRoom(room));
                                }
                            }
                            if ui.button("Help").clicked() {
                                self.send(Cmd::BridgeCommand { bot: b.bot.into(), text: "help".into() });
                            }
                            if ui.button("Log out").clicked() {
                                self.send(Cmd::BridgeCommand { bot: b.bot.into(), text: "logout".into() });
                            }
                        });
                    }
                });
            ui.add_space(8.0);
        }
        ui.label(
            RichText::new(
                "Voice and video calls stay inside Matrix; no bridge carries Discord calls. \
                 Logging in with your own Discord account isn't something Discord officially allows, \
                 so there's a small risk to that account.",
            )
            .small()
            .color(pal().text_faint),
        );
    }
}
