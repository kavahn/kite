//! Colour themes. Every colour the UI uses comes from the current `Palette`; `theme::apply` sets it.

use eframe::egui::Color32;
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Palette {
    pub dark: bool,
    /// Server rail, the darkest surface.
    #[serde(with = "hex")]
    pub rail: Color32,
    /// Room list and windows.
    #[serde(with = "hex")]
    pub sidebar: Color32,
    /// Chat area.
    #[serde(with = "hex")]
    pub main: Color32,
    /// Insets: code blocks, graphs, text fields' surroundings.
    #[serde(with = "hex")]
    pub panel: Color32,
    #[serde(with = "hex")]
    pub input: Color32,
    #[serde(with = "hex")]
    pub hover: Color32,
    #[serde(with = "hex")]
    pub selected: Color32,
    #[serde(with = "hex")]
    pub border: Color32,
    /// Behind video.
    #[serde(with = "hex")]
    pub stage: Color32,
    /// Fill for primary buttons.
    #[serde(with = "hex")]
    pub accent: Color32,
    /// Selection highlights: chips, switches, active tabs.
    #[serde(with = "hex")]
    pub accent_strong: Color32,
    /// Text drawn on `accent_strong`.
    #[serde(with = "hex")]
    pub on_accent: Color32,
    #[serde(with = "hex")]
    pub link: Color32,
    #[serde(with = "hex")]
    pub green: Color32,
    #[serde(with = "hex")]
    pub red: Color32,
    #[serde(with = "hex")]
    pub yellow: Color32,
    #[serde(with = "hex")]
    pub text: Color32,
    #[serde(with = "hex")]
    pub text_strong: Color32,
    #[serde(with = "hex")]
    pub text_muted: Color32,
    #[serde(with = "hex")]
    pub text_faint: Color32,
}

/// Colours are saved as "#rrggbb" so the settings file stays readable and hand-editable.
mod hex {
    use eframe::egui::Color32;
    use serde::{Deserialize, Deserializer, Serializer, de::Error};

    pub fn serialize<S: Serializer>(c: &Color32, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&format!("#{:02x}{:02x}{:02x}", c.r(), c.g(), c.b()))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Color32, D::Error> {
        let s = String::deserialize(d)?;
        let h = s.trim_start_matches('#');
        if h.len() != 6 {
            return Err(D::Error::custom("expected #rrggbb"));
        }
        let v = u32::from_str_radix(h, 16).map_err(D::Error::custom)?;
        Ok(Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8))
    }
}

static CURRENT: RwLock<Palette> = RwLock::new(DEFAULT);

/// The palette in use.
pub fn pal() -> Palette {
    *CURRENT.read()
}

pub fn set(p: Palette) {
    *CURRENT.write() = p;
}

const fn rgb(hex: u32) -> Color32 {
    Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

/// Black or white, whichever reads better on `fill`.
pub fn contrast_on(fill: Color32) -> Color32 {
    let l = 0.2126 * fill.r() as f32 + 0.7152 * fill.g() as f32 + 0.0722 * fill.b() as f32;
    if l > 150.0 { Color32::from_rgb(0x10, 0x10, 0x10) } else { Color32::WHITE }
}

/// Surfaces darkest → lightest (for dark themes): rail, sidebar, main, panel, input, hover, selected, border.
/// Text: strong, normal, muted, faint. Signals: green, red, yellow.
#[allow(clippy::too_many_arguments)]
const fn build(dark: bool, s: [u32; 8], t: [u32; 4], accent: u32, button: u32, sig: [u32; 3], on_accent: u32) -> Palette {
    Palette {
        dark,
        rail: rgb(s[0]),
        sidebar: rgb(s[1]),
        main: rgb(s[2]),
        panel: rgb(s[3]),
        input: rgb(s[4]),
        hover: rgb(s[5]),
        selected: rgb(s[6]),
        border: rgb(s[7]),
        stage: if dark { rgb(0x000000) } else { rgb(0x18181b) },
        accent: rgb(button),
        accent_strong: rgb(accent),
        on_accent: rgb(on_accent),
        link: rgb(accent),
        green: rgb(sig[0]),
        red: rgb(sig[1]),
        yellow: rgb(sig[2]),
        text_strong: rgb(t[0]),
        text: rgb(t[1]),
        text_muted: rgb(t[2]),
        text_faint: rgb(t[3]),
    }
}

pub const DEFAULT: Palette = {
    let mut p = build(
        true,
        [0x0a0a0a, 0x141414, 0x1a1a1a, 0x101010, 0x242424, 0x222222, 0x2e2e2e, 0x2a2a2a],
        [0xf5f5f5, 0xd4d4d4, 0x8f8f8f, 0x5e5e5e],
        0xe6e6e6,
        0x3c3c3c,
        [0x3ec76f, 0xe04a4a, 0xd9a43a],
        0x101010,
    );
    p.link = rgb(0xbfbfbf);
    p
};

pub struct Theme {
    pub name: &'static str,
    pub palette: Palette,
}

pub const THEMES: &[Theme] = &[
    Theme { name: "Default", palette: DEFAULT },
    Theme {
        name: "AMOLED",
        palette: build(
            true,
            [0x000000, 0x000000, 0x050505, 0x000000, 0x141414, 0x121212, 0x1e1e1e, 0x1c1c1c],
            [0xffffff, 0xd8d8d8, 0x8a8a8a, 0x555555],
            0xeeeeee,
            0x2a2a2a,
            [0x3ec76f, 0xe04a4a, 0xd9a43a],
            0x000000,
        ),
    },
    Theme {
        name: "Light",
        palette: build(
            false,
            [0xe3e3e3, 0xf0f0f0, 0xfafafa, 0xebebeb, 0xe6e6e6, 0xe4e4e4, 0xd6d6d6, 0xd0d0d0],
            [0x0a0a0a, 0x262626, 0x6b6b6b, 0x9a9a9a],
            0x1f1f1f,
            0x2b2b2b,
            [0x1f9d52, 0xd03b3b, 0xb7791f],
            0xffffff,
        ),
    },
    Theme {
        name: "Catppuccin Mocha",
        palette: build(
            true,
            [0x11111b, 0x181825, 0x1e1e2e, 0x181825, 0x313244, 0x2a2b3c, 0x45475a, 0x313244],
            [0xcdd6f4, 0xbac2de, 0x9399b2, 0x6c7086],
            0xcba6f7,
            0x585b70,
            [0xa6e3a1, 0xf38ba8, 0xf9e2af],
            0x11111b,
        ),
    },
    Theme {
        name: "Catppuccin Macchiato",
        palette: build(
            true,
            [0x181926, 0x1e2030, 0x24273a, 0x1e2030, 0x363a4f, 0x2e3248, 0x494d64, 0x363a4f],
            [0xcad3f5, 0xb8c0e0, 0x939ab7, 0x6e738d],
            0xc6a0f6,
            0x5b6078,
            [0xa6da95, 0xed8796, 0xeed49f],
            0x181926,
        ),
    },
    Theme {
        name: "Catppuccin Frappé",
        palette: build(
            true,
            [0x232634, 0x292c3c, 0x303446, 0x292c3c, 0x414559, 0x3a3e52, 0x51576d, 0x414559],
            [0xc6d0f5, 0xb5bfe2, 0x949cbb, 0x737994],
            0xca9ee6,
            0x626880,
            [0xa6d189, 0xe78284, 0xe5c890],
            0x232634,
        ),
    },
    Theme {
        name: "Catppuccin Latte",
        palette: build(
            false,
            [0xdce0e8, 0xe6e9ef, 0xeff1f5, 0xe6e9ef, 0xccd0da, 0xd8dbe3, 0xbcc0cc, 0xccd0da],
            [0x4c4f69, 0x5c5f77, 0x7c7f93, 0x9ca0b0],
            0x8839ef,
            0x7287fd,
            [0x40a02b, 0xd20f39, 0xdf8e1d],
            0xeff1f5,
        ),
    },
    Theme {
        name: "Tokyo Night",
        palette: build(
            true,
            [0x13141c, 0x16161e, 0x1a1b26, 0x16161e, 0x292e42, 0x222436, 0x33384f, 0x292e42],
            [0xc0caf5, 0xa9b1d6, 0x737aa2, 0x565f89],
            0x7aa2f7,
            0x3d59a1,
            [0x9ece6a, 0xf7768e, 0xe0af68],
            0x16161e,
        ),
    },
    Theme {
        name: "Tokyo Night Storm",
        palette: build(
            true,
            [0x1b1e2d, 0x1f2335, 0x24283b, 0x1f2335, 0x2f344d, 0x292e42, 0x3b4261, 0x2f344d],
            [0xc0caf5, 0xa9b1d6, 0x737aa2, 0x565f89],
            0x7aa2f7,
            0x3d59a1,
            [0x9ece6a, 0xf7768e, 0xe0af68],
            0x1f2335,
        ),
    },
    Theme {
        name: "Tokyo Night Day",
        palette: build(
            false,
            [0xd0d5e3, 0xd8dbe5, 0xe1e2e7, 0xd8dbe5, 0xc4c8da, 0xccd0de, 0xb7bdd3, 0xc4c8da],
            [0x1e3a7a, 0x3760bf, 0x6172b0, 0x8990b3],
            0x2e7de9,
            0x2e7de9,
            [0x587539, 0xf52a65, 0x8c6c3e],
            0xe1e2e7,
        ),
    },
    Theme {
        name: "Dracula",
        palette: build(
            true,
            [0x191a21, 0x21222c, 0x282a36, 0x21222c, 0x343746, 0x2f3140, 0x44475a, 0x343746],
            [0xf8f8f2, 0xe2e2dc, 0x9aa5ce, 0x6272a4],
            0xbd93f9,
            0x6272a4,
            [0x50fa7b, 0xff5555, 0xf1fa8c],
            0x191a21,
        ),
    },
    Theme {
        name: "Nord",
        palette: build(
            true,
            [0x242933, 0x2b303b, 0x2e3440, 0x2b303b, 0x3b4252, 0x353b49, 0x434c5e, 0x3b4252],
            [0xeceff4, 0xd8dee9, 0x9aa3b5, 0x616e88],
            0x88c0d0,
            0x5e81ac,
            [0xa3be8c, 0xbf616a, 0xebcb8b],
            0x242933,
        ),
    },
    Theme {
        name: "Gruvbox Dark",
        palette: build(
            true,
            [0x161819, 0x1d2021, 0x282828, 0x1d2021, 0x3c3836, 0x32302f, 0x504945, 0x3c3836],
            [0xfbf1c7, 0xebdbb2, 0xa89984, 0x7c6f64],
            0xfe8019,
            0x665c54,
            [0xb8bb26, 0xfb4934, 0xfabd2f],
            0x1d2021,
        ),
    },
    Theme {
        name: "Gruvbox Light",
        palette: build(
            false,
            [0xebdbb2, 0xf2e5bc, 0xfbf1c7, 0xf2e5bc, 0xebdbb2, 0xe8dcb5, 0xd5c4a1, 0xd5c4a1],
            [0x282828, 0x3c3836, 0x7c6f64, 0xa89984],
            0xaf3a03,
            0x7c6f64,
            [0x79740e, 0x9d0006, 0xb57614],
            0xfbf1c7,
        ),
    },
    Theme {
        name: "One Dark",
        palette: build(
            true,
            [0x1b1d23, 0x21252b, 0x282c34, 0x21252b, 0x2c313a, 0x2c313c, 0x3e4451, 0x2c313a],
            [0xe6e6e6, 0xabb2bf, 0x7f848e, 0x5c6370],
            0x61afef,
            0x3e4451,
            [0x98c379, 0xe06c75, 0xe5c07b],
            0x1b1d23,
        ),
    },
    Theme {
        name: "Solarized Dark",
        palette: build(
            true,
            [0x00212b, 0x002b36, 0x002b36, 0x00252f, 0x073642, 0x06313c, 0x0d4553, 0x073642],
            [0xfdf6e3, 0x93a1a1, 0x839496, 0x586e75],
            0x268bd2,
            0x0d4553,
            [0x859900, 0xdc322f, 0xb58900],
            0x002b36,
        ),
    },
    Theme {
        name: "Solarized Light",
        palette: build(
            false,
            [0xe4ddc8, 0xeee8d5, 0xfdf6e3, 0xeee8d5, 0xeee8d5, 0xe9e2cd, 0xddd6c1, 0xd9d2bd],
            [0x073642, 0x586e75, 0x657b83, 0x93a1a1],
            0x268bd2,
            0x268bd2,
            [0x859900, 0xdc322f, 0xb58900],
            0xfdf6e3,
        ),
    },
    Theme {
        name: "Rosé Pine",
        palette: build(
            true,
            [0x13111e, 0x1f1d2e, 0x191724, 0x1f1d2e, 0x26233a, 0x21202e, 0x403d52, 0x26233a],
            [0xe0def4, 0xd5d2ec, 0x908caa, 0x6e6a86],
            0xc4a7e7,
            0x403d52,
            [0x9ccfd8, 0xeb6f92, 0xf6c177],
            0x191724,
        ),
    },
    Theme {
        name: "Rosé Pine Moon",
        palette: build(
            true,
            [0x1c1a2c, 0x2a273f, 0x232136, 0x2a273f, 0x393552, 0x2a283e, 0x44415a, 0x393552],
            [0xe0def4, 0xd5d2ec, 0x908caa, 0x6e6a86],
            0xc4a7e7,
            0x44415a,
            [0x9ccfd8, 0xeb6f92, 0xf6c177],
            0x232136,
        ),
    },
    Theme {
        name: "Rosé Pine Dawn",
        palette: build(
            false,
            [0xf2e9e1, 0xfffaf3, 0xfaf4ed, 0xf4ede8, 0xf2e9e1, 0xf4ede8, 0xdfdad9, 0xdfdad9],
            [0x575279, 0x575279, 0x797593, 0x9893a5],
            0x907aa9,
            0x907aa9,
            [0x56949f, 0xb4637a, 0xea9d34],
            0xfaf4ed,
        ),
    },
    Theme {
        name: "Everforest",
        palette: build(
            true,
            [0x1e2326, 0x232a2e, 0x2d353b, 0x232a2e, 0x343f44, 0x313b40, 0x475258, 0x3d484d],
            [0xe9e1cc, 0xd3c6aa, 0x9da9a0, 0x7a8478],
            0xa7c080,
            0x475258,
            [0xa7c080, 0xe67e80, 0xdbbc7f],
            0x232a2e,
        ),
    },
    Theme {
        name: "Kanagawa",
        palette: build(
            true,
            [0x16161d, 0x181820, 0x1f1f28, 0x181820, 0x2a2a37, 0x262631, 0x363646, 0x2a2a37],
            [0xf2ecbc, 0xdcd7ba, 0xa6a69c, 0x727169],
            0x7e9cd8,
            0x54546d,
            [0x98bb6c, 0xe46876, 0xe6c384],
            0x16161d,
        ),
    },
    Theme {
        name: "GitHub Dark",
        palette: build(
            true,
            [0x010409, 0x0d1117, 0x0d1117, 0x010409, 0x161b22, 0x161b22, 0x21262d, 0x30363d],
            [0xf0f6fc, 0xe6edf3, 0x9198a1, 0x6e7681],
            0x4493f8,
            0x238636,
            [0x3fb950, 0xf85149, 0xd29922],
            0x0d1117,
        ),
    },
    Theme {
        name: "GitHub Light",
        palette: build(
            false,
            [0xeaeef2, 0xf6f8fa, 0xffffff, 0xf6f8fa, 0xf6f8fa, 0xeff2f5, 0xdde3ea, 0xd0d7de],
            [0x1f2328, 0x1f2328, 0x59636e, 0x818b98],
            0x0969da,
            0x1f883d,
            [0x1a7f37, 0xcf222e, 0x9a6700],
            0xffffff,
        ),
    },
    Theme {
        name: "Monokai",
        palette: build(
            true,
            [0x161613, 0x1e1f1c, 0x272822, 0x1e1f1c, 0x3e3d32, 0x34352d, 0x49483e, 0x3e3d32],
            [0xf8f8f2, 0xe6e6dc, 0x9e9d8f, 0x75715e],
            0xa6e22e,
            0x49483e,
            [0xa6e22e, 0xf92672, 0xe6db74],
            0x161613,
        ),
    },
];

/// Field names and labels for the custom theme editor, in display order.
pub const FIELDS: &[(&str, &str)] = &[
    ("rail", "Server bar"),
    ("sidebar", "Sidebar"),
    ("main", "Chat background"),
    ("panel", "Insets"),
    ("input", "Inputs"),
    ("hover", "Hover"),
    ("selected", "Selected"),
    ("border", "Borders"),
    ("accent_strong", "Accent"),
    ("on_accent", "Text on accent"),
    ("accent", "Buttons"),
    ("link", "Links"),
    ("text_strong", "Headings"),
    ("text", "Text"),
    ("text_muted", "Secondary text"),
    ("text_faint", "Faint text"),
    ("green", "Speaking / OK"),
    ("red", "Live / danger"),
    ("yellow", "Warning"),
    ("stage", "Video background"),
];

impl Palette {
    pub fn field_mut(&mut self, name: &str) -> Option<&mut Color32> {
        Some(match name {
            "rail" => &mut self.rail,
            "sidebar" => &mut self.sidebar,
            "main" => &mut self.main,
            "panel" => &mut self.panel,
            "input" => &mut self.input,
            "hover" => &mut self.hover,
            "selected" => &mut self.selected,
            "border" => &mut self.border,
            "stage" => &mut self.stage,
            "accent" => &mut self.accent,
            "accent_strong" => &mut self.accent_strong,
            "on_accent" => &mut self.on_accent,
            "link" => &mut self.link,
            "green" => &mut self.green,
            "red" => &mut self.red,
            "yellow" => &mut self.yellow,
            "text" => &mut self.text,
            "text_strong" => &mut self.text_strong,
            "text_muted" => &mut self.text_muted,
            "text_faint" => &mut self.text_faint,
            _ => return None,
        })
    }
}

pub fn find(name: &str) -> Option<&'static Theme> {
    THEMES.iter().find(|t| t.name == name)
}

/// What the user picked: a built-in theme by name, or their own colours.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ThemeChoice {
    /// A name from `THEMES`, or "Custom".
    pub name: String,
    /// The custom palette (starts as a copy of whatever theme was active).
    pub custom: Option<Palette>,
    /// UI scale, 0.8–1.5.
    pub scale: f32,
}

impl Default for ThemeChoice {
    fn default() -> Self {
        Self { name: "Default".into(), custom: None, scale: 1.0 }
    }
}

impl ThemeChoice {
    pub fn palette(&self) -> Palette {
        if self.name == "Custom" {
            return self.custom.unwrap_or(DEFAULT);
        }
        find(&self.name).map(|t| t.palette).unwrap_or(DEFAULT)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// WCAG contrast ratio between two colours.
    fn contrast(a: Color32, b: Color32) -> f32 {
        fn lum(c: Color32) -> f32 {
            let f = |v: u8| {
                let v = v as f32 / 255.0;
                if v <= 0.03928 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
            };
            0.2126 * f(c.r()) + 0.7152 * f(c.g()) + 0.0722 * f(c.b())
        }
        let (x, y) = (lum(a) + 0.05, lum(b) + 0.05);
        x.max(y) / x.min(y)
    }

    #[test]
    fn themes_are_readable() {
        for t in THEMES {
            let p = t.palette;
            assert!(contrast(p.text, p.main) >= 4.5, "{}: body text {:.1}", t.name, contrast(p.text, p.main));
            assert!(contrast(p.text_strong, p.sidebar) >= 4.5, "{}: strong text", t.name);
            assert!(contrast(p.text_muted, p.main) >= 2.5, "{}: muted text {:.1}", t.name, contrast(p.text_muted, p.main));
            assert!(contrast(p.on_accent, p.accent_strong) >= 3.0, "{}: on accent {:.1}", t.name, contrast(p.on_accent, p.accent_strong));
        }
    }

    #[test]
    fn every_editor_field_exists() {
        let mut p = DEFAULT;
        for (f, _) in FIELDS {
            assert!(p.field_mut(f).is_some(), "{f}");
        }
        assert_eq!(FIELDS.len(), 20);
    }

    #[test]
    fn palette_round_trips_as_hex() {
        let p = find("Nord").unwrap().palette;
        let j = serde_json::to_string(&p).unwrap();
        assert!(j.contains("\"main\":\"#2e3440\""), "{j}");
        assert_eq!(serde_json::from_str::<Palette>(&j).unwrap(), p);
    }

    #[test]
    fn names_are_unique_and_custom_falls_back() {
        let mut names: Vec<_> = THEMES.iter().map(|t| t.name).collect();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), THEMES.len());
        let c = ThemeChoice { name: "Custom".into(), ..Default::default() };
        assert_eq!(c.palette(), DEFAULT);
        let n = ThemeChoice { name: "Nonexistent".into(), ..Default::default() };
        assert_eq!(n.palette(), DEFAULT);
    }
}
