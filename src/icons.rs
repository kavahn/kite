//! Icons come from Phosphor (https://phosphoricons.com, MIT), bundled as a font by egui-phosphor.
//! `paint` takes an icon, a square to fit it in, and a colour.

use eframe::egui::{self, Align2, Color32, FontFamily, FontId, Painter, Pos2, Rect, Stroke, Vec2};
use egui_phosphor::regular as ph;

/// Font family names registered by `install`.
pub const REGULAR: &str = "phosphor";
pub const FILL: &str = "phosphor-fill";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[allow(dead_code)]
pub enum Icon {
    Home,
    Cube,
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
    CameraOff,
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
    Palette,
    Plug,
    Users,
    User,
    Shield,
    Bell,
    SignOut,
    Image,
    PopOut,
    Eye,
    EyeOff,
    Copy,
    Search,
    Link,
    Globe,
    Keyboard,
    Info,
    Key,
    Send,
    Dots,
    Refresh,
    CaretDown,
    CaretRight,
    Qr,
    Discord,
    WhatsApp,
    Telegram,
    Signal,
    Slack,
    Instagram,
    Messenger,
    Bluesky,
    Sms,
}

impl Icon {
    pub fn glyph(self) -> &'static str {
        match self {
            Icon::Home => ph::HOUSE,
            Icon::Cube => ph::CUBE,
            Icon::Hash => ph::HASH,
            Icon::Speaker => ph::SPEAKER_HIGH,
            Icon::SpeakerOff => ph::SPEAKER_SLASH,
            Icon::Mic => ph::MICROPHONE,
            Icon::MicOff => ph::MICROPHONE_SLASH,
            Icon::Headphones | Icon::HeadphonesOff => ph::HEADPHONES,
            Icon::Phone => ph::PHONE_DISCONNECT,
            Icon::Screen => ph::SCREENCAST,
            Icon::Camera => ph::VIDEO_CAMERA,
            Icon::CameraOff => ph::VIDEO_CAMERA_SLASH,
            Icon::Stop => ph::STOP,
            Icon::Chat => ph::CHAT_CIRCLE,
            Icon::Gear => ph::GEAR_SIX,
            Icon::Lock => ph::LOCK_SIMPLE,
            Icon::Check => ph::CHECK,
            Icon::Warn => ph::WARNING,
            Icon::Fullscreen => ph::CORNERS_OUT,
            Icon::ExitFullscreen => ph::CORNERS_IN,
            Icon::Back => ph::ARROW_LEFT,
            Icon::Minus => ph::MINUS,
            Icon::Plus => ph::PLUS,
            Icon::Close => ph::X,
            Icon::Reply => ph::ARROW_BEND_UP_LEFT,
            Icon::Edit => ph::PENCIL_SIMPLE,
            Icon::Trash => ph::TRASH,
            Icon::Smile => ph::SMILEY,
            Icon::Attach => ph::PAPERCLIP,
            Icon::Download => ph::DOWNLOAD_SIMPLE,
            Icon::File => ph::FILE,
            Icon::Play => ph::PLAY,
            Icon::External => ph::ARROW_SQUARE_OUT,
            Icon::Folder => ph::FOLDER_OPEN,
            Icon::Palette => ph::PALETTE,
            Icon::Plug => ph::PLUGS_CONNECTED,
            Icon::Users => ph::USERS,
            Icon::User => ph::USER_CIRCLE,
            Icon::Shield => ph::SHIELD_CHECK,
            Icon::Bell => ph::BELL,
            Icon::SignOut => ph::SIGN_OUT,
            Icon::Image => ph::IMAGE,
            Icon::PopOut => ph::PICTURE_IN_PICTURE,
            Icon::Eye => ph::EYE,
            Icon::EyeOff => ph::EYE_SLASH,
            Icon::Copy => ph::COPY,
            Icon::Search => ph::MAGNIFYING_GLASS,
            Icon::Link => ph::LINK,
            Icon::Globe => ph::GLOBE,
            Icon::Keyboard => ph::KEYBOARD,
            Icon::Info => ph::INFO,
            Icon::Key => ph::KEY,
            Icon::Send => ph::PAPER_PLANE_RIGHT,
            Icon::Dots => ph::DOTS_THREE,
            Icon::Refresh => ph::ARROW_CLOCKWISE,
            Icon::CaretDown => ph::CARET_DOWN,
            Icon::CaretRight => ph::CARET_RIGHT,
            Icon::Qr => ph::QR_CODE,
            Icon::Discord => ph::DISCORD_LOGO,
            Icon::WhatsApp => ph::WHATSAPP_LOGO,
            Icon::Telegram => ph::TELEGRAM_LOGO,
            Icon::Signal => ph::CHAT_CENTERED_TEXT,
            Icon::Slack => ph::SLACK_LOGO,
            Icon::Instagram => ph::INSTAGRAM_LOGO,
            Icon::Messenger => ph::MESSENGER_LOGO,
            Icon::Bluesky => ph::BUTTERFLY,
            Icon::Sms => ph::CHAT_TEXT,
        }
    }
}

pub fn font(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(REGULAR.into()))
}

pub fn fill_font(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(FILL.into()))
}

/// Paint `icon` centred in `rect` (uses the smaller side) in `color`.
pub fn paint(p: &Painter, rect: Rect, icon: Icon, color: Color32) {
    let side = rect.width().min(rect.height());
    let c = rect.center();
    p.text(c, Align2::CENTER_CENTER, icon.glyph(), font(side), color);
    if icon == Icon::HeadphonesOff {
        // Phosphor has no crossed-out headphones, so add the slash.
        let r = side * 0.42;
        p.line_segment([c + Vec2::new(-r, -r), c + Vec2::new(r, r)], Stroke::new(side * 0.085, color));
    }
}

/// Like `paint` but with the filled style, for "on" states.
pub fn paint_filled(p: &Painter, rect: Rect, icon: Icon, color: Color32) {
    let side = rect.width().min(rect.height());
    p.text(rect.center(), Align2::CENTER_CENTER, icon.glyph(), fill_font(side), color);
}

/// Square rect of side `size` centred at `c`.
pub fn square(c: Pos2, size: f32) -> Rect {
    Rect::from_center_size(c, Vec2::splat(size))
}

/// Add both Phosphor styles. The regular one is also a text fallback, so `RichText` can hold icons.
pub fn install(defs: &mut egui::FontDefinitions) {
    egui_phosphor::add_to_fonts(defs, egui_phosphor::Variant::Regular);
    egui_phosphor::add_font_bytes_as_family(defs, FILL, egui_phosphor::Variant::Fill.font_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;
    use Icon::*;

    const ALL: [Icon; 67] = [
        Home, Hash, Speaker, SpeakerOff, Mic, MicOff, Headphones, HeadphonesOff, Phone, Screen, Camera, CameraOff, Stop, Chat,
        Gear, Lock, Check, Warn, Fullscreen, ExitFullscreen, Back, Minus, Plus, Close, Reply, Edit, Trash, Smile, Attach,
        Download, File, Play, External, Folder, Palette, Plug, Users, User, Shield, Bell, SignOut, Image, PopOut, Eye, EyeOff,
        Copy, Search, Link, Globe, Keyboard, Info, Key, Send, Dots, Refresh, CaretDown, CaretRight, Qr, Discord, WhatsApp,
        Telegram, Signal, Slack, Instagram, Messenger, Bluesky, Sms,
    ];

    #[test]
    fn every_icon_has_a_glyph() {
        let mut defs = egui::FontDefinitions::default();
        install(&mut defs);
        let ctx = egui::Context::default();
        ctx.set_fonts(defs);
        let mut missing = Vec::new();
        let mut out = ctx.run_pass(Default::default(), |ctx| {
            ctx.fonts_mut(|f| {
                for icon in ALL {
                    let ch = icon.glyph().chars().next().unwrap();
                    if !f.has_glyph(&font(16.0), ch) || !f.has_glyph(&fill_font(16.0), ch) {
                        missing.push(icon);
                    }
                }
            });
        });
        out.textures_delta.clear();
        assert!(missing.is_empty(), "missing glyphs: {missing:?}");
    }
}
