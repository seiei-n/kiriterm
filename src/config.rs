//! User configuration (`~/.config/kiriterm/config.toml`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// Per-profile overrides. Any field left out inherits the top-level setting.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct ProfileConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub font_family: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub font_fallbacks: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub font_size: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line_height: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub theme: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub option_as_meta: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scrollback: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shell: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cursor_blink: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub copy_on_select: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_directory: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub padding: Option<f32>,
    /// Command to run instead of the shell for tabs using this profile.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<Vec<String>>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default)]
pub struct Config {
    /// Monospace font family (defaults to Menlo on macOS).
    #[serde(skip_serializing_if = "Option::is_none")]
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub theme: Option<String>,
    /// Treat the Option key as Meta (ESC prefix), like iTerm2's default.
    pub option_as_meta: bool,
    /// Scrollback buffer size in lines.
    pub scrollback: usize,
    /// Automatically load shell integration (prompt marks, cwd tracking).
    pub shell_integration: bool,
    /// Shell to launch (defaults to `$SHELL`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shell: Option<String>,
    /// Cursor blinking.
    pub cursor_blink: bool,
    /// Copy the selected text to the clipboard when a mouse selection ends.
    pub copy_on_select: bool,
    /// Directory new tabs start in (defaults to the active tab's directory).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_directory: Option<String>,
    /// Terminal padding in px.
    pub padding: f32,
    /// Default profile name (defaults to "default").
    pub profile: String,
    /// Named profiles overriding the top-level settings.
    pub profiles: HashMap<String, ProfileConfig>,
    /// Import profiles from the local iTerm2 installation (preferences plist
    /// and DynamicProfiles JSON).
    pub use_iterm2_profiles: bool,
    /// Global hotkey that shows/hides the window, e.g. "alt+space" or
    /// "cmd+alt+g". Disabled when unset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hotkey: Option<String>,
    /// Terminal background opacity (0.2..=1.0). Values below 1 make the
    /// window translucent.
    pub background_opacity: f32,
    /// Blur the content behind the window (frosted glass).
    pub background_blur: bool,
    /// Automatically check GitHub Releases for updates on startup.
    pub auto_check_updates: bool,
    /// Restore previously open windows, tabs, split panes, and working
    /// directories on launch.
    pub restore_session: bool,
    /// Dimming overlay alpha (0.0..=0.6) applied to inactive split panes.
    pub inactive_pane_dim: f32,
    /// Notify automatically when a command running in a background tab takes
    /// at least this many seconds (0 disables auto-notification).
    pub notify_after_secs: u64,
    /// Show the vertical tab & workspace sidebar on the left (`Cmd+Shift+B`).
    pub show_sidebar: bool,
    /// Editor command used when Cmd+clicking `file:line[:col]` paths
    /// (e.g. "zed", "cursor", "code"). Defaults to `$VISUAL` / `$EDITOR` / auto.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub editor: Option<String>,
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
            profile: "default".into(),
            profiles: HashMap::new(),
            use_iterm2_profiles: true,
            hotkey: None,
            background_opacity: 1.0,
            background_blur: false,
            auto_check_updates: true,
            restore_session: true,
            inactive_pane_dim: 0.22,
            notify_after_secs: 10,
            show_sidebar: false,
            editor: None,
        }
    }
}

impl Config {
    pub fn config_dir() -> PathBuf {
        if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME") {
            if !xdg.is_empty() {
                return PathBuf::from(xdg).join("kiriterm");
            }
        }
        let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
        home.join(".config").join("kiriterm")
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

    /// Persist the configuration to `~/.config/kiriterm/config.toml`.
    pub fn save(&self) -> Result<()> {
        let path = Self::config_path();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("failed to create {}", parent.display()))?;
        }
        let text = toml::to_string_pretty(self).context("failed to serialize config")?;
        std::fs::write(&path, text)
            .with_context(|| format!("failed to write {}", path.display()))?;
        Ok(())
    }

    /// Resolve a theme spec (name or `.itermcolors` path) relative to the
    /// config directory.
    pub fn resolve_theme_spec(spec: &str) -> String {
        let lower = spec.to_ascii_lowercase();
        if lower.ends_with(".itermcolors") {
            let path = Path::new(spec);
            if path.is_absolute() || path.is_file() {
                return spec.to_string();
            }
            let rel = Self::config_dir().join(path);
            if rel.is_file() {
                return rel.to_string_lossy().into_owned();
            }
        }
        spec.to_string()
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

    #[test]
    fn parses_profiles() {
        let config: Config = toml::from_str(
            r#"
            font_size = 13.0
            profile = "dev"
            [profiles.dev]
            font_size = 16.0
            theme = "iterm2-dark"
            shell = "/bin/bash"
            scrollback = 5000
            command = ["/usr/bin/vim"]
            "#,
        )
        .unwrap();
        assert_eq!(config.profile, "dev");
        let dev = &config.profiles["dev"];
        assert_eq!(dev.font_size, Some(16.0));
        assert_eq!(dev.theme.as_deref(), Some("iterm2-dark"));
        assert_eq!(dev.shell.as_deref(), Some("/bin/bash"));
        assert_eq!(dev.scrollback, Some(5000));
        assert_eq!(dev.command.as_ref().unwrap(), &vec!["/usr/bin/vim".to_string()]);
        assert_eq!(dev.line_height, None);
    }

    #[test]
    fn config_serializes_and_parses_back() {
        let mut config = Config::default();
        config.font_family = Some("Menlo".into());
        config.font_size = 15.0;
        config.cursor_blink = false;
        config.hotkey = Some("alt+space".into());
        config.profile = "dev".into();
        let mut dev = ProfileConfig::default();
        dev.font_size = Some(18.0);
        dev.shell = Some("/bin/zsh".into());
        config.profiles.insert("dev".into(), dev);
        let text = toml::to_string_pretty(&config).unwrap();
        let parsed: Config = toml::from_str(&text).unwrap();
        assert_eq!(parsed.font_family.as_deref(), Some("Menlo"));
        assert_eq!(parsed.font_size, 15.0);
        assert!(!parsed.cursor_blink);
        assert_eq!(parsed.hotkey.as_deref(), Some("alt+space"));
        assert_eq!(parsed.profile, "dev");
        assert_eq!(parsed.profiles["dev"].font_size, Some(18.0));
        assert_eq!(parsed.profiles["dev"].shell.as_deref(), Some("/bin/zsh"));
        assert_eq!(parsed.background_opacity, 1.0);
        assert!(!parsed.background_blur);
    }
}
