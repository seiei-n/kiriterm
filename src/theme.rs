//! Color themes and iTerm2 `.itermcolors` color preset import.

use std::collections::HashMap;
use std::path::Path;

use anyhow::{Context, Result, anyhow};

/// 24-bit RGB color.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Rgb {
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }

    pub const fn from_hex(hex: u32) -> Self {
        Self {
            r: ((hex >> 16) & 0xff) as u8,
            g: ((hex >> 8) & 0xff) as u8,
            b: (hex & 0xff) as u8,
        }
    }

    pub fn to_hex(self) -> u32 {
        ((self.r as u32) << 16) | ((self.g as u32) << 8) | (self.b as u32)
    }

    /// Blend toward `other` by `t` (0.0 = self, 1.0 = other).
    pub fn lerp(self, other: Rgb, t: f32) -> Rgb {
        let mix = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * t).round().clamp(0.0, 255.0) as u8;
        Rgb::new(mix(self.r, other.r), mix(self.g, other.g), mix(self.b, other.b))
    }

    pub fn dim(self) -> Rgb {
        Rgb::new(
            (self.r as f32 * 0.66) as u8,
            (self.g as f32 * 0.66) as u8,
            (self.b as f32 * 0.66) as u8,
        )
    }
}

/// Terminal color palette.
#[derive(Clone, Debug, PartialEq)]
pub struct Theme {
    pub name: String,
    pub foreground: Rgb,
    pub background: Rgb,
    pub cursor: Rgb,
    pub cursor_text: Rgb,
    pub selection: Rgb,
    pub selected_text: Rgb,
    pub bold: Rgb,
    /// ANSI 0-15 (normal 0-7, bright 8-15).
    pub ansi: [Rgb; 16],
    pub tab_bar_background: Rgb,
    pub tab_active_background: Rgb,
    pub tab_inactive_background: Rgb,
    pub tab_text: Rgb,
    pub tab_inactive_text: Rgb,
    pub mark_prompt: Rgb,
    pub mark_command: Rgb,
}

impl Theme {
    /// Default theme, modelled after iTerm2's "Dark Background" preset.
    pub fn default_dark() -> Self {
        Self {
            name: "iterm2-dark".into(),
            foreground: Rgb::from_hex(0xffffff),
            background: Rgb::from_hex(0x000000),
            cursor: Rgb::from_hex(0xffffff),
            cursor_text: Rgb::from_hex(0x000000),
            selection: Rgb::from_hex(0x808080),
            selected_text: Rgb::from_hex(0xffffff),
            bold: Rgb::from_hex(0xffffff),
            ansi: [
                Rgb::from_hex(0x000000),
                Rgb::from_hex(0xc91b00),
                Rgb::from_hex(0x00c200),
                Rgb::from_hex(0xc7c400),
                Rgb::from_hex(0x0225c7),
                Rgb::from_hex(0xca30c7),
                Rgb::from_hex(0x00c5c7),
                Rgb::from_hex(0xc7c7c7),
                Rgb::from_hex(0x686868),
                Rgb::from_hex(0xff6e67),
                Rgb::from_hex(0x5ffa68),
                Rgb::from_hex(0xfffc67),
                Rgb::from_hex(0x6871ff),
                Rgb::from_hex(0xff77ff),
                Rgb::from_hex(0x60fdff),
                Rgb::from_hex(0xffffff),
            ],
            tab_bar_background: Rgb::from_hex(0x1a1a1a),
            tab_active_background: Rgb::from_hex(0x2d2d2d),
            tab_inactive_background: Rgb::from_hex(0x1a1a1a),
            tab_text: Rgb::from_hex(0xffffff),
            tab_inactive_text: Rgb::from_hex(0x9a9a9a),
            mark_prompt: Rgb::from_hex(0x3b82f6),
            mark_command: Rgb::from_hex(0x22c55e),
        }
    }

    /// Resolve a theme name or path. A path ending in `.itermcolors` is
    /// imported as an iTerm2 color preset.
    pub fn load(spec: &str) -> Result<Self> {
        let lower = spec.to_ascii_lowercase();
        if lower.ends_with(".itermcolors") || Path::new(spec).is_file() {
            return Self::from_itermcolors_file(Path::new(spec));
        }
        match lower.as_str() {
            "iterm2-dark" | "dark" | "default" => Ok(Self::default_dark()),
            other => Err(anyhow!(
                "unknown theme '{other}'. Use a built-in name (iterm2-dark) or a path to a .itermcolors file"
            )),
        }
    }

    /// Import an iTerm2 `.itermcolors` color preset (XML plist).
    pub fn from_itermcolors_file(path: &Path) -> Result<Self> {
        let value = plist::Value::from_file(path)
            .with_context(|| format!("failed to read iTerm2 color preset {}", path.display()))?;
        let dict = value
            .as_dictionary()
            .ok_or_else(|| anyhow!("{} is not an iTerm2 color preset (root is not a dict)", path.display()))?;
        let mut colors: HashMap<String, Rgb> = HashMap::new();
        for key in ITERM_COLOR_KEYS {
            if let Some(c) = plist_color(dict, key) {
                colors.insert((*key).to_string(), c);
            }
        }
        if colors.is_empty() {
            return Err(anyhow!("{} contains no iTerm2 colors", path.display()));
        }
        let name = path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "itermcolors".into());
        Ok(Self::from_iterm_color_map(&colors, &name))
    }

    /// Build a theme from iTerm2 color components keyed by their iTerm2 names
    /// (`Background Color`, `Ansi 0 Color`, ...). Missing keys fall back to
    /// the default dark theme.
    pub fn from_iterm_color_map(colors: &HashMap<String, Rgb>, name: &str) -> Self {
        let mut theme = Self::default_dark();
        theme.name = name.to_string();
        if let Some(c) = colors.get("Background Color") {
            theme.background = *c;
        }
        if let Some(c) = colors.get("Foreground Color") {
            theme.foreground = *c;
        }
        if let Some(c) = colors.get("Bold Color") {
            theme.bold = *c;
        }
        if let Some(c) = colors.get("Cursor Color") {
            theme.cursor = *c;
        }
        if let Some(c) = colors.get("Cursor Text Color") {
            theme.cursor_text = *c;
        }
        if let Some(c) = colors.get("Selection Color") {
            theme.selection = *c;
        }
        if let Some(c) = colors.get("Selected Text Color") {
            theme.selected_text = *c;
        }
        for i in 0..16 {
            let key = format!("Ansi {i} Color");
            if let Some(c) = colors.get(&key) {
                theme.ansi[i] = *c;
            }
        }
        // Derive chrome colors from the palette so the window chrome matches.
        theme.tab_bar_background = theme.background.lerp(theme.foreground, 0.08);
        theme.tab_active_background = theme.background.lerp(theme.foreground, 0.18);
        theme.tab_inactive_background = theme.tab_bar_background;
        theme.tab_text = theme.foreground;
        theme.tab_inactive_text = theme.foreground.lerp(theme.background, 0.45);
        theme
    }

    /// Resolve a named ANSI color (0..=15).
    pub fn ansi(&self, index: usize) -> Rgb {
        self.ansi[index.min(15)]
    }

    /// xterm 256-color palette entry.
    #[allow(dead_code)]
    pub fn indexed(&self, index: u8) -> Rgb {
        match index {
            0..=15 => self.ansi(index as usize),
            16..=231 => {
                const LEVELS: [u8; 6] = [0, 95, 135, 175, 215, 255];
                let i = index as usize - 16;
                Rgb::new(LEVELS[i / 36], LEVELS[(i / 6) % 6], LEVELS[i % 6])
            }
            232..=255 => {
                let v = 8 + (index as u16 - 232) * 10;
                Rgb::new(v as u8, v as u8, v as u8)
            }
        }
    }
}

/// Color keys iTerm2 stores in `.itermcolors` files and profiles.
pub const ITERM_COLOR_KEYS: [&str; 23] = [
    "Background Color",
    "Foreground Color",
    "Bold Color",
    "Cursor Color",
    "Cursor Text Color",
    "Selection Color",
    "Selected Text Color",
    "Ansi 0 Color",
    "Ansi 1 Color",
    "Ansi 2 Color",
    "Ansi 3 Color",
    "Ansi 4 Color",
    "Ansi 5 Color",
    "Ansi 6 Color",
    "Ansi 7 Color",
    "Ansi 8 Color",
    "Ansi 9 Color",
    "Ansi 10 Color",
    "Ansi 11 Color",
    "Ansi 12 Color",
    "Ansi 13 Color",
    "Ansi 14 Color",
    "Ansi 15 Color",
];

pub(crate) fn plist_color(dict: &plist::Dictionary, key: &str) -> Option<Rgb> {
    let entry = dict.get(key)?.as_dictionary()?;
    let component = |name: &str| -> Option<f32> {
        entry
            .get(name)
            .and_then(|v| {
                v.as_real()
                    .or_else(|| v.as_signed_integer().map(|i| i as f64))
                    .or_else(|| v.as_unsigned_integer().map(|i| i as f64))
            })
            .map(|v| v.clamp(0.0, 1.0) as f32)
    };
    let r = component("Red Component")?;
    let g = component("Green Component")?;
    let b = component("Blue Component")?;
    Some(Rgb::new(
        (r * 255.0).round() as u8,
        (g * 255.0).round() as u8,
        (b * 255.0).round() as u8,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Ansi 0 Color</key>
  <dict>
    <key>Red Component</key><real>0.1</real>
    <key>Green Component</key><real>0.2</real>
    <key>Blue Component</key><real>0.3</real>
  </dict>
  <key>Ansi 1 Color</key>
  <dict>
    <key>Red Component</key><real>1.0</real>
    <key>Green Component</key><real>0.0</real>
    <key>Blue Component</key><real>0.0</real>
  </dict>
  <key>Background Color</key>
  <dict>
    <key>Red Component</key><real>0.11</real>
    <key>Green Component</key><real>0.12</real>
    <key>Blue Component</key><real>0.13</real>
  </dict>
  <key>Foreground Color</key>
  <dict>
    <key>Red Component</key><real>0.9</real>
    <key>Green Component</key><real>0.9</real>
    <key>Blue Component</key><real>0.9</real>
  </dict>
  <key>Cursor Color</key>
  <dict>
    <key>Red Component</key><real>0.0</real>
    <key>Green Component</key><real>1.0</real>
    <key>Blue Component</key><real>0.0</real>
  </dict>
</dict>
</plist>"#;

    #[test]
    fn parses_itermcolors() {
        let dir = std::env::temp_dir().join(format!("kiriterm-theme-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("Sample.itermcolors");
        std::fs::write(&path, SAMPLE).unwrap();
        let theme = Theme::from_itermcolors_file(&path).unwrap();
        assert_eq!(theme.name, "Sample");
        assert_eq!(theme.ansi[0], Rgb::new(26, 51, 77));
        assert_eq!(theme.ansi[1], Rgb::new(255, 0, 0));
        assert_eq!(theme.background, Rgb::new(28, 31, 33));
        assert_eq!(theme.foreground, Rgb::new(230, 230, 230));
        assert_eq!(theme.cursor, Rgb::new(0, 255, 0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn indexed_palette() {
        let t = Theme::default_dark();
        assert_eq!(t.indexed(1), t.ansi[1]);
        assert_eq!(t.indexed(16), Rgb::new(0, 0, 0));
        assert_eq!(t.indexed(231), Rgb::new(255, 255, 255));
        assert_eq!(t.indexed(232), Rgb::new(8, 8, 8));
        assert_eq!(t.indexed(255), Rgb::new(238, 238, 238));
    }
}
