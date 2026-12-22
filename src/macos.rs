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
