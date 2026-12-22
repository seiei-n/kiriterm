//! Global hotkey parsing (iTerm2-style "hotkey window" toggle).
//!
//! Examples: `alt+space`, `cmd+alt+g`, `ctrl+shift+f12`.

use global_hotkey::hotkey::{Code, HotKey, Modifiers};

/// Parse a hotkey description such as `"cmd+alt+g"` or `"alt+space"`.
pub fn parse_hotkey(spec: &str) -> Option<HotKey> {
    let mut mods = Modifiers::empty();
    let mut key: Option<Code> = None;
    for part in spec
        .split('+')
        .map(|part| part.trim().to_ascii_lowercase())
        .filter(|part| !part.is_empty())
    {
        match part.as_str() {
            "cmd" | "command" | "super" | "meta" => mods |= Modifiers::META,
            "alt" | "option" | "opt" => mods |= Modifiers::ALT,
            "ctrl" | "control" => mods |= Modifiers::CONTROL,
            "shift" => mods |= Modifiers::SHIFT,
            other => {
                if key.is_some() {
                    return None;
                }
                key = Some(parse_key(other)?);
            }
        }
    }
    let key = key?;
    Some(HotKey::new((!mods.is_empty()).then_some(mods), key))
}

fn parse_key(name: &str) -> Option<Code> {
    let code = match name {
        "space" => Code::Space,
        "enter" | "return" => Code::Enter,
        "tab" => Code::Tab,
        "escape" | "esc" => Code::Escape,
        "backspace" => Code::Backspace,
        "delete" => Code::Delete,
        "backquote" | "`" => Code::Backquote,
        "minus" | "-" => Code::Minus,
        "equal" | "=" => Code::Equal,
        "bracketleft" | "[" => Code::BracketLeft,
        "bracketright" | "]" => Code::BracketRight,
        "backslash" | "\\" => Code::Backslash,
        "semicolon" | ";" => Code::Semicolon,
        "quote" | "'" => Code::Quote,
        "comma" | "," => Code::Comma,
        "period" | "." => Code::Period,
        "slash" | "/" => Code::Slash,
        "up" | "arrowup" => Code::ArrowUp,
        "down" | "arrowdown" => Code::ArrowDown,
        "left" | "arrowleft" => Code::ArrowLeft,
        "right" | "arrowright" => Code::ArrowRight,
        "f1" => Code::F1,
        "f2" => Code::F2,
        "f3" => Code::F3,
        "f4" => Code::F4,
        "f5" => Code::F5,
        "f6" => Code::F6,
        "f7" => Code::F7,
        "f8" => Code::F8,
        "f9" => Code::F9,
        "f10" => Code::F10,
        "f11" => Code::F11,
        "f12" => Code::F12,
        single if single.len() == 1 => {
            let ch = single.chars().next()?;
            match ch {
                'a'..='z' => match ch {
                    'a' => Code::KeyA,
                    'b' => Code::KeyB,
                    'c' => Code::KeyC,
                    'd' => Code::KeyD,
                    'e' => Code::KeyE,
                    'f' => Code::KeyF,
                    'g' => Code::KeyG,
                    'h' => Code::KeyH,
                    'i' => Code::KeyI,
                    'j' => Code::KeyJ,
                    'k' => Code::KeyK,
                    'l' => Code::KeyL,
                    'm' => Code::KeyM,
                    'n' => Code::KeyN,
                    'o' => Code::KeyO,
                    'p' => Code::KeyP,
                    'q' => Code::KeyQ,
                    'r' => Code::KeyR,
                    's' => Code::KeyS,
                    't' => Code::KeyT,
                    'u' => Code::KeyU,
                    'v' => Code::KeyV,
                    'w' => Code::KeyW,
                    'x' => Code::KeyX,
                    'y' => Code::KeyY,
                    _ => Code::KeyZ,
                },
                '0'..='9' => match ch {
                    '0' => Code::Digit0,
                    '1' => Code::Digit1,
                    '2' => Code::Digit2,
                    '3' => Code::Digit3,
                    '4' => Code::Digit4,
                    '5' => Code::Digit5,
                    '6' => Code::Digit6,
                    '7' => Code::Digit7,
                    '8' => Code::Digit8,
                    _ => Code::Digit9,
                },
                _ => return None,
            }
        }
        _ => return None,
    };
    Some(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_common_hotkeys() {
        let hk = parse_hotkey("alt+space").expect("alt+space");
        assert_eq!(hk.key, Code::Space);
        assert_eq!(hk.mods, Modifiers::ALT);

        let hk = parse_hotkey("Cmd+Alt+G").expect("cmd+alt+g");
        assert_eq!(hk.key, Code::KeyG);
        assert_eq!(hk.mods, Modifiers::META | Modifiers::ALT);

        let hk = parse_hotkey("ctrl+shift+f12").expect("ctrl+shift+f12");
        assert_eq!(hk.key, Code::F12);
        assert_eq!(hk.mods, Modifiers::CONTROL | Modifiers::SHIFT);

        let hk = parse_hotkey("cmd+`").expect("cmd+backquote");
        assert_eq!(hk.key, Code::Backquote);

        assert!(parse_hotkey("").is_none());
        assert!(parse_hotkey("cmd+alt").is_none());
        assert!(parse_hotkey("cmd+a+b").is_none());
        assert!(parse_hotkey("cmd+unknownkey").is_none());
    }
}
