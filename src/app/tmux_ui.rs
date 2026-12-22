//! Native tmux control-mode (`tmux -CC`) integration for `AppView`.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use gpui::{AppContext, Context, Entity};

use crate::term::TerminalSession;
use crate::tmux::{TmuxEvent, TmuxLayoutNode, TmuxSplitDir};
use super::layout::{LayoutNode, Pane, SplitDir, Tab};
use super::profile::Profile;
use super::AppView;

pub(super) struct TmuxPaneEntry {
    pub(super) native_id: usize,
    pub(super) session: Entity<TerminalSession>,
}

pub(super) struct TmuxWindow {
    pub(super) id: u32,
    pub(super) name: String,
    pub(super) layout: Option<String>,
    pub(super) active_pane: Option<u32>,
}

/// Metadata parsed from `__KIRITERM_CAP__` right before a `capture-pane` response block.
pub(super) struct PendingCapture {
    pub(super) pane: u32,
    pub(super) cursor_x: usize,
    pub(super) cursor_y: usize,
    pub(super) alternate_on: bool,
}

/// State for native tmux control-mode integration (`tmux -CC`).
pub(super) struct TmuxState {
    pub(super) controller: Entity<TerminalSession>,
    pub(super) control_tx: flume::Sender<Vec<u8>>,
    pub(super) session_name: String,
    pub(super) windows: Vec<TmuxWindow>,
    pub(super) active_window: Option<u32>,
    pub(super) panes: HashMap<u32, TmuxPaneEntry>,
    pub(super) pane_dims: HashMap<usize, (usize, usize)>,
    pub(super) profile: Profile,
    pub(super) client_size: Rc<RefCell<(usize, usize)>>,
    pub(super) rebuild: bool,
    /// Output that arrived for a pane before its session existed.
    pub(super) pending_output: HashMap<u32, Vec<u8>>,
    /// Index in `AppView::tabs` where tmux tabs are inserted (and where the
    /// controller tab returns when exiting control mode), preserving other tabs.
    pub(super) insert_index: usize,
    /// Panes for which an initial `capture-pane` snapshot has been requested.
    pub(super) capture_requested: HashSet<u32>,
    /// Next `%begin/%end` block belongs to this pane's `capture-pane` output.
    pub(super) expect_capture: Option<PendingCapture>,
}

impl AppView {
    pub(super) fn enter_tmux_mode(
        &mut self,
        controller_tab: usize,
        controller_pane_id: usize,
        controller: Entity<TerminalSession>,
        profile: Profile,
        cx: &mut Context<Self>,
    ) {
        let Some(control_tx) = controller.read(cx).writer_channel() else {
            return;
        };
        let (cols, rows) = {
            let session = controller.read(cx);
            (session.cols, session.rows)
        };

        // Remove ONLY the controller pane from its originating tab, leaving
        // all other normal tabs (and sibling split panes, if any) intact.
        let mut insert_index = controller_tab.min(self.tabs.len());
        if let Some(tab) = self.tabs.get_mut(controller_tab) {
            tab.root.remove_leaf(controller_pane_id);
            tab.panes.retain(|pane| pane.id != controller_pane_id);
            self.pane_bounds.remove(&controller_pane_id);
            self.pane_metrics.remove(&controller_pane_id);
            if tab.panes.is_empty() {
                self.tabs.remove(controller_tab);
            } else {
                if !tab.panes.iter().any(|p| p.id == tab.active_pane) {
                    tab.active_pane = tab.panes[0].id;
                }
                insert_index = controller_tab + 1;
            }
        }
        if !self.tabs.is_empty() {
            self.active = self.active.min(self.tabs.len() - 1);
        } else {
            self.active = 0;
        }
        self.marked_range = None;
        self.marked_string.clear();
        self.search = None;
        self.hovered_annotation = None;

        let _ = control_tx.send(
            b"list-windows -F '#{window_id} #{window_layout} #{window_active} #{window_name}'\n"
                .to_vec(),
        );
        let _ = control_tx.send(
            b"list-panes -a -F '#{window_id} #{pane_id} #{pane_active}'\n".to_vec(),
        );
        let _ = control_tx.send(format!("refresh-client -C {cols},{rows}\n").into_bytes());
        self.tmux = Some(TmuxState {
            controller,
            control_tx,
            session_name: String::new(),
            windows: Vec::new(),
            active_window: None,
            panes: HashMap::new(),
            pane_dims: HashMap::new(),
            profile,
            client_size: Rc::new(RefCell::new((cols, rows))),
            rebuild: false,
            pending_output: HashMap::new(),
            insert_index,
            capture_requested: HashSet::new(),
            expect_capture: None,
        });
    }

    pub(super) fn leave_tmux_mode(&mut self, cx: &mut Context<Self>) {
        let Some(mut tmux) = self.tmux.take() else {
            return;
        };
        let was_on_tmux_tab = self.tabs.get(self.active).is_some_and(Tab::is_tmux);
        let first_tmux_idx = self.tabs.iter().position(Tab::is_tmux);

        // Remove ONLY tmux-mirrored tabs, preserving all normal tabs.
        let mut removed_before_active = 0usize;
        let mut idx = 0usize;
        self.tabs.retain(|tab| {
            let keep = !tab.is_tmux();
            if !keep {
                if idx < self.active {
                    removed_before_active += 1;
                }
                for pane in &tab.panes {
                    self.pane_bounds.remove(&pane.id);
                    self.pane_metrics.remove(&pane.id);
                }
            }
            idx += 1;
            keep
        });
        for (_, entry) in tmux.panes.drain() {
            self.pane_bounds.remove(&entry.native_id);
            self.pane_metrics.remove(&entry.native_id);
        }
        tmux.pending_output.clear();
        tmux.controller
            .update(cx, |session, _| session.exit_tmux_control());
        self.marked_range = None;
        self.marked_string.clear();
        self.search = None;

        let insert_at = first_tmux_idx
            .unwrap_or(tmux.insert_index)
            .min(self.tabs.len());
        let pane_id = self.alloc_pane_id();
        self.tabs.insert(
            insert_at,
            Tab::single(pane_id, tmux.controller.clone(), tmux.profile.clone()),
        );
        if was_on_tmux_tab || self.tabs.len() == 1 {
            self.active = insert_at;
        } else {
            self.active = self
                .active
                .saturating_sub(removed_before_active)
                .min(self.tabs.len() - 1);
            if insert_at <= self.active {
                self.active = (self.active + 1).min(self.tabs.len() - 1);
            }
        }
        self.sync_chrome_theme();
        self.sync_active_blink(cx);
    }

    pub(super) fn process_tmux_events(
        &mut self,
        tmux: &mut TmuxState,
        events: Vec<TmuxEvent>,
        cx: &mut Context<Self>,
    ) -> bool {
        let mut leave = false;
        let mut need_list = false;
        for event in events {
            match event {
                TmuxEvent::Output { pane, data } => {
                    if let Some(entry) = tmux.panes.get(&pane) {
                        let session = entry.session.clone();
                        session.update(cx, |session, cx| {
                            session.feed(&data, cx);
                            cx.notify();
                        });
                    } else {
                        tmux.pending_output
                            .entry(pane)
                            .or_default()
                            .extend_from_slice(&data);
                    }
                }
                TmuxEvent::Block { lines, error } => {
                    if let Some(meta) = tmux.expect_capture.take() {
                        if !error {
                            self.apply_tmux_capture(tmux, meta, lines, cx);
                        }
                        continue;
                    }
                    if error {
                        continue;
                    }
                    for raw in lines {
                        let text = String::from_utf8_lossy(&raw);
                        let line = text.trim();
                        if line.is_empty() {
                            continue;
                        }
                        if let Some(rest) = line.strip_prefix("__KIRITERM_CAP__ ") {
                            if let Some(meta) = parse_capture_header(rest) {
                                tmux.expect_capture = Some(meta);
                            }
                            continue;
                        }
                        self.handle_tmux_response_line(tmux, line);
                    }
                }
                TmuxEvent::WindowAdd(id) => {
                    if !tmux.windows.iter().any(|w| w.id == id) {
                        tmux.windows.push(TmuxWindow {
                            id,
                            name: "tmux".into(),
                            layout: None,
                            active_pane: None,
                        });
                        tmux.windows.sort_by_key(|w| w.id);
                    }
                    need_list = true;
                    tmux.rebuild = true;
                }
                TmuxEvent::WindowClose(id) => {
                    tmux.windows.retain(|w| w.id != id);
                    if tmux.active_window == Some(id) {
                        tmux.active_window = None;
                    }
                    tmux.rebuild = true;
                }
                TmuxEvent::WindowRenamed(id, name) => {
                    if let Some(window) = tmux.windows.iter_mut().find(|w| w.id == id) {
                        window.name = name;
                    }
                    tmux.rebuild = true;
                }
                TmuxEvent::LayoutChange { window, layout } => {
                    if let Some(entry) = tmux.windows.iter_mut().find(|w| w.id == window) {
                        entry.layout = Some(layout);
                    } else {
                        tmux.windows.push(TmuxWindow {
                            id: window,
                            name: "tmux".into(),
                            layout: Some(layout),
                            active_pane: None,
                        });
                        tmux.windows.sort_by_key(|w| w.id);
                    }
                    if tmux.active_window.is_none() {
                        tmux.active_window = Some(window);
                    }
                    tmux.rebuild = true;
                }
                TmuxEvent::ActivePane { window, pane } => {
                    if let Some(entry) = tmux.windows.iter_mut().find(|w| w.id == window) {
                        entry.active_pane = Some(pane);
                    }
                    tmux.rebuild = true;
                }
                TmuxEvent::SessionWindowChanged { window } => {
                    tmux.active_window = Some(window);
                    tmux.rebuild = true;
                }
                TmuxEvent::SessionName(name) => tmux.session_name = name,
                TmuxEvent::Exit(_) => leave = true,
            }
        }
        if need_list {
            let _ = tmux.control_tx.send(
                b"list-windows -F '#{window_id} #{window_layout} #{window_active} #{window_name}'\n"
                    .to_vec(),
            );
            let _ = tmux.control_tx.send(
                b"list-panes -a -F '#{window_id} #{pane_id} #{pane_active}'\n".to_vec(),
            );
        }
        leave
    }

    fn handle_tmux_response_line(&mut self, tmux: &mut TmuxState, line: &str) {
        let mut tokens = line.split_whitespace();
        let Some(window_token) = tokens.next() else {
            return;
        };
        let Some(window_id) = window_token
            .strip_prefix('@')
            .and_then(|s| s.parse::<u32>().ok())
        else {
            return;
        };
        let Some(second) = tokens.next() else {
            return;
        };
        if let Some(pane_token) = second.strip_prefix('%') {
            // list-panes: @window %pane active
            if let Ok(pane) = pane_token.parse::<u32>() {
                let active = tokens.next() == Some("1");
                if let Some(window) = tmux.windows.iter_mut().find(|w| w.id == window_id) {
                    if active {
                        window.active_pane = Some(pane);
                    }
                }
                if active {
                    tmux.rebuild = true;
                }
            }
        } else {
            // list-windows: @window layout active name...
            let layout = second.to_string();
            let active = tokens.next() == Some("1");
            let name = tokens.collect::<Vec<_>>().join(" ");
            let name = if name.is_empty() {
                "tmux".to_string()
            } else {
                name
            };
            if let Some(window) = tmux.windows.iter_mut().find(|w| w.id == window_id) {
                window.layout = Some(layout);
                window.name = name;
            } else {
                tmux.windows.push(TmuxWindow {
                    id: window_id,
                    name,
                    layout: Some(layout),
                    active_pane: None,
                });
                tmux.windows.sort_by_key(|w| w.id);
            }
            if active || tmux.active_window.is_none() {
                tmux.active_window = Some(window_id);
            }
            tmux.rebuild = true;
        }
    }

    fn apply_tmux_capture(
        &mut self,
        tmux: &TmuxState,
        meta: PendingCapture,
        lines: Vec<Vec<u8>>,
        cx: &mut Context<Self>,
    ) {
        let Some(entry) = tmux.panes.get(&meta.pane) else {
            return;
        };
        let mut payload = Vec::new();
        // Reset pane state cleanly before replaying the captured screen + history.
        if meta.alternate_on {
            payload.extend_from_slice(b"\x1b[?1049h\x1b[2J\x1b[H");
        } else {
            payload.extend_from_slice(b"\x1b[0m\x1b[2J\x1b[H");
        }
        for (i, line) in lines.iter().enumerate() {
            if i > 0 {
                payload.extend_from_slice(b"\r\n");
            }
            payload.extend_from_slice(line);
        }
        // Restore SGR and exact cursor position (1-based ANSI coordinates).
        let row = meta.cursor_y + 1;
        let col = meta.cursor_x + 1;
        payload.extend_from_slice(format!("\x1b[0m\x1b[{row};{col}H").as_bytes());

        let session = entry.session.clone();
        session.update(cx, |session, cx| {
            session.clear_scrollback();
            session.feed(&payload, cx);
            cx.notify();
        });
    }

    fn request_pane_capture(tmux: &mut TmuxState, pane: u32) {
        if !tmux.capture_requested.insert(pane) {
            return;
        }
        let cmd = format!(
            "display-message -p -t %{pane} '__KIRITERM_CAP__ #{{pane_id}} #{{cursor_x}} #{{cursor_y}} #{{alternate_on}}' ; capture-pane -p -e -S -500 -t %{pane}\n"
        );
        let _ = tmux.control_tx.send(cmd.into_bytes());
    }

    fn layout_to_native(
        node: &TmuxLayoutNode,
        panes: &HashMap<u32, usize>,
        next_split: &mut usize,
    ) -> LayoutNode {
        match node {
            TmuxLayoutNode::Leaf { pane, .. } => {
                LayoutNode::Leaf(panes.get(pane).copied().unwrap_or(0))
            }
            TmuxLayoutNode::Split {
                dir,
                ratio,
                first,
                second,
                ..
            } => {
                let id = *next_split;
                *next_split += 1;
                LayoutNode::Split {
                    id,
                    dir: match dir {
                        TmuxSplitDir::Row => SplitDir::Row,
                        TmuxSplitDir::Column => SplitDir::Column,
                    },
                    ratio: *ratio,
                    first: Box::new(Self::layout_to_native(first, panes, next_split)),
                    second: Box::new(Self::layout_to_native(second, panes, next_split)),
                }
            }
        }
    }

    pub(super) fn rebuild_tmux_tabs(&mut self, tmux: &mut TmuxState, cx: &mut Context<Self>) {
        let mut new_tmux_tabs: Vec<Tab> = Vec::new();
        let mut new_dims: HashMap<usize, (usize, usize)> = HashMap::new();
        let mut window_ids: Vec<u32> = Vec::new();
        let mut newly_created_panes: Vec<u32> = Vec::new();

        for window in &tmux.windows {
            let Some(layout_str) = &window.layout else {
                continue;
            };
            let Some(parsed) = crate::tmux::parse_layout(layout_str) else {
                continue;
            };
            let mut layout_panes = Vec::new();
            parsed.panes(&mut layout_panes);
            if layout_panes.is_empty() {
                continue;
            }
            let mut pane_map: HashMap<u32, usize> = HashMap::new();
            let mut panes: Vec<Pane> = Vec::new();
            for (pane_num, cols, rows) in &layout_panes {
                let entry = if let Some(entry) = tmux.panes.get(pane_num) {
                    (entry.native_id, entry.session.clone())
                } else {
                    let native_id = self.alloc_pane_id();
                    let control = tmux.control_tx.clone();
                    let profile = tmux.profile.clone();
                    let (cols, rows) = (*cols, *rows);
                    let session = cx.new(|cx| {
                        TerminalSession::new_tmux_pane(
                            *pane_num,
                            control,
                            cols,
                            rows,
                            8.0,
                            16.0,
                            profile.scrollback,
                            profile.theme.clone(),
                            profile.cursor_blink,
                            cx,
                        )
                    });
                    self.observe_session(&session, cx);
                    tmux.panes.insert(
                        *pane_num,
                        TmuxPaneEntry {
                            native_id,
                            session: session.clone(),
                        },
                    );
                    if let Some(pending) = tmux.pending_output.remove(pane_num) {
                        session.update(cx, |session, cx| {
                            session.feed(&pending, cx);
                            cx.notify();
                        });
                    }
                    newly_created_panes.push(*pane_num);
                    (native_id, session)
                };
                let (native_id, session) = entry;
                session.update(cx, |session, cx| {
                    session.title = window.name.clone();
                    session.resize(
                        *cols,
                        *rows,
                        session.cell_width,
                        session.cell_height,
                        session.cell_scale,
                    );
                    cx.notify();
                });
                pane_map.insert(*pane_num, native_id);
                new_dims.insert(native_id, (*cols, *rows));
                panes.push(Pane {
                    id: native_id,
                    session,
                    profile: tmux.profile.clone(),
                });
            }
            let root = Self::layout_to_native(&parsed, &pane_map, &mut self.next_split_id);
            let active_pane = window
                .active_pane
                .and_then(|pane| pane_map.get(&pane).copied())
                .unwrap_or(panes[0].id);
            new_tmux_tabs.push(Tab {
                root,
                panes,
                active_pane,
                tmux_window_id: Some(window.id),
                zoomed: false,
            });
            window_ids.push(window.id);
        }

        for pane_num in newly_created_panes {
            Self::request_pane_capture(tmux, pane_num);
        }

        // Drop panes that are no longer part of any window.
        let alive: HashSet<usize> = new_dims.keys().copied().collect();
        let stale: Vec<u32> = tmux
            .panes
            .iter()
            .filter(|(_, entry)| !alive.contains(&entry.native_id))
            .map(|(pane, _)| *pane)
            .collect();
        for pane in stale {
            tmux.capture_requested.remove(&pane);
            if let Some(entry) = tmux.panes.remove(&pane) {
                self.pane_bounds.remove(&entry.native_id);
                self.pane_metrics.remove(&entry.native_id);
            }
        }

        let active_window = tmux
            .active_window
            .filter(|id| window_ids.contains(id))
            .or_else(|| window_ids.first().copied());
        tmux.active_window = active_window;

        // Splice the rebuilt tmux tabs into `self.tabs` without disturbing
        // non-tmux tabs.
        let had_tmux_tabs = self.tabs.iter().any(Tab::is_tmux);
        let was_on_tmux_tab = !had_tmux_tabs
            || self.tabs.get(self.active).is_some_and(Tab::is_tmux);
        let active_normal_pane = (!was_on_tmux_tab)
            .then(|| self.tabs.get(self.active).map(|t| t.active_pane))
            .flatten();
        let insert_at = self
            .tabs
            .iter()
            .position(Tab::is_tmux)
            .unwrap_or(tmux.insert_index)
            .min(self.tabs.len());

        self.tabs.retain(|tab| !tab.is_tmux());
        let insert_at = insert_at.min(self.tabs.len());
        let tmux_count = new_tmux_tabs.len();
        for (offset, tab) in new_tmux_tabs.into_iter().enumerate() {
            self.tabs.insert(insert_at + offset, tab);
        }

        if let Some(pane_id) = active_normal_pane {
            if let Some(pos) = self
                .tabs
                .iter()
                .position(|t| !t.is_tmux() && t.panes.iter().any(|p| p.id == pane_id))
            {
                self.active = pos;
            }
        } else if tmux_count > 0 {
            let local = active_window
                .and_then(|id| window_ids.iter().position(|w| *w == id))
                .unwrap_or(0)
                .min(tmux_count - 1);
            self.active = insert_at + local;
        } else if !self.tabs.is_empty() {
            self.active = self.active.min(self.tabs.len() - 1);
        } else {
            self.active = 0;
        }

        tmux.pane_dims = new_dims;
        self.sync_chrome_theme();
        self.sync_active_blink(cx);
    }

    pub(super) fn tmux_send(&self, command: &str) {
        if let Some(tmux) = &self.tmux {
            let _ = tmux.control_tx.send(format!("{command}\n").into_bytes());
        }
    }

    pub(super) fn tmux_pane_number(&self, native_pane_id: usize) -> Option<u32> {
        self.tmux.as_ref().and_then(|tmux| {
            tmux.panes
                .iter()
                .find(|(_, entry)| entry.native_id == native_pane_id)
                .map(|(pane, _)| *pane)
        })
    }

    pub(super) fn tmux_active_pane_number(&self) -> Option<u32> {
        let tab = self.tabs.get(self.active)?;
        if !tab.is_tmux() {
            return None;
        }
        self.tmux_pane_number(tab.active_pane)
    }

    pub(super) fn tmux_window_id_for_tab(&self, tab_index: usize) -> Option<u32> {
        self.tabs.get(tab_index).and_then(|tab| tab.tmux_window_id)
    }
}

fn parse_capture_header(rest: &str) -> Option<PendingCapture> {
    let mut parts = rest.split_whitespace();
    let pane = parts.next()?.strip_prefix('%')?.parse::<u32>().ok()?;
    let cursor_x = parts.next()?.parse::<usize>().ok()?;
    let cursor_y = parts.next()?.parse::<usize>().ok()?;
    let alternate_on = parts.next().is_some_and(|v| v == "1");
    Some(PendingCapture {
        pane,
        cursor_x,
        cursor_y,
        alternate_on,
    })
}
