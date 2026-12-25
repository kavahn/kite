//! Applies the current theme to egui, plus small drawing helpers shared by the UI.

use crate::icons::{self, Icon};
use eframe::egui::{
    self, Color32, CornerRadius, FontFamily, FontId, Margin, Pos2, Rect, Response, RichText, Sense, Stroke, TextStyle,
    Ui, Vec2, epaint::CircleShape,
};

pub use crate::themes::{contrast_on, pal};
use crate::themes::ThemeChoice;


pub const APP_NAME: &str = "Kite";
/// Lower-case name for files, the Linux app id and the binary.
pub const APP_ID: &str = "kite";

/// The logo (a swallow-tailed kite) as a white-on-transparent texture, tinted when drawn so it
/// follows the theme.
pub struct Logo {
    pub mark: egui::TextureHandle,
}

fn decode_png(bytes: &[u8]) -> egui::ColorImage {
    let img = image::load_from_memory_with_format(bytes, image::ImageFormat::Png).expect("bundled logo").to_rgba8();
    egui::ColorImage::from_rgba_unmultiplied([img.width() as usize, img.height() as usize], img.as_raw())
}

impl Logo {
    pub fn load(ctx: &egui::Context) -> Self {
        let opts = egui::TextureOptions::LINEAR;
        Self {
            mark: ctx.load_texture("logo", decode_png(include_bytes!("../assets/logo-mark.png")), opts),
        }
    }
}

/// Draw a logo texture fitted into `rect` in `color`.
pub fn paint_logo(p: &egui::Painter, tex: &egui::TextureHandle, rect: Rect, color: Color32) {
    let [w, h] = tex.resolution();
    let r = fit_rect(rect, w as f32, h as f32);
    p.image(tex.id(), r, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), color);
}

/// Window / taskbar icon.
pub fn window_icon() -> egui::IconData {
    let img = image::load_from_memory_with_format(include_bytes!("../assets/icons/app-256.png"), image::ImageFormat::Png)
        .expect("bundled icon")
        .to_rgba8();
    egui::IconData { width: img.width(), height: img.height(), rgba: img.into_raw() }
}

/// Fonts are loaded once at startup; `apply` can run again whenever the theme changes.
pub fn install_fonts(ctx: &egui::Context) {
    let mut defs = egui::FontDefinitions::default();
    icons::install(&mut defs);
    add_fallback_fonts(&mut defs);
    ctx.set_fonts(defs);
}

pub fn apply(ctx: &egui::Context, choice: &ThemeChoice) {
    let c = choice.palette();
    crate::themes::set(c);
    ctx.set_theme(if c.dark { egui::Theme::Dark } else { egui::Theme::Light });
    ctx.set_zoom_factor(choice.scale.clamp(0.8, 1.5));
    let mut style = (*ctx.global_style()).clone();
    style.text_styles = [
        (TextStyle::Small, FontId::new(11.5, FontFamily::Proportional)),
        (TextStyle::Body, FontId::new(14.5, FontFamily::Proportional)),
        (TextStyle::Button, FontId::new(14.0, FontFamily::Proportional)),
        (TextStyle::Heading, FontId::new(19.0, FontFamily::Proportional)),
        (TextStyle::Monospace, FontId::new(13.0, FontFamily::Monospace)),
    ]
    .into();
    style.spacing.item_spacing = Vec2::new(8.0, 6.0);
    style.spacing.button_padding = Vec2::new(12.0, 6.0);
    style.spacing.interact_size.y = 28.0;
    style.spacing.slider_width = 180.0;
    style.spacing.scroll.floating = true;
    style.spacing.scroll.bar_width = 8.0;

    let mut visuals = if c.dark { egui::Visuals::dark() } else { egui::Visuals::light() };
    std::mem::swap(&mut style.visuals, &mut visuals);
    let v = &mut style.visuals;
    v.dark_mode = c.dark;
    v.panel_fill = pal().main;
    v.window_fill = pal().sidebar;
    v.window_stroke = Stroke::new(1.0, pal().rail);
    v.window_corner_radius = CornerRadius::same(10);
    v.menu_corner_radius = CornerRadius::same(8);
    v.extreme_bg_color = pal().panel;
    v.faint_bg_color = pal().hover;
    v.hyperlink_color = c.link;
    v.selection.bg_fill = c.accent_strong.gamma_multiply(0.35);
    v.selection.stroke = Stroke::new(1.0, pal().text_strong);
    v.override_text_color = Some(pal().text);
    v.slider_trailing_fill = true;
    v.handle_shape = egui::style::HandleShape::Circle;

    let r = CornerRadius::same(6);
    v.widgets.noninteractive.bg_fill = pal().sidebar;
    v.widgets.noninteractive.weak_bg_fill = pal().sidebar;
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, c.border);
    v.widgets.noninteractive.fg_stroke = Stroke::new(1.0, pal().text);
    v.widgets.noninteractive.corner_radius = r;
    v.widgets.inactive.bg_fill = pal().input;
    v.widgets.inactive.weak_bg_fill = pal().input;
    v.widgets.inactive.bg_stroke = Stroke::NONE;
    v.widgets.inactive.fg_stroke = Stroke::new(1.0, pal().text);
    v.widgets.inactive.corner_radius = r;
    v.widgets.hovered.bg_fill = c.selected;
    v.widgets.hovered.weak_bg_fill = c.selected;
    v.widgets.hovered.bg_stroke = Stroke::NONE;
    v.widgets.hovered.fg_stroke = Stroke::new(1.0, pal().text_strong);
    v.widgets.hovered.corner_radius = r;
    v.widgets.active.bg_fill = c.border.lerp_to_gamma(c.text_muted, 0.25);
    v.widgets.active.weak_bg_fill = v.widgets.active.bg_fill;
    v.widgets.active.bg_stroke = Stroke::NONE;
    v.widgets.active.fg_stroke = Stroke::new(1.0, pal().text_strong);
    v.widgets.active.corner_radius = r;
    v.widgets.open = v.widgets.active;
    v.text_cursor.stroke = Stroke::new(2.0, c.text_strong);
    v.warn_fg_color = c.yellow;
    v.error_fg_color = c.red;
    ctx.set_global_style(style);
}

pub fn panel_frame(fill: Color32, margin: i8) -> egui::Frame {
    egui::Frame::new().fill(fill).inner_margin(Margin::same(margin))
}

/// Avatar background per user: one of six steps between the theme's surfaces and its muted text.
pub fn user_color(user: &str) -> Color32 {
    let h = user.bytes().fold(5381u32, |a, b| a.wrapping_mul(33) ^ b as u32);
    let c = pal();
    c.selected.lerp_to_gamma(c.text_muted, 0.15 + 0.12 * (h % 6) as f32)
}

pub fn initials(name: &str) -> String {
    let n = name.trim_start_matches(['@', '#', '!']);
    let mut it = n.split(|c: char| c.is_whitespace() || c == '-' || c == '_').filter(|w| !w.is_empty());
    let a = it.next().and_then(|w| w.chars().next());
    let b = it.next().and_then(|w| w.chars().next());
    match (a, b) {
        (Some(a), Some(b)) => format!("{}{}", a.to_uppercase(), b.to_uppercase()),
        (Some(a), None) => a.to_uppercase().to_string(),
        _ => "?".into(),
    }
}

/// Circle avatar with initials; `ring` draws the green "speaking" outline.
pub fn avatar(ui: &mut Ui, seed: &str, name: &str, size: f32, ring: bool) -> Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(size), Sense::click());
    paint_avatar(ui, rect.center(), seed, name, size, ring);
    resp
}

pub fn paint_avatar(ui: &Ui, center: Pos2, seed: &str, name: &str, size: f32, ring: bool) {
    let p = ui.painter();
    if ring {
        p.circle_stroke(center, size / 2.0 + 1.5, Stroke::new(2.5, pal().green));
    }
    p.add(CircleShape::filled(center, size / 2.0, user_color(seed)));
    p.text(
        center,
        egui::Align2::CENTER_CENTER,
        initials(name),
        FontId::new(size * 0.4, FontFamily::Proportional),
        contrast_on(user_color(seed)),
    );
}

/// Round icon button for the voice controls. `danger` = red background.
pub fn icon_button(ui: &mut Ui, icon: Icon, tooltip: &str, active: bool, danger: bool) -> Response {
    icon_button_sized(ui, icon, tooltip, active, danger, 32.0)
}

pub fn icon_button_sized(ui: &mut Ui, icon: Icon, tooltip: &str, active: bool, danger: bool, side: f32) -> Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(side), Sense::click());
    let bg = if danger {
        if resp.hovered() { pal().red.lerp_to_gamma(Color32::BLACK, 0.12) } else { pal().red }
    } else if resp.hovered() {
        pal().selected
    } else if active {
        pal().hover
    } else {
        Color32::TRANSPARENT
    };
    ui.painter().rect_filled(rect, CornerRadius::same(6), bg);
    let fg = if danger {
        Color32::WHITE
    } else if active {
        pal().red
    } else if resp.hovered() {
        pal().text_strong
    } else {
        pal().text_muted
    };
    let r = icons::square(rect.center(), side * 0.55);
    if active { icons::paint_filled(ui.painter(), r, icon, fg) } else { icons::paint(ui.painter(), r, icon, fg) }
    resp.on_hover_text(tooltip)
}

/// A non-interactive icon sized like text.
pub fn icon_label(ui: &mut Ui, icon: Icon, size: f32, color: Color32) -> Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    icons::paint(ui.painter(), rect.shrink(size * 0.1), icon, color);
    resp
}

/// Button with an icon followed by text. `fill` = None uses the normal button background.
pub fn icon_text_button(ui: &mut Ui, icon: Icon, text: &str, min_size: Vec2, enabled: bool, fill: Option<Color32>) -> Response {
    let font = FontId::proportional(14.0);
    let fg = if enabled { pal().text_strong } else { pal().text_faint };
    let galley = ui.painter().layout_no_wrap(text.to_owned(), font, fg);
    let icon_side = 15.0;
    let content_w = icon_side + 7.0 + galley.size().x;
    let size = Vec2::new(min_size.x.max(content_w + 20.0), min_size.y.max(28.0));
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, resp) = ui.allocate_exact_size(size, sense);
    let base = fill.unwrap_or(pal().input);
    let bg = if enabled && resp.hovered() { base.gamma_multiply(1.35) } else { base };
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(6), bg);
    let x0 = rect.center().x - content_w / 2.0;
    icons::paint(p, Rect::from_min_size(Pos2::new(x0, rect.center().y - icon_side / 2.0), Vec2::splat(icon_side)), icon, fg);
    p.galley(Pos2::new(x0 + icon_side + 7.0, rect.center().y - galley.size().y / 2.0), galley, fg);
    resp
}

/// Filled pill button (primary actions).
pub fn pill(ui: &mut Ui, text: &str, fill: Color32) -> Response {
    ui.add(
        egui::Button::new(RichText::new(text).color(contrast_on(fill)).strong())
            .fill(fill)
            .corner_radius(CornerRadius::same(6))
            .min_size(Vec2::new(0.0, 32.0)),
    )
}

/// Selectable chip (used in the Go Live dialog).
pub fn chip(ui: &mut Ui, selected: bool, text: &str) -> Response {
    let fill = if selected { pal().accent_strong } else { pal().input };
    let color = if selected { pal().on_accent } else { pal().text };
    ui.add(
        egui::Button::new(RichText::new(text).color(color))
            .fill(fill)
            .corner_radius(CornerRadius::same(16))
            .min_size(Vec2::new(64.0, 30.0)),
    )
}

/// One line of text cut to `max_w`, ending in "…" when it doesn't fit.
pub fn one_line(p: &egui::Painter, text: &str, font: FontId, color: Color32, max_w: f32) -> std::sync::Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple_singleline(text.to_owned(), font, color);
    job.wrap = egui::text::TextWrapping { max_width: max_w.max(1.0), max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
    p.layout_job(job)
}

/// A label that ends in "…" instead of overflowing, limited to `max_w`.
pub fn label_fit(ui: &mut Ui, text: RichText, max_w: f32) -> Response {
    ui.scope(|ui| {
        ui.set_max_width(max_w.max(20.0));
        ui.add(egui::Label::new(text).truncate())
    })
    .inner
}

pub fn section_label(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text.to_uppercase()).small().strong().color(pal().text_muted));
}

/// Red "LIVE" badge.
pub fn live_badge(ui: &mut Ui) {
    let galley = ui.painter().layout_no_wrap("LIVE".into(), FontId::proportional(10.5), Color32::WHITE);
    let (rect, _) = ui.allocate_exact_size(galley.size() + Vec2::new(10.0, 4.0), Sense::hover());
    ui.painter().rect_filled(rect, CornerRadius::same(4), pal().red);
    ui.painter().galley(rect.center() - galley.size() / 2.0, galley, Color32::WHITE);
}

/// Fit a `w×h` image into `area`, keeping the aspect ratio.
pub fn fit_rect(area: Rect, w: f32, h: f32) -> Rect {
    if w <= 0.0 || h <= 0.0 {
        return area;
    }
    let scale = (area.width() / w).min(area.height() / h);
    Rect::from_center_size(area.center(), Vec2::new(w * scale, h * scale))
}

/// egui's bundled fonts cover Latin text and a few emoji; symbols, CJK and most emoji would draw
/// as squares. Append whichever common system fonts exist, after the bundled ones.
fn add_fallback_fonts(defs: &mut egui::FontDefinitions) {
    #[cfg(windows)]
    const CANDIDATES: &[(&str, u32)] = &[
        (r"C:\Windows\Fonts\segoeui.ttf", 0),
        (r"C:\Windows\Fonts\seguisym.ttf", 0),
        (r"C:\Windows\Fonts\seguiemj.ttf", 0),
        (r"C:\Windows\Fonts\msyh.ttc", 0),
        (r"C:\Windows\Fonts\YuGothR.ttc", 0),
        (r"C:\Windows\Fonts\malgun.ttf", 0),
    ];
    #[cfg(not(windows))]
    const CANDIDATES: &[(&str, u32)] = &[
        ("/usr/share/fonts/noto/NotoSans-Regular.ttf", 0),
        ("/usr/share/fonts/truetype/noto/NotoSans-Regular.ttf", 0),
        ("/usr/share/fonts/TTF/DejaVuSans.ttf", 0),
        ("/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf", 0),
        ("/usr/share/fonts/noto/NotoSansSymbols-Regular.ttf", 0),
        ("/usr/share/fonts/truetype/noto/NotoSansSymbols-Regular.ttf", 0),
        ("/usr/share/fonts/noto/NotoSansSymbols2-Regular.ttf", 0),
        ("/usr/share/fonts/truetype/noto/NotoSansSymbols2-Regular.ttf", 0),
        ("/usr/share/fonts/noto/NotoEmoji-Regular.ttf", 0),
        ("/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc", 0),
        ("/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc", 0),
    ];
    let mut added = 0;
    for (i, (path, index)) in CANDIDATES.iter().enumerate() {
        let Ok(bytes) = std::fs::read(path) else { continue };
        let name = format!("system-fallback-{i}");
        let mut data = egui::FontData::from_owned(bytes);
        data.index = *index;
        defs.font_data.insert(name.clone(), std::sync::Arc::new(data));
        for fam in [FontFamily::Proportional, FontFamily::Monospace] {
            defs.families.entry(fam).or_default().push(name.clone());
        }
        added += 1;
    }
    tracing::debug!("loaded {added} fallback fonts");
}

#[cfg(test)]
mod tests {
    #[test]
    fn fallback_fonts_load_and_cover_symbols() {
        let ctx = eframe::egui::Context::default();
        super::install_fonts(&ctx);
        let mut ok = false;
        let mut out = ctx.run_pass(Default::default(), |ctx| {
            ctx.fonts_mut(|f| {
                let id = eframe::egui::FontId::proportional(14.0);
                // ✔ (U+2714), 中 (CJK), ★ (U+2605)
                ok = ['✔', '中', '★'].iter().all(|c| f.has_glyph(&id, *c));
            });
        });
        out.textures_delta.clear();
        assert!(ok || !std::path::Path::new("/usr/share/fonts/noto").exists());
    }
}

