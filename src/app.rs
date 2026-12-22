//! Root GPUI view: tab bar, active terminal, keybindings and IME plumbing.

use std::cell::RefCell;
use std::ops::Range;
use std::path::PathBuf;
use std::rc::Rc;

use gpui::prelude::*;
use gpui::*;

use crate::config::Config;
use crate::shell_integration::{self, Installed};
use crate::term::input::InputOptions;
use crate::term::{self, CellMetrics, SearchMatch, SpawnOptions, TerminalSession, render};
use crate::theme::Theme;
use crate::{ClearBuffer, CloseTab, Copy, DecreaseFontSize, Find, IncreaseFontSize, NewTab, NextTab, Paste, PreviousTab, ResetFontSize};

/// In-terminal search state (Cmd+F).
#[derive(Default)]
struct SearchUi {
    query: String,
    matches: Rc<Vec<SearchMatch>>,
    current: Option<usize>,
    invalid: bool,
}

/// Command line overrides passed from `main`.
#[derive(Clone, Debug, Default)]
pub struct CliOptions {
    pub theme: Option<String>,
    pub font_family: Option<String>,
    pub font_size: Option<f32>,
    pub command: Option<Vec<String>>,
    pub cwd: Option<PathBuf>,
}

/// Register the application key bindings (shared by `main` and tests).
pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("cmd-t", NewTab, None),
        KeyBinding::new("cmd-w", CloseTab, None),
        KeyBinding::new("cmd-c", Copy, None),
        KeyBinding::new("cmd-v", Paste, None),
        KeyBinding::new("cmd-k", ClearBuffer, None),
        KeyBinding::new("cmd-=", IncreaseFontSize, None),
        KeyBinding::new("cmd-shift-=", IncreaseFontSize, None),
        KeyBinding::new("cmd--", DecreaseFontSize, None),
        KeyBinding::new("cmd-0", ResetFontSize, None),
        KeyBinding::new("cmd-shift-[", PreviousTab, None),
        KeyBinding::new("cmd-shift-]", NextTab, None),
        KeyBinding::new("cmd-f", Find, None),
    ]);
}

pub struct AppView {
    config: Config,
    font_family: SharedString,
    fallbacks: FontFallbacks,
    font_size_px: f32,
    line_height: f32,
    theme: Theme,
    tabs: Vec<Entity<TerminalSession>>,
    active: usize,
    focus_handle: FocusHandle,
    bounds_store: Rc<RefCell<Bounds<Pixels>>>,
    metrics_store: Rc<RefCell<CellMetrics>>,
    _subscriptions: Vec<Subscription>,
    shell_integration: Option<Installed>,
    command: Option<Vec<String>>,
    default_cwd: Option<PathBuf>,
    marked_range: Option<Range<usize>>,
    marked_string: String,
    search: Option<SearchUi>,
    last_title: String,
    exited_check: bool,
}

impl AppView {
    pub fn new(cli: CliOptions, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut config = match Config::load() {
            Ok(c) => c,
            Err(err) => {
                eprintln!("gpterm: {err:#}");
                Config::default()
            }
        };
        if let Some(family) = &cli.font_family {
            config.font_family = Some(family.clone());
        }
        if let Some(size) = cli.font_size {
            config.font_size = size;
        }
        let font_family: SharedString = config
            .font_family
            .clone()
            .unwrap_or_else(|| "Menlo".into())
            .into();
        let fallbacks = FontFallbacks::from_fonts(detect_fallbacks(
            &cx.text_system().all_font_names(),
            &font_family,
            &config.font_fallbacks,
        ));
        let theme = match config.resolve_theme(cli.theme.as_deref()) {
            Some(spec) => match Theme::load(&spec) {
                Ok(theme) => theme,
                Err(err) => {
                    eprintln!("gpterm: {err:#}; using the default theme");
                    Theme::default_dark()
                }
            },
            None => Theme::default_dark(),
        };
        let shell_integration = if config.shell_integration {
            match shell_integration::install() {
                Ok(installed) => Some(installed),
                Err(err) => {
                    eprintln!("gpterm: shell integration unavailable: {err:#}");
                    None
                }
            }
        } else {
            None
        };
        let metrics = term::compute_cell_metrics(
            window,
            &font_family,
            px(config.font_size),
            config.line_height,
        );
        let default_cwd = cli.cwd.clone().or_else(|| {
            config
                .default_directory
                .as_ref()
                .map(|d| expand_tilde(d))
                .filter(|d| d.is_dir())
        });

        Self {
            font_size_px: config.font_size,
            line_height: config.line_height,
            config,
            font_family,
            fallbacks,
            theme,
            tabs: Vec::new(),
            active: 0,
            focus_handle: cx.focus_handle(),
            bounds_store: Rc::new(RefCell::new(Bounds::default())),
            metrics_store: Rc::new(RefCell::new(metrics)),
            _subscriptions: Vec::new(),
            shell_integration,
            command: cli.command,
            default_cwd,
            marked_range: None,
            marked_string: String::new(),
            search: None,
            last_title: String::new(),
            exited_check: false,
        }
    }

    pub fn start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let cwd = self.default_cwd.clone();
        let session = self.spawn_session(cwd, window, cx);
        self.tabs.push(session.clone());
        self.active = 0;
        self.observe_session(&session, cx);
        let sub_in = cx.on_focus_in(&self.focus_handle, window, |this, _window, cx| {
            this.notify_focus(true, cx);
        });
        let sub_out = cx.on_focus_out(&self.focus_handle, window, |this, _event, _window, cx| {
            this.notify_focus(false, cx);
        });
        self._subscriptions.push(sub_in);
        self._subscriptions.push(sub_out);
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    fn notify_focus(&mut self, focused: bool, cx: &mut Context<Self>) {
        if self.tabs.is_empty() {
            return;
        }
        let session = self.active_session(cx);
        session.update(cx, |s, cx| {
            s.focus_changed(focused);
            cx.notify();
        });
        cx.notify();
    }

    fn observe_session(&mut self, session: &Entity<TerminalSession>, cx: &mut Context<Self>) {
        let sub = cx.observe(session, |this, _session, cx| {
            this.on_session_notify(cx);
        });
        self._subscriptions.push(sub);
    }

    fn on_session_notify(&mut self, cx: &mut Context<Self>) {
        if self.exited_check {
            // Re-entrancy guard: removing tabs notifies observers.
            cx.notify();
            return;
        }
        self.exited_check = true;
        let exited: Vec<usize> = self
            .tabs
            .iter()
            .enumerate()
            .filter(|(_, tab)| tab.read(cx).exited)
            .map(|(i, _)| i)
            .collect();
        if !exited.is_empty() {
            let active_id = self.tabs.get(self.active).map(|t| t.entity_id());
            let mut new_tabs = Vec::with_capacity(self.tabs.len());
            for (i, tab) in self.tabs.drain(..).enumerate() {
                if !exited.contains(&i) {
                    new_tabs.push(tab);
                }
            }
            self.tabs = new_tabs;
            if self.tabs.is_empty() {
                self.exited_check = false;
                cx.quit();
                return;
            }
            self.active = active_id
                .and_then(|id| self.tabs.iter().position(|t| t.entity_id() == id))
                .unwrap_or_else(|| self.active.min(self.tabs.len() - 1));
        }
        self.exited_check = false;
        cx.notify();
    }

    fn active_session(&self, _cx: &App) -> Entity<TerminalSession> {
        self.tabs[self.active.min(self.tabs.len().saturating_sub(1))].clone()
    }

    fn shell_name(&self) -> String {
        let shell = self
            .config
            .shell
            .clone()
            .filter(|s| !s.is_empty())
            .or_else(|| std::env::var("SHELL").ok().filter(|s| !s.is_empty()))
            .unwrap_or_else(|| "/bin/zsh".into());
        std::path::Path::new(&shell)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    }

    fn spawn_session(
        &self,
        cwd: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<TerminalSession> {
        let metrics = *self.metrics_store.borrow();
        let bounds = *self.bounds_store.borrow();
        let pad = self.config.padding;
        let (cols, rows) = if bounds.size.width > px(0.0) && bounds.size.height > px(0.0) {
            let w = (f32::from(bounds.size.width) - pad * 2.0).max(1.0);
            let h = (f32::from(bounds.size.height) - pad * 2.0).max(1.0);
            (
                ((w / f32::from(metrics.width)).floor() as usize).max(2),
                ((h / f32::from(metrics.height)).floor() as usize).max(1),
            )
        } else {
            let win = window.bounds();
            let w = (f32::from(win.size.width) - pad * 2.0).max(1.0);
            let h = (f32::from(win.size.height) - 32.0 - pad * 2.0).max(1.0);
            (
                ((w / f32::from(metrics.width)).floor() as usize).max(2),
                ((h / f32::from(metrics.height)).floor() as usize).max(1),
            )
        };
        let cwd = cwd
            .or_else(|| self.default_cwd.clone())
            .or_else(|| std::env::var_os("HOME").map(PathBuf::from));
        let env = if self.command.is_none() && self.shell_name() == "zsh" {
            self.shell_integration
                .as_ref()
                .map(shell_integration::zsh_env)
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let opts = SpawnOptions {
            shell: self.config.shell.clone(),
            command: self.command.clone(),
            cwd,
            cols,
            rows,
            cell_width: f32::from(metrics.width),
            cell_height: f32::from(metrics.height),
            scrollback: self.config.scrollback,
            env,
            theme: self.theme.clone(),
        };
        cx.new(|cx| TerminalSession::new(&opts, cx))
    }

    fn clear_marked(&mut self, window: &mut Window) {
        if self.marked_range.take().is_some() {
            self.marked_string.clear();
            window.notify_text_input_changed(&self.focus_handle);
        }
    }

    fn new_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.clear_marked(window);
        self.search = None;
        if self.command.is_some() {
            // `--command` tabs run the same command in the same directory.
            let session = self.spawn_session(None, window, cx);
            self.tabs.push(session.clone());
            self.active = self.tabs.len() - 1;
            self.observe_session(&session, cx);
            window.focus(&self.focus_handle, cx);
            cx.notify();
            return;
        }
        let cwd = self
            .tabs
            .get(self.active)
            .and_then(|t| t.read(cx).cwd.clone());
        let session = self.spawn_session(cwd, window, cx);
        self.tabs.push(session.clone());
        self.active = self.tabs.len() - 1;
        self.observe_session(&session, cx);
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    fn close_tab(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if index >= self.tabs.len() {
            return;
        }
        self.clear_marked(window);
        self.search = None;
        self.tabs.remove(index);
        if self.tabs.is_empty() {
            window.remove_window();
            return;
        }
        if self.active > index || self.active >= self.tabs.len() {
            self.active = self.active.saturating_sub(1);
        }
        self.active = self.active.min(self.tabs.len() - 1);
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    fn select_tab(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if index < self.tabs.len() {
            self.clear_marked(window);
            self.search = None;
            self.active = index;
            window.focus(&self.focus_handle, cx);
            cx.notify();
        }
    }

    fn cycle_tab(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        if self.tabs.is_empty() {
            return;
        }
        let len = self.tabs.len() as isize;
        self.clear_marked(window);
        self.search = None;
        self.active = ((self.active as isize + delta).rem_euclid(len)) as usize;
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    fn copy(&mut self, cx: &mut Context<Self>) {
        let text = self.active_session(cx).read(cx).copy_selection();
        if let Some(text) = text {
            if !text.is_empty() {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
            }
        }
    }

    fn paste(&mut self, cx: &mut Context<Self>) {
        self.marked_range = None;
        self.marked_string.clear();
        let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else {
            return;
        };
        if let Some(search) = self.search.as_mut() {
            let single_line: String = text.chars().filter(|c| *c != '\n' && *c != '\r').collect();
            search.query.push_str(&single_line);
            self.update_search(cx);
            cx.notify();
            return;
        }
        let session = self.active_session(cx);
        session.update(cx, |s, cx| {
            s.paste(&text);
            cx.notify();
        });
        cx.notify();
    }

    // ------------------------------------------------------------------
    // Search (Cmd+F)
    // ------------------------------------------------------------------

    fn open_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.search.is_none() {
            self.search = Some(SearchUi::default());
            self.marked_range = None;
            self.marked_string.clear();
            window.notify_text_input_changed(&self.focus_handle);
            window.focus(&self.focus_handle, cx);
            cx.notify();
        }
    }

    fn close_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.search.take().is_some() {
            self.marked_range = None;
            self.marked_string.clear();
            window.notify_text_input_changed(&self.focus_handle);
            window.focus(&self.focus_handle, cx);
            cx.notify();
        }
    }

    /// Re-run the search for the current query and jump to the first match
    /// at or after the top of the viewport.
    fn update_search(&mut self, cx: &mut Context<Self>) {
        let Some(query) = self.search.as_ref().map(|s| s.query.clone()) else {
            return;
        };
        if query.is_empty() {
            if let Some(search) = self.search.as_mut() {
                search.matches = Rc::new(Vec::new());
                search.current = None;
                search.invalid = false;
            }
            cx.notify();
            return;
        }
        let session = self.active_session(cx);
        let result = session.read(cx).search_all(&query);
        let view_top = {
            let s = session.read(cx);
            let base = s.term.lines_evicted() as i64 + s.term.history_size() as i64;
            base - s.term.display_offset() as i64
        };
        let Some(search) = self.search.as_mut() else {
            return;
        };
        match result {
            Ok(matches) => {
                let matches = Rc::new(matches);
                search.invalid = false;
                search.current = if matches.is_empty() {
                    None
                } else {
                    Some(matches.iter().position(|m| m.abs_start >= view_top).unwrap_or(0))
                };
                search.matches = matches;
            }
            Err(()) => {
                search.invalid = true;
                search.matches = Rc::new(Vec::new());
                search.current = None;
            }
        }
        self.scroll_to_current_match(cx);
        cx.notify();
    }

    fn scroll_to_current_match(&mut self, cx: &mut Context<Self>) {
        let Some(search) = self.search.as_ref() else {
            return;
        };
        let Some(idx) = search.current else {
            return;
        };
        let Some(m) = search.matches.get(idx).copied() else {
            return;
        };
        let session = self.active_session(cx);
        session.update(cx, |s, cx| {
            s.scroll_to_abs_line(m.abs_start);
            cx.notify();
        });
        cx.notify();
    }

    fn search_step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(search) = self.search.as_mut() else {
            return;
        };
        let len = search.matches.len();
        if len == 0 {
            return;
        }
        let current = search.current.unwrap_or(0);
        let next = if forward {
            (current + 1) % len
        } else {
            (current + len - 1) % len
        };
        search.current = Some(next);
        self.scroll_to_current_match(cx);
    }

    fn act_find(&mut self, _: &Find, window: &mut Window, cx: &mut Context<Self>) {
        self.open_search(window, cx);
    }

    fn handle_search_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ks = &event.keystroke;
        let m = &ks.modifiers;
        let key = ks.key.as_str();
        cx.stop_propagation();
        if m.platform {
            match key {
                "g" => {
                    self.search_step(!m.shift, cx);
                }
                "f" => {
                    // Already open; keep the query as-is.
                }
                _ => {}
            }
            return;
        }
        match key {
            "escape" => {
                self.close_search(window, cx);
                return;
            }
            "enter" | "return" => {
                self.search_step(!m.shift, cx);
                return;
            }
            "up" => {
                self.search_step(false, cx);
                return;
            }
            "down" => {
                self.search_step(true, cx);
                return;
            }
            "backspace" => {
                if m.control || m.alt {
                    // Ctrl+W / Option+Backspace: delete the last word.
                    if let Some(search) = self.search.as_mut() {
                        let trimmed = search.query.trim_end();
                        let cut = trimmed
                            .rfind(|c: char| c.is_whitespace())
                            .map(|i| i + 1)
                            .unwrap_or(0);
                        search.query.truncate(cut);
                    }
                } else if let Some(search) = self.search.as_mut() {
                    search.query.pop();
                }
                self.update_search(cx);
                return;
            }
            "u" if m.control => {
                if let Some(search) = self.search.as_mut() {
                    search.query.clear();
                }
                self.update_search(cx);
                return;
            }
            _ => {}
        }
        if let Some(ch) = ks.key_char.as_deref() {
            if !ch.is_empty() && !ch.chars().any(|c| c.is_control()) {
                if let Some(search) = self.search.as_mut() {
                    search.query.push_str(ch);
                }
                self.update_search(cx);
            }
        }
    }

    fn clear_buffer(&mut self, cx: &mut Context<Self>) {
        let session = self.active_session(cx);
        session.update(cx, |s, cx| {
            term::clear_buffer(s);
            cx.notify();
        });
        cx.notify();
    }

    fn change_font_size(&mut self, delta: f32, cx: &mut Context<Self>) {
        self.font_size_px = (self.font_size_px + delta).clamp(6.0, 48.0);
        cx.notify();
    }

    fn jump_prompt(&mut self, forward: bool, cx: &mut Context<Self>) {
        let session = self.active_session(cx);
        session.update(cx, |s, cx| {
            if s.jump_to_prompt(forward) {
                cx.notify();
            }
        });
        cx.notify();
    }

    // ------------------------------------------------------------------
    // Actions
    // ------------------------------------------------------------------

    fn act_new_tab(&mut self, _: &NewTab, window: &mut Window, cx: &mut Context<Self>) {
        self.new_tab(window, cx);
    }
    fn act_close_tab(&mut self, _: &CloseTab, window: &mut Window, cx: &mut Context<Self>) {
        self.close_tab(self.active, window, cx);
    }
    fn act_copy(&mut self, _: &Copy, _window: &mut Window, cx: &mut Context<Self>) {
        self.copy(cx);
    }
    fn act_paste(&mut self, _: &Paste, _window: &mut Window, cx: &mut Context<Self>) {
        self.paste(cx);
    }
    fn act_clear(&mut self, _: &ClearBuffer, _window: &mut Window, cx: &mut Context<Self>) {
        self.clear_buffer(cx);
    }
    fn act_increase(&mut self, _: &IncreaseFontSize, _window: &mut Window, cx: &mut Context<Self>) {
        self.change_font_size(1.0, cx);
    }
    fn act_decrease(&mut self, _: &DecreaseFontSize, _window: &mut Window, cx: &mut Context<Self>) {
        self.change_font_size(-1.0, cx);
    }
    fn act_reset(&mut self, _: &ResetFontSize, _window: &mut Window, cx: &mut Context<Self>) {
        self.font_size_px = self.config.font_size;
        cx.notify();
    }
    fn act_prev_tab(&mut self, _: &PreviousTab, window: &mut Window, cx: &mut Context<Self>) {
        self.cycle_tab(-1, window, cx);
    }
    fn act_next_tab(&mut self, _: &NextTab, window: &mut Window, cx: &mut Context<Self>) {
        self.cycle_tab(1, window, cx);
    }

    // ------------------------------------------------------------------
    // Keyboard
    // ------------------------------------------------------------------

    fn on_key_down(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        if self.search.is_some() {
            self.handle_search_key(event, _window, cx);
            return;
        }
        let ks = &event.keystroke;
        let m = &ks.modifiers;
        let key = ks.key.as_str();

        // Keys bound as app actions are handled by their action handlers;
        // ignore them here so nothing is sent to the PTY twice, but mark the
        // event handled so AppKit doesn't fall through to its own shortcuts.
        if m.platform && !m.control && !m.alt {
            match (key, m.shift) {
                ("t", false) | ("w", false) | ("c", false) | ("v", false) | ("k", false)
                | ("f", false) | ("=", _) | ("+", _) | ("-", false) | ("0", false)
                | ("[", true) | ("]", true) => {
                    cx.stop_propagation();
                    return;
                }
                ("up", false) => {
                    self.jump_prompt(false, cx);
                    cx.stop_propagation();
                    return;
                }
                ("down", false) => {
                    self.jump_prompt(true, cx);
                    cx.stop_propagation();
                    return;
                }
                _ => {
                    if key.len() == 1 && key.as_bytes()[0].is_ascii_digit() {
                        if let Ok(n) = key.parse::<usize>() {
                            if n >= 1 && n <= self.tabs.len() {
                                self.select_tab(n - 1, _window, cx);
                            }
                        }
                        cx.stop_propagation();
                        return;
                    }
                }
            }
        }
        if m.control && !m.platform && !m.alt && key == "tab" {
            self.cycle_tab(if m.shift { -1 } else { 1 }, _window, cx);
            cx.stop_propagation();
            return;
        }

        let options = InputOptions { option_as_meta: self.config.option_as_meta };
        let session = self.active_session(cx);
        session.update(cx, |s, cx| {
            s.handle_keystroke(ks, event.is_held, options);
            cx.notify();
        });
        cx.stop_propagation();
        cx.notify();
    }

    fn on_key_up(&mut self, event: &KeyUpEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let session = self.active_session(cx);
        session.update(cx, |s, _cx| {
            s.handle_key_up(&event.keystroke);
        });
    }

    // ------------------------------------------------------------------
    // Mouse
    // ------------------------------------------------------------------

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus_handle, cx);
        let bounds = *self.bounds_store.borrow();
        if event.button == MouseButton::Left && event.modifiers.platform {
            let link = self.active_session(cx).read(cx).link_at(event.position, bounds);
            if let Some(url) = link {
                cx.open_url(&url);
                return;
            }
        }
        let session = self.active_session(cx);
        session.update(cx, |s, cx| {
            if s.mouse_down(
                event.position,
                bounds,
                event.button,
                event.click_count,
                event.modifiers,
            ) {
                cx.notify();
            }
        });
        cx.notify();
    }

    fn on_mouse_move(&mut self, event: &MouseMoveEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let bounds = *self.bounds_store.borrow();
        let session = self.active_session(cx);
        session.update(cx, |s, cx| {
            if s.mouse_move(event.position, bounds, event.pressed_button, event.modifiers) {
                cx.notify();
            }
            if event.pressed_button.is_some()
                && s.mouse_drag(event.position, bounds, event.pressed_button, event.modifiers)
            {
                cx.notify();
            }
        });
        cx.notify();
    }

    fn on_mouse_up(&mut self, event: &MouseUpEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let bounds = *self.bounds_store.borrow();
        let session = self.active_session(cx);
        session.update(cx, |s, cx| {
            if s.mouse_up(event.position, bounds, event.button, event.modifiers) {
                cx.notify();
            }
        });
        cx.notify();
    }

    fn on_scroll_wheel(&mut self, event: &ScrollEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let bounds = *self.bounds_store.borrow();
        let metrics = *self.metrics_store.borrow();
        let line_h = metrics.height;
        let dy = event.delta.pixel_delta(line_h).y;
        let mut lines = (f32::from(dy) / f32::from(line_h)).round() as i32;
        if lines == 0 && dy != Pixels::ZERO {
            lines = if dy > Pixels::ZERO { 1 } else { -1 };
        }
        let session = self.active_session(cx);
        session.update(cx, |s, cx| {
            if s.scroll(event.position, bounds, lines, event.modifiers) {
                cx.notify();
            }
        });
        cx.notify();
    }

    // ------------------------------------------------------------------
    // Rendering
    // ------------------------------------------------------------------

    fn render_tab_bar(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme.clone();
        let tabs: Vec<(String, bool)> = self
            .tabs
            .iter()
            .enumerate()
            .map(|(i, tab)| (tab.read(cx).display_title(), i == self.active))
            .collect();

        let mut bar = div()
            .id("tab-bar")
            .flex()
            .flex_row()
            .items_center()
            .h(px(32.0))
            .w_full()
            .flex_none()
            .bg(rgb(theme.tab_bar_background.to_hex()))
            .text_sm();

        for (i, (title, active)) in tabs.into_iter().enumerate() {
            let bg = if active { theme.tab_active_background } else { theme.tab_inactive_background };
            let fg = if active { theme.tab_text } else { theme.tab_inactive_text };
            let close_fg = theme.tab_inactive_text;
            let tab = div()
                .id(("tab", i))
                .flex()
                .flex_row()
                .items_center()
                .h_full()
                .px_3()
                .gap_2()
                .bg(rgb(bg.to_hex()))
                .text_color(rgb(fg.to_hex()))
                .cursor_pointer()
                .on_click(cx.listener(move |this, _event: &ClickEvent, window, cx| {
                    this.select_tab(i, window, cx);
                }))
                .child(div().max_w(px(220.0)).truncate().child(title))
                .child(
                    div()
                        .id(("tab-close", i))
                        .px_1()
                        .rounded_sm()
                        .text_color(rgb(close_fg.to_hex()))
                        .cursor_pointer()
                        .hover(|style| style.bg(rgb(0x444444)))
                        .on_click(cx.listener(move |this, _event: &ClickEvent, window, cx| {
                            cx.stop_propagation();
                            this.close_tab(i, window, cx);
                        }))
                        .child("×"),
                );
            bar = bar.child(tab);
        }

        bar = bar.child(
            div()
                .id("new-tab")
                .px_3()
                .h_full()
                .flex()
                .items_center()
                .text_color(rgb(theme.tab_inactive_text.to_hex()))
                .cursor_pointer()
                .hover(|style| style.bg(rgb(theme.tab_active_background.to_hex())))
                .on_click(cx.listener(|this, _event: &ClickEvent, window, cx| {
                    this.new_tab(window, cx);
                }))
                .child("+"),
        );

        bar.into_any_element()
    }

    fn render_search_bar(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let search = self.search.as_ref()?;
        let theme = self.theme.clone();
        let query_empty = search.query.is_empty() && self.marked_string.is_empty();
        let text: String = if query_empty {
            "Search (regex)".to_string()
        } else {
            format!("{}{}", search.query, self.marked_string)
        };
        let text_color = if query_empty {
            rgb(theme.tab_inactive_text.to_hex())
        } else {
            rgb(theme.tab_text.to_hex())
        };
        let status = if search.query.is_empty() {
            String::new()
        } else if search.invalid {
            "Invalid regex".to_string()
        } else if search.matches.is_empty() {
            "No matches".to_string()
        } else {
            format!("{}/{}", search.current.map(|i| i + 1).unwrap_or(0), search.matches.len())
        };
        let status_color = if search.invalid {
            rgb(theme.ansi[1].to_hex())
        } else {
            rgb(theme.tab_inactive_text.to_hex())
        };
        let border = if search.invalid {
            rgb(theme.ansi[1].to_hex())
        } else {
            rgb(theme.mark_prompt.to_hex())
        };
        let button_color = rgb(theme.tab_text.to_hex());
        let hover_bg = rgb(theme.tab_active_background.to_hex());

        Some(
            div()
                .id("search-bar")
                .occlude()
                .absolute()
                .top(px(8.0))
                .right(px(16.0))
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .h(px(28.0))
                .px_2()
                .rounded_md()
                .border_1()
                .border_color(border)
                .bg(rgb(theme.tab_bar_background.to_hex()))
                .text_sm()
                .shadow_lg()
                .child(
                    div()
                        .min_w(px(200.0))
                        .max_w(px(360.0))
                        .truncate()
                        .text_color(text_color)
                        .child(text),
                )
                .child(div().text_color(status_color).child(status))
                .child(
                    div()
                        .id("search-prev")
                        .px_1()
                        .rounded_sm()
                        .cursor_pointer()
                        .text_color(button_color)
                        .hover(move |style| style.bg(hover_bg))
                        .on_click(cx.listener(|this, _event: &ClickEvent, _window, cx| {
                            cx.stop_propagation();
                            this.search_step(false, cx);
                        }))
                        .child("↑"),
                )
                .child(
                    div()
                        .id("search-next")
                        .px_1()
                        .rounded_sm()
                        .cursor_pointer()
                        .text_color(button_color)
                        .hover(move |style| style.bg(hover_bg))
                        .on_click(cx.listener(|this, _event: &ClickEvent, _window, cx| {
                            cx.stop_propagation();
                            this.search_step(true, cx);
                        }))
                        .child("↓"),
                )
                .child(
                    div()
                        .id("search-close")
                        .px_1()
                        .rounded_sm()
                        .cursor_pointer()
                        .text_color(button_color)
                        .hover(move |style| style.bg(hover_bg))
                        .on_click(cx.listener(|this, _event: &ClickEvent, window, cx| {
                            cx.stop_propagation();
                            this.close_search(window, cx);
                        }))
                        .child("×"),
                )
                .into_any_element(),
        )
    }

    fn render_terminal(&self, cx: &mut Context<Self>) -> AnyElement {
        let active = self.tabs.get(self.active).cloned();
        let focus = self.focus_handle.clone();
        let font_family = self.font_family.clone();
        let fallbacks = self.fallbacks.clone();
        let preedit = if self.search.is_none() && self.marked_range.is_some() && !self.marked_string.is_empty() {
            Some(self.marked_string.clone())
        } else {
            None
        };
        let search_overlay = self
            .search
            .as_ref()
            .map(|s| (s.matches.clone(), s.current));
        let font_size = px(self.font_size_px);
        let line_height = self.line_height;
        let padding = self.config.padding;
        let bounds_store = self.bounds_store.clone();
        let metrics_store = self.metrics_store.clone();
        let entity = cx.entity();

        let canvas = canvas(
            move |_bounds, _window, _cx| {},
            move |bounds, _state, window, cx| {
                let metrics = term::compute_cell_metrics(window, &font_family, font_size, line_height);
                *metrics_store.borrow_mut() = metrics;
                let pad = px(padding);
                let inner = Bounds::new(
                    bounds.origin + point(pad, pad),
                    size(
                        (bounds.size.width - pad * 2.0).max(px(1.0)),
                        (bounds.size.height - pad * 2.0).max(px(1.0)),
                    ),
                );
                *bounds_store.borrow_mut() = inner;
                let cols = ((f32::from(inner.size.width) / f32::from(metrics.width)).floor() as usize).max(2);
                let rows = ((f32::from(inner.size.height) / f32::from(metrics.height)).floor() as usize).max(1);
                if let Some(session) = &active {
                    let focused = focus.is_focused(window);
                    let overlay = search_overlay.as_ref().map(|(matches, current)| {
                        render::SearchOverlay { matches: matches.as_slice(), current: *current }
                    });
                    session.update(cx, |s, cx| {
                        s.resize(cols, rows, f32::from(metrics.width), f32::from(metrics.height));
                        render::paint_terminal(
                            s,
                            inner,
                            metrics,
                            &font_family,
                            &fallbacks,
                            preedit.as_deref(),
                            overlay,
                            focused,
                            window,
                            cx,
                        );
                    });
                }
                window.handle_input(&focus, ElementInputHandler::new(bounds, entity.clone()), cx);
            },
        );

        div()
            .id("terminal-area")
            .relative()
            .flex_1()
            .w_full()
            .overflow_hidden()
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::on_mouse_down))
            .on_mouse_down(MouseButton::Middle, cx.listener(Self::on_mouse_down))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up(MouseButton::Right, cx.listener(Self::on_mouse_up))
            .on_mouse_up(MouseButton::Middle, cx.listener(Self::on_mouse_up))
            .on_scroll(cx.listener(Self::on_scroll_wheel))
            .child(canvas.size_full())
            .into_any_element()
    }
}

/// Build the fallback font list: installed Nerd Fonts (Mono variants first,
/// so icons stay single-cell), then user-configured families, then symbol,
/// emoji and CJK system fonts.
fn detect_fallbacks(available: &[String], primary: &str, extra: &[String]) -> Vec<String> {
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

fn expand_tilde(path: &str) -> PathBuf {
    if let Some(rest) = path.strip_prefix("~/") {
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home).join(rest);
        }
    }
    PathBuf::from(path)
}

impl Render for AppView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let title = self
            .tabs
            .get(self.active)
            .map(|t| t.read(cx).display_title())
            .unwrap_or_else(|| "gpterm".into());
        let full_title = format!("{title} — gpterm");
        if full_title != self.last_title {
            window.set_window_title(&full_title);
            self.last_title = full_title;
        }

        let theme = self.theme.clone();
        let tab_bar = self.render_tab_bar(cx);
        let terminal = self.render_terminal(cx);
        let search_bar = self.render_search_bar(cx);

        div()
            .id("gpterm-root")
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(theme.background.to_hex()))
            .text_color(rgb(theme.foreground.to_hex()))
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key_down))
            .on_key_up(cx.listener(Self::on_key_up))
            .on_action(cx.listener(Self::act_new_tab))
            .on_action(cx.listener(Self::act_close_tab))
            .on_action(cx.listener(Self::act_copy))
            .on_action(cx.listener(Self::act_paste))
            .on_action(cx.listener(Self::act_clear))
            .on_action(cx.listener(Self::act_increase))
            .on_action(cx.listener(Self::act_decrease))
            .on_action(cx.listener(Self::act_reset))
            .on_action(cx.listener(Self::act_prev_tab))
            .on_action(cx.listener(Self::act_next_tab))
            .on_action(cx.listener(Self::act_find))
            .child(tab_bar)
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .w_full()
                    .min_h_0()
                    .child(terminal)
                    .children(search_bar),
            )
    }
}

impl EntityInputHandler for AppView {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        if self.marked_range.is_none() {
            return None;
        }
        let units: Vec<u16> = self.marked_string.encode_utf16().collect();
        let range = range.start.min(units.len())..range.end.min(units.len());
        *adjusted_range = Some(range.clone());
        String::from_utf16(&units[range]).ok()
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        // The caret always sits at the end of the marked (composing) text.
        let end = if self.marked_range.is_some() {
            self.marked_string.encode_utf16().count()
        } else {
            0
        };
        Some(UTF16Selection { range: end..end, reversed: false })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        self.marked_range
            .as_ref()
            .map(|_| 0..self.marked_string.encode_utf16().count())
    }

    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.marked_range = None;
        self.marked_string.clear();
        window.notify_text_input_changed(&self.focus_handle);
        cx.notify();
    }

    fn paste(&mut self, item: ClipboardItem, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = item.text() {
            self.marked_range = None;
            self.marked_string.clear();
            if let Some(search) = self.search.as_mut() {
                let single_line: String = text.chars().filter(|c| *c != '\n' && *c != '\r').collect();
                search.query.push_str(&single_line);
                self.update_search(cx);
                window.notify_text_input_changed(&self.focus_handle);
                cx.notify();
                return;
            }
            let session = self.active_session(cx);
            session.update(cx, |s, cx| {
                s.paste(&text);
                cx.notify();
            });
            window.notify_text_input_changed(&self.focus_handle);
            cx.notify();
        }
    }

    fn replace_text_in_range(
        &mut self,
        _range: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.marked_range = None;
        self.marked_string.clear();
        if !text.is_empty() {
            if let Some(search) = self.search.as_mut() {
                let single_line: String = text.chars().filter(|c| *c != '\n' && *c != '\r').collect();
                search.query.push_str(&single_line);
                self.update_search(cx);
            } else {
                let session = self.active_session(cx);
                session.update(cx, |s, cx| {
                    s.write_bytes(text.as_bytes());
                    cx.notify();
                });
            }
        }
        window.notify_text_input_changed(&self.focus_handle);
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        new_text: &str,
        _new_selected_range: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let _ = range;
        if new_text.is_empty() {
            self.marked_range = None;
            self.marked_string.clear();
        } else {
            let len = new_text.encode_utf16().count();
            self.marked_range = Some(0..len);
            self.marked_string = new_text.to_string();
        }
        window.notify_text_input_changed(&self.focus_handle);
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        _range: Range<usize>,
        element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let bounds = *self.bounds_store.borrow();
        let metrics = *self.metrics_store.borrow();
        if bounds.size.width <= px(0.0) || self.tabs.is_empty() {
            return Some(element_bounds);
        }
        let session = self.active_session(cx).read(cx);
        let cursor = session.term.cursor();
        let offset = session.term.display_offset() as i32;
        let row = (cursor.pos.row.0 + offset).max(0) as f32;
        let col = cursor.pos.col.0 as f32;
        let origin = bounds.origin
            + point(
                px(col * f32::from(metrics.width)),
                px(row * f32::from(metrics.height)),
            );
        Some(Bounds::new(origin, size(metrics.width, metrics.height)))
    }

    fn character_index_for_point(
        &mut self,
        _point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }

    fn accepts_text_input(&self, _window: &mut Window, _cx: &mut Context<Self>) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::{AppView, CliOptions};
    use gpui::{
        AppContext, Entity, EntityInputHandler, TestAppContext, VisualTestContext, WindowOptions,
    };
    use rio_vt::crosswords::square::Wide;
    use std::time::Duration;

    fn test_cli_with(command: Vec<&str>) -> CliOptions {
        CliOptions {
            command: Some(command.into_iter().map(|s| s.to_string()).collect()),
            font_family: Some("Menlo".into()),
            ..Default::default()
        }
    }

    fn test_cli() -> CliOptions {
        test_cli_with(vec!["/bin/cat"])
    }

    fn screen_text(view: &Entity<AppView>, cx: &mut TestAppContext) -> String {
        view.read_with(cx, |view, cx| {
            let session = view.tabs[0].read(cx);
            session
                .term
                .visible_rows()
                .iter()
                .map(|row| {
                    row.inner
                        .iter()
                        .filter(|sq| !matches!(sq.wide(), Wide::Spacer | Wide::LeadingSpacer))
                        .map(|sq| match sq.c() {
                            '\0' => ' ',
                            c => c,
                        })
                        .collect::<String>()
                        .trim_end()
                        .to_string()
                })
                .collect::<Vec<_>>()
                .join("\n")
        })
    }

    fn wait_for(view: &Entity<AppView>, cx: &mut TestAppContext, needle: &str) -> String {
        let mut text = String::new();
        for _ in 0..100 {
            text = screen_text(view, cx);
            if text.contains(needle) {
                return text;
            }
            std::thread::sleep(Duration::from_millis(20));
            cx.run_until_parked();
        }
        text
    }

    #[gpui::test]
    async fn typing_reaches_pty_and_echoes(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let window = cx
            .update(|cx| {
                cx.open_window(WindowOptions::default(), |window, cx| {
                    let view = cx.new(|cx| AppView::new(test_cli(), window, cx));
                    view.update(cx, |view, cx| view.start(window, cx));
                    view
                })
            })
            .await
            .unwrap();
        let mut vcx = VisualTestContext::from_window(window.into(), cx);
        let view = window.root(&mut vcx).unwrap();
        // Give the PTY a moment to start.
        std::thread::sleep(Duration::from_millis(100));
        vcx.run_until_parked();

        vcx.simulate_keystrokes("h i");
        let text = wait_for(&view, &mut vcx, "hi");
        assert!(text.contains("hi"), "screen was:\n{text}");

        // Backspace deletes the echoed character in cat.
        vcx.simulate_keystrokes("backspace");
        std::thread::sleep(Duration::from_millis(150));
        vcx.run_until_parked();
        let text = screen_text(&view, &mut vcx);
        assert!(!text.contains("hi"), "screen was:\n{text}");

        // Ctrl+C (0x03) is forwarded to the PTY.
        vcx.simulate_keystrokes("ctrl-c");
        std::thread::sleep(Duration::from_millis(100));
        vcx.run_until_parked();
    }

    #[gpui::test]
    async fn ime_composition_is_held_until_commit(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let window = cx
            .update(|cx| {
                cx.open_window(WindowOptions::default(), |window, cx| {
                    let view = cx.new(|cx| AppView::new(test_cli(), window, cx));
                    view.update(cx, |view, cx| view.start(window, cx));
                    view
                })
            })
            .await
            .unwrap();
        let mut vcx = VisualTestContext::from_window(window.into(), cx);
        let view = window.root(&mut vcx).unwrap();
        std::thread::sleep(Duration::from_millis(100));
        vcx.run_until_parked();

        // Start composing "にほん": nothing may reach the PTY yet, and the
        // composing text is tracked for inline preedit rendering.
        vcx.update(|window, cx| {
            view.update(cx, |view, cx| {
                view.replace_and_mark_text_in_range(None, "にほん", None, window, cx);
            });
        });
        let (marked, has_marked) = view.read_with(&vcx, |view, _| {
            (view.marked_string.clone(), view.marked_range.is_some())
        });
        assert!(has_marked);
        assert_eq!(marked, "にほん");
        std::thread::sleep(Duration::from_millis(120));
        vcx.run_until_parked();
        let text = screen_text(&view, &mut vcx);
        assert!(!text.contains("にほん"), "preedit leaked to PTY:\n{text}");

        // Commit "日本": only the committed text reaches the PTY and echoes.
        vcx.update(|window, cx| {
            view.update(cx, |view, cx| {
                view.replace_text_in_range(None, "日本", window, cx);
            });
        });
        let text = wait_for(&view, &mut vcx, "日本");
        assert!(text.contains("日本"), "screen was:\n{text}");
        let still_marked = view.read_with(&vcx, |view, _| view.marked_range.is_some());
        assert!(!still_marked);
    }

    #[gpui::test]
    async fn tab_shortcuts_work(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        cx.update(|cx| crate::app::bind_keys(cx));
        let window = cx
            .update(|cx| {
                cx.open_window(WindowOptions::default(), |window, cx| {
                    let view = cx.new(|cx| AppView::new(test_cli(), window, cx));
                    view.update(cx, |view, cx| view.start(window, cx));
                    view
                })
            })
            .await
            .unwrap();
        let mut vcx = VisualTestContext::from_window(window.into(), cx);
        let view = window.root(&mut vcx).unwrap();
        std::thread::sleep(Duration::from_millis(80));
        vcx.run_until_parked();

        let tabs = |view: &Entity<AppView>, cx: &mut TestAppContext| {
            view.read_with(cx, |view, _| (view.tabs.len(), view.active))
        };
        assert_eq!(tabs(&view, &mut vcx), (1, 0));

        // Cmd+T opens a second tab and focuses it.
        vcx.simulate_keystrokes("cmd-t");
        assert_eq!(tabs(&view, &mut vcx), (2, 1));

        // Cmd+1 switches back to the first tab.
        vcx.simulate_keystrokes("cmd-1");
        assert_eq!(tabs(&view, &mut vcx), (2, 0));

        // Typing goes to the active tab.
        vcx.simulate_keystrokes("o k");
        let text = wait_for(&view, &mut vcx, "ok");
        assert!(text.contains("ok"), "screen was:\n{text}");

        // Cmd+W closes the active tab.
        vcx.simulate_keystrokes("cmd-w");
        assert_eq!(tabs(&view, &mut vcx), (1, 0));
    }

    #[gpui::test]
    async fn special_keys_are_encoded_for_the_pty(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        cx.update(|cx| crate::app::bind_keys(cx));
        // `cat -v` prints control bytes visibly (e.g. ESC as ^[, Ctrl-A as ^A)
        // with echo disabled, so we can assert the exact bytes reaching the PTY.
        let cli = test_cli_with(vec!["/bin/sh", "-c", "stty -echo -icanon min 1 time 0; cat -v"]);
        let window = cx
            .update(|cx| {
                cx.open_window(WindowOptions::default(), |window, cx| {
                    let view = cx.new(|cx| AppView::new(cli, window, cx));
                    view.update(cx, |view, cx| view.start(window, cx));
                    view
                })
            })
            .await
            .unwrap();
        let mut vcx = VisualTestContext::from_window(window.into(), cx);
        let view = window.root(&mut vcx).unwrap();
        std::thread::sleep(Duration::from_millis(120));
        vcx.run_until_parked();

        // iTerm2 default mappings and control keys.
        vcx.simulate_keystrokes("cmd-left");
        let text = wait_for(&view, &mut vcx, "^A");
        assert!(text.contains("^A"), "Cmd+Left -> Ctrl-A missing:\n{text}");

        vcx.simulate_keystrokes("cmd-right");
        let text = wait_for(&view, &mut vcx, "^A^E");
        assert!(text.contains("^A^E"), "Cmd+Right -> Ctrl-E missing:\n{text}");

        vcx.simulate_keystrokes("alt-left");
        let text = wait_for(&view, &mut vcx, "^A^E^[b");
        assert!(text.contains("^[b"), "Option+Left -> Esc b missing:\n{text}");

        vcx.simulate_keystrokes("ctrl-space");
        let text = wait_for(&view, &mut vcx, "^@");
        assert!(text.contains("^@"), "Ctrl+Space -> NUL missing:\n{text}");

        vcx.simulate_keystrokes("up");
        let text = wait_for(&view, &mut vcx, "^[[A");
        assert!(text.contains("^[[A"), "Up arrow -> CSI A missing:\n{text}");

        vcx.simulate_keystrokes("shift-tab");
        let text = wait_for(&view, &mut vcx, "^[[Z");
        assert!(text.contains("^[[Z"), "Shift+Tab -> CSI Z missing:\n{text}");

        vcx.simulate_keystrokes("backspace");
        let text = wait_for(&view, &mut vcx, "^?");
        assert!(text.contains("^?"), "Backspace -> DEL missing:\n{text}");

        // A multi-byte UTF-8 character typed directly reaches the PTY intact
        // (cat -v renders its bytes 0xE3 0x81 0x82 as M-c M-^A M-^B).
        vcx.simulate_input("あ");
        let text = wait_for(&view, &mut vcx, "M-^A");
        assert!(text.contains("M-^A"), "UTF-8 input missing:\n{text}");
    }

    #[gpui::test]
    async fn search_finds_scrolls_and_cycles_matches(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        cx.update(|cx| crate::app::bind_keys(cx));
        let window = cx
            .update(|cx| {
                cx.open_window(WindowOptions::default(), |window, cx| {
                    let view = cx.new(|cx| AppView::new(test_cli(), window, cx));
                    view.update(cx, |view, cx| view.start(window, cx));
                    view
                })
            })
            .await
            .unwrap();
        let mut vcx = VisualTestContext::from_window(window.into(), cx);
        let view = window.root(&mut vcx).unwrap();
        std::thread::sleep(Duration::from_millis(80));
        vcx.run_until_parked();

        // Feed scrollback content with two matches, one far above the screen.
        vcx.update(|_, cx| {
            let session = view.read(cx).tabs[0].clone();
            session.update(cx, |session, cx| {
                session.feed(b"needle first\r\n", cx);
                for i in 0..80 {
                    session.feed(format!("filler line {i}\r\n").as_bytes(), cx);
                }
                session.feed(b"needle second\r\n", cx);
                cx.notify();
            });
        });

        // Cmd+F opens the search bar; typing goes to the query, not the PTY.
        vcx.simulate_keystrokes("cmd-f");
        assert!(view.read_with(&vcx, |view, _| view.search.is_some()));
        vcx.simulate_keystrokes("n e e d l e");
        let (query, count, invalid, current) = view.read_with(&vcx, |view, _| {
            let search = view.search.as_ref().unwrap();
            (
                search.query.clone(),
                search.matches.len(),
                search.invalid,
                search.current,
            )
        });
        assert_eq!(query, "needle");
        assert!(!invalid);
        assert_eq!(count, 2);
        assert!(current.is_some());
        let current_visible = |view: &Entity<AppView>, vcx: &mut TestAppContext| -> (bool, bool, usize) {
            view.read_with(vcx, |view, cx| {
                let search = view.search.as_ref().unwrap();
                let session = view.tabs[0].read(cx);
                let idx = search.current.unwrap();
                let m = search.matches[idx];
                let base = session.term.lines_evicted() as i64 + session.term.history_size() as i64;
                let offset = session.term.display_offset() as i64;
                let rows = session.term.screen_lines() as i64;
                let top = base - offset;
                (m.abs_start >= top && m.abs_start < top + rows, offset > 0, idx)
            })
        };
        let (visible, _, first_idx) = current_visible(&view, &mut vcx);
        assert!(visible, "current match should be scrolled into view");
        // Typing in the search bar must not reach cat (no extra echo).
        std::thread::sleep(Duration::from_millis(120));
        vcx.run_until_parked();
        let text = screen_text(&view, &mut vcx);
        assert_eq!(text.matches("needle").count(), 1, "screen was:\n{text}");

        // Enter moves to the other match, scrolling it into view.
        vcx.simulate_keystrokes("enter");
        let (visible2, scrolled2, second_idx) = current_visible(&view, &mut vcx);
        assert_ne!(second_idx, first_idx);
        assert!(visible2, "next match should be scrolled into view");
        let _ = scrolled2;

        // Shift+Enter goes back to the previous match.
        vcx.simulate_keystrokes("shift-enter");
        let back = view.read_with(&vcx, |view, _| view.search.as_ref().unwrap().current.unwrap());
        assert_eq!(back, first_idx);

        // An invalid regex is reported instead of panicking.
        vcx.simulate_keystrokes("backspace backspace backspace backspace backspace backspace");
        vcx.simulate_input("(");
        let (q, invalid) = view.read_with(&vcx, |view, _| {
            let s = view.search.as_ref().unwrap();
            (s.query.clone(), s.invalid)
        });
        assert_eq!(q, "(");
        assert!(invalid);

        // Escape closes the search and returns input to the terminal.
        vcx.simulate_keystrokes("escape");
        assert!(view.read_with(&vcx, |view, _| view.search.is_none()));
    }

    #[gpui::test]
    async fn search_accepts_ime_text(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        cx.update(|cx| crate::app::bind_keys(cx));
        let window = cx
            .update(|cx| {
                cx.open_window(WindowOptions::default(), |window, cx| {
                    let view = cx.new(|cx| AppView::new(test_cli(), window, cx));
                    view.update(cx, |view, cx| view.start(window, cx));
                    view
                })
            })
            .await
            .unwrap();
        let mut vcx = VisualTestContext::from_window(window.into(), cx);
        let view = window.root(&mut vcx).unwrap();
        std::thread::sleep(Duration::from_millis(80));
        vcx.run_until_parked();

        vcx.update(|_, cx| {
            let session = view.read(cx).tabs[0].clone();
            session.update(cx, |session, cx| {
                session.feed("日本語のテスト\r\n".as_bytes(), cx);
                cx.notify();
            });
        });
        vcx.simulate_keystrokes("cmd-f");
        vcx.update(|window, cx| {
            view.update(cx, |view, cx| {
                view.replace_and_mark_text_in_range(None, "にほん", None, window, cx);
                view.replace_text_in_range(None, "日本", window, cx);
            });
        });
        let (query, count) = view.read_with(&vcx, |view, _| {
            let s = view.search.as_ref().unwrap();
            (s.query.clone(), s.matches.len())
        });
        assert_eq!(query, "日本");
        assert_eq!(count, 1);
        std::thread::sleep(Duration::from_millis(100));
        vcx.run_until_parked();
        // The query text was not sent to cat.
        let text = screen_text(&view, &mut vcx);
        assert_eq!(text.matches("日本").count(), 1, "screen was:\n{text}");
    }

    #[gpui::test]
    async fn paste_uses_bracketed_paste_when_enabled(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        cx.update(|cx| crate::app::bind_keys(cx));
        let window = cx
            .update(|cx| {
                cx.open_window(WindowOptions::default(), |window, cx| {
                    let view = cx.new(|cx| AppView::new(test_cli(), window, cx));
                    view.update(cx, |view, cx| view.start(window, cx));
                    view
                })
            })
            .await
            .unwrap();
        let mut vcx = VisualTestContext::from_window(window.into(), cx);
        let view = window.root(&mut vcx).unwrap();
        std::thread::sleep(Duration::from_millis(80));
        vcx.run_until_parked();

        // Enable bracketed paste (DECSET 2004) in the session directly, then
        // paste through Cmd+V. cat echoes the bracketed payload; the terminal
        // consumes the markers so only the text is visible.
        vcx.update(|_, cx| {
            let session = view.read(cx).tabs[0].clone();
            session.update(cx, |session, cx| {
                session.feed(b"\x1b[?2004h", cx);
            });
            cx.write_to_clipboard(gpui::ClipboardItem::new_string("pasted".into()));
        });
        vcx.simulate_keystrokes("cmd-v");
        let text = wait_for(&view, &mut vcx, "pasted");
        assert!(text.contains("pasted"), "screen was:\n{text}");
    }
}
