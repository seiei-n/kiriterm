//! iTerm2 proprietary OSC protocol support.
//!
//! `rio-vt` natively understands `OSC 1337;File=...` inline images and
//! `OSC 133` shell-integration prompt marks. This module sits in front of the
//! VT parser as a streaming filter so the rest of iTerm2's proprietary
//! escape codes (`SetMark`, `CurrentDir`, `SetUserVar`, `Copy`, `Badge`,
//! `RequestAttention`, `Capabilities`, multipart file transfers, ...) are
//! observed and acted on instead of being silently dropped.
//!
//! Output is emitted as an ordered list of [`Segment`]s so that events stay
//! interleaved with the bytes they were embedded in (e.g. a prompt mark lands
//! on the exact cursor line even when the prompt text follows in the same
//! read).

use base64::Engine;
use base64::engine::general_purpose::STANDARD;

/// Feature string advertised for `OSC 1337;Capabilities` / `TERM_FEATURES`.
/// See <https://iterm2.com/feature-reporting>.
pub const CAPABILITIES: &str = "T3CwMSc7UUw15Ts3BFGsNoSxF";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Attention {
    Once,
    Yes,
    No,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromptKind {
    /// `OSC 133;A` — a shell prompt begins.
    PromptStart,
    /// `OSC 133;B` — the prompt ended and the command line begins.
    PromptEnd,
    /// `OSC 133;C` — the command was accepted and output begins.
    CommandStart,
    /// `OSC 133;D[;exit]` — the command finished.
    CommandEnd(Option<i32>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Iterm2Event {
    SetMark,
    CurrentDir(String),
    RemoteHost {
        user: Option<String>,
        host: String,
    },
    SetUserVar {
        name: String,
        value: String,
    },
    ShellIntegrationVersion {
        version: String,
        shell: Option<String>,
    },
    ClearScrollback,
    Copy(String),
    /// A `CopyToClipboard=... ... EndCopy` capture completed.
    CopyCaptureComplete {
        name: String,
        text: String,
    },
    /// `SetColors=key=value,key=value,...`
    SetColors(Vec<(String, String)>),
    /// `ReportCellSize`
    ReportCellSize,
    /// `StealFocus`
    StealFocus,
    /// `ReportVariable=<base64 name>`
    ReportVariable(String),
    /// `AddAnnotation` / `AddHiddenAnnotation`.
    AddAnnotation {
        message: String,
        length: Option<usize>,
        x: Option<i64>,
        y: Option<i64>,
        hidden: bool,
    },
    RequestAttention(Attention),
    Badge(String),
    HighlightCursorLine(bool),
    CursorShape(u8),
    Capabilities,
    Prompt(PromptKind),
    DesktopNotification {
        title: String,
        body: String,
    },
}

/// A unit of ordered output from the filter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Segment {
    /// Bytes to feed to the VT parser.
    Bytes(Vec<u8>),
    /// An iTerm2 protocol event.
    Event(Iterm2Event),
}

struct Multipart {
    /// Arguments after `MultipartFile=` (`inline=1;width=...`).
    args: Vec<u8>,
    data: Vec<u8>,
}

/// Cap on captured clipboard data (8 MiB) to bound memory use.
const MAX_CAPTURE_BYTES: usize = 8 * 1024 * 1024;

struct Capture {
    name: String,
    data: Vec<u8>,
}

/// Streaming OSC filter.
pub struct Iterm2Filter {
    pending: Vec<u8>,
    multipart: Option<Multipart>,
    capture: Option<Capture>,
    /// Events collected by the flattened [`Iterm2Filter::feed`] API.
    #[allow(dead_code)]
    pub events: Vec<Iterm2Event>,
}

impl Default for Iterm2Filter {
    fn default() -> Self {
        Self {
            pending: Vec::new(),
            multipart: None,
            capture: None,
            events: Vec::new(),
        }
    }
}

impl Iterm2Filter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed PTY bytes and return ordered segments (bytes for the VT parser
    /// and events), preserving their original order.
    pub fn feed_segments(&mut self, input: &[u8]) -> Vec<Segment> {
        let mut segments: Vec<Segment> = Vec::new();
        let mut bytes: Vec<u8> = Vec::new();
        if input.is_empty() && self.pending.is_empty() {
            return segments;
        }
        let mut data = std::mem::take(&mut self.pending);
        data.extend_from_slice(input);

        let len = data.len();
        let mut i = 0;
        while i < len {
            if data[i] != 0x1b {
                let start = i;
                while i < len && data[i] != 0x1b {
                    i += 1;
                }
                if let Some(capture) = self.capture.as_mut() {
                    // Text between CopyToClipboard and EndCopy goes to the
                    // clipboard instead of being displayed (like iTerm2).
                    let room = MAX_CAPTURE_BYTES.saturating_sub(capture.data.len());
                    let take = room.min(i - start);
                    capture.data.extend_from_slice(&data[start..start + take]);
                } else {
                    bytes.extend_from_slice(&data[start..i]);
                }
                continue;
            }
            // ESC at the very end of the chunk: wait for the next byte.
            if i + 1 >= len {
                self.pending = data[i..].to_vec();
                break;
            }
            if data[i + 1] != b']' {
                // Not an OSC (CSI, charset, etc.) — forward both bytes.
                bytes.extend_from_slice(&data[i..i + 2]);
                i += 2;
                continue;
            }
            match find_osc_end(&data, i + 2) {
                None => {
                    // Incomplete OSC: keep it for the next chunk.
                    self.pending = data[i..].to_vec();
                    break;
                }
                Some((payload_end, seq_end)) => {
                    let payload = &data[i + 2..payload_end];
                    let raw = &data[i..seq_end];
                    let mut raw_bytes = Some(raw);
                    self.handle_osc(payload, &mut raw_bytes, &mut bytes, &mut segments);
                    if let Some(raw) = raw_bytes {
                        bytes.extend_from_slice(raw);
                    }
                    i = seq_end;
                }
            }
        }
        if !bytes.is_empty() {
            segments.push(Segment::Bytes(bytes));
        }
        segments
    }

    /// Flattened API: bytes destined for the VT parser go to `out`, events
    /// accumulate in [`Iterm2Filter::events`].
    #[allow(dead_code)]
    pub fn feed(&mut self, input: &[u8], out: &mut Vec<u8>) {
        for segment in self.feed_segments(input) {
            match segment {
                Segment::Bytes(bytes) => out.extend_from_slice(&bytes),
                Segment::Event(event) => self.events.push(event),
            }
        }
    }

    /// Drop any partially buffered sequence (e.g. on terminal reset).
    #[allow(dead_code)]
    pub fn clear(&mut self) {
        self.pending.clear();
        self.multipart = None;
    }

    fn handle_osc(
        &mut self,
        payload: &[u8],
        raw: &mut Option<&[u8]>,
        bytes: &mut Vec<u8>,
        segments: &mut Vec<Segment>,
    ) {
        let (code, rest) = match payload.iter().position(|&b| b == b';') {
            Some(pos) => (&payload[..pos], &payload[pos + 1..]),
            None => (payload, &payload[payload.len()..]),
        };
        match code {
            b"1337" => self.handle_iterm2(rest, raw, bytes, segments),
            b"133" => {
                if let Some(kind) = parse_osc133(rest) {
                    push_event(bytes, segments, Iterm2Event::Prompt(kind));
                }
            }
            b"9" => {
                // OSC 9;body — iTerm2 desktop notification (OSC 9;4 is progress).
                let body = String::from_utf8_lossy(rest).into_owned();
                if !body.is_empty() && !body.starts_with("4;") {
                    push_event(
                        bytes,
                        segments,
                        Iterm2Event::DesktopNotification { title: String::new(), body },
                    );
                }
            }
            b"777" => {
                // OSC 777;notify;title;body
                let mut parts = rest.splitn(3, |&b| b == b';');
                if parts.next() == Some(b"notify".as_slice()) {
                    let title =
                        String::from_utf8_lossy(parts.next().unwrap_or_default()).into_owned();
                    let body =
                        String::from_utf8_lossy(parts.next().unwrap_or_default()).into_owned();
                    push_event(bytes, segments, Iterm2Event::DesktopNotification { title, body });
                }
            }
            _ => {}
        }
    }

    fn handle_iterm2(
        &mut self,
        rest: &[u8],
        raw: &mut Option<&[u8]>,
        bytes: &mut Vec<u8>,
        segments: &mut Vec<Segment>,
    ) {
        let (key, value) = match rest.iter().position(|&b| b == b'=') {
            Some(pos) => (&rest[..pos], &rest[pos + 1..]),
            None => (rest, &rest[rest.len()..]),
        };
        match key {
            // Inline images: let rio-vt decode and place them.
            b"File" => return,
            // Multipart file transfer: collect parts and replay the
            // complete payload to rio-vt as a single `File=` sequence.
            b"MultipartFile" => {
                self.multipart = Some(Multipart {
                    args: value.to_vec(),
                    data: Vec::new(),
                });
                *raw = None;
                return;
            }
            b"FilePart" => {
                if let Some(mp) = self.multipart.as_mut() {
                    if let Ok(decoded) = STANDARD.decode(trim_ascii(value)) {
                        mp.data.extend_from_slice(&decoded);
                    }
                }
                *raw = None;
                return;
            }
            b"FileEnd" => {
                if let Some(mp) = self.multipart.take() {
                    let mut seq = Vec::with_capacity(mp.args.len() + mp.data.len() * 4 / 3 + 32);
                    seq.extend_from_slice(b"\x1b]1337;File=");
                    seq.extend_from_slice(&mp.args);
                    seq.push(b':');
                    seq.extend_from_slice(STANDARD.encode(&mp.data).as_bytes());
                    seq.push(0x07);
                    bytes.extend_from_slice(&seq);
                }
                *raw = None;
                return;
            }
            b"SetMark" => push_event(bytes, segments, Iterm2Event::SetMark),
            b"CurrentDir" => {
                if let Ok(dir) = std::str::from_utf8(value) {
                    push_event(bytes, segments, Iterm2Event::CurrentDir(dir.to_string()));
                }
            }
            b"RemoteHost" => {
                let text = String::from_utf8_lossy(value);
                let (user, host) = match text.rsplit_once('@') {
                    Some((u, h)) => (Some(u.to_string()), h.to_string()),
                    None => (None, text.into_owned()),
                };
                push_event(bytes, segments, Iterm2Event::RemoteHost { user, host });
            }
            b"SetUserVar" => {
                if let Some(pos) = value.iter().position(|&b| b == b'=') {
                    let name = String::from_utf8_lossy(&value[..pos]).into_owned();
                    let decoded = STANDARD
                        .decode(trim_ascii(&value[pos + 1..]))
                        .ok()
                        .and_then(|bytes| String::from_utf8(bytes).ok());
                    if let Some(value) = decoded {
                        push_event(bytes, segments, Iterm2Event::SetUserVar { name, value });
                    }
                }
            }
            b"ShellIntegrationVersion" => {
                let text = String::from_utf8_lossy(value);
                let mut parts = text.split(';');
                let version = parts.next().unwrap_or_default().to_string();
                let mut shell = None;
                for part in parts {
                    if let Some(s) = part.strip_prefix("shell=") {
                        shell = Some(s.to_string());
                    }
                }
                push_event(bytes, segments, Iterm2Event::ShellIntegrationVersion { version, shell });
            }
            b"ClearScrollback" => push_event(bytes, segments, Iterm2Event::ClearScrollback),
            b"CopyToClipboard" => {
                if let Some(capture) = self.capture.take() {
                    let text = String::from_utf8_lossy(&capture.data).into_owned();
                    push_event(
                        bytes,
                        segments,
                        Iterm2Event::CopyCaptureComplete { name: capture.name, text },
                    );
                }
                self.capture = Some(Capture {
                    name: String::from_utf8_lossy(value).into_owned(),
                    data: Vec::new(),
                });
            }
            b"EndCopy" => {
                if let Some(capture) = self.capture.take() {
                    let text = String::from_utf8_lossy(&capture.data).into_owned();
                    push_event(
                        bytes,
                        segments,
                        Iterm2Event::CopyCaptureComplete { name: capture.name, text },
                    );
                }
            }
            b"SetColors" => {
                let text = String::from_utf8_lossy(value);
                let mut pairs = Vec::new();
                for part in text.split(',') {
                    let part = part.trim();
                    if let Some((k, v)) = part.split_once('=') {
                        let k = k.trim();
                        let v = v.trim();
                        if !k.is_empty() && !v.is_empty() {
                            pairs.push((k.to_string(), v.to_string()));
                        }
                    }
                }
                if !pairs.is_empty() {
                    push_event(bytes, segments, Iterm2Event::SetColors(pairs));
                }
            }
            b"ReportCellSize" => push_event(bytes, segments, Iterm2Event::ReportCellSize),
            b"StealFocus" => push_event(bytes, segments, Iterm2Event::StealFocus),
            b"ReportVariable" => {
                if let Ok(decoded) = STANDARD.decode(trim_ascii(value)) {
                    if let Ok(name) = String::from_utf8(decoded) {
                        push_event(bytes, segments, Iterm2Event::ReportVariable(name));
                    }
                }
            }
            b"AddAnnotation" | b"AddHiddenAnnotation" | b"AddNote" | b"AddHiddenNote" => {
                let hidden = matches!(key, b"AddHiddenAnnotation" | b"AddHiddenNote");
                if let Some((message, length, x, y)) = parse_annotation(value) {
                    push_event(
                        bytes,
                        segments,
                        Iterm2Event::AddAnnotation { message, length, x, y, hidden },
                    );
                }
            }
            b"Copy" => {
                // Format: `Copy=:base64`
                let data = value.strip_prefix(b":").unwrap_or(value);
                if let Ok(decoded) = STANDARD.decode(trim_ascii(data)) {
                    if let Ok(text) = String::from_utf8(decoded) {
                        push_event(bytes, segments, Iterm2Event::Copy(text));
                    }
                }
            }
            b"RequestAttention" => {
                let mode = match value {
                    b"yes" => Attention::Yes,
                    b"no" => Attention::No,
                    _ => Attention::Once,
                };
                push_event(bytes, segments, Iterm2Event::RequestAttention(mode));
            }
            b"Badge" => {
                if let Ok(decoded) = STANDARD.decode(trim_ascii(value)) {
                    if let Ok(text) = String::from_utf8(decoded) {
                        push_event(bytes, segments, Iterm2Event::Badge(text));
                    }
                }
            }
            b"HighlightCursorLine" => {
                let on = matches!(value, b"yes" | b"1" | b"true");
                push_event(bytes, segments, Iterm2Event::HighlightCursorLine(on));
            }
            b"CursorShape" => {
                if let Ok(text) = std::str::from_utf8(value) {
                    if let Ok(shape) = text.trim().parse::<u8>() {
                        push_event(bytes, segments, Iterm2Event::CursorShape(shape));
                    }
                }
            }
            b"Capabilities" => push_event(bytes, segments, Iterm2Event::Capabilities),
            // Other known commands have no visual effect in KiriTerm; swallow
            // them instead of leaking them to the parser.
            _ => {}
        }
        *raw = None;
    }
}

fn flush_bytes(bytes: &mut Vec<u8>, segments: &mut Vec<Segment>) {
    if !bytes.is_empty() {
        segments.push(Segment::Bytes(std::mem::take(bytes)));
    }
}

fn push_event(bytes: &mut Vec<u8>, segments: &mut Vec<Segment>, event: Iterm2Event) {
    flush_bytes(bytes, segments);
    segments.push(Segment::Event(event));
}

fn trim_ascii(bytes: &[u8]) -> &[u8] {
    let start = bytes
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .unwrap_or(bytes.len());
    let end = bytes
        .iter()
        .rposition(|b| !b.is_ascii_whitespace())
        .map(|i| i + 1)
        .unwrap_or(start);
    &bytes[start..end]
}

/// Parse the `AddAnnotation` value forms:
/// `message`, `length | message`, `message | length | x | y`.
fn parse_annotation(value: &[u8]) -> Option<(String, Option<usize>, Option<i64>, Option<i64>)> {
    let text = String::from_utf8_lossy(value);
    let parts: Vec<&str> = text.split('|').map(|p| p.trim()).collect();
    match parts.len() {
        1 => Some((parts[0].to_string(), None, None, None)),
        2 => {
            let length = parts[0].parse::<usize>().ok();
            Some((parts[1].to_string(), length, None, None))
        }
        4 => {
            let length = parts[1].parse::<usize>().ok();
            let x = parts[2].parse::<i64>().ok();
            let y = parts[3].parse::<i64>().ok();
            Some((parts[0].to_string(), length, x, y))
        }
        _ => None,
    }
}

fn parse_osc133(rest: &[u8]) -> Option<PromptKind> {
    let mut parts = rest.split(|&b| b == b';');
    let kind = parts.next()?;
    match kind.first()? {
        b'A' => Some(PromptKind::PromptStart),
        b'B' => Some(PromptKind::PromptEnd),
        b'C' => Some(PromptKind::CommandStart),
        b'D' => {
            let code = parts
                .next()
                .and_then(|p| std::str::from_utf8(p).ok())
                .and_then(|s| s.trim().parse::<i32>().ok());
            Some(PromptKind::CommandEnd(code))
        }
        _ => None,
    }
}

/// Find the end of an OSC payload starting at `from`. Returns
/// `(payload_end, sequence_end)` where the terminator is either BEL or ST
/// (`ESC \`).
fn find_osc_end(data: &[u8], from: usize) -> Option<(usize, usize)> {
    let mut i = from;
    while i < data.len() {
        match data[i] {
            0x07 => return Some((i, i + 1)),
            0x1b if i + 1 < data.len() && data[i + 1] == b'\\' => return Some((i, i + 2)),
            _ => i += 1,
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(filter: &mut Iterm2Filter, chunks: &[&[u8]]) -> Vec<u8> {
        let mut out = Vec::new();
        for chunk in chunks {
            filter.feed(chunk, &mut out);
        }
        out
    }

    #[test]
    fn forwards_normal_text_untouched() {
        let mut f = Iterm2Filter::new();
        let out = run(&mut f, &[b"hello ", b"world\x1b[31mred"]);
        assert_eq!(out, b"hello world\x1b[31mred");
        assert!(f.events.is_empty());
    }

    #[test]
    fn handles_split_sequences() {
        let mut f = Iterm2Filter::new();
        let out = run(&mut f, &[b"a\x1b]13", b"37;Set", b"Mark\x07b"]);
        assert_eq!(out, b"ab");
        assert_eq!(f.events, vec![Iterm2Event::SetMark]);
    }

    #[test]
    fn handles_st_terminator() {
        let mut f = Iterm2Filter::new();
        let out = run(&mut f, &[b"\x1b]1337;CurrentDir=/tmp/foo\x1b\\x"]);
        assert_eq!(out, b"x");
        assert_eq!(f.events, vec![Iterm2Event::CurrentDir("/tmp/foo".into())]);
    }

    #[test]
    fn passes_inline_images_through() {
        let mut f = Iterm2Filter::new();
        let seq = b"\x1b]1337;File=inline=1:AAAA\x07";
        let out = run(&mut f, &[seq]);
        assert_eq!(out, seq);
        assert!(f.events.is_empty());
    }

    #[test]
    fn multipart_is_reassembled_into_file() {
        let mut f = Iterm2Filter::new();
        let out = run(
            &mut f,
            &[
                b"\x1b]1337;MultipartFile=inline=1;width=10px\x07",
                b"\x1b]1337;FilePart=SGVs\x07",
                b"\x1b]1337;FilePart=bG8=\x07",
                b"\x1b]1337;FileEnd\x07",
            ],
        );
        assert_eq!(out, b"\x1b]1337;File=inline=1;width=10px:SGVsbG8=\x07");
    }

    #[test]
    fn segments_preserve_order() {
        let mut f = Iterm2Filter::new();
        let segments = f.feed_segments(b"$ \x1b]133;A\x07ls\x1b]133;C\x07out");
        assert_eq!(
            segments,
            vec![
                Segment::Bytes(b"$ ".to_vec()),
                Segment::Event(Iterm2Event::Prompt(PromptKind::PromptStart)),
                Segment::Bytes(b"\x1b]133;A\x07ls".to_vec()),
                Segment::Event(Iterm2Event::Prompt(PromptKind::CommandStart)),
                Segment::Bytes(b"\x1b]133;C\x07out".to_vec()),
            ]
        );
    }

    #[test]
    fn parses_iterm2_commands() {
        let mut f = Iterm2Filter::new();
        let _ = run(
            &mut f,
            &[
                b"\x1b]1337;RemoteHost=me@example.com\x07",
                b"\x1b]1337;SetUserVar=foo=aGVsbG8=\x07",
                b"\x1b]1337;ShellIntegrationVersion=15;shell=zsh\x07",
                b"\x1b]1337;Copy=:aGkgdGhlcmU=\x07",
                b"\x1b]1337;Badge=YnVn\x07",
                b"\x1b]1337;HighlightCursorLine=yes\x07",
                b"\x1b]1337;CursorShape=1\x07",
                b"\x1b]1337;RequestAttention=yes\x07",
                b"\x1b]1337;Capabilities\x07",
                b"\x1b]1337;ClearScrollback\x07",
            ],
        );
        assert_eq!(
            f.events,
            vec![
                Iterm2Event::RemoteHost { user: Some("me".into()), host: "example.com".into() },
                Iterm2Event::SetUserVar { name: "foo".into(), value: "hello".into() },
                Iterm2Event::ShellIntegrationVersion { version: "15".into(), shell: Some("zsh".into()) },
                Iterm2Event::Copy("hi there".into()),
                Iterm2Event::Badge("bug".into()),
                Iterm2Event::HighlightCursorLine(true),
                Iterm2Event::CursorShape(1),
                Iterm2Event::RequestAttention(Attention::Yes),
                Iterm2Event::Capabilities,
                Iterm2Event::ClearScrollback,
            ]
        );
    }

    #[test]
    fn observes_osc133_marks_and_forwards_them() {
        let mut f = Iterm2Filter::new();
        let out = run(
            &mut f,
            &[b"\x1b]133;A\x07$ ls\x1b]133;C\x07out\x1b]133;D;2\x07"],
        );
        assert_eq!(out, b"\x1b]133;A\x07$ ls\x1b]133;C\x07out\x1b]133;D;2\x07");
        assert_eq!(
            f.events,
            vec![
                Iterm2Event::Prompt(PromptKind::PromptStart),
                Iterm2Event::Prompt(PromptKind::CommandStart),
                Iterm2Event::Prompt(PromptKind::CommandEnd(Some(2))),
            ]
        );
    }

    #[test]
    fn handles_osc9_notifications() {
        let mut f = Iterm2Filter::new();
        let out = run(&mut f, &[b"\x1b]9;build finished\x07"]);
        assert_eq!(out, b"\x1b]9;build finished\x07");
        assert_eq!(
            f.events,
            vec![Iterm2Event::DesktopNotification {
                title: String::new(),
                body: "build finished".into()
            }]
        );
    }
    #[test]
    fn copy_to_clipboard_captures_text_without_displaying_it() {
        let mut f = Iterm2Filter::new();
        let out = run(
            &mut f,
            &[
                b"before\x1b]1337;CopyToClipboard=\x07hello\r\n",
                b"world\x1b]1337;EndCopy\x07after",
            ],
        );
        assert_eq!(out, b"beforeafter");
        assert_eq!(
            f.events,
            vec![Iterm2Event::CopyCaptureComplete {
                name: String::new(),
                text: "hello\r\nworld".into()
            }]
        );
    }

    #[test]
    fn copy_to_clipboard_handles_split_chunks_and_st_terminator() {
        let mut f = Iterm2Filter::new();
        let out = run(
            &mut f,
            &[
                b"\x1b]1337;CopyToClipboard=c\x1b\\data ",
                b"part\x1b]1337;End",
                b"Copy\x1b\\tail",
            ],
        );
        assert_eq!(out, b"tail");
        assert_eq!(
            f.events,
            vec![Iterm2Event::CopyCaptureComplete { name: "c".into(), text: "data part".into() }]
        );
    }

    #[test]
    fn parses_annotations_in_all_forms() {
        let mut f = Iterm2Filter::new();
        let _ = run(
            &mut f,
            &[
                b"\x1b]1337;AddAnnotation=hello world\x07",
                b"\x1b]1337;AddAnnotation=12 | two-part\x07",
                b"\x1b]1337;AddHiddenAnnotation=hidden msg | 5 | 3 | 4\x07",
                b"\x1b]1337;AddNote=legacy\x07",
            ],
        );
        assert_eq!(
            f.events,
            vec![
                Iterm2Event::AddAnnotation {
                    message: "hello world".into(),
                    length: None,
                    x: None,
                    y: None,
                    hidden: false,
                },
                Iterm2Event::AddAnnotation {
                    message: "two-part".into(),
                    length: Some(12),
                    x: None,
                    y: None,
                    hidden: false,
                },
                Iterm2Event::AddAnnotation {
                    message: "hidden msg".into(),
                    length: Some(5),
                    x: Some(3),
                    y: Some(4),
                    hidden: true,
                },
                Iterm2Event::AddAnnotation {
                    message: "legacy".into(),
                    length: None,
                    x: None,
                    y: None,
                    hidden: false,
                },
            ]
        );
    }

    #[test]
    fn parses_set_colors_and_reports() {
        let mut f = Iterm2Filter::new();
        let _ = run(
            &mut f,
            &[
                b"\x1b]1337;SetColors=fg=ff0000,bg=001122,curbg=i:3\x07",
                b"\x1b]1337;ReportCellSize\x07",
                b"\x1b]1337;StealFocus\x07",
                b"\x1b]1337;ReportVariable=c2Vzc2lvbi5uYW1l\x07",
            ],
        );
        assert_eq!(
            f.events,
            vec![
                Iterm2Event::SetColors(vec![
                    ("fg".into(), "ff0000".into()),
                    ("bg".into(), "001122".into()),
                    ("curbg".into(), "i:3".into()),
                ]),
                Iterm2Event::ReportCellSize,
                Iterm2Event::StealFocus,
                Iterm2Event::ReportVariable("session.name".into()),
            ]
        );
    }

}
