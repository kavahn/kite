//! Minimal black-and-grey dark theme and small drawing helpers. Colour is reserved for signals
//! (speaking = green, live/danger = red, warnings = amber).

use crate::icons::{self, Icon};
use eframe::egui::{
    self, Color32, CornerRadius, FontFamily, FontId, Margin, Pos2, Rect, Response, RichText, Sense, Stroke, TextStyle,
    Ui, Vec2, epaint::CircleShape,
};

pub const BG_RAIL: Color32 = Color32::from_rgb(0x0a, 0x0a, 0x0a);
pub const BG_SIDEBAR: Color32 = Color32::from_rgb(0x14, 0x14, 0x14);
pub const BG_MAIN: Color32 = Color32::from_rgb(0x1a, 0x1a, 0x1a);
pub const BG_PANEL: Color32 = Color32::from_rgb(0x10, 0x10, 0x10);
pub const BG_INPUT: Color32 = Color32::from_rgb(0x24, 0x24, 0x24);
pub const BG_HOVER: Color32 = Color32::from_rgb(0x22, 0x22, 0x22);
pub const BG_SELECTED: Color32 = Color32::from_rgb(0x2e, 0x2e, 0x2e);
pub const BG_STAGE: Color32 = Color32::from_rgb(0x00, 0x00, 0x00);
/// Neutral accent for primary buttons / selection.
pub const ACCENT: Color32 = Color32::from_rgb(0x3c, 0x3c, 0x3c);
pub const ACCENT_STRONG: Color32 = Color32::from_rgb(0xe6, 0xe6, 0xe6);
pub const GREEN: Color32 = Color32::from_rgb(0x3e, 0xc7, 0x6f);
pub const RED: Color32 = Color32::from_rgb(0xe0, 0x4a, 0x4a);
pub const YELLOW: Color32 = Color32::from_rgb(0xd9, 0xa4, 0x3a);
pub const TEXT: Color32 = Color32::from_rgb(0xd4, 0xd4, 0xd4);
pub const TEXT_STRONG: Color32 = Color32::from_rgb(0xf5, 0xf5, 0xf5);
pub const TEXT_MUTED: Color32 = Color32::from_rgb(0x8f, 0x8f, 0x8f);
pub const TEXT_FAINT: Color32 = Color32::from_rgb(0x5e, 0x5e, 0x5e);

pub fn apply(ctx: &egui::Context) {
    install_fallback_fonts(ctx);
    ctx.set_theme(egui::Theme::Dark);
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

    let v = &mut style.visuals;
    v.dark_mode = true;
    v.panel_fill = BG_MAIN;
    v.window_fill = BG_SIDEBAR;
    v.window_stroke = Stroke::new(1.0, BG_RAIL);
    v.window_corner_radius = CornerRadius::same(10);
    v.menu_corner_radius = CornerRadius::same(8);
    v.extreme_bg_color = BG_PANEL;
    v.faint_bg_color = BG_HOVER;
    v.hyperlink_color = Color32::from_rgb(0xbf, 0xbf, 0xbf);
    v.selection.bg_fill = Color32::from_rgb(0x55, 0x55, 0x55);
    v.selection.stroke = Stroke::new(1.0, TEXT_STRONG);
    v.override_text_color = Some(TEXT);
    v.slider_trailing_fill = true;
    v.handle_shape = egui::style::HandleShape::Circle;

    let r = CornerRadius::same(6);
    v.widgets.noninteractive.bg_fill = BG_SIDEBAR;
    v.widgets.noninteractive.weak_bg_fill = BG_SIDEBAR;
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, Color32::from_rgb(0x2a, 0x2a, 0x2a));
    v.widgets.noninteractive.fg_stroke = Stroke::new(1.0, TEXT);
    v.widgets.noninteractive.corner_radius = r;
    v.widgets.inactive.bg_fill = BG_INPUT;
    v.widgets.inactive.weak_bg_fill = BG_INPUT;
    v.widgets.inactive.bg_stroke = Stroke::NONE;
    v.widgets.inactive.fg_stroke = Stroke::new(1.0, TEXT);
    v.widgets.inactive.corner_radius = r;
    v.widgets.hovered.bg_fill = Color32::from_rgb(0x30, 0x30, 0x30);
    v.widgets.hovered.weak_bg_fill = Color32::from_rgb(0x30, 0x30, 0x30);
    v.widgets.hovered.bg_stroke = Stroke::NONE;
    v.widgets.hovered.fg_stroke = Stroke::new(1.0, TEXT_STRONG);
    v.widgets.hovered.corner_radius = r;
    v.widgets.active.bg_fill = Color32::from_rgb(0x3a, 0x3a, 0x3a);
    v.widgets.active.weak_bg_fill = Color32::from_rgb(0x3a, 0x3a, 0x3a);
    v.widgets.active.bg_stroke = Stroke::NONE;
    v.widgets.active.fg_stroke = Stroke::new(1.0, TEXT_STRONG);
    v.widgets.active.corner_radius = r;
    v.widgets.open = v.widgets.active;
    ctx.set_global_style(style);
}

pub fn panel_frame(fill: Color32, margin: i8) -> egui::Frame {
    egui::Frame::new().fill(fill).inner_margin(Margin::same(margin))
}

/// Deterministic avatar color per user.
/// Deterministic avatar shade per user (greys only).
pub fn user_color(user: &str) -> Color32 {
    const P: [u8; 6] = [0x3a, 0x45, 0x50, 0x5c, 0x68, 0x74];
    let h = user.bytes().fold(5381u32, |a, b| a.wrapping_mul(33) ^ b as u32);
    let g = P[(h as usize) % P.len()];
    Color32::from_rgb(g, g, g)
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

/// Circle avatar with initials; `ring` draws Discord's green "speaking" outline.
pub fn avatar(ui: &mut Ui, seed: &str, name: &str, size: f32, ring: bool) -> Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(size), Sense::click());
    paint_avatar(ui, rect.center(), seed, name, size, ring);
    resp
}

pub fn paint_avatar(ui: &Ui, center: Pos2, seed: &str, name: &str, size: f32, ring: bool) {
    let p = ui.painter();
    if ring {
        p.circle_stroke(center, size / 2.0 + 1.5, Stroke::new(2.5, GREEN));
    }
    p.add(CircleShape::filled(center, size / 2.0, user_color(seed)));
    p.text(
        center,
        egui::Align2::CENTER_CENTER,
        initials(name),
        FontId::new(size * 0.4, FontFamily::Proportional),
        Color32::WHITE,
    );
}

/// Round icon button like Discord's bottom-bar controls. `danger` = red background.
pub fn icon_button(ui: &mut Ui, icon: Icon, tooltip: &str, active: bool, danger: bool) -> Response {
    icon_button_sized(ui, icon, tooltip, active, danger, 32.0)
}

pub fn icon_button_sized(ui: &mut Ui, icon: Icon, tooltip: &str, active: bool, danger: bool, side: f32) -> Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(side), Sense::click());
    let bg = if danger {
        if resp.hovered() { Color32::from_rgb(0xc8, 0x3c, 0x3c) } else { RED }
    } else if resp.hovered() {
        BG_SELECTED
    } else if active {
        BG_HOVER
    } else {
        Color32::TRANSPARENT
    };
    ui.painter().rect_filled(rect, CornerRadius::same(6), bg);
    let fg = if danger {
        Color32::WHITE
    } else if active {
        RED
    } else if resp.hovered() {
        TEXT_STRONG
    } else {
        TEXT_MUTED
    };
    icons::paint(ui.painter(), icons::square(rect.center(), side * 0.55), icon, fg);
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
    let fg = if enabled { TEXT_STRONG } else { TEXT_FAINT };
    let galley = ui.painter().layout_no_wrap(text.to_owned(), font, fg);
    let icon_side = 15.0;
    let content_w = icon_side + 7.0 + galley.size().x;
    let size = Vec2::new(min_size.x.max(content_w + 20.0), min_size.y.max(28.0));
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, resp) = ui.allocate_exact_size(size, sense);
    let base = fill.unwrap_or(BG_INPUT);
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
        egui::Button::new(RichText::new(text).color(Color32::WHITE).strong())
            .fill(fill)
            .corner_radius(CornerRadius::same(6))
            .min_size(Vec2::new(0.0, 32.0)),
    )
}

/// Selectable chip (used in the Go Live dialog).
pub fn chip(ui: &mut Ui, selected: bool, text: &str) -> Response {
    let fill = if selected { ACCENT_STRONG } else { BG_INPUT };
    let color = if selected { Color32::BLACK } else { TEXT };
    ui.add(
        egui::Button::new(RichText::new(text).color(color))
            .fill(fill)
            .corner_radius(CornerRadius::same(16))
            .min_size(Vec2::new(64.0, 30.0)),
    )
}

pub fn section_label(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text.to_uppercase()).small().strong().color(TEXT_MUTED));
}

/// Red "LIVE" badge.
pub fn live_badge(ui: &mut Ui) {
    let galley = ui.painter().layout_no_wrap("LIVE".into(), FontId::proportional(10.5), Color32::WHITE);
    let (rect, _) = ui.allocate_exact_size(galley.size() + Vec2::new(10.0, 4.0), Sense::hover());
    ui.painter().rect_filled(rect, CornerRadius::same(4), RED);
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

/// egui's bundled fonts cover Latin text and a small emoji subset; anything else (symbols, CJK,
/// most emoji in room names and messages) would draw as squares. Append whatever common system
/// fonts exist as fallbacks, after the bundled ones so the normal look is unchanged.
fn install_fallback_fonts(ctx: &egui::Context) {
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
    let mut defs = egui::FontDefinitions::default();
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
    if added > 0 {
        ctx.set_fonts(defs);
    }
    tracing::debug!("loaded {added} fallback fonts");
}

#[cfg(test)]
mod tests {
    #[test]
    fn fallback_fonts_load_and_cover_symbols() {
        let ctx = eframe::egui::Context::default();
        super::install_fallback_fonts(&ctx);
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

