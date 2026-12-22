//! Profile resolution, font fallback detection, and settings choice builders.

use std::path::PathBuf;

use gpui::{FontFallbacks, SharedString};

use crate::config::{Config, ProfileConfig};
use crate::theme::Theme;
use super::CliOptions;

/// Resolved profile: everything needed to spawn and render a pane.
#[derive(Clone)]
pub(super) struct Profile {
    pub(super) name: String,
    pub(super) font_family: SharedString,
    pub(super) fallbacks: FontFallbacks,
    pub(super) font_size: f32,
    pub(super) line_height: f32,
    pub(super) theme: Theme,
    pub(super) option_as_meta: bool,
    pub(super) scrollback: usize,
    pub(super) shell: Option<String>,
    pub(super) cursor_blink: bool,
    pub(super) copy_on_select: bool,
    pub(super) default_directory: Option<PathBuf>,
    pub(super) padding: f32,
    pub(super) command: Option<Vec<String>>,
    pub(super) badge: Option<String>,
}

pub(super) fn load_theme_spec(spec: Option<&str>, profile_name: &str) -> Theme {
    match spec {
        Some(spec) => {
            let resolved = Config::resolve_theme_spec(spec);
            match Theme::load(&resolved) {
                Ok(theme) => theme,
                Err(err) => {
                    eprintln!(
                        "kiriterm: profile '{profile_name}': {err:#}; using the default theme"
                    );
                    Theme::default_dark()
                }
            }
        }
        None => Theme::default_dark(),
    }
}

/// Merge the top-level config, CLI overrides, `[profiles.*]` sections and
/// iTerm2 profiles into concrete profiles. Returns the profiles (default
/// first) and the default profile name.
pub(super) fn build_profiles(
    config: &Config,
    cli: &CliOptions,
    available_fonts: &[String],
) -> (Vec<Profile>, String) {
    let mut names: Vec<String> = vec!["default".into()];
    let mut extra: Vec<String> = config
        .profiles
        .keys()
        .filter(|name| name.as_str() != "default")
        .cloned()
        .collect();
    extra.sort();
    names.extend(extra);

    let mut profiles = Vec::new();
    for name in names {
        let pc: ProfileConfig = config.profiles.get(&name).cloned().unwrap_or_default();
        let font_family_str = if let Some(family) = &cli.font_family {
            family.clone()
        } else {
            pc.font_family
                .clone()
                .or_else(|| config.font_family.clone())
                .unwrap_or_else(|| "Menlo".into())
        };
        let font_family: SharedString = font_family_str.clone().into();
        let fallback_extra = pc
            .font_fallbacks
            .clone()
            .unwrap_or_else(|| config.font_fallbacks.clone());
        let fallbacks = FontFallbacks::from_fonts(detect_fallbacks(
            available_fonts,
            &font_family_str,
            &fallback_extra,
        ));
        let theme_spec = if cli.theme.is_some() {
            cli.theme.clone()
        } else {
            pc.theme.clone().or_else(|| config.theme.clone())
        };
        let theme = load_theme_spec(theme_spec.as_deref(), &name);
        let font_size = cli
            .font_size
            .unwrap_or_else(|| pc.font_size.unwrap_or(config.font_size));
        let default_directory = pc
            .default_directory
            .clone()
            .or_else(|| config.default_directory.clone())
            .map(|d| expand_tilde(&d))
            .filter(|d| d.is_dir());
        profiles.push(Profile {
            name: name.clone(),
            font_family,
            fallbacks,
            font_size,
            line_height: pc.line_height.unwrap_or(config.line_height),
            theme,
            option_as_meta: pc.option_as_meta.unwrap_or(config.option_as_meta),
            scrollback: pc.scrollback.unwrap_or(config.scrollback),
            shell: pc.shell.clone().or_else(|| config.shell.clone()),
            cursor_blink: pc.cursor_blink.unwrap_or(config.cursor_blink),
            copy_on_select: pc.copy_on_select.unwrap_or(config.copy_on_select),
            default_directory,
            padding: pc.padding.unwrap_or(config.padding),
            command: pc.command.clone(),
            badge: None,
        });
    }

    if config.use_iterm2_profiles {
        for ip in crate::iterm_profiles::load_iterm2_profiles() {
            if profiles.iter().any(|p| p.name == ip.name) {
                continue;
            }
            let font_family_str = if let Some(family) = &cli.font_family {
                family.clone()
            } else {
                ip.font_family
                    .clone()
                    .filter(|family| available_fonts.iter().any(|f| f == family))
                    .or_else(|| config.font_family.clone())
                    .unwrap_or_else(|| "Menlo".into())
            };
            let font_family: SharedString = font_family_str.clone().into();
            let fallbacks = FontFallbacks::from_fonts(detect_fallbacks(
                available_fonts,
                &font_family_str,
                &config.font_fallbacks,
            ));
            let theme = if cli.theme.is_some() {
                load_theme_spec(cli.theme.as_deref(), &ip.name)
            } else {
                ip.theme
                    .clone()
                    .unwrap_or_else(|| load_theme_spec(config.theme.as_deref(), &ip.name))
            };
            let font_size = cli
                .font_size
                .unwrap_or_else(|| ip.font_size.unwrap_or(config.font_size));
            let default_directory = ip
                .working_directory
                .clone()
                .map(|d| expand_tilde(&d))
                .filter(|d| d.is_dir())
                .or_else(|| {
                    config
                        .default_directory
                        .as_ref()
                        .map(|d| expand_tilde(d))
                        .filter(|d| d.is_dir())
                });
            profiles.push(Profile {
                name: ip.name.clone(),
                font_family,
                fallbacks,
                font_size,
                line_height: config.line_height,
                theme,
                option_as_meta: ip.option_as_meta.unwrap_or(config.option_as_meta),
                scrollback: ip.scrollback.unwrap_or(config.scrollback),
                shell: config.shell.clone(),
                cursor_blink: ip.cursor_blink.unwrap_or(config.cursor_blink),
                copy_on_select: ip.copy_on_select.unwrap_or(config.copy_on_select),
                default_directory,
                padding: config.padding,
                command: ip.command.clone(),
                badge: ip.badge.clone(),
            });
        }
    }

    let default_profile = cli
        .profile
        .clone()
        .filter(|name| profiles.iter().any(|p| &p.name == name))
        .or_else(|| {
            profiles
                .iter()
                .any(|p| p.name == config.profile)
                .then(|| config.profile.clone())
        })
        .unwrap_or_else(|| "default".into());
    (profiles, default_profile)
}

pub(super) fn build_font_choices(available: &[String], current: Option<&str>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let preferred = [
        "Menlo",
        "SF Mono",
        "Monaco",
        "FiraCode Nerd Font Mono",
        "FiraCode Nerd Font",
        "JetBrainsMono Nerd Font Mono",
        "JetBrainsMono Nerd Font",
        "MesloLGS NF",
        "Hack Nerd Font Mono",
        "Hack Nerd Font",
        "Cascadia Code",
        "Source Code Pro",
    ];
    for name in preferred {
        if available.iter().any(|f| f == name) && !out.iter().any(|f| f == name) {
            out.push(name.to_string());
        }
    }
    let mut nerd: Vec<String> = available
        .iter()
        .filter(|f| f.to_lowercase().contains("nerd font"))
        .cloned()
        .collect();
    nerd.sort();
    for name in nerd {
        if !out.contains(&name) {
            out.push(name);
        }
    }
    if let Some(current) = current {
        if !out.iter().any(|f| f == current) {
            out.insert(0, current.to_string());
        }
    }
    if out.is_empty() {
        out.push("Menlo".into());
    }
    out
}

pub(super) fn build_theme_choices(current: Option<&str>) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = vec![(
        "iterm2-dark".to_string(),
        "iterm2-dark".to_string(),
    )];
    let mut dirs = vec![Config::config_dir()];
    if let Some(home) = std::env::var_os("HOME") {
        dirs.push(
            PathBuf::from(home).join("Library/Application Support/iTerm2/ColorPresets"),
        );
    }
    for dir in dirs {
        if let Ok(entries) = std::fs::read_dir(&dir) {
            let mut files: Vec<PathBuf> = entries
                .filter_map(|entry| entry.ok().map(|e| e.path()))
                .filter(|path| {
                    path.extension()
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("itermcolors"))
                })
                .collect();
            files.sort();
            for file in files {
                let display = file
                    .file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "theme".into());
                let spec = file.to_string_lossy().into_owned();
                if !out.iter().any(|(_, s)| s == &spec) {
                    out.push((display, spec));
                }
            }
        }
    }
    if let Some(current) = current {
        if !out.iter().any(|(_, spec)| spec == current) {
            out.push((current.to_string(), current.to_string()));
        }
    }
    out
}

pub(super) fn build_hotkey_choices(current: Option<&str>) -> Vec<Option<String>> {
    let mut out: Vec<Option<String>> = vec![
        None,
        Some("alt+space".into()),
        Some("cmd+alt+g".into()),
        Some("ctrl+space".into()),
        Some("cmd+shift+space".into()),
    ];
    if let Some(current) = current {
        if !out.iter().any(|choice| choice.as_deref() == Some(current)) {
            out.push(Some(current.to_string()));
        }
    }
    out
}

/// Build the fallback font list: installed Nerd Fonts (Mono variants first,
/// so icons stay single-cell), then user-configured families, then symbol,
/// emoji and CJK system fonts.
pub(super) fn detect_fallbacks(available: &[String], primary: &str, extra: &[String]) -> Vec<String> {
    let mut nerd: Vec<String> = available
        .iter()
        .filter(|name| name.to_lowercase().contains("nerd font"))
        .cloned()
        .collect();
    nerd.sort_by_key(|name| {
        let lower = name.to_lowercase();
        if lower.contains("mono") {
            0
        } else if lower.contains("symbols") {
            2
        } else {
            1
        }
    });
    let mut out: Vec<String> = Vec::new();
    let system = [
        "Apple Symbols",
        "Apple Color Emoji",
        "Hiragino Sans",
        "Hiragino Kaku Gothic ProN",
        "PingFang SC",
    ];
    for name in nerd
        .into_iter()
        .chain(extra.iter().cloned())
        .chain(system.iter().map(|s| s.to_string()))
    {
        if name != primary && !out.contains(&name) {
            out.push(name);
        }
    }
    out
}

pub(super) fn expand_tilde(path: &str) -> PathBuf {
    if let Some(rest) = path.strip_prefix("~/") {
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home).join(rest);
        }
    }
    PathBuf::from(path)
}
