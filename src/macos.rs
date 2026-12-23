//! macOS native desktop notifications (OSC 9 / OSC 777) and Dock attention
//! bounce (`OSC 1337;RequestAttention`).

use crate::iterm2::Attention;

#[cfg(target_os = "macos")]
mod imp {
    use std::process::Command;
    use std::sync::atomic::{AtomicIsize, Ordering};

    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSApplication, NSRequestUserAttentionType};

    use crate::iterm2::Attention;

    static LAST_REQUEST_ID: AtomicIsize = AtomicIsize::new(-1);

    pub fn request_attention(kind: Attention) {
        if cfg!(test) {
            return;
        }
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let app = NSApplication::sharedApplication(mtm);
        match kind {
            Attention::No => {
                let prev = LAST_REQUEST_ID.swap(-1, Ordering::Relaxed);
                if prev >= 0 {
                    app.cancelUserAttentionRequest(prev);
                }
            }
            Attention::Once => {
                let id = app.requestUserAttention(NSRequestUserAttentionType::InformationalRequest);
                LAST_REQUEST_ID.store(id, Ordering::Relaxed);
            }
            Attention::Yes => {
                let id = app.requestUserAttention(NSRequestUserAttentionType::CriticalRequest);
                LAST_REQUEST_ID.store(id, Ordering::Relaxed);
            }
        }
    }

    pub fn send_notification(title: &str, body: &str) {
        if cfg!(test) {
            return;
        }
        let title = if title.trim().is_empty() {
            "KiriTerm".to_string()
        } else {
            title.to_string()
        };
        let body = body.to_string();
        if body.is_empty() && title == "KiriTerm" {
            return;
        }
        // Pass title and body via argv (`on run argv`) so arbitrary text can
        // never break out of AppleScript string quoting, and run off the UI thread.
        std::thread::spawn(move || {
            let _ = Command::new("/usr/bin/osascript")
                .args([
                    "-e",
                    "on run argv",
                    "-e",
                    "display notification (item 2 of argv) with title (item 1 of argv)",
                    "-e",
                    "end run",
                    "--",
                    &title,
                    &body,
                ])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
        });
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    use crate::iterm2::Attention;

    pub fn request_attention(_kind: Attention) {}
    pub fn send_notification(_title: &str, _body: &str) {}
}

pub fn request_attention(kind: Attention) {
    imp::request_attention(kind);
}

pub fn send_notification(title: &str, body: &str) {
    imp::send_notification(title, body);
}

/// Percent-encode non-ASCII bytes and unsafe ASCII characters while keeping
/// valid RFC 3986 URL syntax and existing `%XX` escapes intact so macOS `open`
/// and `NSURL` reliably accept IRIs (e.g. URLs containing Japanese paths).
pub fn sanitize_url_for_open(url: &str) -> String {
    let bytes = url.as_bytes();
    let mut out = String::with_capacity(url.len() + 16);
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'%'
            && i + 2 < bytes.len()
            && bytes[i + 1].is_ascii_hexdigit()
            && bytes[i + 2].is_ascii_hexdigit()
        {
            out.push('%');
            out.push(bytes[i + 1] as char);
            out.push(bytes[i + 2] as char);
            i += 3;
            continue;
        }
        let safe = b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'-' | b'.' | b'_' | b'~' | b':' | b'/' | b'?' | b'#' | b'[' | b']' | b'@'
                    | b'!' | b'$' | b'&' | b'\'' | b'(' | b')' | b'*' | b'+' | b',' | b';'
                    | b'='
            );
        if safe {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
        i += 1;
    }
    out
}

/// Open a URL in the user's default macOS browser using `/usr/bin/open`
/// (LaunchServices), avoiding `NSURL::URLWithString` silently rejecting IRIs or
/// unescaped query characters.
pub fn open_url(url: &str) {
    if cfg!(test) {
        return;
    }
    let sanitized = sanitize_url_for_open(url.trim());
    if sanitized.is_empty() {
        return;
    }
    std::thread::spawn(move || {
        #[cfg(target_os = "macos")]
        let _ = std::process::Command::new("/usr/bin/open")
            .arg(&sanitized)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
        #[cfg(not(target_os = "macos"))]
        let _ = std::process::Command::new("xdg-open")
            .arg(&sanitized)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
    });
}

/// Open a local file (optionally at `line` and `col`) in the user's preferred
/// code editor, falling back to `zed` / `cursor` / `code` / macOS `open`.
pub fn open_file_in_editor(
    path: &std::path::Path,
    line: Option<usize>,
    col: Option<usize>,
    configured_editor: Option<&str>,
) {
    if cfg!(test) {
        return;
    }
    let path = path.to_path_buf();
    let editor = configured_editor
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| std::env::var("VISUAL").ok().filter(|s| !s.trim().is_empty()))
        .or_else(|| std::env::var("EDITOR").ok().filter(|s| !s.trim().is_empty()));

    std::thread::spawn(move || {
        let candidate = editor.or_else(|| {
            ["zed", "cursor", "code", "windsurf", "subl"]
                .into_iter()
                .find_map(|bin| resolve_binary(bin).map(|p| p.to_string_lossy().into_owned()))
        });
        let target_with_pos = match (line, col) {
            (Some(l), Some(c)) => format!("{}:{l}:{c}", path.display()),
            (Some(l), None) => format!("{}:{l}", path.display()),
            _ => path.display().to_string(),
        };

        if let Some(cmd_str) = candidate {
            let mut parts = cmd_str.split_whitespace();
            if let Some(bin) = parts.next() {
                let resolved_bin = resolve_binary(bin)
                    .unwrap_or_else(|| std::path::PathBuf::from(bin));
                let extra: Vec<&str> = parts.collect();
                let base = resolved_bin
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or(bin)
                    .to_ascii_lowercase();
                let mut cmd = std::process::Command::new(&resolved_bin);
                for arg in extra {
                    cmd.arg(arg);
                }
                match base.as_str() {
                    "code" | "cursor" | "windsurf" | "codium" => {
                        cmd.arg("--goto").arg(&target_with_pos);
                    }
                    "zed" | "subl" | "helix" | "hx" => {
                        cmd.arg(&target_with_pos);
                    }
                    _ => {
                        if let Some(l) = line {
                            cmd.arg(format!("+{l}"));
                        }
                        cmd.arg(&path);
                    }
                }
                if cmd
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn()
                    .is_ok()
                {
                    return;
                }
            }
        }
        // Fallback: macOS default application for the file.
        let _ = std::process::Command::new("/usr/bin/open")
            .arg(&path)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
    });
}

fn resolve_binary(bin: &str) -> Option<std::path::PathBuf> {
    let direct = std::path::Path::new(bin);
    if direct.is_absolute() && direct.is_file() {
        return Some(direct.to_path_buf());
    }
    let paths = std::env::var_os("PATH").unwrap_or_default();
    for dir in std::env::split_paths(&paths) {
        let candidate = dir.join(bin);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    for common in [
        "/opt/homebrew/bin",
        "/usr/local/bin",
        "/Applications/Visual Studio Code.app/Contents/Resources/app/bin",
        "/Applications/Cursor.app/Contents/Resources/app/bin",
    ] {
        let candidate = std::path::Path::new(common).join(bin);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}
