//! Small vector icons drawn with the painter, so they look the same everywhere and never fall back
//! to missing-glyph squares (egui's bundled fonts have very few emoji/symbols).

use eframe::egui::{Color32, CornerRadius, Painter, Pos2, Rect, Shape, Stroke, Vec2};
use std::f32::consts::PI;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[allow(dead_code)]
pub enum Icon {
    Home,
    Hash,
    Speaker,
    SpeakerOff,
    Mic,
    MicOff,
    Headphones,
    HeadphonesOff,
    Phone,
    Screen,
    Camera,
    Stop,
    Chat,
    Gear,
    Lock,
    Check,
    Warn,
    Fullscreen,
    ExitFullscreen,
    Back,
    Minus,
    Plus,
    Close,
    Reply,
    Edit,
    Trash,
    Smile,
    Attach,
    Download,
    File,
    Play,
    External,
    Folder,
}

/// Paint `icon` centred in `rect` (uses the smaller side) in `color`.
pub fn paint(p: &Painter, rect: Rect, icon: Icon, color: Color32) {
    let c = rect.center();
    let r = rect.width().min(rect.height()) * 0.5;
    let w = (r * 0.15).max(1.4);
    let s = Stroke::new(w, color);
    // Unit coordinates (-1..1, y down) → screen.
    let at = |x: f32, y: f32| Pos2::new(c.x + x * r, c.y + y * r);
    let line = |pts: &[(f32, f32)]| p.add(Shape::line(pts.iter().map(|&(x, y)| at(x, y)).collect(), s));
    let seg = |a: (f32, f32), b: (f32, f32)| p.line_segment([at(a.0, a.1), at(b.0, b.1)], s);
    let arc = |cx: f32, cy: f32, rad: f32, a0: f32, a1: f32, st: Stroke| {
        let n = 20;
        let pts = (0..=n)
            .map(|i| {
                let a = a0 + (a1 - a0) * i as f32 / n as f32;
                at(cx + rad * a.cos(), cy + rad * a.sin())
            })
            .collect();
        p.add(Shape::line(pts, st));
    };
    let urect = |x0: f32, y0: f32, x1: f32, y1: f32| Rect::from_min_max(at(x0, y0), at(x1, y1));
    let round = |k: f32| CornerRadius::same((r * k).round().clamp(0.0, 255.0) as u8);
    let slash = || {
        // Gap in the background colour is not known here, so just draw a bold slash.
        p.line_segment([at(-0.85, -0.85), at(0.85, 0.85)], Stroke::new(w * 1.2, color));
    };

    match icon {
        Icon::Home => {
            line(&[(-0.85, 0.0), (0.0, -0.75), (0.85, 0.0)]);
            line(&[(-0.55, -0.2), (-0.55, 0.75), (0.55, 0.75), (0.55, -0.2)]);
        }
        Icon::Hash => {
            seg((-0.2, -0.8), (-0.4, 0.8));
            seg((0.4, -0.8), (0.2, 0.8));
            seg((-0.7, -0.3), (0.75, -0.3));
            seg((-0.75, 0.3), (0.7, 0.3));
        }
        Icon::Speaker | Icon::SpeakerOff => {
            let body = [(-0.85, -0.3), (-0.45, -0.3), (0.0, -0.72), (0.0, 0.72), (-0.45, 0.3), (-0.85, 0.3)];
            p.add(Shape::convex_polygon(body.iter().map(|&(x, y)| at(x, y)).collect(), color, Stroke::NONE));
            if icon == Icon::Speaker {
                arc(0.0, 0.0, 0.4, -PI / 4.0, PI / 4.0, s);
                arc(0.0, 0.0, 0.72, -PI / 4.0, PI / 4.0, s);
            } else {
                seg((0.3, -0.3), (0.85, 0.3));
                seg((0.3, 0.3), (0.85, -0.3));
            }
        }
        Icon::Mic | Icon::MicOff => {
            p.rect_filled(urect(-0.28, -0.85, 0.28, 0.2), round(0.28), color);
            arc(0.0, -0.1, 0.52, 0.0, PI, s);
            seg((0.0, 0.42), (0.0, 0.78));
            seg((-0.32, 0.8), (0.32, 0.8));
            if icon == Icon::MicOff {
                slash();
            }
        }
        Icon::Headphones | Icon::HeadphonesOff => {
            arc(0.0, 0.15, 0.68, PI, 2.0 * PI, s);
            p.rect_filled(urect(-0.88, 0.05, -0.45, 0.78), round(0.12), color);
            p.rect_filled(urect(0.45, 0.05, 0.88, 0.78), round(0.12), color);
            if icon == Icon::HeadphonesOff {
                slash();
            }
        }
        Icon::Phone => {
            // Handset lying on its back.
            arc(0.0, 0.55, 0.78, PI * 1.15, PI * 1.85, Stroke::new(w * 1.7, color));
            p.rect_filled(urect(-0.92, -0.05, -0.45, 0.35), round(0.12), color);
            p.rect_filled(urect(0.45, -0.05, 0.92, 0.35), round(0.12), color);
        }
        Icon::Screen => {
            p.rect_stroke(urect(-0.85, -0.68, 0.85, 0.38), round(0.1), s, eframe::egui::StrokeKind::Middle);
            seg((0.0, 0.4), (0.0, 0.72));
            seg((-0.4, 0.75), (0.4, 0.75));
        }
        Icon::Camera => {
            p.rect_stroke(urect(-0.85, -0.5, 0.35, 0.5), round(0.12), s, eframe::egui::StrokeKind::Middle);
            p.add(Shape::convex_polygon(vec![at(0.42, -0.05), at(0.88, -0.42), at(0.88, 0.42), at(0.42, 0.05)], color, Stroke::NONE));
        }
        Icon::Stop => {
            p.rect_filled(urect(-0.5, -0.5, 0.5, 0.5), round(0.12), color);
        }
        Icon::Chat => {
            p.rect_stroke(urect(-0.82, -0.72, 0.82, 0.38), round(0.25), s, eframe::egui::StrokeKind::Middle);
            line(&[(-0.4, 0.38), (-0.55, 0.8), (0.05, 0.38)]);
        }
        Icon::Gear => {
            for k in 0..8 {
                let a = k as f32 * PI / 4.0;
                p.line_segment(
                    [at(0.5 * a.cos(), 0.5 * a.sin()), at(0.85 * a.cos(), 0.85 * a.sin())],
                    Stroke::new(w * 1.8, color),
                );
            }
            p.circle_stroke(c, r * 0.55, s);
            p.circle_stroke(c, r * 0.22, s);
        }
        Icon::Lock => {
            p.rect_filled(urect(-0.6, -0.05, 0.6, 0.8), round(0.12), color);
            arc(0.0, -0.3, 0.36, PI, 2.0 * PI, s);
            seg((-0.36, -0.3), (-0.36, -0.05));
            seg((0.36, -0.3), (0.36, -0.05));
        }
        Icon::Check => {
            line(&[(-0.7, 0.0), (-0.22, 0.48), (0.75, -0.55)]);
        }
        Icon::Warn => {
            p.add(Shape::closed_line(vec![at(0.0, -0.82), at(0.88, 0.72), at(-0.88, 0.72)], s));
            seg((0.0, -0.25), (0.0, 0.2));
            p.circle_filled(at(0.0, 0.46), w * 0.75, color);
        }
        Icon::Fullscreen => {
            for (sx, sy) in [(-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
                line(&[(0.8 * sx, 0.3 * sy), (0.8 * sx, 0.8 * sy), (0.3 * sx, 0.8 * sy)]);
            }
        }
        Icon::ExitFullscreen => {
            for (sx, sy) in [(-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
                line(&[(0.25 * sx, 0.8 * sy), (0.25 * sx, 0.25 * sy), (0.8 * sx, 0.25 * sy)]);
            }
        }
        Icon::Back => {
            seg((-0.7, 0.0), (0.75, 0.0));
            line(&[(-0.15, -0.55), (-0.7, 0.0), (-0.15, 0.55)]);
        }
        Icon::Minus => {
            seg((-0.6, 0.0), (0.6, 0.0));
        }
        Icon::Plus => {
            seg((-0.6, 0.0), (0.6, 0.0));
            seg((0.0, -0.6), (0.0, 0.6));
        }
        Icon::Close => {
            seg((-0.55, -0.55), (0.55, 0.55));
            seg((-0.55, 0.55), (0.55, -0.55));
        }
        Icon::Reply => {
            line(&[(-0.2, -0.65), (-0.75, -0.15), (-0.2, 0.35)]);
            seg((-0.75, -0.15), (0.2, -0.15));
            arc(0.2, 0.3, 0.45, -PI / 2.0, 0.0, s);
            seg((0.65, 0.3), (0.65, 0.7));
        }
        Icon::Edit => {
            p.add(Shape::closed_line(vec![at(0.45, -0.8), at(0.8, -0.45), at(-0.35, 0.7), at(-0.8, 0.8), at(-0.7, 0.35)], s));
            seg((0.2, -0.55), (0.55, -0.2));
        }
        Icon::Trash => {
            seg((-0.75, -0.55), (0.75, -0.55));
            line(&[(-0.25, -0.55), (-0.2, -0.8), (0.2, -0.8), (0.25, -0.55)]);
            line(&[(-0.55, -0.55), (-0.45, 0.8), (0.45, 0.8), (0.55, -0.55)]);
            seg((-0.15, -0.25), (-0.12, 0.5));
            seg((0.15, -0.25), (0.12, 0.5));
        }
        Icon::Smile => {
            p.circle_stroke(c, r * 0.82, s);
            p.circle_filled(at(-0.3, -0.22), w * 0.8, color);
            p.circle_filled(at(0.3, -0.22), w * 0.8, color);
            arc(0.0, 0.05, 0.45, PI * 0.2, PI * 0.8, s);
        }
        Icon::Attach => {
            // Discord-style "+" in a circle.
            p.circle_filled(c, r * 0.85, color);
            let bg = Color32::from_rgb(0x24, 0x24, 0x24);
            p.line_segment([at(-0.42, 0.0), at(0.42, 0.0)], Stroke::new(w * 1.2, bg));
            p.line_segment([at(0.0, -0.42), at(0.0, 0.42)], Stroke::new(w * 1.2, bg));
        }
        Icon::Download => {
            seg((0.0, -0.8), (0.0, 0.35));
            line(&[(-0.4, -0.05), (0.0, 0.35), (0.4, -0.05)]);
            line(&[(-0.8, 0.35), (-0.8, 0.8), (0.8, 0.8), (0.8, 0.35)]);
        }
        Icon::File => {
            p.add(Shape::closed_line(vec![at(-0.6, -0.85), at(0.25, -0.85), at(0.65, -0.45), at(0.65, 0.85), at(-0.6, 0.85)], s));
            line(&[(0.25, -0.85), (0.25, -0.45), (0.65, -0.45)]);
        }
        Icon::Play => {
            p.add(Shape::convex_polygon(vec![at(-0.45, -0.7), at(0.75, 0.0), at(-0.45, 0.7)], color, Stroke::NONE));
        }
        Icon::External => {
            line(&[(0.1, -0.75), (0.75, -0.75), (0.75, -0.1)]);
            seg((0.75, -0.75), (-0.05, 0.05));
            line(&[(0.45, 0.25), (0.45, 0.75), (-0.75, 0.75), (-0.75, -0.45), (-0.25, -0.45)]);
        }
        Icon::Folder => {
            p.add(Shape::closed_line(vec![at(-0.85, -0.65), at(-0.25, -0.65), at(-0.1, -0.45), at(0.85, -0.45), at(0.85, 0.7), at(-0.85, 0.7)], s));
        }
    }
}

/// Square rect of side `size` centred at `c`.
pub fn square(c: Pos2, size: f32) -> Rect {
    Rect::from_center_size(c, Vec2::splat(size))
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{self, LayerId, epaint::Primitive};

    const ALL: [Icon; 33] = [
        Icon::Home, Icon::Hash, Icon::Speaker, Icon::SpeakerOff, Icon::Mic, Icon::MicOff, Icon::Headphones,
        Icon::HeadphonesOff, Icon::Phone, Icon::Screen, Icon::Camera, Icon::Stop, Icon::Chat, Icon::Gear, Icon::Lock,
        Icon::Check, Icon::Warn, Icon::Fullscreen, Icon::ExitFullscreen, Icon::Back, Icon::Minus, Icon::Plus,
        Icon::Close, Icon::Reply, Icon::Edit, Icon::Trash, Icon::Smile, Icon::Attach, Icon::Download, Icon::File,
        Icon::Play, Icon::External, Icon::Folder,
    ];

    /// Rasterises every icon (CPU, 4x supersampled) to a PPM so they can be eyeballed without a window.
    /// `ICON_SHEET=/path/out.ppm cargo test icon_sheet -- --ignored`
    #[test]
    #[ignore]
    fn icon_sheet() {
        let cell = 64.0;
        let (w, h) = ((cell * 11.0) as usize, (cell * 4.0) as usize);
        let ctx = egui::Context::default();
        let out = ctx.run_pass(Default::default(), |ctx| {
            let p = ctx.layer_painter(LayerId::background());
            for (i, icon) in ALL.iter().enumerate() {
                for (row, side) in [(0usize, 40.0), (2, 16.0)] {
                    let c = Pos2::new((i % 11) as f32 * cell + cell / 2.0, ((i / 11) + row) as f32 * cell + cell / 2.0);
                    paint(&p, square(c, side), *icon, Color32::from_gray(0xe6));
                }
            }
        });
        let prims = ctx.tessellate(out.shapes, 1.0);
        let ss = 4usize;
        let (sw, sh) = (w * ss, h * ss);
        let mut acc = vec![0f32; sw * sh];
        for cp in prims {
            let Primitive::Mesh(m) = cp.primitive else { continue };
            for t in m.indices.chunks(3) {
                let v = [&m.vertices[t[0] as usize], &m.vertices[t[1] as usize], &m.vertices[t[2] as usize]];
                let pt = |i: usize| (v[i].pos.x * ss as f32, v[i].pos.y * ss as f32);
                let (a, b, c) = (pt(0), pt(1), pt(2));
                let area = (b.0 - a.0) * (c.1 - a.1) - (b.1 - a.1) * (c.0 - a.0);
                if area.abs() < 1e-6 { continue; }
                let minx = a.0.min(b.0).min(c.0).floor().max(0.0) as usize;
                let maxx = (a.0.max(b.0).max(c.0).ceil() as usize).min(sw - 1);
                let miny = a.1.min(b.1).min(c.1).floor().max(0.0) as usize;
                let maxy = (a.1.max(b.1).max(c.1).ceil() as usize).min(sh - 1);
                for y in miny..=maxy {
                    for x in minx..=maxx {
                        let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                        let w0 = ((b.0 - px) * (c.1 - py) - (b.1 - py) * (c.0 - px)) / area;
                        let w1 = ((c.0 - px) * (a.1 - py) - (c.1 - py) * (a.0 - px)) / area;
                        let w2 = 1.0 - w0 - w1;
                        if w0 >= 0.0 && w1 >= 0.0 && w2 >= 0.0 {
                            let alpha = (w0 * v[0].color.a() as f32 + w1 * v[1].color.a() as f32 + w2 * v[2].color.a() as f32) / 255.0;
                            let d = &mut acc[y * sw + x];
                            *d = *d + alpha * (1.0 - *d);
                        }
                    }
                }
            }
        }
        let mut ppm = format!("P6 {w} {h} 255\n").into_bytes();
        for y in 0..h {
            for x in 0..w {
                let mut a = 0.0;
                for dy in 0..ss { for dx in 0..ss { a += acc[(y * ss + dy) * sw + x * ss + dx]; } }
                let a = a / (ss * ss) as f32;
                let g = (0x14 as f32 + a * (0xe6 - 0x14) as f32) as u8;
                ppm.extend([g, g, g]);
            }
        }
        let path = std::env::var("ICON_SHEET").unwrap_or_else(|_| "icons.ppm".into());
        std::fs::write(path, ppm).unwrap();
    }
}
