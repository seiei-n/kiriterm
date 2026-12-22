//! User configuration (`~/.config/gpterm/config.toml`).

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::Deserialize;

#[derive(Clone, Debug, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Monospace font family (defaults to Menlo on macOS).
    pub font_family: Option<String>,
    /// Additional fallback font families for glyphs missing from the primary
    /// font (Nerd Font icons, emoji, CJK). Installed Nerd Fonts are detected
    /// automatically and prepended.
    pub font_fallbacks: Vec<String>,
    /// Font size in px.
    pub font_size: f32,
    /// Line height as a multiple of the font size.
    pub line_height: f32,
    /// Theme name (`iterm2-dark`) or a path to a `.itermcolors` file.
    pub theme: Option<String>,
    /// Treat the Option key as Meta (ESC prefix), like iTerm2's default.
    pub option_as_meta: bool,
    /// Scrollback buffer size in lines.
    pub scrollback: usize,
    /// Automatically load shell integration (prompt marks, cwd tracking).
    pub shell_integration: bool,
    /// Shell to launch (defaults to `$SHELL`).
    pub shell: Option<String>,
    /// Cursor blinking.
    pub cursor_blink: bool,
    /// Copy the selected text to the clipboard when a mouse selection ends.
    pub copy_on_select: bool,
    /// Directory new tabs start in (defaults to the active tab's directory).
    pub default_directory: Option<String>,
    /// Terminal padding in px.
    pub padding: f32,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            font_family: None,
            font_fallbacks: Vec::new(),
            font_size: 13.0,
            line_height: 1.25,
            theme: None,
            option_as_meta: true,
            scrollback: 10_000,
            shell_integration: true,
            shell: None,
            cursor_blink: true,
            copy_on_select: true,
            default_directory: None,
            padding: 8.0,
        }
    }
}

impl Config {
    pub fn config_dir() -> PathBuf {
        if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME") {
            if !xdg.is_empty() {
                return PathBuf::from(xdg).join("gpterm");
            }
        }
        let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
        home.join(".config").join("gpterm")
    }

    pub fn config_path() -> PathBuf {
        Self::config_dir().join("config.toml")
    }

    pub fn load() -> Result<Self> {
        let path = Self::config_path();
        if !path.is_file() {
            return Ok(Self::default());
        }
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("failed to read {}", path.display()))?;
        let config: Config = toml::from_str(&text)
            .with_context(|| format!("failed to parse {}", path.display()))?;
        Ok(config)
    }

    /// Resolve the configured theme path relative to the config directory.
    pub fn resolve_theme(&self, cli_theme: Option<&str>) -> Option<String> {
        let spec = cli_theme.map(|s| s.to_string()).or_else(|| self.theme.clone())?;
        let lower = spec.to_ascii_lowercase();
        if lower.ends_with(".itermcolors") {
            let path = Path::new(&spec);
            if path.is_absolute() || path.is_file() {
                return Some(spec);
            }
            let rel = Self::config_dir().join(path);
            if rel.is_file() {
                return Some(rel.to_string_lossy().into_owned());
            }
        }
        Some(spec)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_partial_config() {
        let config: Config = toml::from_str(
            r#"
            font_size = 15.0
            theme = "/tmp/My.itermcolors"
            option_as_meta = false
            "#,
        )
        .unwrap();
        assert_eq!(config.font_size, 15.0);
        assert_eq!(config.theme.as_deref(), Some("/tmp/My.itermcolors"));
        assert!(!config.option_as_meta);
        // Defaults for unspecified keys.
        assert_eq!(config.scrollback, 10_000);
        assert_eq!(config.line_height, 1.25);
        assert!(config.shell_integration);
    }
}
