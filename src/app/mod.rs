//! Root GPUI view: tab bar, active terminal, keybindings and IME plumbing.

mod layout;
mod palette;
mod profile;
mod render_ui;
mod search;
mod settings;
mod tmux_ui;

#[cfg(test)]
mod tests;

use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use gpui::prelude::*;
use gpui::*;

use crate::config::Config;
use crate::session::{SESSION_VERSION, SavedLayout, SavedPane, SavedSession, SavedTab, SavedWindow};
use crate::shell_integration::{self, Installed};
use crate::term::input::InputOptions;
use crate::term::{self, CellMetrics, ClickTarget, SpawnOptions, TerminalSession};
use crate::theme::Theme;
use crate::{
    ClearBuffer, ClosePane, CloseTab, Copy, CopyLastOutput, DecreaseFontSize, Find,
    IncreaseFontSize, MinimizeWindow, NewTab, NewWindow, NextPane, NextTab, OpenCommandPalette,
    OpenSettings, Paste, PreviousPane, PreviousTab, ResetFontSize, SplitDown, SplitRight,
    ToggleFullScreen, ToggleSidebar, ZoomPane, ZoomWindow,
};
use crate::updater::UpdateStatus;

use layout::{DividerDrag, FocusDir, LayoutNode, Pane, SplitDir, Tab};
use palette::PaletteUi;
use profile::{
    Profile, build_font_choices, build_hotkey_choices, build_profiles, build_theme_choices,
};
use render_ui::ContextMenuState;
use search::SearchUi;
use tmux_ui::TmuxState;

/// App-wide global hotkey state shared across windows so opening multiple
/// windows (Cmd+N) does not register duplicate OS hotkeys.
pub struct GlobalHotkeyState {
    manager: Option<GlobalHotKeyManager>,
    hotkey_id: Arc<AtomicU32>,
}

impl Global for GlobalHotkeyState {}

impl GlobalHotkeyState {
    pub fn init(spec: Option<&str>, cx: &mut App) {
        if cfg!(test) {
            return;
        }
        let hotkey_id = Arc::new(AtomicU32::new(0));
        let mut state = Self {
            manager: None,
            hotkey_id: hotkey_id.clone(),
        };
        state.reregister(spec);
        cx.set_global(state);

        // Dedicated listener thread wakes the app even while hidden.
        let (tx, rx) = flume::unbounded::<()>();
        std::thread::spawn(move || {
            let receiver = GlobalHotKeyEvent::receiver();
            while let Ok(event) = receiver.recv() {
                let active = hotkey_id.load(Ordering::Relaxed);
                if active != 0
                    && event.id() == active
                    && event.state() == HotKeyState::Pressed
                    && tx.send(()).is_err()
                {
                    break;
                }
            }
        });
        cx.spawn(async move |cx| {
            while rx.recv_async().await.is_ok() {
                cx.update(|cx| {
                    let any_active = cx
                        .windows()
                        .iter()
                        .any(|w| w.update(cx, |_, window, _| window.is_window_active()).unwrap_or(false));
                    if any_active {
                        cx.hide();
                    } else {
                        cx.activate(true);
                        if let Some(first) = cx.windows().first().copied() {
                            let _ = first.update(cx, |_, window, _| {
                                window.activate_window();
                            });
                        }
                    }
                });
            }
        })
        .detach();
    }

    pub fn reregister(&mut self, spec: Option<&str>) {
        if cfg!(test) {
            return;
        }
        self.manager = None;
        self.hotkey_id.store(0, Ordering::Relaxed);
        let Some(spec) = spec else {
            return;
        };
        match crate::hotkey::parse_hotkey(spec) {
            Some(hotkey) => match GlobalHotKeyManager::new() {
                Ok(manager) => match manager.register(hotkey) {
                    Ok(()) => {
                        self.hotkey_id.store(hotkey.id(), Ordering::Relaxed);
                        self.manager = Some(manager);
                    }
                    Err(err) => eprintln!("kiriterm: failed to register hotkey '{spec}': {err}"),
                },
                Err(err) => eprintln!("kiriterm: failed to initialize global hotkeys: {err}"),
            },
            None => eprintln!("kiriterm: invalid hotkey '{spec}'"),
        }
    }
}

/// Snapshot every open KiriTerm window and persist it to `session.json`
/// (unless disabled in config or running under tests).
pub fn save_all_windows(cx: &mut App) {
    if cfg!(test) {
        return;
    }
    let mut should_save = false;
    let mut windows = Vec::new();
    for handle in cx.windows() {
        let Some(app_handle) = handle.downcast::<AppView>() else {
            continue;
        };
        if let Ok((restore, snapshot)) = app_handle.update(cx, |view, window, cx| {
            (view.config.restore_session, view.snapshot_window(window, cx))
        }) {
            if restore {
                should_save = true;
                if let Some(saved) = snapshot {
                    windows.push(saved);
                }
            }
        }
    }
    if !should_save {
        SavedSession::clear();
        return;
    }
    if windows.is_empty() {
        return;
    }
    let session = SavedSession {
        version: SESSION_VERSION,
        windows,
    };
    if let Err(err) = session.save() {
        eprintln!("kiriterm: failed to save session: {err:#}");
    }
}

/// Command line overrides passed from `main`.
#[derive(Clone, Debug, Default)]
pub struct CliOptions {
    pub theme: Option<String>,
    pub font_family: Option<String>,
    pub font_size: Option<f32>,
    pub command: Option<Vec<String>>,
    pub cwd: Option<PathBuf>,
    pub profile: Option<String>,
    pub hotkey: Option<String>,
    pub open_settings: bool,
    pub background_opacity: Option<f32>,
    pub background_blur: Option<bool>,
}

/// Register the application key bindings (shared by `main` and tests).
pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("cmd-n", NewWindow, None),
        KeyBinding::new("cmd-t", NewTab, None),
        KeyBinding::new("cmd-c", Copy, None),
        KeyBinding::new("cmd-shift-c", CopyLastOutput, None),
        KeyBinding::new("cmd-v", Paste, None),
        KeyBinding::new("cmd-k", ClearBuffer, None),
        KeyBinding::new("cmd-=", IncreaseFontSize, None),
        KeyBinding::new("cmd-shift-=", IncreaseFontSize, None),
        KeyBinding::new("cmd--", DecreaseFontSize, None),
        KeyBinding::new("cmd-0", ResetFontSize, None),
        KeyBinding::new("cmd-shift-[", PreviousTab, None),
        KeyBinding::new("cmd-shift-]", NextTab, None),
        KeyBinding::new("cmd-f", Find, None),
        KeyBinding::new("cmd-shift-b", ToggleSidebar, None),
        KeyBinding::new("cmd-shift-p", OpenCommandPalette, None),
        KeyBinding::new("cmd-,", OpenSettings, None),
        KeyBinding::new("cmd-w", ClosePane, None),
        KeyBinding::new("cmd-shift-w", CloseTab, None),
        KeyBinding::new("cmd-d", SplitRight, None),
        KeyBinding::new("cmd-shift-d", SplitDown, None),
        KeyBinding::new("cmd-shift-enter", ZoomPane, None),
        KeyBinding::new("cmd-[", PreviousPane, None),
        KeyBinding::new("cmd-]", NextPane, None),
        KeyBinding::new("cmd-m", MinimizeWindow, None),
        KeyBinding::new("ctrl-cmd-f", ToggleFullScreen, None),
    ]);
}

pub struct AppView {
    config: Config,
    profiles: Vec<Profile>,
    default_profile: String,
    /// Chrome (tab bar, search bar, menus) theme, synced to the active pane.
    theme: Theme,
    tabs: Vec<Tab>,
    active: usize,
    next_pane_id: usize,
    next_split_id: usize,
    focus_handle: FocusHandle,
    window_focused: bool,
    pane_bounds: HashMap<usize, Rc<RefCell<Bounds<Pixels>>>>,
    pane_metrics: HashMap<usize, Rc<RefCell<CellMetrics>>>,
    _subscriptions: Vec<Subscription>,
    shell_integration: Option<Installed>,
    command: Option<Vec<String>>,
    default_cwd: Option<PathBuf>,
    marked_range: Option<Range<usize>>,
    marked_string: String,
    search: Option<SearchUi>,
    palette: Option<PaletteUi>,
    context_menu: Option<ContextMenuState>,
    /// (pane id, annotation index) under the pointer.
    hovered_annotation: Option<(usize, usize)>,
    /// (pane id, visible `(row, start_col, end_col)` spans) under Cmd+Hover.
    hovered_link: Option<(usize, Vec<(usize, usize, usize)>)>,
    /// Pane whose scrollbar thumb is being dragged.
    scrollbar_drag: Option<usize>,
    /// In-progress divider drag (split resizing).
    divider_drag: Option<DividerDrag>,
    last_title: String,
    exited_check: bool,
    window_handle: Option<gpui::AnyWindowHandle>,
    _hotkey_manager: Option<GlobalHotKeyManager>,
    hotkey_id: Arc<AtomicU32>,
    tmux: Option<TmuxState>,
    settings_open: bool,
    update_status: UpdateStatus,
    toast: Option<String>,
    toast_task: Option<Task<()>>,
    font_choices: Vec<String>,
    theme_choices: Vec<(String, String)>,
    hotkey_choices: Vec<Option<String>>,
}

impl AppView {
    pub fn new(cli: CliOptions, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let config = if cfg!(test) {
            Config::default()
        } else {
            match Config::load() {
                Ok(c) => c,
                Err(err) => {
                    eprintln!("kiriterm: {err:#}");
                    Config::default()
                }
            }
        };
        Self::new_with_config(cli, config, window, cx)
    }

    pub fn new_with_config(
        cli: CliOptions,
        mut config: Config,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        // Fold CLI overrides into the effective config so the settings UI
        // shows and persists what is actually in use.
        if let Some(family) = &cli.font_family {
            config.font_family = Some(family.clone());
        }
        if let Some(size) = cli.font_size {
            config.font_size = size;
        }
        if let Some(theme) = &cli.theme {
            config.theme = Some(theme.clone());
        }
        if let Some(profile) = &cli.profile {
            config.profile = profile.clone();
        }
        if let Some(hotkey) = &cli.hotkey {
            config.hotkey = Some(hotkey.clone());
        }
        if let Some(opacity) = cli.background_opacity {
            config.background_opacity = opacity.clamp(0.2, 1.0);
        }
        if let Some(blur) = cli.background_blur {
            config.background_blur = blur;
        }
        let available_fonts = cx.text_system().all_font_names();
        let font_choices = build_font_choices(&available_fonts, config.font_family.as_deref());
        let theme_choices = build_theme_choices(config.theme.as_deref());
        let hotkey_choices = build_hotkey_choices(config.hotkey.as_deref());
        let (profiles, default_profile) = build_profiles(&config, &cli, &available_fonts);
        let default_profile_obj = profiles
            .iter()
            .find(|p| p.name == default_profile)
            .unwrap_or(&profiles[0])
            .clone();
        let shell_integration = if config.shell_integration {
            match shell_integration::install() {
                Ok(installed) => Some(installed),
                Err(err) => {
                    eprintln!("kiriterm: shell integration unavailable: {err:#}");
                    None
                }
            }
        } else {
            None
        };
        let default_cwd = cli
            .cwd
            .clone()
            .or_else(|| default_profile_obj.default_directory.clone());
        let open_settings = cli.open_settings;

        // If the app didn't install a shared GlobalHotkeyState, fall back to
        // a per-window hotkey manager (single-window compatibility).
        let mut hotkey_manager = None;
        let hotkey_id = Arc::new(AtomicU32::new(0));
        if !cfg!(test) && !cx.has_global::<GlobalHotkeyState>() {
            if let Some(spec) = config.hotkey.clone() {
                match crate::hotkey::parse_hotkey(&spec) {
                    Some(hotkey) => match GlobalHotKeyManager::new() {
                        Ok(manager) => match manager.register(hotkey) {
                            Ok(()) => {
                                hotkey_id.store(hotkey.id(), Ordering::Relaxed);
                                hotkey_manager = Some(manager);
                            }
                            Err(err) => {
                                eprintln!("kiriterm: failed to register hotkey '{spec}': {err}");
                            }
                        },
                        Err(err) => {
                            eprintln!("kiriterm: failed to initialize global hotkeys: {err}");
                        }
                    },
                    None => eprintln!("kiriterm: invalid hotkey '{spec}'"),
                }
            }
        }

        Self {
            config,
            profiles,
            default_profile,
            theme: default_profile_obj.theme.clone(),
            tabs: Vec::new(),
            active: 0,
            next_pane_id: 0,
            next_split_id: 0,
            focus_handle: cx.focus_handle(),
            window_focused: true,
            pane_bounds: HashMap::new(),
            pane_metrics: HashMap::new(),
            _subscriptions: Vec::new(),
            shell_integration,
            command: cli.command,
            default_cwd,
            marked_range: None,
            marked_string: String::new(),
            search: None,
            palette: None,
            context_menu: None,
            hovered_annotation: None,
            hovered_link: None,
            scrollbar_drag: None,
            divider_drag: None,
            last_title: String::new(),
            exited_check: false,
            window_handle: None,
            _hotkey_manager: hotkey_manager,
            hotkey_id,
            tmux: None,
            settings_open: open_settings,
            update_status: UpdateStatus::Idle,
            toast: None,
            toast_task: None,
            font_choices,
            theme_choices,
            hotkey_choices,
        }
    }

    pub fn active_cwd(&self, cx: &App) -> Option<PathBuf> {
        self.active_session(cx)
            .and_then(|s| s.read(cx).cwd.clone())
            .or_else(|| self.default_cwd.clone())
    }

    fn default_profile_obj(&self) -> &Profile {
        self.profiles
            .iter()
            .find(|p| p.name == self.default_profile)
            .unwrap_or(&self.profiles[0])
    }

    fn profile_by_name(&self, name: &str) -> Option<&Profile> {
        self.profiles.iter().find(|p| p.name == name)
    }

    fn active_profile(&self) -> Option<&Profile> {
        self.tabs.get(self.active).map(|tab| tab.active_profile())
    }

    fn pane_profile(&self, pane_id: usize) -> Option<Profile> {
        self.tabs
            .get(self.active)
            .and_then(|tab| tab.profile_of(pane_id))
    }

    fn pane_metrics_of(&self, pane_id: usize) -> CellMetrics {
        self.pane_metrics
            .get(&pane_id)
            .map(|m| *m.borrow())
            .unwrap_or(CellMetrics {
                width: px(8.0),
                height: px(16.0),
                font_size: px(13.0),
                scale: 2.0,
            })
    }

    /// Keep the chrome theme in sync with the active pane's profile.
    fn sync_chrome_theme(&mut self) {
        if let Some(profile) = self.active_profile() {
            self.theme = profile.theme.clone();
        }
    }

    /// Ensure only the currently focused active pane runs a cursor blink timer,
    /// and clear its pending attention flag.
    fn sync_active_blink(&self, cx: &mut Context<Self>) {
        for (tab_idx, tab) in self.tabs.iter().enumerate() {
            let is_active_tab = tab_idx == self.active;
            for pane in &tab.panes {
                let active_and_focused =
                    self.window_focused && is_active_tab && pane.id == tab.active_pane;
                pane.session.update(cx, |s, cx| {
                    s.set_blink_active(active_and_focused, cx);
                    if active_and_focused {
                        if s.attention {
                            s.attention = false;
                        }
                        s.clear_completed_status();
                    }
                });
            }
        }
    }

    pub fn start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let cwd = self.default_cwd.clone();
        let profile = self.default_profile_obj().clone();
        let session = self.spawn_session(cwd, &profile, window, cx);
        let pane_id = self.alloc_pane_id();
        self.tabs.push(Tab::single(pane_id, session.clone(), profile));
        self.active = 0;
        self.observe_session(&session, cx);
        self.finish_start(window, cx);
    }

    /// Restore tabs, split layouts, profiles, and working directories from a
    /// previously saved window snapshot. Falls back to a single default tab if
    /// the snapshot has no valid tabs.
    pub fn start_from_saved(
        &mut self,
        saved: SavedWindow,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for saved_tab in saved.tabs {
            let mut id_map: HashMap<usize, usize> = HashMap::new();
            let mut panes: Vec<Pane> = Vec::new();
            for sp in saved_tab.panes {
                let profile = self
                    .profile_by_name(&sp.profile)
                    .cloned()
                    .unwrap_or_else(|| self.default_profile_obj().clone());
                let cwd = sp
                    .cwd
                    .map(PathBuf::from)
                    .filter(|p| p.is_dir());
                let session = self.spawn_session(cwd, &profile, window, cx);
                let pane_id = self.alloc_pane_id();
                self.observe_session(&session, cx);
                id_map.insert(sp.id, pane_id);
                panes.push(Pane {
                    id: pane_id,
                    session,
                    profile,
                });
            }
            if panes.is_empty() {
                continue;
            }
            let root = LayoutNode::from_saved(&saved_tab.root, &id_map, &mut self.next_split_id)
                .unwrap_or_else(|| LayoutNode::Leaf(panes[0].id));
            let active_pane = id_map
                .get(&saved_tab.active_pane)
                .copied()
                .unwrap_or(panes[0].id);
            self.tabs.push(Tab {
                root,
                panes,
                active_pane,
                tmux_window_id: None,
                zoomed: false,
            });
        }
        if self.tabs.is_empty() {
            self.start(window, cx);
            return;
        }
        self.active = saved.active_tab.min(self.tabs.len() - 1);
        self.finish_start(window, cx);
    }

    /// Build a serializable snapshot of this window's tabs, split layouts,
    /// profiles, and working directories.
    pub fn snapshot_window(&self, window: &Window, cx: &App) -> Option<SavedWindow> {
        let mut tabs: Vec<SavedTab> = Vec::new();
        let mut active_tab = 0usize;
        for (idx, tab) in self.tabs.iter().enumerate() {
            if tab.is_tmux() {
                continue;
            }
            let panes: Vec<SavedPane> = tab
                .panes
                .iter()
                .map(|pane| {
                    let cwd = pane
                        .session
                        .read(cx)
                        .cwd
                        .as_ref()
                        .map(|p| p.to_string_lossy().into_owned());
                    SavedPane {
                        id: pane.id,
                        profile: pane.profile.name.clone(),
                        cwd,
                    }
                })
                .collect();
            if panes.is_empty() {
                continue;
            }
            if idx == self.active {
                active_tab = tabs.len();
            }
            tabs.push(SavedTab {
                root: tab.root.to_saved(),
                panes,
                active_pane: tab.active_pane,
            });
        }
        if let Some(tmux) = &self.tmux {
            let insert_at = tmux.insert_index.min(tabs.len());
            let cwd = tmux
                .controller
                .read(cx)
                .cwd
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned());
            let id = usize::MAX - 1;
            let on_tmux = self.tabs.get(self.active).is_some_and(Tab::is_tmux);
            tabs.insert(
                insert_at,
                SavedTab {
                    root: SavedLayout::Leaf { id },
                    panes: vec![SavedPane {
                        id,
                        profile: tmux.profile.name.clone(),
                        cwd,
                    }],
                    active_pane: id,
                },
            );
            if on_tmux {
                active_tab = insert_at;
            } else if insert_at <= active_tab {
                active_tab += 1;
            }
        }
        if tabs.is_empty() {
            return None;
        }
        let bounds = window.window_bounds().get_bounds();
        Some(SavedWindow {
            x: f32::from(bounds.origin.x),
            y: f32::from(bounds.origin.y),
            width: f32::from(bounds.size.width),
            height: f32::from(bounds.size.height),
            active_tab: active_tab.min(tabs.len() - 1),
            tabs,
        })
    }

    pub(super) fn schedule_session_save(&self, cx: &mut Context<Self>) {
        if cfg!(test) || !self.config.restore_session {
            return;
        }
        cx.spawn(async move |_, cx| {
            cx.update(|cx| save_all_windows(cx));
        })
        .detach();
    }

    fn finish_start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_chrome_theme();
        let sub_in = cx.on_focus_in(&self.focus_handle, window, |this, _window, cx| {
            this.notify_focus(true, cx);
        });
        let sub_out = cx.on_focus_out(&self.focus_handle, window, |this, _event, _window, cx| {
            this.notify_focus(false, cx);
        });
        self._subscriptions.push(sub_in);
        self._subscriptions.push(sub_out);
        self.window_handle = Some(window.window_handle());
        window.set_background_appearance(self.window_background_appearance());

        if !cfg!(test) && !cx.has_global::<GlobalHotkeyState>() {
            let hotkey_id = self.hotkey_id.clone();
            let (tx, rx) = flume::unbounded::<()>();
            std::thread::spawn(move || {
                let receiver = GlobalHotKeyEvent::receiver();
                while let Ok(event) = receiver.recv() {
                    let active = hotkey_id.load(Ordering::Relaxed);
                    if active != 0
                        && event.id() == active
                        && event.state() == HotKeyState::Pressed
                        && tx.send(()).is_err()
                    {
                        break;
                    }
                }
            });
            cx.spawn(async move |this, cx| {
                while rx.recv_async().await.is_ok() {
                    if this
                        .update(cx, |app, cx| app.toggle_hotkey_window(cx))
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .detach();
        }
        window.focus(&self.focus_handle, cx);
        self.sync_active_blink(cx);
        if !cfg!(test) && self.config.auto_check_updates {
            self.start_update_check(false, cx);
        }
        self.schedule_session_save(cx);
        cx.notify();
    }

    /// Show/focus the window when inactive; hide the app when active.
    fn toggle_hotkey_window(&mut self, cx: &mut Context<Self>) {
        let Some(handle) = self.window_handle else {
            return;
        };
        let focus = self.focus_handle.clone();
        let _ = handle.update(cx, |_root, window, cx| {
            if window.is_window_active() {
                cx.hide();
            } else {
                cx.activate(true);
                window.activate_window();
                window.focus(&focus, cx);
            }
        });
    }

    fn notify_focus(&mut self, focused: bool, cx: &mut Context<Self>) {
        self.window_focused = focused;
        self.sync_active_blink(cx);
        if self.tabs.is_empty() {
            return;
        }
        let Some(session) = self.active_session(cx) else {
            return;
        };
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
            // Re-entrancy guard: removing panes notifies observers.
            cx.notify();
            return;
        }
        self.exited_check = true;

        // A session that started `tmux -CC` switches that pane into tmux
        // control-mode integration while keeping all other tabs intact.
        if self.tmux.is_none() {
            let found = self.tabs.iter().enumerate().find_map(|(tab_idx, tab)| {
                tab.panes
                    .iter()
                    .find(|pane| pane.session.read(cx).is_control_mode())
                    .map(|pane| (tab_idx, pane.id, pane.session.clone(), pane.profile.clone()))
            });
            if let Some((tab_idx, pane_id, controller, profile)) = found {
                self.enter_tmux_mode(tab_idx, pane_id, controller, profile, cx);
            }
        }
        if let Some(mut tmux) = self.tmux.take() {
            let events = tmux
                .controller
                .update(cx, |session, _| session.take_tmux_events());
            let mut leave = tmux.controller.read(cx).exited;
            if !events.is_empty() && self.process_tmux_events(&mut tmux, events, cx) {
                leave = true;
            }
            if tmux.rebuild {
                tmux.rebuild = false;
                self.rebuild_tmux_tabs(&mut tmux, cx);
            }
            self.tmux = Some(tmux);
            if leave {
                self.leave_tmux_mode(cx);
            }
        }

        let mut changed = false;
        let mut tab_idx = 0;
        while tab_idx < self.tabs.len() {
            let exited_ids: Vec<usize> = self.tabs[tab_idx]
                .panes
                .iter()
                .filter(|pane| {
                    let session = pane.session.read(cx);
                    session.exited && session.error.is_none()
                })
                .map(|pane| pane.id)
                .collect();
            if exited_ids.is_empty() {
                tab_idx += 1;
                continue;
            }
            changed = true;
            let empty = {
                let tab = &mut self.tabs[tab_idx];
                for id in &exited_ids {
                    tab.root.remove_leaf(*id);
                }
                tab.panes.retain(|pane| !exited_ids.contains(&pane.id));
                if !tab.panes.is_empty() && !tab.panes.iter().any(|p| p.id == tab.active_pane) {
                    tab.active_pane = tab.panes[0].id;
                }
                tab.panes.is_empty()
            };
            for id in &exited_ids {
                self.pane_bounds.remove(id);
                self.pane_metrics.remove(id);
            }
            if empty {
                self.tabs.remove(tab_idx);
                if self.active >= self.tabs.len() && self.active > 0 {
                    self.active -= 1;
                }
            } else {
                tab_idx += 1;
            }
        }
        if changed && self.tabs.is_empty() {
            self.exited_check = false;
            if let Some(handle) = self.window_handle {
                let _ = handle.update(cx, |_, window, _| {
                    window.remove_window();
                });
            } else {
                cx.quit();
            }
            return;
        }
        if changed {
            self.marked_range = None;
            self.marked_string.clear();
            self.search = None;
            self.sync_chrome_theme();
            self.sync_active_blink(cx);
        }
        self.exited_check = false;
        cx.notify();
    }

    fn alloc_pane_id(&mut self) -> usize {
        let id = self.next_pane_id;
        self.next_pane_id += 1;
        id
    }

    fn alloc_split_id(&mut self) -> usize {
        let id = self.next_split_id;
        self.next_split_id += 1;
        id
    }

    fn active_session(&self, _cx: &App) -> Option<Entity<TerminalSession>> {
        let tab = self
            .tabs
            .get(self.active.min(self.tabs.len().saturating_sub(1)))?;
        Some(tab.active_session())
    }

    fn shell_name_for(shell: &Option<String>) -> String {
        let shell = shell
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
        profile: &Profile,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<TerminalSession> {
        let metrics = term::compute_cell_metrics(
            window,
            &profile.font_family,
            px(profile.font_size),
            profile.line_height,
        );
        let pad = profile.padding;
        let active_dims = self.tabs.get(self.active).map(|tab| {
            let session = tab.active_session();
            let session = session.read(cx);
            (session.cols, session.rows)
        });
        let (cols, rows) = if let Some(dims) = active_dims {
            dims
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
            .or_else(|| profile.default_directory.clone())
            .or_else(|| self.default_cwd.clone())
            .or_else(|| std::env::var_os("HOME").map(PathBuf::from));
        let command = self.command.clone().or_else(|| profile.command.clone());
        let env = if command.is_none() && Self::shell_name_for(&profile.shell) == "zsh" {
            self.shell_integration
                .as_ref()
                .map(shell_integration::zsh_env)
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let opts = SpawnOptions {
            shell: profile.shell.clone(),
            command,
            cwd,
            cols,
            rows,
            cell_width: f32::from(metrics.width),
            cell_height: f32::from(metrics.height),
            scrollback: profile.scrollback,
            env,
            theme: profile.theme.clone(),
            cursor_blink: profile.cursor_blink,
            badge: profile.badge.clone(),
            notify_after_secs: self.config.notify_after_secs,
        };
        cx.new(|cx| TerminalSession::new(&opts, cx))
    }

    fn clear_marked(&mut self, window: &mut Window) {
        self.context_menu = None;
        self.hovered_annotation = None;
        self.scrollbar_drag = None;
        self.divider_drag = None;
        if self.marked_range.take().is_some() {
            self.marked_string.clear();
            window.notify_text_input_changed(&self.focus_handle);
        }
    }

    fn new_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.tabs.get(self.active).is_some_and(Tab::is_tmux) {
            self.tmux_send("new-window");
            return;
        }
        self.clear_marked(window);
        self.search = None;
        let profile = self
            .active_profile()
            .cloned()
            .unwrap_or_else(|| self.default_profile_obj().clone());
        let cwd = if self.command.is_some() || profile.command.is_some() {
            None
        } else {
            self.tabs
                .get(self.active)
                .and_then(|tab| tab.active_session().read(cx).cwd.clone())
        };
        let session = self.spawn_session(cwd, &profile, window, cx);
        let pane_id = self.alloc_pane_id();
        self.tabs.push(Tab::single(pane_id, session.clone(), profile));
        self.active = self.tabs.len() - 1;
        self.observe_session(&session, cx);
        self.sync_chrome_theme();
        self.sync_active_blink(cx);
        self.schedule_session_save(cx);
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    /// Open a new tab using the named profile (KiriTerm or imported iTerm2).
    fn new_tab_with_profile(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.tabs.get(self.active).is_some_and(Tab::is_tmux) {
            self.tmux_send("new-window");
            return;
        }
        let Some(profile) = self.profile_by_name(name).cloned() else {
            return;
        };
        self.clear_marked(window);
        self.search = None;
        let cwd = profile.default_directory.clone().or_else(|| {
            self.tabs
                .get(self.active)
                .and_then(|tab| tab.active_session().read(cx).cwd.clone())
        });
        let session = self.spawn_session(cwd, &profile, window, cx);
        let pane_id = self.alloc_pane_id();
        self.tabs.push(Tab::single(pane_id, session.clone(), profile));
        self.active = self.tabs.len() - 1;
        self.observe_session(&session, cx);
        self.sync_chrome_theme();
        self.sync_active_blink(cx);
        self.schedule_session_save(cx);
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    fn activate_pane(&mut self, pane_id: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return;
        };
        if tab.active_pane == pane_id {
            return;
        }
        tab.active_pane = pane_id;
        tab.zoomed = false;
        let is_tmux = tab.is_tmux();
        self.clear_marked(window);
        self.search = None;
        self.sync_chrome_theme();
        self.sync_active_blink(cx);
        if is_tmux {
            if let Some(pane) = self.tmux_pane_number(pane_id) {
                self.tmux_send(&format!("select-pane -t %{pane}"));
            }
        }
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    fn session_by_id(&self, pane_id: usize) -> Option<Entity<TerminalSession>> {
        self.tabs.get(self.active).and_then(|tab| tab.session(pane_id))
    }

    fn split_active(&mut self, dir: SplitDir, window: &mut Window, cx: &mut Context<Self>) {
        if self.tabs.get(self.active).is_some_and(Tab::is_tmux) {
            if let Some(pane) = self.tmux_active_pane_number() {
                let flag = match dir {
                    SplitDir::Row => "-h",
                    SplitDir::Column => "-v",
                };
                self.tmux_send(&format!("split-window {flag} -t %{pane}"));
            }
            return;
        }
        let Some(tab) = self.tabs.get(self.active) else {
            return;
        };
        let source = tab.active_session();
        let target = tab.active_pane;
        let profile = tab.active_profile().clone();
        let cwd = source.read(cx).cwd.clone();
        let session = self.spawn_session(cwd, &profile, window, cx);
        let new_id = self.alloc_pane_id();
        let split_id = self.alloc_split_id();
        let tab = &mut self.tabs[self.active];
        if tab.root.split_leaf(target, new_id, dir, split_id) {
            tab.panes.push(Pane {
                id: new_id,
                session: session.clone(),
                profile,
            });
            tab.active_pane = new_id;
            tab.zoomed = false;
            self.observe_session(&session, cx);
            self.clear_marked(window);
            self.search = None;
            self.sync_chrome_theme();
            self.sync_active_blink(cx);
            self.schedule_session_save(cx);
            window.focus(&self.focus_handle, cx);
            cx.notify();
        }
    }

    /// Close the active pane; closes the tab (or window) when it was the
    /// last pane.
    fn close_active_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.tabs.is_empty() {
            return;
        }
        let tab_idx = self.active.min(self.tabs.len() - 1);
        if self.tabs[tab_idx].is_tmux() {
            let tab = &self.tabs[tab_idx];
            if tab.panes.len() > 1 {
                if let Some(pane) = self.tmux_pane_number(tab.active_pane) {
                    self.tmux_send(&format!("kill-pane -t %{pane}"));
                }
            } else if let Some(window_id) = self.tmux_window_id_for_tab(tab_idx) {
                self.tmux_send(&format!("kill-window -t @{window_id}"));
            }
            return;
        }
        self.clear_marked(window);
        self.search = None;
        let pane_id = self.tabs[tab_idx].active_pane;
        let empty = {
            let tab = &mut self.tabs[tab_idx];
            tab.root.remove_leaf(pane_id);
            tab.panes.retain(|pane| pane.id != pane_id);
            if !tab.panes.is_empty() && !tab.panes.iter().any(|p| p.id == tab.active_pane) {
                tab.active_pane = tab.panes[0].id;
            }
            if tab.panes.len() <= 1 {
                tab.zoomed = false;
            }
            tab.panes.is_empty()
        };
        self.pane_bounds.remove(&pane_id);
        self.pane_metrics.remove(&pane_id);
        if empty {
            self.tabs.remove(tab_idx);
            if self.tabs.is_empty() {
                if !cfg!(test) && cx.windows().len() <= 1 {
                    SavedSession::clear();
                }
                window.remove_window();
                return;
            }
            self.active = self.active.min(self.tabs.len() - 1);
        }
        self.sync_chrome_theme();
        self.sync_active_blink(cx);
        self.schedule_session_save(cx);
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    fn cycle_pane(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return;
        };
        let ids = tab.leaf_ids();
        if ids.len() <= 1 {
            return;
        }
        let current = ids
            .iter()
            .position(|id| *id == tab.active_pane)
            .unwrap_or(0) as isize;
        let next = ids[((current + delta).rem_euclid(ids.len() as isize)) as usize];
        tab.active_pane = next;
        tab.zoomed = false;
        let is_tmux = tab.is_tmux();
        self.clear_marked(window);
        self.search = None;
        self.sync_chrome_theme();
        self.sync_active_blink(cx);
        if is_tmux {
            if let Some(pane) = self.tmux_pane_number(next) {
                self.tmux_send(&format!("select-pane -t %{pane}"));
            }
        }
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    fn focus_pane_dir(&mut self, dir: FocusDir, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return;
        };
        let mut rects = Vec::new();
        tab.root.collect_rects((0.0, 0.0, 1.0, 1.0), &mut rects);
        let Some(&(_, cur)) = rects.iter().find(|(id, _)| *id == tab.active_pane) else {
            return;
        };
        let (cx0, cy0) = (cur.0 + cur.2 / 2.0, cur.1 + cur.3 / 2.0);
        let mut best: Option<(usize, f32)> = None;
        for &(id, r) in &rects {
            if id == tab.active_pane {
                continue;
            }
            let (rx, ry) = (r.0 + r.2 / 2.0, r.1 + r.3 / 2.0);
            let (dx, dy) = (rx - cx0, ry - cy0);
            let in_dir = match dir {
                FocusDir::Left => dx < -0.01,
                FocusDir::Right => dx > 0.01,
                FocusDir::Up => dy < -0.01,
                FocusDir::Down => dy > 0.01,
            };
            if !in_dir {
                continue;
            }
            let dist = dx * dx + dy * dy;
            if best.is_none_or(|(_, d)| dist < d) {
                best = Some((id, dist));
            }
        }
        if let Some((id, _)) = best {
            tab.active_pane = id;
            tab.zoomed = false;
            let is_tmux = tab.is_tmux();
            self.clear_marked(window);
            self.search = None;
            self.sync_chrome_theme();
            self.sync_active_blink(cx);
            if is_tmux {
                if let Some(pane) = self.tmux_pane_number(id) {
                    self.tmux_send(&format!("select-pane -t %{pane}"));
                }
            }
            window.focus(&self.focus_handle, cx);
            cx.notify();
        }
    }

    fn close_tab(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if index >= self.tabs.len() {
            return;
        }
        if let Some(window_id) = self.tmux_window_id_for_tab(index) {
            self.tmux_send(&format!("kill-window -t @{window_id}"));
            return;
        }
        self.clear_marked(window);
        self.search = None;
        let removed = self.tabs.remove(index);
        for pane in &removed.panes {
            self.pane_bounds.remove(&pane.id);
            self.pane_metrics.remove(&pane.id);
        }
        if self.tabs.is_empty() {
            if !cfg!(test) && cx.windows().len() <= 1 {
                SavedSession::clear();
            }
            window.remove_window();
            return;
        }
        if self.active > index || self.active >= self.tabs.len() {
            self.active = self.active.saturating_sub(1);
        }
        self.active = self.active.min(self.tabs.len() - 1);
        self.sync_chrome_theme();
        self.sync_active_blink(cx);
        self.schedule_session_save(cx);
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    fn select_tab(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if index < self.tabs.len() {
            self.clear_marked(window);
            self.search = None;
            self.active = index;
            self.sync_chrome_theme();
            self.sync_active_blink(cx);
            if let Some(window_id) = self.tmux_window_id_for_tab(index) {
                self.tmux_send(&format!("select-window -t @{window_id}"));
            }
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
        self.sync_chrome_theme();
        self.sync_active_blink(cx);
        if let Some(window_id) = self.tmux_window_id_for_tab(self.active) {
            self.tmux_send(&format!("select-window -t @{window_id}"));
        }
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    pub(super) fn toggle_zoom_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return;
        };
        if tab.panes.len() <= 1 {
            tab.zoomed = false;
            return;
        }
        tab.zoomed = !tab.zoomed;
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    pub(super) fn drop_paths_to_pane(
        &mut self,
        pane_id: usize,
        paths: &ExternalPaths,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if paths.paths().is_empty() {
            return;
        }
        let escaped: Vec<String> = paths
            .paths()
            .iter()
            .map(|p| shell_escape_path(&p.to_string_lossy()))
            .collect();
        let text = format!("{} ", escaped.join(" "));
        self.activate_pane(pane_id, window, cx);
        if let Some(session) = self.session_by_id(pane_id) {
            session.update(cx, |s, cx| {
                s.write_bytes(text.as_bytes());
                cx.notify();
            });
        }
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    pub(super) fn show_toast(&mut self, msg: String, cx: &mut Context<Self>) {
        self.toast = Some(msg);
        if !cfg!(test) {
            self.toast_task = Some(cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(1800))
                    .await;
                let _ = this.update(cx, |app, cx| {
                    app.toast = None;
                    cx.notify();
                });
            }));
        }
        cx.notify();
    }

    pub(super) fn copy_last_output(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.active_session(cx) else {
            return;
        };
        if let Some(output) = session.read(cx).last_command_output() {
            let line_count = output.lines().count();
            cx.write_to_clipboard(ClipboardItem::new_string(output));
            self.show_toast(
                format!(
                    "Copied last output ({line_count} {})",
                    if line_count == 1 { "line" } else { "lines" }
                ),
                cx,
            );
        } else {
            self.show_toast("No command output to copy".into(), cx);
        }
    }

    fn copy(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.active_session(cx) else {
            return;
        };
        let text = session.read(cx).copy_selection();
        if let Some(text) = text {
            if !text.is_empty() {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
            }
        }
    }

    fn paste_clipboard_item(&mut self, item: ClipboardItem, cx: &mut Context<Self>) {
        self.marked_range = None;
        self.marked_string.clear();
        if let Some(text) = item.text() {
            if let Some(palette) = self.palette.as_mut() {
                let single_line: String =
                    text.chars().filter(|c| *c != '\n' && *c != '\r').collect();
                palette.query.push_str(&single_line);
                palette.selected = 0;
                cx.notify();
                return;
            }
            if let Some(search) = self.search.as_mut() {
                let single_line: String =
                    text.chars().filter(|c| *c != '\n' && *c != '\r').collect();
                search.query.push_str(&single_line);
                self.update_search(cx);
                cx.notify();
                return;
            }
            if let Some(session) = self.active_session(cx) {
                session.update(cx, |s, cx| {
                    s.paste(&text);
                    cx.notify();
                });
            }
            cx.notify();
            return;
        }

        // Non-text clipboard entries (Finder copied files or screenshots/images):
        // write shell-escaped path(s) into the terminal so CLI tools & AI agents
        // can consume them directly.
        if self.search.is_some() || self.palette.is_some() {
            return;
        }
        let mut pasted_paths: Vec<String> = Vec::new();
        let mut saved_image = false;
        for entry in item.entries() {
            match entry {
                ClipboardEntry::ExternalPaths(paths) => {
                    for p in paths.paths() {
                        pasted_paths.push(shell_escape_path(&p.to_string_lossy()));
                    }
                }
                ClipboardEntry::Image(img) => {
                    if let Ok(path) = save_clipboard_image(img) {
                        pasted_paths.push(shell_escape_path(&path.to_string_lossy()));
                        saved_image = true;
                    }
                }
                ClipboardEntry::String(_) => {}
            }
        }
        if !pasted_paths.is_empty() {
            let text = pasted_paths.join(" ");
            if let Some(session) = self.active_session(cx) {
                session.update(cx, |s, cx| {
                    s.write_bytes(text.as_bytes());
                    cx.notify();
                });
            }
            if saved_image {
                self.show_toast("Pasted screenshot path".into(), cx);
            }
        }
    }

    fn paste(&mut self, cx: &mut Context<Self>) {
        let Some(item) = cx.read_from_clipboard() else {
            return;
        };
        self.paste_clipboard_item(item, cx);
    }

    fn clear_buffer(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.active_session(cx) else {
            return;
        };
        session.update(cx, |s, cx| {
            term::clear_buffer(s);
            cx.notify();
        });
        cx.notify();
    }

    fn change_font_size(&mut self, delta: f32, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return;
        };
        let active_pane = tab.active_pane;
        if let Some(pane) = tab.panes.iter_mut().find(|p| p.id == active_pane) {
            pane.profile.font_size = (pane.profile.font_size + delta).clamp(6.0, 48.0);
            cx.notify();
        }
    }

    fn jump_prompt(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(session) = self.active_session(cx) else {
            return;
        };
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
    fn act_close_pane(&mut self, _: &ClosePane, window: &mut Window, cx: &mut Context<Self>) {
        self.close_active_pane(window, cx);
    }
    fn act_split_right(&mut self, _: &SplitRight, window: &mut Window, cx: &mut Context<Self>) {
        self.split_active(SplitDir::Row, window, cx);
    }
    fn act_split_down(&mut self, _: &SplitDown, window: &mut Window, cx: &mut Context<Self>) {
        self.split_active(SplitDir::Column, window, cx);
    }
    fn act_zoom_pane(&mut self, _: &ZoomPane, window: &mut Window, cx: &mut Context<Self>) {
        self.toggle_zoom_pane(window, cx);
    }
    fn act_prev_pane(&mut self, _: &PreviousPane, window: &mut Window, cx: &mut Context<Self>) {
        self.cycle_pane(-1, window, cx);
    }
    fn act_next_pane(&mut self, _: &NextPane, window: &mut Window, cx: &mut Context<Self>) {
        self.cycle_pane(1, window, cx);
    }
    fn act_copy(&mut self, _: &Copy, _window: &mut Window, cx: &mut Context<Self>) {
        self.copy(cx);
    }
    fn act_copy_last_output(
        &mut self,
        _: &CopyLastOutput,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.copy_last_output(cx);
    }
    fn act_toggle_sidebar(
        &mut self,
        _: &ToggleSidebar,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle_sidebar(window, cx);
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
        let reset = self.default_profile_obj().font_size;
        if let Some(tab) = self.tabs.get_mut(self.active) {
            let active_pane = tab.active_pane;
            if let Some(pane) = tab.panes.iter_mut().find(|p| p.id == active_pane) {
                pane.profile.font_size = reset;
            }
        }
        cx.notify();
    }
    fn act_prev_tab(&mut self, _: &PreviousTab, window: &mut Window, cx: &mut Context<Self>) {
        self.cycle_tab(-1, window, cx);
    }
    fn act_next_tab(&mut self, _: &NextTab, window: &mut Window, cx: &mut Context<Self>) {
        self.cycle_tab(1, window, cx);
    }
    fn act_minimize_window(
        &mut self,
        _: &MinimizeWindow,
        window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        window.minimize_window();
    }
    fn act_zoom_window(&mut self, _: &ZoomWindow, window: &mut Window, _cx: &mut Context<Self>) {
        window.zoom_window();
    }
    fn act_toggle_fullscreen(
        &mut self,
        _: &ToggleFullScreen,
        window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        window.toggle_fullscreen();
    }

    // ------------------------------------------------------------------
    // Keyboard
    // ------------------------------------------------------------------

    fn on_key_down(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        if self.palette.is_some() {
            self.handle_palette_key(event, _window, cx);
            return;
        }
        if self.settings_open {
            if event.keystroke.key == "escape" {
                self.settings_open = false;
                cx.notify();
            }
            cx.stop_propagation();
            return;
        }
        if self.context_menu.is_some() {
            self.context_menu = None;
            if event.keystroke.key == "escape" {
                cx.stop_propagation();
                cx.notify();
                return;
            }
            cx.notify();
        }
        if self.search.is_some() {
            self.handle_search_key(event, _window, cx);
            return;
        }
        let ks = &event.keystroke;
        let m = &ks.modifiers;
        let key = ks.key.as_str();

        // Escape closes an open annotation popup.
        if key == "escape" && !m.modified() {
            if let Some(session) = self.active_session(cx) {
                if session.read(cx).open_annotation.is_some() {
                    session.update(cx, |s, cx| {
                        s.open_annotation = None;
                        cx.notify();
                    });
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
            }
        }

        // Cmd+Option+Arrow moves focus between split panes.
        if m.platform && m.alt && !m.control {
            let dir = match key {
                "left" => Some(FocusDir::Left),
                "right" => Some(FocusDir::Right),
                "up" => Some(FocusDir::Up),
                "down" => Some(FocusDir::Down),
                _ => None,
            };
            if let Some(dir) = dir {
                self.focus_pane_dir(dir, _window, cx);
                cx.stop_propagation();
                return;
            }
        }

        // Keys bound as app actions are handled by their action handlers;
        // ignore them here so nothing is sent to the PTY twice, but mark the
        // event handled so AppKit doesn't fall through to its own shortcuts.
        if m.platform && m.control && !m.alt && !m.shift && key == "f" {
            cx.stop_propagation();
            return;
        }
        if m.platform && !m.control && !m.alt {
            match (key, m.shift) {
                ("n", false) | ("t", false) | ("w", _) | ("c", _) | ("v", false)
                | ("k", false) | ("f", false) | ("d", _) | (",", false) | ("=", _)
                | ("+", _) | ("-", false) | ("0", false) | ("[", _) | ("]", _)
                | ("m", false) | ("p", true) | ("b", true) | ("enter", true)
                | ("return", true) => {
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

        let options = InputOptions {
            option_as_meta: self
                .active_profile()
                .map(|p| p.option_as_meta)
                .unwrap_or(true),
        };
        if let Some(session) = self.active_session(cx) {
            session.update(cx, |s, cx| {
                s.handle_keystroke(ks, event.is_held, options);
                cx.notify();
            });
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn on_key_up(&mut self, event: &KeyUpEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.active_session(cx) else {
            return;
        };
        session.update(cx, |s, _cx| {
            s.handle_key_up(&event.keystroke);
        });
    }

    // ------------------------------------------------------------------
    // Mouse
    // ------------------------------------------------------------------

    fn start_divider_drag(
        &mut self,
        tab_index: usize,
        split_id: usize,
        dir: SplitDir,
        pos: gpui::Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.tabs.get(tab_index) else {
            return;
        };
        let Some((first_ids, second_ids)) = tab.root.split_leaves(split_id) else {
            return;
        };
        let mut min = f32::MAX;
        let mut max = f32::MIN;
        for id in first_ids.iter().chain(second_ids.iter()) {
            let b = self.pane_bounds(*id);
            let (lo, hi) = match dir {
                SplitDir::Row => (f32::from(b.left()), f32::from(b.right())),
                SplitDir::Column => (f32::from(b.top()), f32::from(b.bottom())),
            };
            min = min.min(lo);
            max = max.max(hi);
        }
        let span = (max - min).max(40.0);
        let Some(start_ratio) = tab.root.split_ratio(split_id) else {
            return;
        };
        let start = match dir {
            SplitDir::Row => f32::from(pos.x),
            SplitDir::Column => f32::from(pos.y),
        };
        self.divider_drag = Some(DividerDrag {
            tab: tab_index,
            split_id,
            dir,
            start,
            start_ratio,
            span,
        });
        cx.stop_propagation();
        cx.notify();
    }

    fn on_root_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(drag) = self.divider_drag else {
            return;
        };
        let pos = match drag.dir {
            SplitDir::Row => f32::from(event.position.x),
            SplitDir::Column => f32::from(event.position.y),
        };
        let new_ratio = (drag.start_ratio + (pos - drag.start) / drag.span).clamp(0.08, 0.92);
        if let Some(tab) = self.tabs.get_mut(drag.tab) {
            if tab.root.set_split_ratio(drag.split_id, new_ratio) {
                cx.notify();
            }
        }
        cx.stop_propagation();
    }

    fn on_root_mouse_up(
        &mut self,
        _event: &MouseUpEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.divider_drag.take().is_some() {
            self.schedule_session_save(cx);
            cx.stop_propagation();
            cx.notify();
        }
    }

    fn pane_bounds(&self, pane_id: usize) -> Bounds<Pixels> {
        self.pane_bounds
            .get(&pane_id)
            .map(|bounds| *bounds.borrow())
            .unwrap_or_default()
    }

    fn scrollbar_hit(&self, pane_id: usize, pos: gpui::Point<Pixels>, cx: &App) -> bool {
        let bounds = self.pane_bounds(pane_id);
        if bounds.size.width <= px(0.0) {
            return false;
        }
        let has_history = self
            .session_by_id(pane_id)
            .is_some_and(|s| s.read(cx).term.history_size() > 0);
        has_history
            && f32::from(pos.x) >= f32::from(bounds.right()) - 12.0
            && pos.x <= bounds.right() + px(2.0)
            && pos.y >= bounds.origin.y
            && pos.y <= bounds.bottom()
    }

    /// Map a pointer y coordinate on the scrollbar track to a display offset.
    fn scrollbar_offset_at(&self, pane_id: usize, y: f32, cx: &App) -> Option<usize> {
        let bounds = self.pane_bounds(pane_id);
        let session = self.session_by_id(pane_id)?;
        let session = session.read(cx);
        let history = session.term.history_size();
        if history == 0 {
            return None;
        }
        let visible = session.term.screen_lines() as f32;
        let total = visible + history as f32;
        let track_h = f32::from(bounds.size.height);
        let thumb_h = (track_h * visible / total).clamp(track_h.min(24.0), track_h);
        let top = f32::from(bounds.origin.y);
        let frac = ((y - top - thumb_h / 2.0) / (track_h - thumb_h).max(1.0)).clamp(0.0, 1.0);
        let offset = (history as f32 * (1.0 - frac)).round() as usize;
        Some(offset)
    }

    fn on_pane_mouse_down(
        &mut self,
        pane_id: usize,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.divider_drag.is_some() {
            return;
        }
        window.focus(&self.focus_handle, cx);
        if self
            .tabs
            .get(self.active)
            .is_some_and(|tab| tab.active_pane != pane_id)
        {
            self.activate_pane(pane_id, window, cx);
        }
        let bounds = self.pane_bounds(pane_id);
        let Some(session) = self.session_by_id(pane_id) else {
            return;
        };
        // Right-click: let programs with mouse reporting receive it; otherwise
        // open the context menu.
        if event.button == MouseButton::Right
            && (!session.read(cx).mouse_reporting() || event.modifiers.shift)
        {
            self.context_menu = Some(ContextMenuState {
                x: event.position.x,
                y: event.position.y,
            });
            cx.notify();
            return;
        }
        if event.button == MouseButton::Left && self.scrollbar_hit(pane_id, event.position, cx) {
            self.scrollbar_drag = Some(pane_id);
            if let Some(offset) =
                self.scrollbar_offset_at(pane_id, f32::from(event.position.y), cx)
            {
                session.update(cx, |s, cx| {
                    s.set_scroll_offset(offset);
                    cx.notify();
                });
            }
            cx.notify();
            return;
        }
        if event.button == MouseButton::Left && event.modifiers.platform {
            let target = session.read(cx).target_at(event.position, bounds);
            if let Some(target) = target {
                cx.stop_propagation();
                match target {
                    ClickTarget::Url(url) => {
                        crate::macos::open_url(&url);
                    }
                    ClickTarget::File { path, line, col } => {
                        crate::macos::open_file_in_editor(
                            &path,
                            line,
                            col,
                            self.config.editor.as_deref(),
                        );
                    }
                }
                return;
            }
        }
        session.update(cx, |s, cx| {
            s.open_annotation = None;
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

    fn on_pane_mouse_move(
        &mut self,
        pane_id: usize,
        event: &MouseMoveEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.divider_drag.is_some() {
            return;
        }
        let bounds = self.pane_bounds(pane_id);
        let Some(session) = self.session_by_id(pane_id) else {
            return;
        };
        if self.scrollbar_drag == Some(pane_id) && event.pressed_button.is_some() {
            if let Some(offset) =
                self.scrollbar_offset_at(pane_id, f32::from(event.position.y), cx)
            {
                session.update(cx, |s, cx| {
                    s.set_scroll_offset(offset);
                    cx.notify();
                });
            }
            cx.notify();
            return;
        }
        // Hovering the annotation marker in the right gutter shows its note.
        if event.pressed_button.is_none() {
            let metrics = self.pane_metrics_of(pane_id);
            let cell_h = f32::from(metrics.height);
            let mut new_hover = None;
            if cell_h > 0.0
                && f32::from(event.position.x) >= f32::from(bounds.right()) - 18.0
                && event.position.x <= bounds.right() + px(4.0)
            {
                let y = f32::from(event.position.y - bounds.origin.y);
                if y >= 0.0 {
                    let row = (y / cell_h).floor() as i64;
                    let s = session.read(cx);
                    let base = s.term.lines_evicted() as i64 + s.term.history_size() as i64;
                    let offset = s.term.display_offset() as i64;
                    let abs_line = base - offset + row;
                    if let Some(idx) = s.annotations.iter().position(|a| a.abs_line == abs_line) {
                        new_hover = Some((pane_id, idx));
                    }
                }
            }
            if self.hovered_annotation != new_hover {
                self.hovered_annotation = new_hover;
                cx.notify();
            }
            let new_link = if event.modifiers.platform {
                session
                    .read(cx)
                    .target_span_at(event.position, bounds)
                    .map(|(_, spans)| (pane_id, spans))
            } else {
                None
            };
            if self.hovered_link != new_link {
                self.hovered_link = new_link;
                cx.notify();
            }
        } else if self.hovered_link.is_some() {
            self.hovered_link = None;
            cx.notify();
        }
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

    fn on_pane_mouse_up(
        &mut self,
        pane_id: usize,
        event: &MouseUpEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.divider_drag.is_some() {
            return;
        }
        if self.scrollbar_drag == Some(pane_id) {
            self.scrollbar_drag = None;
            cx.notify();
            return;
        }
        let bounds = self.pane_bounds(pane_id);
        let Some(session) = self.session_by_id(pane_id) else {
            return;
        };
        session.update(cx, |s, cx| {
            if s.mouse_up(event.position, bounds, event.button, event.modifiers) {
                cx.notify();
            }
        });
        let copy_on_select = self
            .pane_profile(pane_id)
            .map(|p| p.copy_on_select)
            .unwrap_or(self.config.copy_on_select);
        if event.button == MouseButton::Left && copy_on_select {
            if let Some(text) = session.read(cx).copy_selection() {
                if !text.is_empty() {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                }
            }
        }
        cx.notify();
    }

    fn on_pane_scroll(
        &mut self,
        pane_id: usize,
        event: &ScrollEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let bounds = self.pane_bounds(pane_id);
        let metrics = self.pane_metrics_of(pane_id);
        let line_h = metrics.height;
        let dy = event.delta.pixel_delta(line_h).y;
        let mut lines = (f32::from(dy) / f32::from(line_h)).round() as i32;
        if lines == 0 && dy != Pixels::ZERO {
            lines = if dy > Pixels::ZERO { 1 } else { -1 };
        }
        let Some(session) = self.session_by_id(pane_id) else {
            return;
        };
        session.update(cx, |s, cx| {
            if s.scroll(event.position, bounds, lines, event.modifiers) {
                cx.notify();
            }
        });
        cx.notify();
    }
}

impl Render for AppView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let title = self
            .tabs
            .get(self.active)
            .map(|t| t.active_session().read(cx).display_title())
            .unwrap_or_else(|| "KiriTerm".into());
        let full_title = format!("{title} — KiriTerm");
        if full_title != self.last_title {
            window.set_window_title(&full_title);
            self.last_title = full_title;
        }

        let theme = self.theme.clone();
        let tab_bar = self.render_tab_bar(cx);
        let sidebar = self.render_sidebar(cx);
        let terminal = self.render_terminal(cx);
        let search_bar = self.render_search_bar(cx);
        let toast = self.render_toast();
        let window_bounds = window.bounds();
        let context_menu = self.render_context_menu(window_bounds, cx);
        let settings = self.render_settings(cx);
        let palette = self.render_command_palette(cx);

        div()
            .id("kiriterm-root")
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .text_color(rgb(theme.foreground.to_hex()))
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key_down))
            .on_key_up(cx.listener(Self::on_key_up))
            .on_modifiers_changed(cx.listener(|this, event: &ModifiersChangedEvent, _window, cx| {
                if !event.modifiers.platform && this.hovered_link.is_some() {
                    this.hovered_link = None;
                    cx.notify();
                }
            }))
            .on_mouse_move(cx.listener(Self::on_root_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_root_mouse_up))
            .on_action(cx.listener(Self::act_new_tab))
            .on_action(cx.listener(Self::act_close_tab))
            .on_action(cx.listener(Self::act_copy))
            .on_action(cx.listener(Self::act_copy_last_output))
            .on_action(cx.listener(Self::act_paste))
            .on_action(cx.listener(Self::act_clear))
            .on_action(cx.listener(Self::act_increase))
            .on_action(cx.listener(Self::act_decrease))
            .on_action(cx.listener(Self::act_reset))
            .on_action(cx.listener(Self::act_prev_tab))
            .on_action(cx.listener(Self::act_next_tab))
            .on_action(cx.listener(Self::act_find))
            .on_action(cx.listener(Self::act_close_pane))
            .on_action(cx.listener(Self::act_split_right))
            .on_action(cx.listener(Self::act_split_down))
            .on_action(cx.listener(Self::act_zoom_pane))
            .on_action(cx.listener(Self::act_prev_pane))
            .on_action(cx.listener(Self::act_next_pane))
            .on_action(cx.listener(Self::act_toggle_sidebar))
            .on_action(cx.listener(Self::act_open_palette))
            .on_action(cx.listener(Self::act_open_settings))
            .on_action(cx.listener(Self::act_check_for_updates))
            .on_action(cx.listener(Self::act_minimize_window))
            .on_action(cx.listener(Self::act_zoom_window))
            .on_action(cx.listener(Self::act_toggle_fullscreen))
            .child(tab_bar)
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_row()
                    .flex_1()
                    .w_full()
                    .min_h_0()
                    .children(sidebar)
                    .child(
                        div()
                            .relative()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .h_full()
                            .min_w_0()
                            .min_h_0()
                            .overflow_hidden()
                            .child(terminal)
                            .children(search_bar)
                            .children(toast),
                    ),
            )
            .children(context_menu)
            .children(settings)
            .children(palette)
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
        Some(UTF16Selection {
            range: end..end,
            reversed: false,
        })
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
        self.paste_clipboard_item(item, cx);
        window.notify_text_input_changed(&self.focus_handle);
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
            if let Some(palette) = self.palette.as_mut() {
                let single_line: String =
                    text.chars().filter(|c| *c != '\n' && *c != '\r').collect();
                palette.query.push_str(&single_line);
                palette.selected = 0;
            } else if let Some(search) = self.search.as_mut() {
                let single_line: String =
                    text.chars().filter(|c| *c != '\n' && *c != '\r').collect();
                search.query.push_str(&single_line);
                self.update_search(cx);
            } else if let Some(session) = self.active_session(cx) {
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
        let active_pane = self.tabs.get(self.active).map(|tab| tab.active_pane);
        let bounds = active_pane.map(|id| self.pane_bounds(id)).unwrap_or_default();
        let metrics = active_pane
            .map(|id| self.pane_metrics_of(id))
            .unwrap_or(CellMetrics {
                width: px(8.0),
                height: px(16.0),
                font_size: px(13.0),
                scale: 2.0,
            });
        if bounds.size.width <= px(0.0) || self.tabs.is_empty() {
            return Some(element_bounds);
        }
        let Some(entity) = self.active_session(cx) else {
            return Some(element_bounds);
        };
        let session = entity.read(cx);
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

/// POSIX-safe shell quoting for paths dropped from Finder.
pub(super) fn shell_escape_path(path: &str) -> String {
    if !path.is_empty()
        && path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'.' | b'-' | b'_' | b'+' | b':'))
    {
        return path.to_string();
    }
    format!("'{}'", path.replace('\'', "'\\''"))
}

/// Save a clipboard image to a temporary file so pasting a macOS screenshot
/// inserts its file path directly into the terminal (useful for CLI AI agents).
pub(super) fn save_clipboard_image(img: &gpui::Image) -> anyhow::Result<PathBuf> {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let ext = match img.format() {
        gpui::ImageFormat::Png => "png",
        gpui::ImageFormat::Jpeg => "jpg",
        gpui::ImageFormat::Webp => "webp",
        gpui::ImageFormat::Gif => "gif",
        gpui::ImageFormat::Bmp => "bmp",
        _ => "png",
    };
    let path = std::env::temp_dir().join(format!(
        "kiriterm-paste-{stamp}-{}.{ext}",
        std::process::id()
    ));
    let raw = img.bytes();
    if matches!(img.format(), gpui::ImageFormat::Tiff) {
        if let Ok(decoded) = image::load_from_memory(raw) {
            decoded.save_with_format(&path, image::ImageFormat::Png)?;
            return Ok(path);
        }
    }
    std::fs::write(&path, raw)?;
    Ok(path)
}
