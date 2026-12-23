//! PTY-backed terminal session: VT state, iTerm2 protocol state, I/O and input.

pub mod input;
pub mod render;

use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use gpui::{
    Bounds, ClipboardItem, Context, Font, FontFeatures, FontStyle, FontWeight, Modifiers,
    MouseButton, Pixels, Point, RenderImage, SharedString, Task, Window, px,
};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
use rio_vt::ansi::{ClearMode, CursorShape};
use rio_vt::performer::handler::Handler;
use rio_vt::config::colors::ColorRgb;
use rio_vt::crosswords::grid::Scroll;
use rio_vt::crosswords::pos::{Column, Direction, Line, Pos, Side};
use rio_vt::crosswords::search::{RegexIter, RegexSearch};
use rio_vt::crosswords::{Crosswords, CrosswordsSize, Mode};
use rio_vt::event::{EventListener, ProgressState, RioEvent, WindowId};
use rio_vt::performer::handler::Processor;
use rio_vt::selection::{Selection, SelectionType};

use crate::iterm2::{CAPABILITIES, Iterm2Event, Iterm2Filter, PromptKind, Segment};
use crate::theme::{Rgb, Theme};
use crate::tmux::{DCS_PREFIX, TmuxEvent, TmuxParser};

#[derive(Clone, Copy, Debug)]
pub struct CellMetrics {
    pub width: Pixels,
    pub height: Pixels,
    pub font_size: Pixels,
    pub scale: f32,
}

/// Measure the monospace cell box for a font.
pub fn compute_cell_metrics(
    window: &Window,
    font_family: &SharedString,
    font_size: Pixels,
    line_height_ratio: f32,
) -> CellMetrics {
    let font = Font {
        family: font_family.clone(),
        weight: FontWeight::NORMAL,
        style: FontStyle::Normal,
        features: FontFeatures::default(),
        fallbacks: None,
    };
    let fid = window.text_system().resolve_font(&font);
    let width = window
        .text_system()
        .advance(fid, font_size, 'm')
        .map(|s| s.width)
        .unwrap_or_else(|_| px(f32::from(font_size) * 0.6));
    let height = px((f32::from(font_size) * line_height_ratio).round());
    CellMetrics { width, height, font_size, scale: window.scale_factor() }
}

/// Collects terminal events emitted by the VT engine.
#[derive(Clone)]
pub struct Listener {
    events: Arc<Mutex<Vec<RioEvent>>>,
}

impl EventListener for Listener {
    fn send_event(&self, event: RioEvent, _window: WindowId) {
        if let Ok(mut queue) = self.events.lock() {
            queue.push(event);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MarkKind {
    /// Shell prompt start (`OSC 133;A`).
    Prompt,
    /// Command output start (`OSC 133;C`).
    Command,
    /// User mark (`OSC 1337;SetMark`).
    User,
}

/// Command lifecycle status derived from OSC 133 shell integration marks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TabStatus {
    Running,
    Success,
    Error(i32),
}

/// Recorded command execution span from OSC 133 shell integration marks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CommandBlock {
    pub prompt_abs_line: i64,
    pub output_start_abs_line: i64,
    pub output_end_abs_line: Option<i64>,
    pub exit_code: Option<i32>,
    pub duration_ms: Option<u64>,
}

/// Clickable target resolved under Cmd+Click.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClickTarget {
    Url(String),
    File {
        path: PathBuf,
        line: Option<usize>,
        col: Option<usize>,
    },
}

/// Progress reported by a program through OSC 9;4.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Progress {
    pub state: ProgressState,
    pub percent: Option<u8>,
}

/// A search match in stable absolute grid coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SearchMatch {
    pub abs_start: i64,
    pub start_col: usize,
    pub abs_end: i64,
    pub end_col: usize,
}

/// A note attached to a range of cells on a line (OSC 1337 annotations).
#[derive(Clone, Debug)]
pub struct Annotation {
    pub abs_line: i64,
    pub col: usize,
    pub length: usize,
    pub message: String,
    pub hidden: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct Mark {
    /// Absolute line index in the scrollback ring (`lines_evicted + history + line`).
    pub abs_line: i64,
    pub kind: MarkKind,
}

/// Everything needed to start a shell session.
#[derive(Clone, Debug)]
pub struct SpawnOptions {
    pub shell: Option<String>,
    pub command: Option<Vec<String>>,
    pub cwd: Option<PathBuf>,
    pub cols: usize,
    pub rows: usize,
    pub cell_width: f32,
    pub cell_height: f32,
    pub scrollback: usize,
    /// Extra environment variables (used for zsh shell-integration bootstrap).
    pub env: Vec<(String, String)>,
    pub theme: Theme,
    pub cursor_blink: bool,
    /// Initial badge text (from a profile).
    pub badge: Option<String>,
    /// Auto-notify when a background command finishes after >= N seconds (0 = off).
    pub notify_after_secs: u64,
}

struct PtyParts {
    master: Box<dyn MasterPty + Send>,
    child: Box<dyn Child + Send + Sync>,
    reader: Box<dyn Read + Send>,
    writer: Box<dyn Write + Send>,
}

fn spawn_pty(opts: &SpawnOptions) -> anyhow::Result<PtyParts> {
    let pty_system = native_pty_system();
    let rows = opts.rows.max(1) as u16;
    let cols = opts.cols.max(2) as u16;
    let pair = pty_system.openpty(PtySize {
        rows,
        cols,
        pixel_width: (cols as f32 * opts.cell_width).round() as u16,
        pixel_height: (rows as f32 * opts.cell_height).round() as u16,
    })?;

    let mut cmd = if let Some(argv) = &opts.command {
        if argv.is_empty() {
            anyhow::bail!("empty command");
        }
        let mut c = CommandBuilder::new(&argv[0]);
        for arg in &argv[1..] {
            c.arg(arg);
        }
        c
    } else {
        let shell = opts
            .shell
            .clone()
            .filter(|s| !s.is_empty())
            .or_else(|| std::env::var("SHELL").ok().filter(|s| !s.is_empty()))
            .unwrap_or_else(|| "/bin/zsh".into());
        let mut c = CommandBuilder::new(&shell);
        let name = std::path::Path::new(&shell)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if matches!(name.as_str(), "zsh" | "bash" | "fish" | "sh" | "ksh" | "tcsh") {
            c.arg("-l");
        }
        c
    };

    // Advertise iTerm2 compatibility so iTerm2-aware tools and shell
    // integration scripts take their iTerm2 paths.
    // Do not leak a parent herdr/tmux multiplexer environment into the
    // spawned shell: programs like `herdr` refuse to start nested, and a
    // stale SSH_AUTH_SOCK would point at the outer multiplexer's agent.
    for key in [
        "HERDR_ENV",
        "HERDR_PANE_ID",
        "HERDR_SESSION",
        "HERDR_SOCKET_PATH",
        "HERDR_TAB_ID",
        "HERDR_WORKSPACE_ID",
        "HERDR_BIN_PATH",
        "HERDR_CONFIG_PATH",
    ] {
        cmd.env_remove(key);
    }
    if std::env::var("SSH_AUTH_SOCK")
        .ok()
        .is_some_and(|value| value.contains("herdr"))
    {
        cmd.env_remove("SSH_AUTH_SOCK");
    }
    cmd.env("TERM", "xterm-256color");
    cmd.env("COLORTERM", "truecolor");
    cmd.env("TERM_PROGRAM", "iTerm.app");
    cmd.env("TERM_PROGRAM_VERSION", "3.5.14");
    cmd.env("LC_TERMINAL", "iTerm2");
    cmd.env("LC_TERMINAL_VERSION", "3.5.14");
    cmd.env("TERM_FEATURES", CAPABILITIES);
    cmd.env("ITERM_SESSION_ID", format!("w0t0p0:{:08X}-0000-4000-8000-000000000000", std::process::id()));
    // GUI apps launched from Finder/Dock/Spotlight inherit no LANG/LC_CTYPE,
    // which drops shells, tmux, and CLI tools back to 7-bit POSIX C locale and
    // garbles multi-byte UTF-8 (Japanese). Ensure a UTF-8 locale is always set.
    let has_utf8_locale = ["LC_ALL", "LC_CTYPE", "LANG"].iter().any(|key| {
        std::env::var(key)
            .ok()
            .is_some_and(|v| v.to_ascii_uppercase().contains("UTF-8") || v.to_ascii_uppercase().contains("UTF8"))
    });
    if !has_utf8_locale {
        cmd.env("LANG", "en_US.UTF-8");
        cmd.env("LC_CTYPE", "UTF-8");
    }
    for (k, v) in &opts.env {
        cmd.env(k, v);
    }
    if let Some(cwd) = &opts.cwd {
        if cwd.is_dir() {
            cmd.cwd(cwd);
        }
    }

    let child = pair.slave.spawn_command(cmd)?;
    drop(pair.slave);
    let reader = pair.master.try_clone_reader()?;
    let writer = pair.master.take_writer()?;
    Ok(PtyParts { master: pair.master, child, reader, writer })
}

pub struct TerminalSession {
    pub term: Crosswords<Listener>,
    processor: Processor,
    filter: Iterm2Filter,
    listener: Listener,
    master: Option<Box<dyn MasterPty + Send>>,
    child: Option<Box<dyn Child + Send + Sync>>,
    writer_tx: Option<flume::Sender<Vec<u8>>>,

    pub title: String,
    pub cwd: Option<PathBuf>,
    pub git_branch: Option<String>,
    pub remote_host: Option<(Option<String>, String)>,
    pub user_vars: HashMap<String, String>,
    pub shell_integration: Option<(String, Option<String>)>,
    pub badge: Option<String>,
    pub highlight_cursor_line: bool,
    pub cursor_shape_override: Option<CursorShape>,
    pub marks: Vec<Mark>,
    pub command_blocks: Vec<CommandBlock>,
    last_prompt_abs_line: Option<i64>,
    pub annotations: Vec<Annotation>,
    pub open_annotation: Option<usize>,
    pub last_exit_code: Option<i32>,
    pub images: HashMap<u64, Arc<RenderImage>>,
    pub cols: usize,
    pub rows: usize,
    pub cell_width: f32,
    pub cell_height: f32,
    pub exited: bool,
    pub error: Option<String>,
    pub bell_count: u64,
    pub attention: bool,
    pub last_notification: Option<(String, String)>,
    pub tab_status: Option<TabStatus>,
    pub command_started_at: Option<std::time::Instant>,
    pub notify_after_secs: u64,
    pub theme: Theme,
    pub cursor_blink: bool,
    pub blink_on: bool,
    blink_active: bool,
    blink_task: Option<Task<()>>,
    pub last_activity: std::time::Instant,
    /// Runtime palette overrides from `OSC 1337;SetColors`.
    pub color_overrides: HashMap<String, Rgb>,
    /// Tab color from `OSC 1337;SetColors=tab=...`.
    pub tab_color: Option<Rgb>,
    /// Progress bar from OSC 9;4.
    pub progress: Option<Progress>,
    pub cell_scale: f32,
    /// When this session is a tmux pane: (tmux pane number, controller writer).
    tmux_pane: Option<(u32, flume::Sender<Vec<u8>>)>,
    /// When this session runs tmux in control mode (`tmux -CC`).
    control_mode: bool,
    tmux_parser: TmuxParser,
    tmux_events: Vec<TmuxEvent>,
    probe_buf: Vec<u8>,
}

impl TerminalSession {
    pub fn new(opts: &SpawnOptions, cx: &mut Context<Self>) -> Self {
        let cols = opts.cols.max(2);
        let rows = opts.rows.max(1);
        let cell_width = opts.cell_width.max(1.0);
        let cell_height = opts.cell_height.max(1.0);
        let listener = Listener { events: Arc::new(Mutex::new(Vec::new())) };
        let size = make_size(cols, rows, cell_width, cell_height);
        let term = Crosswords::new(
            size,
            CursorShape::Block,
            listener.clone(),
            WindowId::from(0),
            0,
            opts.scrollback.max(100),
        );

        let initial_branch = opts.cwd.as_deref().and_then(git_branch_for_dir);
        let mut session = Self {
            term,
            processor: Processor::default(),
            filter: Iterm2Filter::new(),
            listener,
            master: None,
            child: None,
            writer_tx: None,
            title: String::new(),
            cwd: opts.cwd.clone(),
            git_branch: initial_branch,
            remote_host: None,
            user_vars: HashMap::new(),
            shell_integration: None,
            badge: opts.badge.clone(),
            highlight_cursor_line: false,
            cursor_shape_override: None,
            marks: Vec::new(),
            command_blocks: Vec::new(),
            last_prompt_abs_line: None,
            annotations: Vec::new(),
            open_annotation: None,
            last_exit_code: None,
            images: HashMap::new(),
            cols,
            rows,
            cell_width,
            cell_height,
            exited: false,
            error: None,
            bell_count: 0,
            attention: false,
            last_notification: None,
            tab_status: None,
            command_started_at: None,
            notify_after_secs: opts.notify_after_secs,
            theme: opts.theme.clone(),
            cursor_blink: opts.cursor_blink,
            blink_on: true,
            blink_active: true,
            blink_task: None,
            last_activity: std::time::Instant::now(),
            color_overrides: HashMap::new(),
            tab_color: None,
            progress: None,
            cell_scale: 2.0,
            tmux_pane: None,
            control_mode: false,
            tmux_parser: TmuxParser::new(),
            tmux_events: Vec::new(),
            probe_buf: Vec::new(),
        };

        match spawn_pty(opts) {
            Ok(parts) => {
                session.master = Some(parts.master);
                session.child = Some(parts.child);
                let (write_tx, write_rx) = flume::unbounded::<Vec<u8>>();
                session.writer_tx = Some(write_tx);
                let mut writer = parts.writer;
                std::thread::spawn(move || {
                    while let Ok(bytes) = write_rx.recv() {
                        if writer.write_all(&bytes).is_err() {
                            break;
                        }
                        let _ = writer.flush();
                    }
                });

                let (read_tx, read_rx) = flume::unbounded::<Vec<u8>>();
                let mut reader = parts.reader;
                std::thread::spawn(move || {
                    let mut buf = [0u8; 32 * 1024];
                    loop {
                        match reader.read(&mut buf) {
                            Ok(0) | Err(_) => break,
                            Ok(n) => {
                                if read_tx.send(buf[..n].to_vec()).is_err() {
                                    break;
                                }
                            }
                        }
                    }
                });

                cx.spawn(async move |this, cx| {
                    // Drain bursts of queued PTY chunks in one update so fast
                    // output does not trigger redundant repaints per chunk.
                    const MAX_BATCH_BYTES: usize = 256 * 1024;
                    while let Ok(first) = read_rx.recv_async().await {
                        let mut batch = first;
                        while batch.len() < MAX_BATCH_BYTES {
                            match read_rx.try_recv() {
                                Ok(next) => batch.extend_from_slice(&next),
                                Err(_) => break,
                            }
                        }
                        let updated = this.update(cx, |session, cx| {
                            session.feed(&batch, cx);
                            cx.notify();
                        });
                        if updated.is_err() {
                            return;
                        }
                    }
                    let _ = this.update(cx, |session, cx| {
                        session.on_pty_closed();
                        cx.notify();
                    });
                })
                .detach();
            }
            Err(err) => {
                session.error = Some(format!("failed to start shell: {err:#}"));
                session.exited = true;
            }
        }

        session.sync_blink_task(cx);

        session
    }

    /// Create a terminal session that mirrors one tmux pane in control mode.
    /// Output arrives via [`TerminalSession::feed`]; input is forwarded to
    /// tmux with `send-keys -H` over `control`.
    #[allow(clippy::too_many_arguments)]
    pub fn new_tmux_pane(
        pane: u32,
        control: flume::Sender<Vec<u8>>,
        cols: usize,
        rows: usize,
        cell_width: f32,
        cell_height: f32,
        scrollback: usize,
        theme: Theme,
        cursor_blink: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        let cols = cols.max(2);
        let rows = rows.max(1);
        let cell_width = cell_width.max(1.0);
        let cell_height = cell_height.max(1.0);
        let listener = Listener { events: Arc::new(Mutex::new(Vec::new())) };
        let size = make_size(cols, rows, cell_width, cell_height);
        let term = Crosswords::new(
            size,
            CursorShape::Block,
            listener.clone(),
            WindowId::from(0),
            0,
            scrollback.max(100),
        );
        let session = Self {
            term,
            processor: Processor::default(),
            filter: Iterm2Filter::new(),
            listener,
            master: None,
            child: None,
            writer_tx: None,
            title: String::new(),
            cwd: None,
            git_branch: None,
            remote_host: None,
            user_vars: HashMap::new(),
            shell_integration: None,
            badge: None,
            highlight_cursor_line: false,
            cursor_shape_override: None,
            marks: Vec::new(),
            command_blocks: Vec::new(),
            last_prompt_abs_line: None,
            annotations: Vec::new(),
            open_annotation: None,
            last_exit_code: None,
            images: HashMap::new(),
            cols,
            rows,
            cell_width,
            cell_height,
            exited: false,
            error: None,
            bell_count: 0,
            attention: false,
            last_notification: None,
            tab_status: None,
            command_started_at: None,
            notify_after_secs: 0,
            theme,
            cursor_blink,
            blink_on: true,
            blink_active: false,
            blink_task: None,
            last_activity: std::time::Instant::now(),
            color_overrides: HashMap::new(),
            tab_color: None,
            progress: None,
            cell_scale: 2.0,
            tmux_pane: Some((pane, control)),
            control_mode: false,
            tmux_parser: TmuxParser::new(),
            tmux_events: Vec::new(),
            probe_buf: Vec::new(),
        };
        let mut session = session;
        session.sync_blink_task(cx);
        session
    }

    /// Clear completed command status dots (Success / Error) once the user
    /// views the tab, while preserving a `Running` indicator.
    pub fn clear_completed_status(&mut self) {
        if !matches!(self.tab_status, Some(TabStatus::Running)) {
            self.tab_status = None;
        }
    }

    /// Enable or disable cursor blinking on this session, starting or stopping
    /// the background blink timer accordingly.
    pub fn set_cursor_blink(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.cursor_blink == enabled {
            return;
        }
        self.cursor_blink = enabled;
        self.blink_on = true;
        self.sync_blink_task(cx);
    }

    #[cfg(test)]
    pub fn has_blink_task(&self) -> bool {
        self.blink_task.is_some()
    }

    /// Mark whether this pane is currently the focused, visible active pane.
    /// Background/unfocused panes stop their blink timers to avoid idle wakes.
    pub fn set_blink_active(&mut self, active: bool, cx: &mut Context<Self>) {
        if self.blink_active == active {
            return;
        }
        self.blink_active = active;
        if active {
            self.blink_on = true;
        }
        self.sync_blink_task(cx);
    }

    fn sync_blink_task(&mut self, cx: &mut Context<Self>) {
        if self.cursor_blink && self.blink_active && !self.exited {
            if self.blink_task.is_none() {
                self.blink_task = Some(cx.spawn(async move |this, cx| {
                    loop {
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(530))
                            .await;
                        let alive = this.update(cx, |session, cx| {
                            if !session.cursor_blink || !session.blink_active || session.exited {
                                return;
                            }
                            session.blink_on = !session.blink_on;
                            cx.notify();
                        });
                        if alive.is_err() {
                            break;
                        }
                    }
                }));
            }
        } else {
            self.blink_task = None;
        }
    }

    /// Channel to write raw bytes to this session's PTY (used by tmux panes
    /// to send control-mode commands to the tmux client).
    pub fn writer_channel(&self) -> Option<flume::Sender<Vec<u8>>> {
        self.writer_tx.clone()
    }

    pub fn is_control_mode(&self) -> bool {
        self.control_mode
    }

    pub fn take_tmux_events(&mut self) -> Vec<TmuxEvent> {
        std::mem::take(&mut self.tmux_events)
    }

    /// Leave tmux control mode and resume normal terminal processing.
    pub fn exit_tmux_control(&mut self) {
        self.control_mode = false;
        self.tmux_parser.clear();
        self.tmux_events.clear();
        self.probe_buf.clear();
    }

    /// Reset the cursor blink phase on user activity.
    fn touch(&mut self) {
        self.blink_on = true;
        self.last_activity = std::time::Instant::now();
    }

    /// Whether the program asked for mouse reporting.
    pub fn mouse_reporting(&self) -> bool {
        in_mouse_mode(self.term.mode())
    }

    // ------------------------------------------------------------------
    // I/O
    // ------------------------------------------------------------------

    pub fn write_bytes(&self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        if let Some((pane, control)) = &self.tmux_pane {
            // Forward input to tmux as `send-keys -H <hex bytes>`.
            for chunk in bytes.chunks(256) {
                let hex: Vec<String> = chunk.iter().map(|b| format!("{b:02x}")).collect();
                let command = format!("send-keys -t %{pane} -H {}\n", hex.join(" "));
                let _ = control.send(command.into_bytes());
            }
            return;
        }
        if let Some(tx) = &self.writer_tx {
            let _ = tx.send(bytes.to_vec());
        }
    }

    /// Feed raw PTY output through the iTerm2 filter and VT parser.
    ///
    /// For a session running `tmux -CC`, the `DCS 1000p` handshake switches
    /// the session into tmux control mode: subsequent output is parsed into
    /// [`TmuxEvent`]s instead of being rendered.
    pub fn feed(&mut self, bytes: &[u8], cx: &mut Context<Self>) {
        if self.control_mode {
            let events = self.tmux_parser.feed(bytes);
            self.tmux_events.extend(events);
            return;
        }
        if self.tmux_pane.is_none() {
            let data = if self.probe_buf.is_empty() {
                bytes.to_vec()
            } else {
                let mut data = std::mem::take(&mut self.probe_buf);
                data.extend_from_slice(bytes);
                data
            };
            if let Some(pos) = find_bytes(&data, DCS_PREFIX) {
                if pos > 0 {
                    self.feed_normal(&data[..pos], cx);
                }
                self.control_mode = true;
                self.tmux_parser = TmuxParser::new();
                let events = self.tmux_parser.feed(&data[pos + DCS_PREFIX.len()..]);
                self.tmux_events.extend(events);
                return;
            }
            let keep = longest_prefix_suffix(&data, DCS_PREFIX);
            let split = data.len() - keep;
            if split > 0 {
                self.feed_normal(&data[..split], cx);
            }
            if keep > 0 {
                self.probe_buf = data[split..].to_vec();
            }
            return;
        }
        self.feed_normal(bytes, cx);
    }

    fn feed_normal(&mut self, bytes: &[u8], cx: &mut Context<Self>) {
        if !bytes.is_empty() {
            self.touch();
        }
        let segments = self.filter.feed_segments(bytes);
        for segment in segments {
            match segment {
                Segment::Bytes(out) => {
                    if !out.is_empty() {
                        self.processor.advance(&mut self.term, &out);
                    }
                }
                Segment::Event(event) => self.handle_iterm2_event(event, cx),
            }
        }
        self.handle_rio_events(cx);
        self.term.damage_event_in_flight = false;
        self.trim_marks();
        self.trim_command_blocks();
        self.trim_annotations();
    }

    fn trim_command_blocks(&mut self) {
        let min_abs = self.term.lines_evicted() as i64;
        if self
            .command_blocks
            .first()
            .is_some_and(|b| b.output_end_abs_line.unwrap_or(b.output_start_abs_line) < min_abs)
        {
            self.command_blocks.retain(|b| {
                b.output_end_abs_line.unwrap_or(b.output_start_abs_line) >= min_abs
            });
        }
    }

    /// Update `cwd` and refresh the cached Git branch without spawning any subprocess.
    pub fn set_cwd(&mut self, dir: Option<PathBuf>) {
        if self.cwd == dir {
            return;
        }
        self.git_branch = dir.as_deref().and_then(git_branch_for_dir);
        self.cwd = dir;
    }

    fn trim_annotations(&mut self) {
        let min_abs = self.term.lines_evicted() as i64;
        if !self.annotations.first().is_some_and(|a| a.abs_line < min_abs) {
            return;
        }
        let old_open = self.open_annotation;
        let open_removed = old_open.is_some_and(|idx| {
            self.annotations
                .get(idx)
                .is_some_and(|a| a.abs_line < min_abs)
        });
        let mut removed_before_open = 0usize;
        let mut kept = Vec::with_capacity(self.annotations.len());
        for (idx, annotation) in self.annotations.drain(..).enumerate() {
            if annotation.abs_line >= min_abs {
                kept.push(annotation);
            } else if old_open.is_some_and(|open| idx < open) {
                removed_before_open += 1;
            }
        }
        self.annotations = kept;
        self.open_annotation = if open_removed {
            None
        } else {
            old_open.map(|open| open - removed_before_open)
        };
    }

    fn on_pty_closed(&mut self) {
        self.exited = true;
        self.blink_task = None;
        if let Some(child) = &mut self.child {
            let _ = child.try_wait();
        }
    }

    fn trim_marks(&mut self) {
        let min_abs = self.term.lines_evicted() as i64;
        if self.marks.first().is_some_and(|m| m.abs_line < min_abs) {
            self.marks.retain(|m| m.abs_line >= min_abs);
        }
    }

    fn current_abs_line(&self) -> i64 {
        let base = self.term.lines_evicted() as i64 + self.term.history_size() as i64;
        base + self.term.cursor().pos.row.0 as i64
    }

    fn push_mark(&mut self, kind: MarkKind) {
        let abs_line = self.current_abs_line();
        if let Some(last) = self.marks.last_mut() {
            if last.abs_line == abs_line && last.kind == kind {
                return;
            }
        }
        self.marks.push(Mark { abs_line, kind });
        self.marks.sort_by_key(|m| m.abs_line);
    }

    fn handle_iterm2_event(&mut self, event: Iterm2Event, cx: &mut Context<Self>) {
        match event {
            Iterm2Event::SetMark => self.push_mark(MarkKind::User),
            Iterm2Event::CurrentDir(dir) => self.set_cwd(Some(PathBuf::from(dir))),
            Iterm2Event::RemoteHost { user, host } => self.remote_host = Some((user, host)),
            Iterm2Event::SetUserVar { name, value } => {
                self.user_vars.insert(name, value);
            }
            Iterm2Event::ShellIntegrationVersion { version, shell } => {
                self.shell_integration = Some((version, shell));
            }
            Iterm2Event::ClearScrollback => {
                self.term.clear_saved_history();
                self.trim_marks();
                self.trim_command_blocks();
                self.trim_annotations();
            }
            Iterm2Event::Copy(text) => {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
            }
            Iterm2Event::SetColors(pairs) => {
                for (key, value) in pairs {
                    if key == "tab" {
                        if value == "default" {
                            self.tab_color = None;
                        } else if let Some(color) = parse_color_value(&value, &self.theme) {
                            self.tab_color = Some(color);
                        }
                    } else if key == "preset" {
                        // Changing color presets at runtime is not supported.
                    } else if let Some(color) = parse_color_value(&value, &self.theme) {
                        self.color_overrides.insert(key, color);
                    }
                }
            }
            Iterm2Event::ReportCellSize => {
                let reply = format!(
                    "\x1b]1337;ReportCellSize={};{};{}\x1b\\",
                    compact_float(self.cell_height),
                    compact_float(self.cell_width),
                    compact_float(self.cell_scale),
                );
                self.write_bytes(reply.as_bytes());
            }
            Iterm2Event::StealFocus => {
                cx.activate(true);
            }
            Iterm2Event::ReportVariable(name) => {
                let value: Option<String> = match name.as_str() {
                    "session.name" => Some(self.display_title()),
                    "session.path" => self.cwd.as_ref().map(|p| p.to_string_lossy().into_owned()),
                    "session.columns" => Some(self.cols.to_string()),
                    "session.rows" => Some(self.rows.to_string()),
                    "session.width" => Some((self.cols as f32 * self.cell_width).round().to_string()),
                    "session.height" => Some((self.rows as f32 * self.cell_height).round().to_string()),
                    _ => None,
                };
                if let Some(value) = value {
                    let reply = format!(
                        "\x1b]1337;ReportVariable={}\x1b\\",
                        STANDARD.encode(value.as_bytes())
                    );
                    self.write_bytes(reply.as_bytes());
                }
            }
            Iterm2Event::CopyCaptureComplete { name: _, text } => {
                let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
                cx.write_to_clipboard(ClipboardItem::new_string(normalized));
            }
            Iterm2Event::AddAnnotation { message, length, x, y, hidden } => {
                let base = self.term.lines_evicted() as i64 + self.term.history_size() as i64;
                let (col, abs_line) = if let (Some(x), Some(y)) = (x, y) {
                    let offset = self.term.display_offset() as i64;
                    (x.max(0) as usize, base - offset + y)
                } else {
                    let cursor = self.term.cursor();
                    (cursor.pos.col.0, base + cursor.pos.row.0 as i64)
                };
                let col = col.min(self.cols.saturating_sub(1));
                let length = length
                    .unwrap_or_else(|| self.cols.saturating_sub(col).max(1))
                    .max(1);
                self.annotations.push(Annotation {
                    abs_line,
                    col,
                    length,
                    message,
                    hidden,
                });
                if !hidden {
                    self.open_annotation = Some(self.annotations.len() - 1);
                }
            }
            Iterm2Event::RequestAttention(kind) => {
                self.attention = !matches!(kind, crate::iterm2::Attention::No);
                crate::macos::request_attention(kind);
            }
            Iterm2Event::Badge(text) => {
                self.badge = if text.is_empty() { None } else { Some(text) };
            }
            Iterm2Event::HighlightCursorLine(on) => self.highlight_cursor_line = on,
            Iterm2Event::CursorShape(shape) => {
                self.cursor_shape_override = match shape {
                    0 => Some(CursorShape::Block),
                    1 => Some(CursorShape::Beam),
                    2 => Some(CursorShape::Underline),
                    _ => None,
                };
            }
            Iterm2Event::Capabilities => {
                let reply = format!("\x1b]1337;Capabilities={CAPABILITIES}\x1b\\");
                self.write_bytes(reply.as_bytes());
            }
            Iterm2Event::Prompt(kind) => match kind {
                PromptKind::PromptStart => {
                    self.push_mark(MarkKind::Prompt);
                    self.last_prompt_abs_line = Some(self.current_abs_line());
                }
                PromptKind::CommandStart => {
                    self.push_mark(MarkKind::Command);
                    let cur = self.current_abs_line();
                    let prompt_line = self.last_prompt_abs_line.unwrap_or(cur);
                    self.command_blocks.push(CommandBlock {
                        prompt_abs_line: prompt_line,
                        output_start_abs_line: cur,
                        output_end_abs_line: None,
                        exit_code: None,
                        duration_ms: None,
                    });
                    if self.command_blocks.len() > 2_000 {
                        self.command_blocks.drain(..self.command_blocks.len() - 2_000);
                    }
                    self.command_started_at = Some(std::time::Instant::now());
                    self.tab_status = Some(TabStatus::Running);
                }
                PromptKind::CommandEnd(code) => {
                    if code.is_some() {
                        self.last_exit_code = code;
                    }
                    let exit = code.unwrap_or(0);
                    self.tab_status = Some(if exit == 0 {
                        TabStatus::Success
                    } else {
                        TabStatus::Error(exit)
                    });
                    let elapsed = self.command_started_at.take().map(|t| t.elapsed());
                    let cur = self.current_abs_line();
                    if let Some(block) = self.command_blocks.last_mut() {
                        if block.output_end_abs_line.is_none() {
                            block.output_end_abs_line = Some(cur);
                            block.exit_code = Some(exit);
                            block.duration_ms = elapsed.map(|d| d.as_millis() as u64);
                        }
                    }
                    if let Some(elapsed) = elapsed {
                        if !self.blink_active
                            && self.notify_after_secs > 0
                            && elapsed >= std::time::Duration::from_secs(self.notify_after_secs)
                        {
                            self.attention = true;
                            let title = if exit == 0 {
                                "Command finished".to_string()
                            } else {
                                format!("Command failed (exit {exit})")
                            };
                            let body = format!(
                                "{} ({}s)",
                                self.display_title(),
                                elapsed.as_secs()
                            );
                            self.last_notification = Some((title.clone(), body.clone()));
                            crate::macos::request_attention(crate::iterm2::Attention::Once);
                            crate::macos::send_notification(&title, &body);
                        }
                    }
                }
                PromptKind::PromptEnd => {}
            },
            Iterm2Event::DesktopNotification { title, body } => {
                log::info!("desktop notification: {title} {body}");
                self.last_notification = Some((title.clone(), body.clone()));
                crate::macos::send_notification(&title, &body);
            }
        }
    }

    fn handle_rio_events(&mut self, cx: &mut Context<Self>) {
        let events: Vec<RioEvent> = {
            let mut queue = match self.listener.events.lock() {
                Ok(q) => q,
                Err(_) => return,
            };
            std::mem::take(&mut *queue)
        };
        for event in events {
            match event {
                RioEvent::Title(_, title) => self.title = title,
                RioEvent::ResetTitle => self.title.clear(),
                RioEvent::PtyWrite(_, text) => self.write_bytes(text.as_bytes()),
                RioEvent::ClipboardStore(_, text) => {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                }
                RioEvent::ClipboardLoad(_, _, formatter) => {
                    if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                        let reply = formatter(&text);
                        self.write_bytes(reply.as_bytes());
                    }
                }
                RioEvent::ColorRequest(_, index, formatter) => {
                    let rgb = self.resolve_color_request(index);
                    let reply = formatter(rgb);
                    self.write_bytes(reply.as_bytes());
                }
                RioEvent::TextAreaSizeRequest(_, formatter) => {
                    let size = rio_vt::event::WindowSize {
                        rows: self.rows as u16,
                        cols: self.cols as u16,
                        width: (self.cols as f32 * self.cell_width).round() as u16,
                        height: (self.rows as f32 * self.cell_height).round() as u16,
                    };
                    let reply = formatter(size);
                    self.write_bytes(reply.as_bytes());
                }
                RioEvent::CurrentDirectoryChanged(_) => {
                    let dir = self.term.current_directory.clone();
                    self.set_cwd(dir);
                }
                RioEvent::CommandFinished { exit_status, .. } => {
                    if exit_status.is_some() {
                        self.last_exit_code = exit_status;
                    }
                }
                RioEvent::UpdateGraphics { queues, .. } => {
                    for key in queues.remove_queue {
                        self.images.remove(&key);
                    }
                    for data in queues.pending {
                        let key = (1u64 << 32) + data.id.get();
                        match graphic_to_render_image(data.width, data.height, &data.pixels) {
                            Some(image) => {
                                self.images.insert(key, image);
                            }
                            None => {
                                self.images.remove(&key);
                            }
                        }
                    }
                    for (id, data) in queues.pending_images {
                        let key = u64::from(id);
                        match graphic_to_render_image(data.width, data.height, &data.pixels) {
                            Some(image) => {
                                self.images.insert(key, image);
                            }
                            None => {
                                self.images.remove(&key);
                            }
                        }
                    }
                }
                RioEvent::ProgressReport(report) => {
                    self.progress = if matches!(report.state, ProgressState::Remove) {
                        None
                    } else {
                        Some(Progress { state: report.state, percent: report.progress })
                    };
                }
                RioEvent::Bell(_) => {
                    self.bell_count += 1;
                }
                RioEvent::ChildExited(_, _) => {
                    self.exited = true;
                }
                RioEvent::DesktopNotification { title, body } => {
                    log::info!("desktop notification: {title} {body}");
                    self.last_notification = Some((title.clone(), body.clone()));
                    crate::macos::send_notification(&title, &body);
                }
                _ => {}
            }
        }
    }

    fn resolve_color_request(&self, index: usize) -> ColorRgb {
        let overrides = self.term.colors();
        if let Some(arr) = overrides[index] {
            return ColorRgb::from_color_arr(arr);
        }
        let theme = &self.theme;
        let rgb = match index {
            0..=15 => theme.ansi(index),
            256 => theme.foreground,
            257 => theme.background,
            258 => theme.cursor,
            _ => theme.foreground,
        };
        ColorRgb { r: rgb.r, g: rgb.g, b: rgb.b }
    }

    // ------------------------------------------------------------------
    // Geometry
    // ------------------------------------------------------------------

    pub fn resize(&mut self, cols: usize, rows: usize, cell_w: f32, cell_h: f32, scale: f32) {
        let cols = cols.max(2);
        let rows = rows.max(1);
        let cell_w = cell_w.max(1.0);
        let cell_h = cell_h.max(1.0);
        self.cell_scale = scale.max(1.0);
        if cols == self.cols
            && rows == self.rows
            && (cell_w - self.cell_width).abs() < 0.01
            && (cell_h - self.cell_height).abs() < 0.01
        {
            return;
        }
        self.cols = cols;
        self.rows = rows;
        self.cell_width = cell_w;
        self.cell_height = cell_h;
        self.term.resize(make_size(cols, rows, cell_w, cell_h));
        if let Some(master) = &self.master {
            let _ = master.resize(PtySize {
                rows: rows as u16,
                cols: cols as u16,
                pixel_width: (cols as f32 * cell_w).round() as u16,
                pixel_height: (rows as f32 * cell_h).round() as u16,
            });
        }
        self.term.damage_event_in_flight = false;
    }

    // ------------------------------------------------------------------
    // Input
    // ------------------------------------------------------------------

    pub fn handle_keystroke(
        &mut self,
        keystroke: &gpui::Keystroke,
        is_held: bool,
        options: input::InputOptions,
    ) {
        let bytes = input::keystroke_to_bytes(
            keystroke,
            is_held,
            self.term.mode(),
            self.term.keyboard_mode(),
            options,
        );
        if !bytes.is_empty() {
            self.touch();
        }
        self.write_bytes(&bytes);
    }

    /// Forward a key-release event (only meaningful under the Kitty keyboard
    /// protocol with REPORT_EVENT_TYPES enabled).
    pub fn handle_key_up(&mut self, keystroke: &gpui::Keystroke) {
        if let Some(bytes) =
            input::key_up_to_bytes(keystroke, self.term.mode(), self.term.keyboard_mode())
        {
            self.write_bytes(&bytes);
        }
    }

    pub fn paste(&mut self, text: &str) {
        self.touch();
        let mode = self.term.mode();
        if mode.contains(Mode::BRACKETED_PASTE) {
            let mut bytes = Vec::with_capacity(text.len() + 16);
            bytes.extend_from_slice(b"\x1b[200~");
            // Strip embedded bracketed-paste terminators and control chars
            // other than tab/CR/LF.
            let filtered: String = text
                .replace("\x1b[201~", "")
                .chars()
                .filter(|c| !c.is_control() || matches!(c, '\t' | '\r' | '\n'))
                .collect();
            bytes.extend_from_slice(filtered.as_bytes());
            bytes.extend_from_slice(b"\x1b[201~");
            self.write_bytes(&bytes);
        } else {
            let normalized = text.replace("\r\n", "\r").replace('\n', "\r");
            self.write_bytes(normalized.as_bytes());
        }
    }

    pub fn copy_selection(&self) -> Option<String> {
        self.term.selection_to_string()
    }

    pub fn focus_changed(&mut self, focused: bool) {
        if self.term.mode().contains(Mode::FOCUS_IN_OUT) {
            self.write_bytes(if focused { b"\x1b[I" } else { b"\x1b[O" });
        }
    }

    pub fn clear_scrollback(&mut self) {
        self.term.clear_saved_history();
        self.trim_marks();
        self.trim_command_blocks();
        self.trim_annotations();
    }

    /// Extract the plain-text output of the most recent OSC 133 command block
    /// (including lines that scrolled into history).
    pub fn last_command_output(&self) -> Option<String> {
        let block = self.command_blocks.last()?;
        let base = self.term.lines_evicted() as i64 + self.term.history_size() as i64;
        let min_abs = self.term.lines_evicted() as i64;
        let max_abs = base + self.term.screen_lines() as i64 - 1;
        let start_abs = block.output_start_abs_line.max(min_abs);
        let raw_end = block
            .output_end_abs_line
            .unwrap_or_else(|| self.current_abs_line());
        // OSC 133;D is emitted on the line where the next prompt is about to start;
        // exclude that line when output spanned at least one line.
        let end_abs = if raw_end > start_abs {
            (raw_end - 1).min(max_abs)
        } else {
            raw_end.min(max_abs)
        };
        if end_abs < start_abs {
            return None;
        }
        let mut lines = Vec::new();
        for abs in start_abs..=end_abs {
            let rel = (abs - base) as i32;
            let row = &self.term.grid[Line(rel)];
            let line: String = row
                .inner
                .iter()
                .take(self.cols)
                .filter(|sq| !matches!(
                    sq.wide(),
                    rio_vt::crosswords::square::Wide::Spacer
                        | rio_vt::crosswords::square::Wide::LeadingSpacer
                ))
                .map(|sq| match sq.c() {
                    '\0' => ' ',
                    c => c,
                })
                .collect();
            lines.push(line.trim_end().to_string());
        }
        while lines.last().is_some_and(|l| l.is_empty()) {
            lines.pop();
        }
        if lines.is_empty() {
            None
        } else {
            Some(lines.join("\n"))
        }
    }

    pub fn jump_to_prompt(&mut self, forward: bool) -> bool {
        let base = self.term.lines_evicted() as i64 + self.term.history_size() as i64;
        let offset = self.term.display_offset() as i64;
        let top_abs = base - offset;
        let target = if forward {
            self.marks
                .iter()
                .filter(|m| m.kind != MarkKind::Command && m.abs_line > top_abs)
                .map(|m| m.abs_line)
                .min()
        } else {
            self.marks
                .iter()
                .filter(|m| m.kind != MarkKind::Command && m.abs_line < top_abs)
                .map(|m| m.abs_line)
                .max()
        };
        if let Some(abs) = target {
            let new_offset = (base - abs).clamp(0, self.term.history_size() as i64);
            let delta = new_offset - offset;
            if delta != 0 {
                self.term.scroll_display(Scroll::Delta(delta as i32));
            }
            true
        } else {
            false
        }
    }

    /// Search the whole scrollback + screen with a regular expression.
    /// Matching is case-insensitive unless the pattern contains uppercase
    /// letters (same behaviour as Alacritty/Rio). Returns `Err(())` for an
    /// invalid regex.
    pub fn search_all(&self, query: &str) -> Result<Vec<SearchMatch>, ()> {
        if query.is_empty() {
            return Ok(Vec::new());
        }
        let mut regex = RegexSearch::new(query).map_err(|_| ())?;
        let history = self.term.history_size() as i32;
        let screen_lines = self.term.screen_lines() as i32;
        let columns = self.term.columns();
        if screen_lines <= 0 || columns == 0 {
            return Ok(Vec::new());
        }
        let start = Pos::new(Line(-history), Column(0));
        let end = Pos::new(Line(screen_lines - 1), Column(columns - 1));
        let base = self.term.lines_evicted() as i64 + self.term.history_size() as i64;
        let mut matches = Vec::new();
        for m in RegexIter::new(start, end, Direction::Right, &self.term, &mut regex) {
            let s = *m.start();
            let e = *m.end();
            matches.push(SearchMatch {
                abs_start: base + s.row.0 as i64,
                start_col: s.col.0,
                abs_end: base + e.row.0 as i64,
                end_col: e.col.0,
            });
            if matches.len() >= 50_000 {
                break;
            }
        }
        Ok(matches)
    }

    /// Set the scrollback display offset (0 = bottom/live screen,
    /// history_size = top of scrollback).
    pub fn set_scroll_offset(&mut self, offset: usize) {
        let history = self.term.history_size();
        let target = offset.min(history) as i32;
        let current = self.term.display_offset() as i32;
        if target != current {
            self.term.scroll_display(Scroll::Delta(target - current));
        }
    }

    /// Scroll the viewport so that the given absolute line is visible.
    pub fn scroll_to_abs_line(&mut self, abs_line: i64) {
        let base = self.term.lines_evicted() as i64 + self.term.history_size() as i64;
        let offset = self.term.display_offset() as i64;
        let rows = self.term.screen_lines() as i64;
        let top = base - offset;
        if abs_line >= top && abs_line < top + rows {
            return;
        }
        // Put the target about a third of the way down the viewport.
        let new_offset = (base - abs_line + rows / 3).clamp(0, self.term.history_size() as i64);
        let delta = new_offset - offset;
        if delta != 0 {
            self.term.scroll_display(Scroll::Delta(delta as i32));
        }
    }

    /// Return the hyperlink (OSC 8), plain URL (including soft-wrapped URLs),
    /// or existing local `file:line[:col]` target under a window-space point.
    pub fn target_at(&self, pos: Point<Pixels>, bounds: Bounds<Pixels>) -> Option<ClickTarget> {
        self.target_span_at(pos, bounds).map(|(target, _)| target)
    }

    /// Resolve a clickable target under `pos` together with its visible
    /// `(screen_row, start_col, end_col)` cell spans for Cmd+Hover underline.
    pub fn target_span_at(
        &self,
        pos: Point<Pixels>,
        bounds: Bounds<Pixels>,
    ) -> Option<(ClickTarget, Vec<(usize, usize, usize)>)> {
        if self.cols == 0 || self.rows == 0 {
            return None;
        }
        let (col, row) = self.screen_cell_at(pos, bounds);
        let offset = self.term.display_offset() as i32;
        let rel = row as i32 - offset;
        let min_rel = -(self.term.history_size() as i32);
        let max_rel = self.term.screen_lines() as i32 - 1;
        if rel < min_rel || rel > max_rel {
            return None;
        }

        // 1. Explicit OSC 8 hyperlink on the clicked cell (or lead cell of a wide char).
        let link_col = if matches!(
            self.term.grid[Line(rel)][Column(col)].wide(),
            rio_vt::crosswords::square::Wide::Spacer
        ) && col > 0
        {
            col - 1
        } else {
            col
        };
        if let Some(link) = self.term.cell_hyperlink(Line(rel), Column(link_col)) {
            let uri = link.uri().to_string();
            if !uri.is_empty() {
                let id = self.term.cell_hyperlink_id(Line(rel), Column(link_col));
                let mut spans = Vec::new();
                if let Some(target_id) = id {
                    let row_start = (rel - 4).max(min_rel);
                    let row_end = (rel + 4).min(max_rel);
                    for r in row_start..=row_end {
                        let screen_r = r + offset;
                        if screen_r < 0 || screen_r >= self.rows as i32 {
                            continue;
                        }
                        let mut c = 0;
                        while c < self.cols {
                            if self.term.cell_hyperlink_id(Line(r), Column(c)) == Some(target_id) {
                                let start_c = c;
                                while c < self.cols
                                    && self.term.cell_hyperlink_id(Line(r), Column(c))
                                        == Some(target_id)
                                {
                                    c += 1;
                                }
                                spans.push((screen_r as usize, start_c, c));
                            } else {
                                c += 1;
                            }
                        }
                    }
                }
                return Some((ClickTarget::Url(uri), spans));
            }
        }

        // 2. Join contiguous soft-wrapped rows around `rel` so multi-line URLs
        //    and paths resolve completely whether clicked on line 1 or line 2+.
        let last_col = Column(self.cols - 1);
        let mut start_rel = rel;
        let mut steps = 0;
        while start_rel > min_rel && steps < 16 {
            if self.term.grid[Line(start_rel - 1)][last_col].wrapline() {
                start_rel -= 1;
                steps += 1;
            } else {
                break;
            }
        }
        let mut end_rel = rel;
        steps = 0;
        while end_rel < max_rel && steps < 16 {
            if self.term.grid[Line(end_rel)][last_col].wrapline() {
                end_rel += 1;
                steps += 1;
            } else {
                break;
            }
        }

        let mut logical = String::new();
        let mut cell_map: Vec<(i32, usize, usize)> = Vec::new();
        let mut clicked_idx: Option<usize> = None;

        for r in start_rel..=end_rel {
            let row_ref = &self.term.grid[Line(r)];
            for c in 0..self.cols.min(row_ref.inner.len()) {
                let sq = row_ref.inner[c];
                if matches!(
                    sq.wide(),
                    rio_vt::crosswords::square::Wide::Spacer
                        | rio_vt::crosswords::square::Wide::LeadingSpacer
                ) {
                    continue;
                }
                let width = if matches!(sq.wide(), rio_vt::crosswords::square::Wide::Wide) {
                    2
                } else {
                    1
                };
                let idx = cell_map.len();
                if r == rel && col >= c && col < c + width {
                    clicked_idx = Some(idx);
                }
                logical.push(match sq.c() {
                    '\0' => ' ',
                    ch => ch,
                });
                cell_map.push((r, c, width));
            }
        }
        let clicked_idx = clicked_idx?;

        let spans_for_range = |start_ch: usize, end_ch: usize| -> Vec<(usize, usize, usize)> {
            let mut spans: Vec<(usize, usize, usize)> = Vec::new();
            for &(r, c, w) in cell_map.get(start_ch..end_ch).unwrap_or(&[]) {
                let screen_r = r + offset;
                if screen_r < 0 || screen_r >= self.rows as i32 {
                    continue;
                }
                let sr = screen_r as usize;
                let ec = (c + w).min(self.cols);
                if let Some(last) = spans.last_mut() {
                    if last.0 == sr && last.2 == c {
                        last.2 = ec;
                        continue;
                    }
                }
                spans.push((sr, c, ec));
            }
            spans
        };

        if let Some((url, start_ch, end_ch)) = find_url_at(&logical, clicked_idx) {
            return Some((ClickTarget::Url(url), spans_for_range(start_ch, end_ch)));
        }
        if let Some((target, start_ch, end_ch)) =
            parse_file_target_span_at(&logical, clicked_idx, self.cwd.as_deref())
        {
            return Some((target, spans_for_range(start_ch, end_ch)));
        }
        None
    }

    pub fn display_title(&self) -> String {
        if !self.title.is_empty() {
            return self.title.clone();
        }
        if let Some(cwd) = &self.cwd {
            if let Some(name) = cwd.file_name() {
                return name.to_string_lossy().into_owned();
            }
        }
        "shell".into()
    }

    // ------------------------------------------------------------------
    // Mouse
    // ------------------------------------------------------------------

    /// Convert a window-space position to (column, screen row), clamped to the grid.
    fn screen_cell_at(&self, pos: Point<Pixels>, bounds: Bounds<Pixels>) -> (usize, usize) {
        let x = f32::from(pos.x - bounds.origin.x);
        let y = f32::from(pos.y - bounds.origin.y);
        let col = ((x / self.cell_width).floor().max(0.0) as usize).min(self.cols.saturating_sub(1));
        let row = ((y / self.cell_height).floor().max(0.0) as usize).min(self.rows.saturating_sub(1));
        (col, row)
    }

    fn grid_pos_at(&self, pos: Point<Pixels>, bounds: Bounds<Pixels>) -> Pos {
        let (col, row) = self.screen_cell_at(pos, bounds);
        let line = row as i32 - self.term.display_offset() as i32;
        Pos::new(Line(line), Column(col))
    }

    fn report_mouse(
        &self,
        btn: u8,
        col: usize,
        row: usize,
        release: bool,
        mode: Mode,
        modifiers: &Modifiers,
    ) {
        let bytes = encode_mouse(btn, col, row, release, mode, modifiers);
        self.write_bytes(&bytes);
    }

    pub fn mouse_down(
        &mut self,
        pos: Point<Pixels>,
        bounds: Bounds<Pixels>,
        button: MouseButton,
        click_count: usize,
        modifiers: Modifiers,
    ) -> bool {
        self.touch();
        let mode = self.term.mode();
        let (col, row) = self.screen_cell_at(pos, bounds);
        if in_mouse_mode(mode) && !modifiers.shift {
            if let Some(btn) = button_code(button) {
                self.report_mouse(btn, col, row, false, mode, &modifiers);
            }
            return false;
        }
        let ty = if modifiers.control && modifiers.alt {
            SelectionType::Block
        } else {
            match click_count {
                2 => SelectionType::Semantic,
                n if n >= 3 => SelectionType::Lines,
                _ => SelectionType::Simple,
            }
        };
        let point = self.grid_pos_at(pos, bounds);
        self.term.selection = Some(Selection::new(ty, point, Side::Left));
        true
    }

    pub fn mouse_drag(
        &mut self,
        pos: Point<Pixels>,
        bounds: Bounds<Pixels>,
        pressed_button: Option<MouseButton>,
        modifiers: Modifiers,
    ) -> bool {
        let mode = self.term.mode();
        if in_mouse_mode(mode) && !modifiers.shift {
            if mode.intersects(Mode::MOUSE_DRAG | Mode::MOUSE_MOTION) {
                if let Some(btn) = pressed_button.and_then(button_code) {
                    let (col, row) = self.screen_cell_at(pos, bounds);
                    self.report_mouse(btn | 32, col, row, false, mode, &modifiers);
                }
            }
            return false;
        }
        if self.term.selection.is_some() {
            let point = self.grid_pos_at(pos, bounds);
            if let Some(selection) = self.term.selection.as_mut() {
                selection.update(point, Side::Right);
            }
            return true;
        }
        false
    }

    pub fn mouse_move(
        &mut self,
        pos: Point<Pixels>,
        bounds: Bounds<Pixels>,
        pressed_button: Option<MouseButton>,
        modifiers: Modifiers,
    ) -> bool {
        let mode = self.term.mode();
        if pressed_button.is_none() && mode.contains(Mode::MOUSE_MOTION) && !modifiers.shift {
            let (col, row) = self.screen_cell_at(pos, bounds);
            self.report_mouse(35, col, row, false, mode, &modifiers);
        }
        false
    }

    pub fn mouse_up(
        &mut self,
        pos: Point<Pixels>,
        bounds: Bounds<Pixels>,
        button: MouseButton,
        modifiers: Modifiers,
    ) -> bool {
        let mode = self.term.mode();
        if in_mouse_mode(mode) && !modifiers.shift {
            if let Some(btn) = button_code(button) {
                let (col, row) = self.screen_cell_at(pos, bounds);
                self.report_mouse(btn, col, row, true, mode, &modifiers);
            }
            return false;
        }
        true
    }

    /// Handle a scroll wheel event. `lines` is positive when scrolling up
    /// (into scrollback / wheel up).
    pub fn scroll(
        &mut self,
        pos: Point<Pixels>,
        bounds: Bounds<Pixels>,
        lines: i32,
        modifiers: Modifiers,
    ) -> bool {
        if lines == 0 {
            return false;
        }
        self.touch();
        let mode = self.term.mode();
        let (col, row) = self.screen_cell_at(pos, bounds);
        if in_mouse_mode(mode) && !modifiers.shift {
            let btn = if lines > 0 { 64 } else { 65 };
            for _ in 0..lines.abs() {
                self.report_mouse(btn, col, row, false, mode, &modifiers);
            }
            return false;
        }
        if mode.contains(Mode::ALT_SCREEN)
            && mode.contains(Mode::ALTERNATE_SCROLL)
            && !modifiers.shift
        {
            let app_cursor = mode.contains(Mode::APP_CURSOR);
            let seq: &[u8] = match (lines > 0, app_cursor) {
                (true, true) => b"\x1bOA",
                (true, false) => b"\x1b[A",
                (false, true) => b"\x1bOB",
                (false, false) => b"\x1b[B",
            };
            let mut out = Vec::new();
            for _ in 0..lines.abs() {
                out.extend_from_slice(seq);
            }
            self.write_bytes(&out);
            return false;
        }
        self.term.scroll_display(Scroll::Delta(lines));
        true
    }
}

impl Drop for TerminalSession {
    fn drop(&mut self) {
        // Closing the PTY master hangs up the shell; also make sure the
        // child is gone if it ignored the hangup.
        self.writer_tx = None;
        self.master = None;
        if let Some(child) = &mut self.child {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// Read the current Git branch for `dir` directly from `.git/HEAD` (including
/// worktrees and submodules) without spawning any subprocess.
pub fn git_branch_for_dir(dir: &std::path::Path) -> Option<String> {
    for ancestor in dir.ancestors() {
        let dot_git = ancestor.join(".git");
        let head_path = if dot_git.is_dir() {
            dot_git.join("HEAD")
        } else if dot_git.is_file() {
            let content = std::fs::read_to_string(&dot_git).ok()?;
            let raw = content.trim().strip_prefix("gitdir:")?.trim();
            let gitdir = if std::path::Path::new(raw).is_absolute() {
                PathBuf::from(raw)
            } else {
                ancestor.join(raw)
            };
            gitdir.join("HEAD")
        } else {
            continue;
        };
        let head = std::fs::read_to_string(head_path).ok()?;
        let head = head.trim();
        if let Some(branch) = head.strip_prefix("ref: refs/heads/") {
            return Some(branch.to_string());
        }
        if head.len() >= 7 && head.chars().all(|c| c.is_ascii_hexdigit()) {
            return Some(head[..7].to_string());
        }
        return None;
    }
    None
}

/// Detect an existing local file path (with optional `:line[:col]`) under `col`
/// in a single terminal row.
/// Find a URL covering `char_idx` inside a logical terminal line.
/// Stops cleanly at whitespace, quotes, backticks, box-drawing characters, and
/// Japanese/full-width punctuation, and trims unmatched trailing delimiters.
pub fn find_url_at(text: &str, char_idx: usize) -> Option<(String, usize, usize)> {
    let url_re = regex::Regex::new(
        r#"(?:https?://|file://|mailto:|www\.|localhost:\d+)[^\s"'`<>|\u{2500}-\u{257F}\u{3000}-\u{303F}\u{FF01}-\u{FF60}]+"#,
    )
    .ok()?;
    for m in url_re.find_iter(text) {
        let raw = m.as_str();
        let trimmed = trim_url_trailing(raw);
        if trimmed.is_empty() {
            continue;
        }
        let start = text[..m.start()].chars().count();
        let end = start + trimmed.chars().count();
        if char_idx >= start && char_idx < end {
            let normalized = if trimmed.starts_with("www.") {
                format!("https://{trimmed}")
            } else if trimmed.starts_with("localhost:") {
                format!("http://{trimmed}")
            } else {
                trimmed.to_string()
            };
            return Some((normalized, start, end));
        }
    }
    None
}

fn trim_url_trailing(mut s: &str) -> &str {
    loop {
        let Some(last) = s.chars().next_back() else {
            break;
        };
        let should_trim = match last {
            ',' | '.' | ';' | ':' | '!' | '?' => true,
            ')' => s.matches(')').count() > s.matches('(').count(),
            ']' => s.matches(']').count() > s.matches('[').count(),
            '}' => s.matches('}').count() > s.matches('{').count(),
            _ => false,
        };
        if should_trim {
            s = &s[..s.len() - last.len_utf8()];
        } else {
            break;
        }
    }
    s
}

#[cfg(test)]
pub fn parse_file_target_at(
    row_text: &str,
    col: usize,
    cwd: Option<&std::path::Path>,
) -> Option<ClickTarget> {
    parse_file_target_span_at(row_text, col, cwd).map(|(target, _, _)| target)
}

fn parse_file_target_span_at(
    row_text: &str,
    col: usize,
    cwd: Option<&std::path::Path>,
) -> Option<(ClickTarget, usize, usize)> {
    let re = regex::Regex::new(
        r#"(?:~/|\.{1,2}/|/|[A-Za-z0-9_.\-]+/)[A-Za-z0-9_@.\-/]+(?::(\d+)(?::(\d+))?)?"#,
    )
    .ok()?;
    for caps in re.captures_iter(row_text) {
        let m = caps.get(0)?;
        let token = m
            .as_str()
            .trim_end_matches(|c| matches!(c, ')' | ']' | '}' | ',' | '.' | ';'));
        let start = row_text[..m.start()].chars().count();
        let end = start + token.chars().count();
        if col < start || col >= end {
            continue;
        }
        let (path_str, line, col_num) = match (caps.get(1), caps.get(2)) {
            (Some(l), Some(c)) => {
                let suffix = format!(":{}:{}", l.as_str(), c.as_str());
                (
                    token.strip_suffix(&suffix).unwrap_or(token),
                    l.as_str().parse::<usize>().ok(),
                    c.as_str().parse::<usize>().ok(),
                )
            }
            (Some(l), None) => {
                let suffix = format!(":{}", l.as_str());
                (
                    token.strip_suffix(&suffix).unwrap_or(token),
                    l.as_str().parse::<usize>().ok(),
                    None,
                )
            }
            _ => (token, None, None),
        };
        let resolved = if let Some(rest) = path_str.strip_prefix("~/") {
            std::env::var_os("HOME").map(|h| PathBuf::from(h).join(rest))?
        } else if std::path::Path::new(path_str).is_absolute() {
            PathBuf::from(path_str)
        } else if let Some(base) = cwd {
            base.join(path_str)
        } else {
            continue;
        };
        if resolved.is_file() {
            return Some((
                ClickTarget::File {
                    path: resolved,
                    line,
                    col: col_num,
                },
                start,
                end,
            ));
        }
    }
    None
}

/// Parse an iTerm2 color value (`RRGGBB`, `RGB`, `cs:RRGGBB`, `i:N`).
fn parse_color_value(value: &str, theme: &Theme) -> Option<Rgb> {
    let value = value.trim();
    if let Some(rest) = value.strip_prefix("i:") {
        let index = rest.split('@').next()?.parse::<u8>().ok()?;
        return Some(theme.indexed(index));
    }
    let hex = match value.split_once(':') {
        Some((cs, rest)) if matches!(cs, "srgb" | "rgb" | "p3") => rest,
        Some(_) => return None,
        None => value,
    };
    let hex = hex.trim_start_matches('#');
    let hex = hex.trim();
    if hex.len() == 3 && hex.chars().all(|c| c.is_ascii_hexdigit()) {
        let mut expanded = String::with_capacity(6);
        for c in hex.chars() {
            expanded.push(c);
            expanded.push(c);
        }
        return parse_color_value(&expanded, theme);
    }
    if hex.len() == 6 && hex.chars().all(|c| c.is_ascii_hexdigit()) {
        let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
        let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
        let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
        return Some(Rgb::new(r, g, b));
    }
    None
}

/// Format a float like iTerm2's compact float (17.50 -> "17.5", 2.00 -> "2").
fn compact_float(value: f32) -> String {
    let mut s = format!("{value:.2}");
    if s.contains('.') {
        while s.ends_with('0') {
            s.pop();
        }
        if s.ends_with('.') {
            s.pop();
        }
    }
    s
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// Length of the longest suffix of `data` that is a prefix of `pattern`.
fn longest_prefix_suffix(data: &[u8], pattern: &[u8]) -> usize {
    let max = data.len().min(pattern.len().saturating_sub(1));
    for len in (1..=max).rev() {
        if data[data.len() - len..] == pattern[..len] {
            return len;
        }
    }
    0
}

fn make_size(cols: usize, rows: usize, cell_w: f32, cell_h: f32) -> CrosswordsSize {
    CrosswordsSize::new_with_dimensions(
        cols,
        rows,
        (cols as f32 * cell_w).round() as u32,
        (rows as f32 * cell_h).round() as u32,
        cell_w.round().max(1.0) as u32,
        cell_h.round().max(1.0) as u32,
    )
}

/// Convert RGBA/RGB8 pixels from rio-vt into a GPUI image (which expects BGRA).
fn graphic_to_render_image(width: usize, height: usize, pixels: &[u8]) -> Option<Arc<RenderImage>> {
    let count = width.checked_mul(height)?;
    if count == 0 || width == 0 || height == 0 {
        return None;
    }
    let bpp = pixels.len() / count;
    if pixels.len() != count * bpp {
        return None;
    }
    let mut bgra = Vec::with_capacity(count * 4);
    match bpp {
        4 => {
            for p in pixels.chunks_exact(4) {
                bgra.extend_from_slice(&[p[2], p[1], p[0], p[3]]);
            }
        }
        3 => {
            for p in pixels.chunks_exact(3) {
                bgra.extend_from_slice(&[p[2], p[1], p[0], 255]);
            }
        }
        _ => return None,
    }
    let buffer = image::RgbaImage::from_raw(width as u32, height as u32, bgra)?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(buffer)])))
}

fn in_mouse_mode(mode: Mode) -> bool {
    mode.intersects(Mode::MOUSE_REPORT_CLICK | Mode::MOUSE_DRAG | Mode::MOUSE_MOTION)
}

fn button_code(button: MouseButton) -> Option<u8> {
    match button {
        MouseButton::Left => Some(0),
        MouseButton::Middle => Some(1),
        MouseButton::Right => Some(2),
        MouseButton::Navigate(_) => None,
    }
}

fn modifier_bits(modifiers: &Modifiers) -> u8 {
    let mut bits = 0;
    if modifiers.shift {
        bits |= 4;
    }
    if modifiers.alt {
        bits |= 8;
    }
    if modifiers.control {
        bits |= 16;
    }
    bits
}

fn encode_mouse(
    btn: u8,
    col: usize,
    row: usize,
    release: bool,
    mode: Mode,
    modifiers: &Modifiers,
) -> Vec<u8> {
    let btn = btn | modifier_bits(modifiers);
    let col1 = col + 1;
    let row1 = row + 1;
    if mode.contains(Mode::SGR_MOUSE) {
        let suffix = if release { 'm' } else { 'M' };
        return format!("\x1b[<{btn};{col1};{row1}{suffix}").into_bytes();
    }
    let code = if release { 3 | modifier_bits(modifiers) } else { btn };
    if mode.contains(Mode::UTF8_MOUSE) {
        let mut out = vec![0x1b, b'[', b'M', code.saturating_add(32)];
        let encode = |v: usize| -> [u8; 2] {
            let v = v.min(2015);
            [0xC0 | (v >> 6) as u8, 0x80 | (v & 0x3F) as u8]
        };
        out.extend_from_slice(&encode(col1));
        out.extend_from_slice(&encode(row1));
        out
    } else {
        let clamp = |v: usize| (v.min(222) as u8).saturating_add(32);
        vec![0x1b, b'[', b'M', code.saturating_add(32), clamp(col1), clamp(row1)]
    }
}

/// Clear the terminal screen and scrollback (used by Cmd+K).
pub fn clear_buffer(session: &mut TerminalSession) {
    Handler::clear_screen(&mut session.term, ClearMode::All);
    session.clear_scrollback();
    session.term.damage_event_in_flight = false;
}
