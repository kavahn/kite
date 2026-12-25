//! Chat markdown: bold, italic, strikethrough, `code`, code blocks, quotes, lists, headings and
//! links (written or bare URLs). Rendered from the plain `body`, never from HTML, so nothing a
//! sender writes can inject markup. Single newlines are line breaks, as in every chat app.

use eframe::egui::{self, Color32, CornerRadius, Margin, RichText, Sense, Stroke, Ui, Vec2};
use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};

use crate::theme::pal;

#[derive(Clone, Default, Debug)]
struct Style {
    bold: bool,
    italic: bool,
    strike: bool,
    code: bool,
    link: Option<String>,
}

#[derive(Clone, Debug)]
struct Run {
    text: String,
    style: Style,
}

#[derive(Clone, Debug)]
enum Block {
    Para(Vec<Run>),
    Heading(u8, Vec<Run>),
    Code(String),
    Quote(Vec<Block>),
    List(Option<u64>, Vec<Vec<Block>>),
    Rule,
}

#[derive(Clone, Debug, Default)]
pub struct Doc {
    blocks: Vec<Block>,
    /// http(s) links in order of appearance (for embeds).
    pub links: Vec<String>,
}

enum Frame {
    Root(Vec<Block>),
    Quote(Vec<Block>),
    List(Option<u64>, Vec<Vec<Block>>),
    Item(Vec<Block>),
}

impl Frame {
    fn push(&mut self, b: Block) {
        match self {
            Frame::Root(v) | Frame::Quote(v) | Frame::Item(v) => v.push(b),
            Frame::List(_, items) => match items.last_mut() {
                Some(last) => last.push(b),
                None => items.push(vec![b]),
            },
        }
    }
}

pub fn is_web_link(url: &str) -> bool {
    let l = url.to_ascii_lowercase();
    l.starts_with("https://") || l.starts_with("http://")
}

/// A matrix.to room link (opened inside Kite instead of the browser).
pub fn is_room_link(url: &str) -> bool {
    let l = url.to_ascii_lowercase();
    l.starts_with("https://matrix.to/#/!") || l.starts_with("https://matrix.to/#/#") || l.starts_with("https://matrix.to/#/%23")
}

static CLICKED_ROOM_LINK: parking_lot::Mutex<Option<String>> = parking_lot::Mutex::new(None);

/// A room link clicked in a message since the last call.
pub fn take_room_link() -> Option<String> {
    CLICKED_ROOM_LINK.lock().take()
}

pub fn click_room_link(url: &str) {
    *CLICKED_ROOM_LINK.lock() = Some(url.to_owned());
}

fn openable(url: &str) -> bool {
    is_web_link(url) || url.to_ascii_lowercase().starts_with("mailto:")
}

pub fn parse(text: &str) -> Doc {
    let mut stack = vec![Frame::Root(Vec::new())];
    let mut runs: Vec<Run> = Vec::new();
    let mut style = Style::default();
    let mut code: Option<String> = None;
    let mut links: Vec<String> = Vec::new();
    let finder = linkify::LinkFinder::new();

    fn flush(stack: &mut [Frame], runs: &mut Vec<Run>) {
        if !runs.is_empty() {
            stack.last_mut().unwrap().push(Block::Para(std::mem::take(runs)));
        }
    }

    for ev in Parser::new_ext(text, Options::ENABLE_STRIKETHROUGH) {
        match ev {
            Event::Start(Tag::Paragraph) => flush(&mut stack, &mut runs),
            Event::End(TagEnd::Paragraph) => flush(&mut stack, &mut runs),
            Event::Start(Tag::Heading { .. }) => flush(&mut stack, &mut runs),
            Event::End(TagEnd::Heading(level)) => {
                let r = std::mem::take(&mut runs);
                stack.last_mut().unwrap().push(Block::Heading(level as u8, r));
            }
            Event::Start(Tag::BlockQuote(_)) => {
                flush(&mut stack, &mut runs);
                stack.push(Frame::Quote(Vec::new()));
            }
            Event::End(TagEnd::BlockQuote(_)) => {
                flush(&mut stack, &mut runs);
                if let Some(Frame::Quote(v)) = stack.pop() {
                    stack.last_mut().unwrap().push(Block::Quote(v));
                }
            }
            Event::Start(Tag::List(start)) => {
                flush(&mut stack, &mut runs);
                stack.push(Frame::List(start, Vec::new()));
            }
            Event::End(TagEnd::List(_)) => {
                flush(&mut stack, &mut runs);
                if let Some(Frame::List(start, items)) = stack.pop() {
                    stack.last_mut().unwrap().push(Block::List(start, items));
                }
            }
            Event::Start(Tag::Item) => stack.push(Frame::Item(Vec::new())),
            Event::End(TagEnd::Item) => {
                flush(&mut stack, &mut runs);
                if let Some(Frame::Item(v)) = stack.pop() {
                    if let Some(Frame::List(_, items)) = stack.last_mut() {
                        items.push(v);
                    }
                }
            }
            Event::Start(Tag::CodeBlock(_)) => {
                flush(&mut stack, &mut runs);
                code = Some(String::new());
            }
            Event::End(TagEnd::CodeBlock) => {
                let c = code.take().unwrap_or_default();
                stack.last_mut().unwrap().push(Block::Code(c.trim_end_matches('\n').to_owned()));
            }
            Event::Start(Tag::Emphasis) => style.italic = true,
            Event::End(TagEnd::Emphasis) => style.italic = false,
            Event::Start(Tag::Strong) => style.bold = true,
            Event::End(TagEnd::Strong) => style.bold = false,
            Event::Start(Tag::Strikethrough) => style.strike = true,
            Event::End(TagEnd::Strikethrough) => style.strike = false,
            Event::Start(Tag::Link { dest_url, .. }) | Event::Start(Tag::Image { dest_url, .. }) => {
                let u = dest_url.to_string();
                if is_web_link(&u) {
                    links.push(u.clone());
                }
                style.link = Some(u);
            }
            Event::End(TagEnd::Link) | Event::End(TagEnd::Image) => style.link = None,
            Event::Text(t) | Event::Html(t) | Event::InlineHtml(t) => {
                if let Some(c) = code.as_mut() {
                    c.push_str(&t);
                } else if style.link.is_some() || style.code {
                    runs.push(Run { text: t.to_string(), style: style.clone() });
                } else {
                    // Bare URLs become links.
                    let mut last = 0;
                    for l in finder.links(&t) {
                        if l.kind() != &linkify::LinkKind::Url || !is_web_link(l.as_str()) {
                            continue;
                        }
                        if l.start() > last {
                            runs.push(Run { text: t[last..l.start()].to_owned(), style: style.clone() });
                        }
                        links.push(l.as_str().to_owned());
                        runs.push(Run {
                            text: l.as_str().to_owned(),
                            style: Style { link: Some(l.as_str().to_owned()), ..style.clone() },
                        });
                        last = l.end();
                    }
                    if last < t.len() {
                        runs.push(Run { text: t[last..].to_owned(), style: style.clone() });
                    }
                }
            }
            Event::Code(t) => runs.push(Run { text: t.to_string(), style: Style { code: true, ..style.clone() } }),
            Event::SoftBreak | Event::HardBreak => {
                if let Some(c) = code.as_mut() {
                    c.push('\n');
                } else {
                    runs.push(Run { text: "\n".into(), style: style.clone() });
                }
            }
            Event::Rule => {
                flush(&mut stack, &mut runs);
                stack.last_mut().unwrap().push(Block::Rule);
            }
            _ => {}
        }
    }
    flush(&mut stack, &mut runs);
    while stack.len() > 1 {
        let f = stack.pop().unwrap();
        let b = match f {
            Frame::Quote(v) => Block::Quote(v),
            Frame::List(s, i) => Block::List(s, i),
            Frame::Item(v) => Block::List(None, vec![v]),
            Frame::Root(v) => Block::Quote(v),
        };
        stack.last_mut().unwrap().push(b);
    }
    links.dedup();
    let Some(Frame::Root(blocks)) = stack.pop() else { unreachable!() };
    Doc { blocks, links }
}

/// Draw a parsed message. `italic` is for emotes.
pub fn show(ui: &mut Ui, doc: &Doc, color: Color32, size: f32, italic: bool) {
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 4.0;
        blocks(ui, &doc.blocks, color, size, italic);
    });
}

fn blocks(ui: &mut Ui, bs: &[Block], color: Color32, size: f32, italic: bool) {
    for b in bs {
        match b {
            Block::Para(runs) => inline(ui, runs, color, size, italic, false),
            Block::Heading(level, runs) => {
                let s = match level {
                    1 => size * 1.5,
                    2 => size * 1.3,
                    _ => size * 1.12,
                };
                inline(ui, runs, pal().text_strong, s, italic, true);
            }
            Block::Code(text) => {
                egui::Frame::new()
                    .fill(pal().panel)
                    .stroke(Stroke::new(1.0, pal().border))
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(Margin::same(8))
                    .show(ui, |ui| {
                        ui.set_max_width(ui.available_width());
                        ui.add(
                            egui::Label::new(RichText::new(text).monospace().size(size - 1.0).color(color))
                                .selectable(true)
                                .wrap(),
                        );
                    });
            }
            Block::Quote(inner) => {
                ui.horizontal_top(|ui| {
                    let (r, _) = ui.allocate_exact_size(Vec2::new(3.0, 18.0), Sense::hover());
                    let start = r.min;
                    ui.add_space(8.0);
                    let resp = ui.vertical(|ui| blocks(ui, inner, color, size, italic)).response;
                    ui.painter().rect_filled(
                        egui::Rect::from_min_max(start, egui::pos2(start.x + 3.0, resp.rect.max.y)),
                        CornerRadius::same(2),
                        pal().text_faint,
                    );
                });
            }
            Block::List(start, items) => {
                for (i, item) in items.iter().enumerate() {
                    ui.horizontal_top(|ui| {
                        let marker = match start {
                            Some(n) => format!("{}.", n + i as u64),
                            None => "•".into(),
                        };
                        ui.add_sized(Vec2::new(18.0, size + 4.0), egui::Label::new(RichText::new(marker).size(size).color(pal().text_faint)));
                        ui.vertical(|ui| blocks(ui, item, color, size, italic));
                    });
                }
            }
            Block::Rule => {
                ui.separator();
            }
        }
    }
}

fn inline(ui: &mut Ui, runs: &[Run], color: Color32, size: f32, italic: bool, strong: bool) {
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        for r in runs {
            for (i, piece) in r.text.split('\n').enumerate() {
                if i > 0 {
                    ui.end_row();
                }
                if piece.is_empty() {
                    continue;
                }
                let mut rt = RichText::new(piece).size(size).color(color);
                if r.style.bold || strong {
                    rt = rt.strong();
                    if !r.style.code {
                        rt = rt.color(pal().text_strong);
                    }
                }
                if r.style.italic || italic {
                    rt = rt.italics();
                }
                if r.style.strike {
                    rt = rt.strikethrough();
                }
                if r.style.code {
                    rt = rt.code().size(size - 1.0);
                }
                match &r.style.link {
                    Some(url) => {
                        let resp = ui.add(egui::Link::new(rt.color(pal().text_strong).underline()));
                        let resp = resp.on_hover_text(url);
                        if resp.clicked() && is_room_link(url) {
                            click_room_link(url);
                        } else if resp.clicked() && openable(url) {
                            let _ = open::that_detached(url);
                        }
                        resp.context_menu(|ui| {
                            if ui.button("Copy link").clicked() {
                                ui.ctx().copy_text(url.clone());
                                ui.close();
                            }
                        });
                    }
                    None => {
                        ui.add(egui::Label::new(rt).selectable(true));
                    }
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_links_and_structure() {
        let d = parse("hi **there** see https://example.com/a?b=1 and [docs](https://docs.rs)\n> quoted\n\n```\ncode\n```");
        assert_eq!(d.links, vec!["https://example.com/a?b=1".to_string(), "https://docs.rs".to_string()]);
        assert!(d.blocks.iter().any(|b| matches!(b, Block::Quote(_))));
        assert!(d.blocks.iter().any(|b| matches!(b, Block::Code(c) if c == "code")));
    }

    #[test]
    fn ignores_non_web_links() {
        let d = parse("[x](javascript:alert(1)) file:///etc/passwd");
        assert!(d.links.is_empty());
        assert!(!openable("javascript:alert(1)"));
        assert!(!openable("file:///etc/passwd"));
    }
}
