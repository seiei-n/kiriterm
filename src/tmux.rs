//! tmux control mode (`tmux -CC`) protocol parsing.
//!
//! tmux sends a `DCS 1000p ... ST` stream containing line-oriented control
//! events (`%output`, `%layout-change`, `%window-add`, ...). This module parses
//! those lines into [`TmuxEvent`]s and parses tmux layout strings into a tree.

/// Prefix tmux emits when entering control mode.
pub const DCS_PREFIX: &[u8] = b"\x1bP1000p";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TmuxEvent {
    /// `%output %<pane> <escaped data>`
    Output { pane: u32, data: Vec<u8> },
    WindowAdd(u32),
    WindowClose(u32),
    WindowRenamed(u32, String),
    LayoutChange { window: u32, layout: String },
    ActivePane { window: u32, pane: u32 },
    SessionWindowChanged { window: u32 },
    SessionName(String),
    /// Raw response lines from a control-mode command (`%begin` .. `%end`/`%error`),
    /// preserving ANSI escapes and blank lines (needed for `capture-pane -e`).
    Block { lines: Vec<Vec<u8>>, error: bool },
    Exit(Option<String>),
}

/// Line-buffered parser for tmux control-mode output.
#[derive(Default)]
pub struct TmuxParser {
    buffer: Vec<u8>,
    in_block: bool,
    block_lines: Vec<Vec<u8>>,
}

impl TmuxParser {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn feed(&mut self, bytes: &[u8]) -> Vec<TmuxEvent> {
        self.buffer.extend_from_slice(bytes);
        let mut events = Vec::new();
        while let Some(pos) = self.buffer.iter().position(|&b| b == b'\n') {
            let mut line: Vec<u8> = self.buffer.drain(..=pos).collect();
            line.pop(); // '\n'
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            let trimmed = trim_dcs(&line);
            if trimmed.starts_with(b"%begin") {
                self.in_block = true;
                self.block_lines.clear();
                continue;
            }
            if trimmed.starts_with(b"%end") || trimmed.starts_with(b"%error") {
                let error = trimmed.starts_with(b"%error");
                let lines = std::mem::take(&mut self.block_lines);
                self.in_block = false;
                events.push(TmuxEvent::Block { lines, error });
                continue;
            }
            if self.in_block {
                // Preserve raw bytes (including ANSI escapes and blank lines)
                // inside response blocks, only stripping any trailing ST.
                let mut raw = line.as_slice();
                while raw.ends_with(b"\x1b\\") {
                    raw = &raw[..raw.len() - 2];
                }
                self.block_lines.push(raw.to_vec());
                continue;
            }
            if let Some(event) = parse_line(&line) {
                events.push(event);
            }
        }
        // Guard against a runaway partial line (e.g. binary garbage).
        if self.buffer.len() > 1 << 20 {
            self.buffer.clear();
        }
        events
    }

    pub fn clear(&mut self) {
        self.buffer.clear();
        self.in_block = false;
        self.block_lines.clear();
    }
}

fn trim_dcs(mut line: &[u8]) -> &[u8] {
    loop {
        // Strip trailing ST (ESC \).
        if line.ends_with(b"\x1b\\") {
            line = &line[..line.len() - 2];
            continue;
        }
        // Strip leading/trailing control bytes except printable text.
        let start = line
            .iter()
            .position(|b| *b >= 0x20 || *b == b'\t')
            .unwrap_or(line.len());
        line = &line[start..];
        let end = line
            .iter()
            .rposition(|b| *b >= 0x20 || *b == b'\t')
            .map(|i| i + 1)
            .unwrap_or(0);
        line = &line[..end];
        break;
    }
    line
}

fn parse_line(line: &[u8]) -> Option<TmuxEvent> {
    // Strip trailing ST (`ESC \`) and leading non-printable framing bytes, but
    // NEVER run `String::from_utf8_lossy` on `%output` / `%extended-output`:
    // tmux control mode emits bytes >= 0x80 raw, so a 3-byte Japanese UTF-8
    // character frequently spans two consecutive `%output` lines. Converting
    // each line independently with `from_utf8_lossy` would corrupt both halves
    // into U+FFFD (``).
    let mut raw = line;
    while raw.ends_with(b"\x1b\\") {
        raw = &raw[..raw.len() - 2];
    }
    let start = raw
        .iter()
        .position(|b| *b >= 0x20 || *b == b'\t')
        .unwrap_or(raw.len());
    raw = &raw[start..];
    if raw.first() != Some(&b'%') {
        return None;
    }

    if let Some(after_cmd) = raw.strip_prefix(b"%output ") {
        let rest = trim_leading_ascii_spaces(after_cmd);
        let sep = rest.iter().position(|&b| b == b' ')?;
        let pane_str = std::str::from_utf8(&rest[..sep]).ok()?;
        let pane = pane_str.strip_prefix('%')?.parse::<u32>().ok()?;
        let data = &rest[sep + 1..];
        return Some(TmuxEvent::Output {
            pane,
            data: decode_tmux_data(data),
        });
    }

    // tmux 3.2+ `%extended-output %<pane> <age> [flags...] : <data>`
    if let Some(after_cmd) = raw.strip_prefix(b"%extended-output ") {
        let rest = trim_leading_ascii_spaces(after_cmd);
        let sep = rest.iter().position(|&b| b == b' ')?;
        let pane_str = std::str::from_utf8(&rest[..sep]).ok()?;
        let pane = pane_str.strip_prefix('%')?.parse::<u32>().ok()?;
        let tail = &rest[sep + 1..];
        let colon = tail.windows(3).position(|w| w == b" : ")?;
        let data = &tail[colon + 3..];
        return Some(TmuxEvent::Output {
            pane,
            data: decode_tmux_data(data),
        });
    }

    let line = trim_dcs(raw);
    let text = String::from_utf8_lossy(line);
    let (cmd, rest) = match text.find(' ') {
        Some(i) => (&text[..i], text[i + 1..].trim_start()),
        None => (text.as_ref(), ""),
    };
    match cmd {
        "%window-add" => Some(TmuxEvent::WindowAdd(parse_window_id(rest)?)),
        "%window-close" => Some(TmuxEvent::WindowClose(parse_window_id(rest)?)),
        "%window-renamed" => {
            let (id, name) = rest.split_once(' ')?;
            Some(TmuxEvent::WindowRenamed(
                parse_window_id(id)?,
                name.to_string(),
            ))
        }
        "%layout-change" => {
            let mut parts = rest.split_whitespace();
            let window = parse_window_id(parts.next()?)?;
            let layout = parts.next()?.to_string();
            Some(TmuxEvent::LayoutChange { window, layout })
        }
        "%window-pane-changed" => {
            let mut parts = rest.split_whitespace();
            let window = parse_window_id(parts.next()?)?;
            let pane = parts.next()?.strip_prefix('%')?.parse::<u32>().ok()?;
            Some(TmuxEvent::ActivePane { window, pane })
        }
        "%session-window-changed" => {
            let mut parts = rest.split_whitespace();
            let _session = parts.next()?;
            let window = parse_window_id(parts.next()?)?;
            Some(TmuxEvent::SessionWindowChanged { window })
        }
        "%session-changed" => {
            let mut parts = rest.split_whitespace();
            let _session = parts.next()?;
            let name = parts.next().unwrap_or("").to_string();
            Some(TmuxEvent::SessionName(name))
        }
        "%exit" => Some(TmuxEvent::Exit(if rest.is_empty() {
            None
        } else {
            Some(rest.to_string())
        })),
        _ => None,
    }
}

fn trim_leading_ascii_spaces(mut s: &[u8]) -> &[u8] {
    while let Some(&b' ') = s.first() {
        s = &s[1..];
    }
    s
}

fn parse_window_id(s: &str) -> Option<u32> {
    s.strip_prefix('@')?.parse::<u32>().ok()
}

/// Decode tmux control-mode escaped output (`\033`, `\015`, `\343`, ...).
pub fn decode_tmux_data(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        if input[i] == b'\\' {
            if i + 3 < input.len() {
                let d = &input[i + 1..i + 4];
                if d.iter().all(|b| (b'0'..=b'7').contains(b)) {
                    let value =
                        (d[0] - b'0') as u16 * 64 + (d[1] - b'0') as u16 * 8 + (d[2] - b'0') as u16;
                    if value <= 255 {
                        out.push(value as u8);
                        i += 4;
                        continue;
                    }
                }
            }
            if i + 1 < input.len() && input[i + 1] == b'\\' {
                out.push(b'\\');
                i += 2;
                continue;
            }
        }
        out.push(input[i]);
        i += 1;
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TmuxSplitDir {
    /// Panes side by side (tmux `{...}` layout).
    Row,
    /// Panes stacked (tmux `[...]` layout).
    Column,
}

#[derive(Debug, Clone, PartialEq)]
pub enum TmuxLayoutNode {
    Leaf {
        pane: u32,
        cols: usize,
        rows: usize,
    },
    Split {
        dir: TmuxSplitDir,
        ratio: f32,
        cols: usize,
        rows: usize,
        first: Box<TmuxLayoutNode>,
        second: Box<TmuxLayoutNode>,
    },
}

impl TmuxLayoutNode {
    pub fn panes(&self, out: &mut Vec<(u32, usize, usize)>) {
        match self {
            TmuxLayoutNode::Leaf { pane, cols, rows } => out.push((*pane, *cols, *rows)),
            TmuxLayoutNode::Split { first, second, .. } => {
                first.panes(out);
                second.panes(out);
            }
        }
    }
}

/// Parse a tmux layout string such as
/// `8205,80x24,0,0{40x24,0,0,0,39x24,41,0,1}`.
pub fn parse_layout(spec: &str) -> Option<TmuxLayoutNode> {
    let body = match spec.split_once(',') {
        Some((checksum, rest)) if checksum.chars().all(|c| c.is_ascii_hexdigit()) => rest,
        _ => spec,
    };
    let mut parser = LayoutParser {
        s: body.as_bytes(),
        i: 0,
    };
    let (node, _w, _h) = parser.parse_node()?;
    if parser.i != parser.s.len() {
        return None;
    }
    Some(node)
}

struct LayoutParser<'a> {
    s: &'a [u8],
    i: usize,
}

impl LayoutParser<'_> {
    fn peek(&self) -> Option<u8> {
        self.s.get(self.i).copied()
    }

    fn expect(&mut self, byte: u8) -> Option<()> {
        if self.peek()? == byte {
            self.i += 1;
            Some(())
        } else {
            None
        }
    }

    fn parse_num(&mut self) -> Option<usize> {
        let start = self.i;
        while self.peek().is_some_and(|b| b.is_ascii_digit()) {
            self.i += 1;
        }
        if self.i == start {
            return None;
        }
        std::str::from_utf8(&self.s[start..self.i]).ok()?.parse().ok()
    }

    fn parse_dims(&mut self) -> Option<(usize, usize)> {
        let w = self.parse_num()?;
        self.expect(b'x')?;
        let h = self.parse_num()?;
        Some((w, h))
    }

    fn parse_node(&mut self) -> Option<(TmuxLayoutNode, usize, usize)> {
        let (w, h) = self.parse_dims()?;
        self.expect(b',')?;
        let _x = self.parse_num()?;
        self.expect(b',')?;
        let _y = self.parse_num()?;
        match self.peek()? {
            b',' => {
                self.i += 1;
                let pane = self.parse_num()? as u32;
                Some((
                    TmuxLayoutNode::Leaf {
                        pane,
                        cols: w,
                        rows: h,
                    },
                    w,
                    h,
                ))
            }
            b'{' | b'[' => {
                let open = self.s[self.i];
                self.i += 1;
                let dir = if open == b'{' {
                    TmuxSplitDir::Row
                } else {
                    TmuxSplitDir::Column
                };
                let mut children = Vec::new();
                loop {
                    children.push(self.parse_node()?);
                    match self.peek()? {
                        b',' => self.i += 1,
                        b'}' | b']' => {
                            self.i += 1;
                            break;
                        }
                        _ => return None,
                    }
                }
                let node = combine_children(children, dir)?;
                Some((node, w, h))
            }
            _ => None,
        }
    }
}

fn combine_children(
    children: Vec<(TmuxLayoutNode, usize, usize)>,
    dir: TmuxSplitDir,
) -> Option<TmuxLayoutNode> {
    if children.is_empty() {
        return None;
    }
    let mut iter = children.into_iter();
    let (mut node, mut node_w, mut node_h) = iter.next()?;
    let mut rest: Vec<(TmuxLayoutNode, usize, usize)> = iter.collect();
    // Fold right-to-left so the first child stays on the left/top.
    while let Some((next, next_w, next_h)) = rest.pop() {
        let first_size = match dir {
            TmuxSplitDir::Row => node_w,
            TmuxSplitDir::Column => node_h,
        };
        let next_size = match dir {
            TmuxSplitDir::Row => next_w,
            TmuxSplitDir::Column => next_h,
        };
        let total = (first_size + next_size).max(1) as f32;
        let ratio = (first_size as f32 / total).clamp(0.05, 0.95);
        let cols = match dir {
            TmuxSplitDir::Row => node_w + next_w,
            TmuxSplitDir::Column => node_w.max(next_w),
        };
        let rows = match dir {
            TmuxSplitDir::Row => node_h.max(next_h),
            TmuxSplitDir::Column => node_h + next_h,
        };
        node = TmuxLayoutNode::Split {
            dir,
            ratio,
            cols,
            rows,
            first: Box::new(node),
            second: Box::new(next),
        };
        node_w = cols;
        node_h = rows;
    }
    Some(node)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_output_events_and_escapes() {
        let mut parser = TmuxParser::new();
        let events = parser.feed(b"%output %0 hello\\015\\012\\033[1mworld\r\n%output %12 \\033M\r\n");
        assert_eq!(
            events,
            vec![
                TmuxEvent::Output {
                    pane: 0,
                    data: b"hello\r\n\x1b[1mworld".to_vec()
                },
                TmuxEvent::Output {
                    pane: 12,
                    data: b"\x1bM".to_vec()
                },
            ]
        );
    }

    #[test]
    fn parses_window_and_layout_events() {
        let mut parser = TmuxParser::new();
        let events = parser.feed(
            b"%window-add @0\r\n%window-renamed @0 tmux\r\n%layout-change @0 8205,80x24,0,0{40x24,0,0,0,39x24,41,0,1} 8205,80x24,0,0{40x24,0,0,0,39x24,41,0,1} *\r\n%window-pane-changed @0 %1\r\n%session-changed $0 main\r\n%window-close @0\r\n%exit\r\n",
        );
        assert_eq!(
            events,
            vec![
                TmuxEvent::WindowAdd(0),
                TmuxEvent::WindowRenamed(0, "tmux".into()),
                TmuxEvent::LayoutChange {
                    window: 0,
                    layout: "8205,80x24,0,0{40x24,0,0,0,39x24,41,0,1}".into()
                },
                TmuxEvent::ActivePane { window: 0, pane: 1 },
                TmuxEvent::SessionName("main".into()),
                TmuxEvent::WindowClose(0),
                TmuxEvent::Exit(None),
            ]
        );

        // Command output between %begin/%end becomes a Block event, preserving
        // ANSI escapes and blank lines (needed for capture-pane -e).
        let events = parser.feed(
            b"%begin 1 2 1\r\n\x1b[32m@0 b25d,80x24,0,0,0 1 bash\r\n\r\n%end 1 2 1\r\n",
        );
        assert_eq!(
            events,
            vec![TmuxEvent::Block {
                lines: vec![
                    b"\x1b[32m@0 b25d,80x24,0,0,0 1 bash".to_vec(),
                    Vec::new(),
                ],
                error: false,
            }]
        );
    }

    #[test]
    fn parses_horizontal_and_vertical_layouts() {
        let layout = parse_layout("8205,80x24,0,0{40x24,0,0,0,39x24,41,0,1}").unwrap();
        let mut panes = Vec::new();
        layout.panes(&mut panes);
        assert_eq!(panes, vec![(0, 40, 24), (1, 39, 24)]);
        match &layout {
            TmuxLayoutNode::Split { dir, ratio, .. } => {
                assert_eq!(*dir, TmuxSplitDir::Row);
                assert!((ratio - 40.0 / 79.0).abs() < 0.01, "ratio {ratio}");
            }
            _ => panic!("expected split"),
        }

        let layout = parse_layout("abcd,80x24,0,0[80x12,0,0,0,80x11,0,13,1]").unwrap();
        let mut panes = Vec::new();
        layout.panes(&mut panes);
        assert_eq!(panes, vec![(0, 80, 12), (1, 80, 11)]);
        match &layout {
            TmuxLayoutNode::Split { dir, ratio, .. } => {
                assert_eq!(*dir, TmuxSplitDir::Column);
                assert!((ratio - 12.0 / 23.0).abs() < 0.01, "ratio {ratio}");
            }
            _ => panic!("expected split"),
        }

        // Nested layout: left pane and two stacked panes on the right.
        let nested = parse_layout("0000,80x24,0,0{39x24,0,0,0,40x24,40,0[40x12,40,0,1,40x11,40,13,2]}").unwrap();
        let mut panes = Vec::new();
        nested.panes(&mut panes);
        assert_eq!(panes, vec![(0, 39, 24), (1, 40, 12), (2, 40, 11)]);
    }

    #[test]
    fn preserves_raw_utf8_split_across_output_lines() {
        // '日' = E6 97 A5, '本' = E6 9C AC, '語' = E8 AA 9E.
        // Split right inside '本' across two %output lines (as tmux -CC does
        // when streaming Claude Code output) and also test %extended-output.
        let jp = "日本語テスト".as_bytes();
        let split = 4; // inside '本' (after E6)
        let mut stream = Vec::new();
        stream.extend_from_slice(b"%output %0 ");
        stream.extend_from_slice(&jp[..split]);
        stream.extend_from_slice(b"\r\n%output %0 ");
        stream.extend_from_slice(&jp[split..]);
        stream.extend_from_slice(b"\r\n%extended-output %0 12 : ");
        stream.extend_from_slice(b"\\343\\201\\202"); // octal-escaped 'あ'
        stream.extend_from_slice(b"\r\n");

        let mut parser = TmuxParser::new();
        let events = parser.feed(&stream);
        let mut combined = Vec::new();
        for ev in events {
            if let TmuxEvent::Output { pane, data } = ev {
                assert_eq!(pane, 0);
                combined.extend_from_slice(&data);
            }
        }
        assert_eq!(
            std::str::from_utf8(&combined).expect("reconstructed UTF-8 must be valid"),
            "日本語テストあ"
        );
    }
}
