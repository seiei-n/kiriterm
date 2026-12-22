//! Import profiles from a local iTerm2 installation.
//!
//! Sources:
//! - `~/Library/Preferences/com.googlecode.iterm2.plist` → `New Bookmarks`
//! - `~/Library/Application Support/iTerm2/DynamicProfiles/*.json`
//! - `~/Library/Application Support/iTerm2/ColorPresets/<name>.itermcolors`
//!   (referenced by a profile's `Color Preset Name` when it has no inline colors)

use std::collections::HashMap;
use std::path::PathBuf;

use crate::theme::{ITERM_COLOR_KEYS, Rgb, Theme};

#[derive(Clone, Debug)]
pub struct ItermProfile {
    pub name: String,
    #[allow(dead_code)]
    pub guid: Option<String>,
    pub font_family: Option<String>,
    pub font_size: Option<f32>,
    pub theme: Option<Theme>,
    pub scrollback: Option<usize>,
    pub option_as_meta: Option<bool>,
    pub cursor_blink: Option<bool>,
    pub copy_on_select: Option<bool>,
    pub command: Option<Vec<String>>,
    pub working_directory: Option<String>,
    pub badge: Option<String>,
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

fn prefs_plist_path() -> Option<PathBuf> {
    home_dir().map(|h| h.join("Library/Preferences/com.googlecode.iterm2.plist"))
}

fn dynamic_profiles_dir() -> Option<PathBuf> {
    home_dir().map(|h| h.join("Library/Application Support/iTerm2/DynamicProfiles"))
}

fn color_presets_dir() -> Option<PathBuf> {
    home_dir().map(|h| h.join("Library/Application Support/iTerm2/ColorPresets"))
}

/// Load all iTerm2 profiles. Returns an empty list when iTerm2 isn't present.
pub fn load_iterm2_profiles() -> Vec<ItermProfile> {
    let mut out = Vec::new();
    if let Some(path) = prefs_plist_path() {
        if let Ok(value) = plist::Value::from_file(&path) {
            out.extend(parse_plist_profiles(&value));
        }
    }
    if let Some(dir) = dynamic_profiles_dir() {
        if let Ok(entries) = std::fs::read_dir(&dir) {
            let mut files: Vec<PathBuf> = entries
                .filter_map(|entry| entry.ok().map(|e| e.path()))
                .filter(|path| {
                    path.extension()
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
                })
                .collect();
            files.sort();
            for file in files {
                if let Ok(text) = std::fs::read_to_string(&file) {
                    out.extend(parse_dynamic_profile_json(&text));
                }
            }
        }
    }
    // Drop nameless and duplicate profiles (first wins: prefs before dynamic).
    let mut seen = std::collections::HashSet::new();
    out.retain(|profile| !profile.name.is_empty() && seen.insert(profile.name.clone()));
    out
}

#[derive(Default)]
struct RawProfile {
    name: Option<String>,
    guid: Option<String>,
    font: Option<String>,
    colors: HashMap<String, Rgb>,
    color_preset_name: Option<String>,
    scrollback: Option<usize>,
    unlimited_scrollback: bool,
    option_key_sends: Option<i64>,
    blinking_cursor: Option<bool>,
    copy_on_select: Option<bool>,
    custom_command: bool,
    command: Option<String>,
    working_directory: Option<String>,
    badge: Option<String>,
}

fn finalize(raw: RawProfile) -> Option<ItermProfile> {
    let name = raw.name?;
    if name.trim().is_empty() {
        return None;
    }
    let (font_family, font_size) = match raw.font.as_deref().and_then(resolve_iterm_font) {
        Some((family, size)) => (Some(family), size),
        None => (None, None),
    };
    let theme = if raw.colors.is_empty() {
        raw.color_preset_name
            .as_deref()
            .and_then(load_color_preset)
    } else {
        Some(Theme::from_iterm_color_map(&raw.colors, &name))
    };
    let scrollback = if raw.unlimited_scrollback {
        Some(100_000)
    } else {
        raw.scrollback.filter(|lines| *lines > 0)
    };
    let option_as_meta = raw.option_key_sends.map(|value| value != 0);
    let command = if raw.custom_command {
        raw.command
            .as_deref()
            .map(str::trim)
            .filter(|cmd| !cmd.is_empty())
            .map(build_command)
    } else {
        None
    };
    let working_directory = raw
        .working_directory
        .filter(|dir| !dir.trim().is_empty());
    let badge = raw.badge.filter(|text| !text.is_empty());
    Some(ItermProfile {
        name,
        guid: raw.guid,
        font_family,
        font_size,
        theme,
        scrollback,
        option_as_meta,
        cursor_blink: raw.blinking_cursor,
        copy_on_select: raw.copy_on_select,
        command,
        working_directory,
        badge,
    })
}

/// Parse the preferences plist (`New Bookmarks`).
pub fn parse_plist_profiles(root: &plist::Value) -> Vec<ItermProfile> {
    let Some(dict) = root.as_dictionary() else {
        return Vec::new();
    };
    let Some(bookmarks) = dict.get("New Bookmarks").and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    bookmarks
        .iter()
        .filter_map(|item| item.as_dictionary())
        .filter_map(parse_plist_profile)
        .collect()
}

fn parse_plist_profile(dict: &plist::Dictionary) -> Option<ItermProfile> {
    let get_str = |key: &str| dict.get(key).and_then(|v| v.as_string()).map(|s| s.to_string());
    let get_bool = |key: &str| dict.get(key).and_then(|v| v.as_boolean());
    let get_int = |key: &str| {
        dict.get(key).and_then(|v| {
            v.as_signed_integer()
                .or_else(|| v.as_unsigned_integer().map(|n| n as i64))
        })
    };
    let mut colors = HashMap::new();
    for key in ITERM_COLOR_KEYS {
        if let Some(color) = crate::theme::plist_color(dict, key) {
            colors.insert(key.to_string(), color);
        }
    }
    let custom_command = match dict.get("Custom Command") {
        Some(plist::Value::Boolean(b)) => *b,
        Some(plist::Value::String(s)) => s.eq_ignore_ascii_case("yes"),
        _ => false,
    };
    finalize(RawProfile {
        name: get_str("Name"),
        guid: get_str("Guid"),
        font: get_str("Normal Font"),
        colors,
        color_preset_name: get_str("Color Preset Name"),
        scrollback: get_int("Scrollback Lines").and_then(|n| usize::try_from(n).ok()),
        unlimited_scrollback: get_bool("Unlimited Scrollback").unwrap_or(false),
        option_key_sends: get_int("Option Key Sends"),
        blinking_cursor: get_bool("Blinking Cursor"),
        copy_on_select: get_bool("Copy to Pasteboard on Selection"),
        custom_command,
        command: get_str("Command"),
        working_directory: get_str("Working Directory"),
        badge: get_str("Badge Text"),
    })
}

/// Parse a DynamicProfiles JSON document (`{"Profiles": [ ... ]}`).
pub fn parse_dynamic_profile_json(text: &str) -> Vec<ItermProfile> {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(text) else {
        return Vec::new();
    };
    let Some(profiles) = value.get("Profiles").and_then(|p| p.as_array()) else {
        return Vec::new();
    };
    profiles
        .iter()
        .filter_map(|item| item.as_object())
        .filter_map(parse_json_profile)
        .collect()
}

fn parse_json_profile(map: &serde_json::Map<String, serde_json::Value>) -> Option<ItermProfile> {
    let get_str = |key: &str| map.get(key).and_then(|v| v.as_str()).map(|s| s.to_string());
    let get_bool = |key: &str| map.get(key).and_then(|v| v.as_bool());
    let get_int = |key: &str| {
        map.get(key).and_then(|v| {
            v.as_i64()
                .or_else(|| v.as_u64().map(|n| n as i64))
                .or_else(|| v.as_f64().map(|f| f as i64))
        })
    };
    let mut colors = HashMap::new();
    for key in ITERM_COLOR_KEYS {
        let Some(color) = map.get(key).and_then(|v| v.as_object()) else {
            continue;
        };
        let component = |name: &str| -> Option<f32> {
            color.get(name).and_then(|v| {
                v.as_f64()
                    .or_else(|| v.as_i64().map(|i| i as f64))
                    .map(|f| f.clamp(0.0, 1.0) as f32)
            })
        };
        if let (Some(r), Some(g), Some(b)) = (
            component("Red Component"),
            component("Green Component"),
            component("Blue Component"),
        ) {
            colors.insert(
                key.to_string(),
                Rgb::new(
                    (r * 255.0).round() as u8,
                    (g * 255.0).round() as u8,
                    (b * 255.0).round() as u8,
                ),
            );
        }
    }
    let custom_command = match map.get("Custom Command") {
        Some(serde_json::Value::Bool(b)) => *b,
        Some(serde_json::Value::String(s)) => s.eq_ignore_ascii_case("yes"),
        _ => false,
    };
    finalize(RawProfile {
        name: get_str("Name"),
        guid: get_str("Guid"),
        font: get_str("Normal Font"),
        colors,
        color_preset_name: get_str("Color Preset Name"),
        scrollback: get_int("Scrollback Lines").and_then(|n| usize::try_from(n).ok()),
        unlimited_scrollback: get_bool("Unlimited Scrollback").unwrap_or(false),
        option_key_sends: get_int("Option Key Sends"),
        blinking_cursor: get_bool("Blinking Cursor"),
        copy_on_select: get_bool("Copy to Pasteboard on Selection"),
        custom_command,
        command: get_str("Command"),
        working_directory: get_str("Working Directory"),
        badge: get_str("Badge Text"),
    })
}

/// Parse an iTerm2 font spec like `Menlo-Regular 14` into a family name
/// (resolved through CoreText) and a pixel size.
fn resolve_iterm_font(spec: &str) -> Option<(String, Option<f32>)> {
    let spec = spec.trim();
    if spec.is_empty() {
        return None;
    }
    let (ps_name, size) = match spec.rsplit_once(' ') {
        Some((name, size_str)) => match size_str.parse::<f32>() {
            Ok(size) => (name.trim(), Some(size)),
            Err(_) => (spec, None),
        },
        None => (spec, None),
    };
    let family = core_text::font::new_from_name(ps_name, 12.0)
        .ok()
        .map(|font| font.family_name())
        .filter(|family| !family.is_empty())
        .unwrap_or_else(|| ps_name.to_string());
    Some((family, size))
}

/// Turn an iTerm2 `Command` string into an argv. iTerm2's tmux control mode
/// (`tmux -CC`) isn't supported, so `-CC` is dropped to run regular tmux.
fn build_command(command: &str) -> Vec<String> {
    let mut tokens: Vec<&str> = command.split_whitespace().collect();
    if tokens.first().is_some_and(|token| token.ends_with("tmux")) {
        tokens.retain(|token| *token != "-CC");
    }
    vec!["/bin/sh".to_string(), "-c".to_string(), tokens.join(" ")]
}

fn load_color_preset(name: &str) -> Option<Theme> {
    let name = name.trim();
    if name.is_empty() || name.contains('/') || name.contains('\\') {
        return None;
    }
    let path = color_presets_dir()?.join(format!("{name}.itermcolors"));
    if !path.is_file() {
        return None;
    }
    Theme::from_itermcolors_file(&path).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn color(r: f64, g: f64, b: f64) -> plist::Value {
        let mut dict = plist::Dictionary::new();
        dict.insert("Red Component".into(), plist::Value::Real(r));
        dict.insert("Green Component".into(), plist::Value::Real(g));
        dict.insert("Blue Component".into(), plist::Value::Real(b));
        plist::Value::Dictionary(dict)
    }

    #[test]
    fn parses_plist_bookmarks() {
        let mut profile = plist::Dictionary::new();
        profile.insert("Name".into(), plist::Value::String("Dark".into()));
        profile.insert("Guid".into(), plist::Value::String("GUID-1".into()));
        profile.insert(
            "Normal Font".into(),
            plist::Value::String("Menlo-Regular 15".into()),
        );
        profile.insert("Ansi 1 Color".into(), color(1.0, 0.0, 0.0));
        profile.insert("Background Color".into(), color(0.0, 0.1, 0.2));
        profile.insert("Scrollback Lines".into(), plist::Value::Integer(5000.into()));
        profile.insert("Option Key Sends".into(), plist::Value::Integer(2.into()));
        profile.insert("Blinking Cursor".into(), plist::Value::Boolean(false));
        profile.insert(
            "Copy to Pasteboard on Selection".into(),
            plist::Value::Boolean(true),
        );
        profile.insert("Custom Command".into(), plist::Value::String("Yes".into()));
        profile.insert(
            "Command".into(),
            plist::Value::String("/opt/homebrew/bin/tmux -CC new -A -s main".into()),
        );
        profile.insert(
            "Working Directory".into(),
            plist::Value::String("/tmp".into()),
        );
        profile.insert("Badge Text".into(), plist::Value::String("dev".into()));

        let mut root = plist::Dictionary::new();
        root.insert(
            "New Bookmarks".into(),
            plist::Value::Array(vec![plist::Value::Dictionary(profile)]),
        );
        let parsed = parse_plist_profiles(&plist::Value::Dictionary(root));
        assert_eq!(parsed.len(), 1);
        let p = &parsed[0];
        assert_eq!(p.name, "Dark");
        assert_eq!(p.guid.as_deref(), Some("GUID-1"));
        assert_eq!(p.font_family.as_deref(), Some("Menlo"));
        assert_eq!(p.font_size, Some(15.0));
        assert_eq!(p.scrollback, Some(5000));
        assert_eq!(p.option_as_meta, Some(true));
        assert_eq!(p.cursor_blink, Some(false));
        assert_eq!(p.copy_on_select, Some(true));
        assert_eq!(p.working_directory.as_deref(), Some("/tmp"));
        assert_eq!(p.badge.as_deref(), Some("dev"));
        let command = p.command.as_ref().unwrap();
        assert_eq!(command[0], "/bin/sh");
        assert_eq!(command[1], "-c");
        assert_eq!(command[2], "/opt/homebrew/bin/tmux new -A -s main");
        let theme = p.theme.as_ref().unwrap();
        assert_eq!(theme.background, Rgb::new(0, 26, 51));
        assert_eq!(theme.ansi[1], Rgb::new(255, 0, 0));
    }

    #[test]
    fn parses_dynamic_profile_json() {
        let json = r#"{
          "Profiles": [
            {
              "Name": "Work",
              "Normal Font": "Menlo-Regular 14",
              "Background Color": {"Red Component": 0.5, "Green Component": 0.25, "Blue Component": 0.0},
              "Scrollback Lines": 2000,
              "Option Key Sends": 0,
              "Custom Command": "No",
              "Working Directory": "/tmp"
            }
          ]
        }"#;
        let parsed = parse_dynamic_profile_json(json);
        assert_eq!(parsed.len(), 1);
        let p = &parsed[0];
        assert_eq!(p.name, "Work");
        assert_eq!(p.font_family.as_deref(), Some("Menlo"));
        assert_eq!(p.font_size, Some(14.0));
        assert_eq!(p.option_as_meta, Some(false));
        assert!(p.command.is_none());
        assert_eq!(p.theme.as_ref().unwrap().background, Rgb::new(128, 64, 0));
    }
}
