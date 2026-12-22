//! Keyboard encoding: GPUI keystrokes → terminal input bytes.
//!
//! Implements xterm sequences, application cursor/keypad modes, the Kitty
//! keyboard protocol (CSI u), and iTerm2's default key mappings (Option as
//! Meta, Cmd+Left/Right = Ctrl-A/E, Cmd+Delete = Ctrl-U, Option+Left/Right =
//! Esc b/f, Option+Delete = Ctrl-W).

use gpui::Keystroke;
use rio_vt::ansi::KeyboardModes;
use rio_vt::crosswords::Mode;

#[derive(Clone, Copy, Debug)]
pub struct InputOptions {
    pub option_as_meta: bool,
}

impl Default for InputOptions {
    fn default() -> Self {
        Self { option_as_meta: true }
    }
}

fn ctrl_char(c: char) -> Option<u8> {
    let lower = c.to_ascii_lowercase();
    match lower {
        'a'..='z' => Some(lower as u8 - b'a' + 1),
        '@' | ' ' | '2' => Some(0),
        '[' | '3' => Some(0x1b),
        '\\' | '4' => Some(0x1c),
        ']' | '5' => Some(0x1d),
        '^' | '6' | '~' => Some(0x1e),
        '_' | '7' | '/' => Some(0x1f),
        '8' | '?' => Some(0x7f),
        _ => None,
    }
}

fn csi_modifier(modifiers: &gpui::Modifiers) -> u8 {
    let mut m = 1;
    if modifiers.shift {
        m += 1;
    }
    if modifiers.alt {
        m += 2;
    }
    if modifiers.control {
        m += 4;
    }
    if modifiers.platform {
        m += 8;
    }
    m
}

fn has_csi_modifier(modifiers: &gpui::Modifiers) -> bool {
    modifiers.shift || modifiers.alt || modifiers.control || modifiers.platform
}

fn cursor_key(final_byte: char, mode: Mode, modifiers: &gpui::Modifiers) -> Vec<u8> {
    if has_csi_modifier(modifiers) {
        format!("\x1b[1;{}{}", csi_modifier(modifiers), final_byte).into_bytes()
    } else if mode.contains(Mode::APP_CURSOR) {
        format!("\x1bO{final_byte}").into_bytes()
    } else {
        format!("\x1b[{final_byte}").into_bytes()
    }
}

fn tilde_key(number: u8, mode: Mode, modifiers: &gpui::Modifiers, app_cursor: Option<char>) -> Vec<u8> {
    if !has_csi_modifier(modifiers) {
        if let Some(letter) = app_cursor.filter(|_| mode.contains(Mode::APP_CURSOR)) {
            return format!("\x1bO{letter}").into_bytes();
        }
        return format!("\x1b[{number}~").into_bytes();
    }
    format!("\x1b[{number};{}~", csi_modifier(modifiers)).into_bytes()
}

fn function_key(letter: Option<char>, number: Option<u8>, modifiers: &gpui::Modifiers) -> Vec<u8> {
    let m = csi_modifier(modifiers);
    if has_csi_modifier(modifiers) {
        if let Some(letter) = letter {
            return format!("\x1b[1;{m}{letter}").into_bytes();
        }
        if let Some(number) = number {
            return format!("\x1b[{number};{m}~").into_bytes();
        }
    }
    if let Some(letter) = letter {
        format!("\x1bOP{letter}").into_bytes()
    } else if let Some(number) = number {
        format!("\x1b[{number}~").into_bytes()
    } else {
        Vec::new()
    }
}

/// Convert a GPUI keystroke into bytes to write to the PTY.
pub fn keystroke_to_bytes(
    keystroke: &Keystroke,
    is_held: bool,
    mode: Mode,
    keyboard_mode: KeyboardModes,
    options: InputOptions,
) -> Vec<u8> {
    let key = keystroke.key.as_str();
    let modifiers = &keystroke.modifiers;

    // Kitty keyboard protocol.
    if mode.intersects(Mode::KITTY_KEYBOARD_PROTOCOL) && !keyboard_mode.is_empty() {
        let event = keyboard_mode
            .contains(KeyboardModes::REPORT_EVENT_TYPES)
            .then_some(if is_held { 2u8 } else { 1u8 });
        APP_CURSOR_MODE.with(|m| m.set(mode.contains(Mode::APP_CURSOR)));
        if let Some(bytes) = kitty_encode(keystroke, event, keyboard_mode) {
            return bytes;
        }
    }

    // iTerm2 default key mappings (checked before generic modifier handling).
    if modifiers.platform && !modifiers.control && !modifiers.alt && !modifiers.shift {
        match key {
            "left" => return vec![0x01],  // Ctrl-A: beginning of line
            "right" => return vec![0x05], // Ctrl-E: end of line
            "backspace" => return vec![0x15], // Ctrl-U: kill to line start
            _ => {}
        }
    }
    if modifiers.alt && !modifiers.platform && !modifiers.control && options.option_as_meta {
        match key {
            "left" => return b"\x1bb".to_vec(),
            "right" => return b"\x1bf".to_vec(),
            "backspace" => return vec![0x17], // Ctrl-W: delete word backward
            "delete" => return b"\x1bd".to_vec(),
            _ => {}
        }
    }

    // Enter / Return.
    if key == "enter" || key == "return" {
        if modifiers.shift && !modifiers.platform {
            // Shift+Enter inserts a newline in TUIs (Claude Code, etc.).
            return b"\x1b\r".to_vec();
        }
        if modifiers.platform {
            return Vec::new();
        }
        if modifiers.alt && options.option_as_meta && !modifiers.control {
            return b"\x1b\r".to_vec();
        }
        if modifiers.control && !modifiers.alt {
            return vec![b'\n'];
        }
        return vec![b'\r'];
    }

    // Escape.
    if key == "escape" {
        return vec![0x1b];
    }

    // Tab.
    if key == "tab" {
        if modifiers.shift {
            return b"\x1b[Z".to_vec();
        }
        if modifiers.alt && options.option_as_meta {
            return b"\x1b\t".to_vec();
        }
        return vec![b'\t'];
    }

    // Backspace.
    if key == "backspace" {
        if modifiers.control && !modifiers.alt {
            return vec![0x08];
        }
        if modifiers.alt && options.option_as_meta {
            return b"\x1b\x7f".to_vec();
        }
        return vec![0x7f];
    }

    // Control combinations: Ctrl+<letter> and friends.
    if modifiers.control && !modifiers.platform {
        let ch = if key == "space" {
            Some(' ')
        } else if key.chars().count() == 1 {
            key.chars().next()
        } else {
            keystroke.key_char.as_deref().and_then(|s| {
                let mut it = s.chars();
                match (it.next(), it.next()) {
                    (Some(c), None) => Some(c),
                    _ => None,
                }
            })
        };
        if let Some(c) = ch {
            if let Some(ctrl) = ctrl_char(c) {
                if modifiers.alt && options.option_as_meta {
                    return vec![0x1b, ctrl];
                }
                return vec![ctrl];
            }
        }
    }

    // Arrows / navigation with modifiers and special keys.
    match key {
        "up" => return cursor_key('A', mode, modifiers),
        "down" => return cursor_key('B', mode, modifiers),
        "right" => return cursor_key('C', mode, modifiers),
        "left" => return cursor_key('D', mode, modifiers),
        "home" => return cursor_key('H', mode, modifiers),
        "end" => return cursor_key('F', mode, modifiers),
        "pageup" => return tilde_key(5, mode, modifiers, None),
        "pagedown" => return tilde_key(6, mode, modifiers, None),
        "insert" => return tilde_key(2, mode, modifiers, None),
        "delete" => return tilde_key(3, mode, modifiers, None),
        "f1" => return function_key(Some('P'), None, modifiers),
        "f2" => return function_key(Some('Q'), None, modifiers),
        "f3" => return function_key(Some('R'), None, modifiers),
        "f4" => return function_key(Some('S'), None, modifiers),
        "f5" => return function_key(None, Some(15), modifiers),
        "f6" => return function_key(None, Some(17), modifiers),
        "f7" => return function_key(None, Some(18), modifiers),
        "f8" => return function_key(None, Some(19), modifiers),
        "f9" => return function_key(None, Some(20), modifiers),
        "f10" => return function_key(None, Some(21), modifiers),
        "f11" => return function_key(None, Some(23), modifiers),
        "f12" => return function_key(None, Some(24), modifiers),
        "f13" => return function_key(None, Some(25), modifiers),
        "f14" => return function_key(None, Some(26), modifiers),
        "f15" => return function_key(None, Some(28), modifiers),
        "f16" => return function_key(None, Some(29), modifiers),
        "f17" => return function_key(None, Some(31), modifiers),
        "f18" => return function_key(None, Some(32), modifiers),
        "f19" => return function_key(None, Some(33), modifiers),
        "f20" => return function_key(None, Some(34), modifiers),
        "kp0" => return numpad('0', 'p', mode, modifiers),
        "kp1" => return numpad('1', 'q', mode, modifiers),
        "kp2" => return numpad('2', 'r', mode, modifiers),
        "kp3" => return numpad('3', 's', mode, modifiers),
        "kp4" => return numpad('4', 't', mode, modifiers),
        "kp5" => return numpad('5', 'u', mode, modifiers),
        "kp6" => return numpad('6', 'v', mode, modifiers),
        "kp7" => return numpad('7', 'w', mode, modifiers),
        "kp8" => return numpad('8', 'x', mode, modifiers),
        "kp9" => return numpad('9', 'y', mode, modifiers),
        "kpadd" => return numpad('+', 'k', mode, modifiers),
        "kpsubtract" => return numpad('-', 'm', mode, modifiers),
        "kpmultiply" => return numpad('*', 'j', mode, modifiers),
        "kpdivide" => return numpad('/', 'o', mode, modifiers),
        "kpdecimal" => return numpad('.', 'n', mode, modifiers),
        "kpenter" => return numpad('\r', 'M', mode, modifiers),
        _ => {}
    }

    if modifiers.platform {
        // Unhandled Cmd shortcuts are swallowed, not sent as text.
        return Vec::new();
    }

    // Alt/Option as Meta: ESC prefix + base key.
    if modifiers.alt && options.option_as_meta {
        let base = if key.chars().count() == 1 {
            let c = key.chars().next().unwrap();
            if modifiers.shift { c.to_ascii_uppercase() } else { c }
        } else if key == "space" {
            ' '
        } else {
            return Vec::new();
        };
        let mut out = vec![0x1b];
        let mut buf = [0u8; 4];
        out.extend_from_slice(base.encode_utf8(&mut buf).as_bytes());
        return out;
    }

    // Plain text: prefer the platform-provided character (handles Shift,
    // dead keys and Option-composed characters). An explicitly empty
    // key_char means a dead key / IME is composing; send nothing.
    if let Some(ch) = keystroke.key_char.as_deref() {
        if ch.is_empty() {
            return Vec::new();
        }
        if !ch.chars().any(|c| c.is_control()) {
            return ch.as_bytes().to_vec();
        }
    }
    if key == "space" {
        return vec![b' '];
    }
    if key.chars().count() == 1 {
        let c = key.chars().next().unwrap();
        let c = if modifiers.shift { c.to_ascii_uppercase() } else { c };
        let mut buf = [0u8; 4];
        return c.encode_utf8(&mut buf).as_bytes().to_vec();
    }
    Vec::new()
}

fn numpad(normal: char, app: char, mode: Mode, modifiers: &gpui::Modifiers) -> Vec<u8> {
    if has_csi_modifier(modifiers) {
        return Vec::new();
    }
    if mode.contains(Mode::APP_KEYPAD) {
        format!("\x1bO{app}").into_bytes()
    } else {
        let mut buf = [0u8; 4];
        normal.encode_utf8(&mut buf).as_bytes().to_vec()
    }
}

// =========================================================================
// Kitty keyboard protocol (CSI u)
// =========================================================================

fn kitty_modifier_mask(modifiers: &gpui::Modifiers) -> u8 {
    let mut m = 0;
    if modifiers.shift {
        m |= 1;
    }
    if modifiers.alt {
        m |= 2;
    }
    if modifiers.control {
        m |= 4;
    }
    if modifiers.platform {
        m |= 8;
    }
    m
}

fn modifier_param(mask: u8, event: Option<u8>) -> String {
    let m = mask + 1;
    match event {
        Some(ev) => format!("{m}:{ev}"),
        None => m.to_string(),
    }
}

fn kitty_csi_u(
    code: &str,
    mask: u8,
    event: Option<u8>,
    associated_text: Option<&str>,
) -> Vec<u8> {
    let mut out = format!("\x1b[{code}");
    if mask != 0 || event.is_some() || associated_text.is_some() {
        out.push(';');
        out.push_str(&modifier_param(mask, event));
        if let Some(text) = associated_text {
            out.push(';');
            out.push_str(text);
        }
    }
    out.push('u');
    out.into_bytes()
}

/// Encode a keystroke with the Kitty keyboard protocol.
///
/// Returns `None` when the legacy encoder should handle the key (plain text
/// keys and, under the disambiguate-only flag, Enter/Tab/Backspace keep
/// their legacy bytes per the Kitty specification).
///
/// `event` is `Some(1)` for press, `Some(2)` for repeat and `Some(3)` for
/// release (release is only sent when REPORT_EVENT_TYPES is enabled).
fn kitty_encode(
    keystroke: &Keystroke,
    event: Option<u8>,
    keyboard_mode: KeyboardModes,
) -> Option<Vec<u8>> {
    let key = keystroke.key.as_str();
    let modifiers = &keystroke.modifiers;
    let mask = kitty_modifier_mask(modifiers);
    let report_all = keyboard_mode.contains(KeyboardModes::REPORT_ALL_KEYS_AS_ESC);
    let disambiguate = keyboard_mode.contains(KeyboardModes::DISAMBIGUATE_ESC_CODES) || report_all;
    if !disambiguate {
        return None;
    }
    let report_alt = keyboard_mode.contains(KeyboardModes::REPORT_ALTERNATE_KEYS);
    let report_text = keyboard_mode.contains(KeyboardModes::REPORT_ASSOCIATED_TEXT);

    // Functional keys always use the canonical CSI / SS3 encodings from the
    // "Functional key definitions" table.
    let cursor_final = match key {
        "up" => Some('A'),
        "down" => Some('B'),
        "right" => Some('C'),
        "left" => Some('D'),
        "home" => Some('H'),
        "end" => Some('F'),
        _ => None,
    };
    if let Some(final_byte) = cursor_final {
        if mask == 0 && event.is_none() {
            return Some(if keyboard_mode_has_app_cursor(keystroke) {
                format!("\x1bO{final_byte}").into_bytes()
            } else {
                format!("\x1b[{final_byte}").into_bytes()
            });
        }
        return Some(format!("\x1b[1;{}{final_byte}", modifier_param(mask, event)).into_bytes());
    }
    let tilde_number = match key {
        "insert" => Some(2),
        "delete" => Some(3),
        "pageup" => Some(5),
        "pagedown" => Some(6),
        "f5" => Some(15),
        "f6" => Some(17),
        "f7" => Some(18),
        "f8" => Some(19),
        "f9" => Some(20),
        "f10" => Some(21),
        "f11" => Some(23),
        "f12" => Some(24),
        "f13" => Some(25),
        "f14" => Some(26),
        "f15" => Some(28),
        "f16" => Some(29),
        "f17" => Some(31),
        "f18" => Some(32),
        "f19" => Some(33),
        "f20" => Some(34),
        "f21" => Some(42),
        "f22" => Some(43),
        "f23" => Some(44),
        "f24" => Some(45),
        _ => None,
    };
    if let Some(number) = tilde_number {
        if mask == 0 && event.is_none() {
            return Some(format!("\x1b[{number}~").into_bytes());
        }
        return Some(format!("\x1b[{number};{}~", modifier_param(mask, event)).into_bytes());
    }
    let ss3_letter = match key {
        "f1" => Some('P'),
        "f2" => Some('Q'),
        "f3" => Some('R'),
        "f4" => Some('S'),
        _ => None,
    };
    if let Some(letter) = ss3_letter {
        if mask == 0 && event.is_none() {
            return Some(format!("\x1bO{letter}").into_bytes());
        }
        return Some(format!("\x1b[1;{}{letter}", modifier_param(mask, event)).into_bytes());
    }
    let keypad_code = match key {
        "kp0" => Some(57399),
        "kp1" => Some(57400),
        "kp2" => Some(57401),
        "kp3" => Some(57402),
        "kp4" => Some(57403),
        "kp5" => Some(57404),
        "kp6" => Some(57405),
        "kp7" => Some(57406),
        "kp8" => Some(57407),
        "kp9" => Some(57408),
        "kpdecimal" => Some(57409),
        "kpdivide" => Some(57410),
        "kpmultiply" => Some(57411),
        "kpsubtract" => Some(57412),
        "kpadd" => Some(57413),
        "kpenter" => Some(57414),
        _ => None,
    };
    if let Some(code) = keypad_code {
        return Some(kitty_csi_u(&code.to_string(), mask, event, None));
    }

    // Escape / Enter / Tab / Backspace.
    if key == "escape" {
        return Some(kitty_csi_u("27", mask, event, None));
    }
    if matches!(key, "enter" | "return" | "tab" | "backspace") {
        if !report_all {
            // Disambiguate-only: these keep their legacy bytes.
            return None;
        }
        let code = match key {
            "enter" | "return" => "13",
            "tab" => "9",
            _ => "127",
        };
        return Some(kitty_csi_u(code, mask, event, None));
    }

    // Printable keys.
    let code_point: Option<u32> = if key == "space" {
        Some(32)
    } else if key.chars().count() == 1 {
        let c = key.chars().next().unwrap();
        if c.is_ascii_uppercase() {
            Some(c.to_ascii_lowercase() as u32)
        } else {
            Some(c as u32)
        }
    } else {
        keystroke
            .key_char
            .as_deref()
            .and_then(|s| s.chars().next())
            .map(|c| c as u32)
    };
    let Some(code) = code_point else {
        return None;
    };

    // Plain text keys stay text under the disambiguate-only flag.
    let text_producing = !modifiers.control && !modifiers.alt && !modifiers.platform;
    if text_producing && !report_all {
        return None;
    }
    if key == "space" && mask == 0 && !report_all {
        return None;
    }

    let shifted = report_alt
        .then(|| {
            if modifiers.shift {
                keystroke
                    .key_char
                    .as_deref()
                    .filter(|s| s.chars().count() == 1)
                    .map(|s| s.chars().next().unwrap() as u32)
                    .filter(|shifted| *shifted != code)
            } else {
                None
            }
        })
        .flatten();
    let code_field = match shifted {
        Some(shifted) => format!("{code}:{shifted}"),
        None => code.to_string(),
    };
    let associated_text: Option<String> = report_text
        .then(|| {
            keystroke.key_char.as_deref().map(|text| {
                text.chars()
                    .map(|c| (c as u32).to_string())
                    .collect::<Vec<_>>()
                    .join(":")
            })
        })
        .flatten()
        .filter(|s| !s.is_empty());
    Some(kitty_csi_u(&code_field, mask, event, associated_text.as_deref()))
}

// The Kitty encoder needs to know whether cursor keys are in application
// mode; it is passed via a thread-local set right before encoding. Keeping
// the signature simple avoids threading `Mode` through every helper.
thread_local! {
    static APP_CURSOR_MODE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn keyboard_mode_has_app_cursor(_keystroke: &Keystroke) -> bool {
    APP_CURSOR_MODE.with(|m| m.get())
}

/// Encode a key-release event. Only produces output when the Kitty keyboard
/// protocol's REPORT_EVENT_TYPES flag is active.
pub fn key_up_to_bytes(
    keystroke: &Keystroke,
    mode: Mode,
    keyboard_mode: KeyboardModes,
) -> Option<Vec<u8>> {
    if !mode.intersects(Mode::KITTY_KEYBOARD_PROTOCOL)
        || !keyboard_mode.contains(KeyboardModes::REPORT_EVENT_TYPES)
    {
        return None;
    }
    APP_CURSOR_MODE.with(|m| m.set(mode.contains(Mode::APP_CURSOR)));
    let bytes = kitty_encode(keystroke, Some(3), keyboard_mode);
    bytes.filter(|b| !b.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::Modifiers;

    fn ks(key: &str, key_char: Option<&str>, modifiers: Modifiers) -> Keystroke {
        Keystroke {
            modifiers,
            key: key.into(),
            key_char: key_char.map(|s| s.into()),
        }
    }

    fn plain() -> Modifiers {
        Modifiers::default()
    }

    fn bytes(ks: &Keystroke, mode: Mode, kb: KeyboardModes, opts: InputOptions) -> Vec<u8> {
        keystroke_to_bytes(ks, false, mode, kb, opts)
    }

    #[test]
    fn plain_text_and_ctrl() {
        let opts = InputOptions::default();
        let mode = Mode::empty();
        assert_eq!(bytes(&ks("a", Some("a"), plain()), mode, KeyboardModes::empty(), opts), b"a");
        let ctrl = Modifiers { control: true, ..plain() };
        assert_eq!(bytes(&ks("c", None, ctrl), mode, KeyboardModes::empty(), opts), vec![0x03]);
        // Ctrl+Space is NUL, Ctrl+/ is 0x1f.
        assert_eq!(bytes(&ks("space", Some(" "), ctrl), mode, KeyboardModes::empty(), opts), vec![0x00]);
        assert_eq!(bytes(&ks("/", None, ctrl), mode, KeyboardModes::empty(), opts), vec![0x1f]);
    }

    #[test]
    fn dead_key_with_empty_key_char_sends_nothing() {
        let opts = InputOptions { option_as_meta: false };
        let alt = Modifiers { alt: true, ..plain() };
        assert_eq!(bytes(&ks("e", Some(""), alt), Mode::empty(), KeyboardModes::empty(), opts), Vec::<u8>::new());
    }

    #[test]
    fn arrows_respect_app_cursor() {
        let opts = InputOptions::default();
        assert_eq!(bytes(&ks("up", None, plain()), Mode::empty(), KeyboardModes::empty(), opts), b"\x1b[A");
        assert_eq!(bytes(&ks("up", None, plain()), Mode::APP_CURSOR, KeyboardModes::empty(), opts), b"\x1bOA");
        let ctrl = Modifiers { control: true, ..plain() };
        assert_eq!(
            bytes(&ks("right", None, ctrl), Mode::empty(), KeyboardModes::empty(), opts),
            b"\x1b[1;5C"
        );
    }

    #[test]
    fn iterm2_default_keymaps() {
        let opts = InputOptions::default();
        let mode = Mode::empty();
        let cmd = Modifiers { platform: true, ..plain() };
        assert_eq!(bytes(&ks("left", None, cmd), mode, KeyboardModes::empty(), opts), vec![0x01]);
        assert_eq!(bytes(&ks("right", None, cmd), mode, KeyboardModes::empty(), opts), vec![0x05]);
        assert_eq!(bytes(&ks("backspace", None, cmd), mode, KeyboardModes::empty(), opts), vec![0x15]);
        let alt = Modifiers { alt: true, ..plain() };
        assert_eq!(bytes(&ks("left", None, alt), mode, KeyboardModes::empty(), opts), b"\x1bb");
        assert_eq!(bytes(&ks("backspace", None, alt), mode, KeyboardModes::empty(), opts), vec![0x17]);
        assert_eq!(bytes(&ks("b", Some("∫"), alt), mode, KeyboardModes::empty(), opts), b"\x1bb");
    }

    #[test]
    fn option_compose_when_not_meta() {
        let opts = InputOptions { option_as_meta: false };
        let alt = Modifiers { alt: true, ..plain() };
        assert_eq!(
            bytes(&ks("n", Some("ñ"), alt), Mode::empty(), KeyboardModes::empty(), opts),
            "ñ".as_bytes()
        );
    }

    #[test]
    fn kitty_disambiguate_follows_spec() {
        let opts = InputOptions::default();
        let mode = Mode::KITTY_KEYBOARD_PROTOCOL;
        let kb = KeyboardModes::DISAMBIGUATE_ESC_CODES;
        // Escape becomes CSI u.
        assert_eq!(bytes(&ks("escape", None, plain()), mode, kb, opts), b"\x1b[27u");
        // Plain text stays text.
        assert_eq!(bytes(&ks("a", Some("a"), plain()), mode, kb, opts), b"a");
        // Ctrl+a becomes CSI u with modifier 5.
        let ctrl = Modifiers { control: true, ..plain() };
        assert_eq!(bytes(&ks("a", None, ctrl), mode, kb, opts), b"\x1b[97;5u");
        // Alt+b becomes CSI u with modifier 3.
        let alt = Modifiers { alt: true, ..plain() };
        assert_eq!(bytes(&ks("b", Some("∫"), alt), mode, kb, opts), b"\x1b[98;3u");
        // Enter/Tab/Backspace keep legacy bytes under disambiguate-only.
        assert_eq!(bytes(&ks("enter", Some("\n"), plain()), mode, kb, opts), b"\r");
        assert_eq!(bytes(&ks("backspace", None, plain()), mode, kb, opts), vec![0x7f]);
        let shift = Modifiers { shift: true, ..plain() };
        assert_eq!(bytes(&ks("tab", None, shift), mode, kb, opts), b"\x1b[Z");
        // Functional keys keep canonical CSI/SS3 encodings, not CSI u codes.
        assert_eq!(bytes(&ks("up", None, plain()), mode, kb, opts), b"\x1b[A");
        assert_eq!(bytes(&ks("up", None, plain()), mode | Mode::APP_CURSOR, kb, opts), b"\x1bOA");
        assert_eq!(bytes(&ks("right", None, ctrl), mode, kb, opts), b"\x1b[1;5C");
        assert_eq!(bytes(&ks("f5", None, plain()), mode, kb, opts), b"\x1b[15~");
        assert_eq!(bytes(&ks("f1", None, plain()), mode, kb, opts), b"\x1bOP");
    }

    #[test]
    fn kitty_report_all_and_event_types() {
        let opts = InputOptions::default();
        let mode = Mode::KITTY_KEYBOARD_PROTOCOL;
        let kb = KeyboardModes::DISAMBIGUATE_ESC_CODES
            | KeyboardModes::REPORT_ALL_KEYS_AS_ESC
            | KeyboardModes::REPORT_EVENT_TYPES;
        // Text keys become CSI u (with the press event type).
        assert_eq!(bytes(&ks("a", Some("a"), plain()), mode, kb, opts), b"\x1b[97;1:1u");
        let ctrl = Modifiers { control: true, ..plain() };
        assert_eq!(bytes(&ks("a", None, ctrl), mode, kb, opts), b"\x1b[97;5:1u");
        // Enter/Tab/Backspace use CSI u under report-all.
        assert_eq!(bytes(&ks("enter", Some("\n"), plain()), mode, kb, opts), b"\x1b[13;1:1u");
        assert_eq!(bytes(&ks("tab", None, plain()), mode, kb, opts), b"\x1b[9;1:1u");
        assert_eq!(bytes(&ks("backspace", None, plain()), mode, kb, opts), b"\x1b[127;1:1u");
        // Repeat and release events.
        let a = ks("a", Some("a"), plain());
        assert_eq!(keystroke_to_bytes(&a, true, mode, kb, opts), b"\x1b[97;1:2u");
        assert_eq!(key_up_to_bytes(&a, mode, kb).unwrap(), b"\x1b[97;1:3u");
        // Functional keys carry the event type in the modifier parameter.
        let up = ks("up", None, plain());
        assert_eq!(keystroke_to_bytes(&up, false, mode, kb, opts), b"\x1b[1;1:1A");
        assert_eq!(key_up_to_bytes(&up, mode, kb).unwrap(), b"\x1b[1;1:3A");
        // Without REPORT_EVENT_TYPES no release events are emitted.
        let kb_plain = KeyboardModes::DISAMBIGUATE_ESC_CODES;
        assert!(key_up_to_bytes(&a, mode, kb_plain).is_none());
    }

    #[test]
    fn kitty_alternate_keys() {
        let opts = InputOptions::default();
        let mode = Mode::KITTY_KEYBOARD_PROTOCOL;
        let kb = KeyboardModes::DISAMBIGUATE_ESC_CODES
            | KeyboardModes::REPORT_ALL_KEYS_AS_ESC
            | KeyboardModes::REPORT_ALTERNATE_KEYS;
        let shift = Modifiers { shift: true, ..plain() };
        assert_eq!(bytes(&ks("a", Some("A"), shift), mode, kb, opts), b"\x1b[97:65;2u");
    }
}
