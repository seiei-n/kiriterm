//! Root GPUI view: tab bar, active terminal, keybindings and IME plumbing.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::PathBuf;
use std::rc::Rc;

use gpui::prelude::*;
use gpui::*;

use crate::config::{Config, ProfileConfig};
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use crate::shell_integration::{self, Installed};
use crate::term::input::InputOptions;
use crate::term::{self, CellMetrics, SearchMatch, SpawnOptions, TerminalSession, render};
use crate::theme::{Rgb, Theme};
use crate::tmux::{TmuxEvent, TmuxLayoutNode, TmuxSplitDir};
use crate::{
    ClearBuffer, ClosePane, CloseTab, Copy, DecreaseFontSize, Find, IncreaseFontSize, NewTab,
    NextPane, NextTab, OpenSettings, Paste, PreviousPane, PreviousTab, ResetFontSize, SplitDown,
    SplitRight,
};

/// Right-click context menu position (window coordinates).
#[derive(Clone, Copy)]
struct ContextMenuState {
    x: Pixels,
    y: Pixels,
}

struct TmuxPaneEntry {
    native_id: usize,
    session: Entity<TerminalSession>,
}

struct TmuxWindow {
    id: u32,
    name: String,
    layout: Option<String>,
    active_pane: Option<u32>,
}

/// State for native tmux control-mode integration (`tmux -CC`).
struct TmuxState {
    controller: Entity<TerminalSession>,
    control_tx: flume::Sender<Vec<u8>>,
    session_name: String,
    windows: Vec<TmuxWindow>,
    active_window: Option<u32>,
    panes: HashMap<u32, TmuxPaneEntry>,
    pane_dims: HashMap<usize, (usize, usize)>,
    profile: Profile,
    client_size: Rc<RefCell<(usize, usize)>>,
    rebuild: bool,
    /// Output that arrived for a pane before its session existed.
    pending_output: HashMap<u32, Vec<u8>>,
}

/// State of an in-progress divider drag.
#[derive(Clone, Copy)]
struct DividerDrag {
    tab: usize,
    split_id: usize,
    dir: SplitDir,
    start: f32,
    start_ratio: f32,
    span: f32,
}

/// In-terminal search state (Cmd+F).
#[derive(Default)]
struct SearchUi {
    query: String,
    matches: Rc<Vec<SearchMatch>>,
    current: Option<usize>,
    invalid: bool,
}

/// Direction of a split.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SplitDir {
    /// Panes side by side with a vertical divider (Cmd+D).
    Row,
    /// Panes stacked with a horizontal divider (Cmd+Shift+D).
    Column,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FocusDir {
    Left,
    Right,
    Up,
    Down,
}

/// Binary split tree. Leaves reference pane ids.
#[derive(Clone)]
enum LayoutNode {
    Leaf(usize),
    Split {
        id: usize,
        dir: SplitDir,
        ratio: f32,
        first: Box<LayoutNode>,
        second: Box<LayoutNode>,
    },
}

impl LayoutNode {
    /// Replace the leaf `target` with a split containing `target` and `new_id`.
    fn split_leaf(&mut self, target: usize, new_id: usize, dir: SplitDir, split_id: usize) -> bool {
        match self {
            LayoutNode::Leaf(id) if *id == target => {
                *self = LayoutNode::Split {
                    id: split_id,
                    dir,
                    ratio: 0.5,
                    first: Box::new(LayoutNode::Leaf(target)),
                    second: Box::new(LayoutNode::Leaf(new_id)),
                };
                true
            }
            LayoutNode::Leaf(_) => false,
            LayoutNode::Split { first, second, .. } => {
                first.split_leaf(target, new_id, dir, split_id)
                    || second.split_leaf(target, new_id, dir, split_id)
            }
        }
    }

    fn split_ratio(&self, id: usize) -> Option<f32> {
        match self {
            LayoutNode::Leaf(_) => None,
            LayoutNode::Split { id: sid, ratio, first, second, .. } => {
                if *sid == id {
                    Some(*ratio)
                } else {
                    first.split_ratio(id).or_else(|| second.split_ratio(id))
                }
            }
        }
    }

    fn set_split_ratio(&mut self, id: usize, new_ratio: f32) -> bool {
        match self {
            LayoutNode::Leaf(_) => false,
            LayoutNode::Split { id: sid, ratio, first, second, .. } => {
                if *sid == id {
                    *ratio = new_ratio;
                    true
                } else {
                    first.set_split_ratio(id, new_ratio) || second.set_split_ratio(id, new_ratio)
                }
            }
        }
    }

    /// Leaf ids under the first and second child of the split `id`.
    fn split_leaves(&self, id: usize) -> Option<(Vec<usize>, Vec<usize>)> {
        match self {
            LayoutNode::Leaf(_) => None,
            LayoutNode::Split { id: sid, first, second, .. } => {
                if *sid == id {
                    let mut a = Vec::new();
                    let mut b = Vec::new();
                    first.leaf_ids(&mut a);
                    second.leaf_ids(&mut b);
                    Some((a, b))
                } else {
                    first.split_leaves(id).or_else(|| second.split_leaves(id))
                }
            }
        }
    }

    /// First split in the tree: (id, direction, ratio). Used by tests.
    #[cfg(test)]
    fn first_split(&self) -> Option<(usize, SplitDir, f32)> {
        match self {
            LayoutNode::Leaf(_) => None,
            LayoutNode::Split { id, dir, ratio, first, second } => first
                .first_split()
                .or_else(|| second.first_split())
                .or(Some((*id, *dir, *ratio))),
        }
    }

    /// Remove a leaf. Returns true if this node became empty and must be
    /// removed from its parent.
    fn remove_leaf(&mut self, target: usize) -> bool {
        match self {
            LayoutNode::Leaf(id) => *id == target,
            LayoutNode::Split { first, second, .. } => {
                let first_empty = first.remove_leaf(target);
                let second_empty = second.remove_leaf(target);
                match (first_empty, second_empty) {
                    (false, false) => false,
                    (true, false) => {
                        let other = std::mem::replace(second.as_mut(), LayoutNode::Leaf(0));
                        *self = other;
                        false
                    }
                    (false, true) => {
                        let other = std::mem::replace(first.as_mut(), LayoutNode::Leaf(0));
                        *self = other;
                        false
                    }
                    (true, true) => true,
                }
            }
        }
    }

    fn leaf_ids(&self, out: &mut Vec<usize>) {
        match self {
            LayoutNode::Leaf(id) => out.push(*id),
            LayoutNode::Split { first, second, .. } => {
                first.leaf_ids(out);
                second.leaf_ids(out);
            }
        }
    }

    /// Normalized rectangles (x, y, w, h in 0..1) for each pane.
    fn collect_rects(&self, rect: (f32, f32, f32, f32), out: &mut Vec<(usize, (f32, f32, f32, f32))>) {
        match self {
            LayoutNode::Leaf(id) => out.push((*id, rect)),
            LayoutNode::Split { dir, ratio, first, second, .. } => {
                let (x, y, w, h) = rect;
                match dir {
                    SplitDir::Row => {
                        let w1 = w * ratio;
                        first.collect_rects((x, y, w1, h), out);
                        second.collect_rects((x + w1, y, w - w1, h), out);
                    }
                    SplitDir::Column => {
                        let h1 = h * ratio;
                        first.collect_rects((x, y, w, h1), out);
                        second.collect_rects((x, y + h1, w, h - h1), out);
                    }
                }
            }
        }
    }
}

struct Pane {
    id: usize,
    session: Entity<TerminalSession>,
    profile: Profile,
}

struct Tab {
    root: LayoutNode,
    panes: Vec<Pane>,
    active_pane: usize,
}

impl Tab {
    fn single(id: usize, session: Entity<TerminalSession>, profile: Profile) -> Self {
        Self {
            root: LayoutNode::Leaf(id),
            panes: vec![Pane { id, session, profile }],
            active_pane: id,
        }
    }

    fn session(&self, id: usize) -> Option<Entity<TerminalSession>> {
        self.panes.iter().find(|p| p.id == id).map(|p| p.session.clone())
    }

    fn active_session(&self) -> Entity<TerminalSession> {
        self.session(self.active_pane)
            .or_else(|| self.panes.first().map(|p| p.session.clone()))
            .expect("tab has at least one pane")
    }

    fn active_profile(&self) -> &Profile {
        self.panes
            .iter()
            .find(|p| p.id == self.active_pane)
            .or_else(|| self.panes.first())
            .map(|p| &p.profile)
            .expect("tab has at least one pane")
    }

    fn profile_of(&self, id: usize) -> Option<Profile> {
        self.panes.iter().find(|p| p.id == id).map(|p| p.profile.clone())
    }

    fn leaf_ids(&self) -> Vec<usize> {
        let mut out = Vec::new();
        self.root.leaf_ids(&mut out);
        out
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

/// Resolved profile: everything needed to spawn and render a pane.
#[derive(Clone)]
struct Profile {
    name: String,
    font_family: SharedString,
    fallbacks: FontFallbacks,
    font_size: f32,
    line_height: f32,
    theme: Theme,
    option_as_meta: bool,
    scrollback: usize,
    shell: Option<String>,
    cursor_blink: bool,
    copy_on_select: bool,
    default_directory: Option<PathBuf>,
    padding: f32,
    command: Option<Vec<String>>,
    badge: Option<String>,
}

fn load_theme_spec(spec: Option<&str>, profile_name: &str) -> Theme {
    match spec {
        Some(spec) => {
            let resolved = Config::resolve_theme_spec(spec);
            match Theme::load(&resolved) {
                Ok(theme) => theme,
                Err(err) => {
                    eprintln!("gpterm: profile '{profile_name}': {err:#}; using the default theme");
                    Theme::default_dark()
                }
            }
        }
        None => Theme::default_dark(),
    }
}

/// Merge the top-level config, CLI overrides, `[profiles.*]` sections and
/// iTerm2 profiles into concrete profiles. Returns the profiles (default
/// first) and the default profile name.
fn build_profiles(config: &Config, cli: &CliOptions, available_fonts: &[String]) -> (Vec<Profile>, String) {
    let mut names: Vec<String> = vec!["default".into()];
    let mut extra: Vec<String> = config
        .profiles
        .keys()
        .filter(|name| name.as_str() != "default")
        .cloned()
        .collect();
    extra.sort();
    names.extend(extra);

    let mut profiles = Vec::new();
    for name in names {
        let pc: ProfileConfig = config.profiles.get(&name).cloned().unwrap_or_default();
        let font_family_str = if let Some(family) = &cli.font_family {
            family.clone()
        } else {
            pc.font_family
                .clone()
                .or_else(|| config.font_family.clone())
                .unwrap_or_else(|| "Menlo".into())
        };
        let font_family: SharedString = font_family_str.clone().into();
        let fallback_extra = pc
            .font_fallbacks
            .clone()
            .unwrap_or_else(|| config.font_fallbacks.clone());
        let fallbacks = FontFallbacks::from_fonts(detect_fallbacks(
            available_fonts,
            &font_family_str,
            &fallback_extra,
        ));
        let theme_spec = if cli.theme.is_some() {
            cli.theme.clone()
        } else {
            pc.theme.clone().or_else(|| config.theme.clone())
        };
        let theme = load_theme_spec(theme_spec.as_deref(), &name);
        let font_size = cli
            .font_size
            .unwrap_or_else(|| pc.font_size.unwrap_or(config.font_size));
        let default_directory = pc
            .default_directory
            .clone()
            .or_else(|| config.default_directory.clone())
            .map(|d| expand_tilde(&d))
            .filter(|d| d.is_dir());
        profiles.push(Profile {
            name: name.clone(),
            font_family,
            fallbacks,
            font_size,
            line_height: pc.line_height.unwrap_or(config.line_height),
            theme,
            option_as_meta: pc.option_as_meta.unwrap_or(config.option_as_meta),
            scrollback: pc.scrollback.unwrap_or(config.scrollback),
            shell: pc.shell.clone().or_else(|| config.shell.clone()),
            cursor_blink: pc.cursor_blink.unwrap_or(config.cursor_blink),
            copy_on_select: pc.copy_on_select.unwrap_or(config.copy_on_select),
            default_directory,
            padding: pc.padding.unwrap_or(config.padding),
            command: pc.command.clone(),
            badge: None,
        });
    }

    if config.use_iterm2_profiles {
        for ip in crate::iterm_profiles::load_iterm2_profiles() {
            if profiles.iter().any(|p| p.name == ip.name) {
                continue;
            }
            let font_family_str = if let Some(family) = &cli.font_family {
                family.clone()
            } else {
                ip.font_family
                    .clone()
                    .filter(|family| available_fonts.iter().any(|f| f == family))
                    .or_else(|| config.font_family.clone())
                    .unwrap_or_else(|| "Menlo".into())
            };
            let font_family: SharedString = font_family_str.clone().into();
            let fallbacks = FontFallbacks::from_fonts(detect_fallbacks(
                available_fonts,
                &font_family_str,
                &config.font_fallbacks,
            ));
            let theme = if cli.theme.is_some() {
                load_theme_spec(cli.theme.as_deref(), &ip.name)
            } else {
                ip.theme
                    .clone()
                    .unwrap_or_else(|| load_theme_spec(config.theme.as_deref(), &ip.name))
            };
            let font_size = cli
                .font_size
                .unwrap_or_else(|| ip.font_size.unwrap_or(config.font_size));
            let default_directory = ip
                .working_directory
                .clone()
                .map(|d| expand_tilde(&d))
                .filter(|d| d.is_dir())
                .or_else(|| {
                    config
                        .default_directory
                        .as_ref()
                        .map(|d| expand_tilde(d))
                        .filter(|d| d.is_dir())
                });
            profiles.push(Profile {
                name: ip.name.clone(),
                font_family,
                fallbacks,
                font_size,
                line_height: config.line_height,
                theme,
                option_as_meta: ip.option_as_meta.unwrap_or(config.option_as_meta),
                scrollback: ip.scrollback.unwrap_or(config.scrollback),
                shell: config.shell.clone(),
                cursor_blink: ip.cursor_blink.unwrap_or(config.cursor_blink),
                copy_on_select: ip.copy_on_select.unwrap_or(config.copy_on_select),
                default_directory,
                padding: config.padding,
                command: ip.command.clone(),
                badge: ip.badge.clone(),
            });
        }
    }

    let default_profile = cli
        .profile
        .clone()
        .filter(|name| profiles.iter().any(|p| &p.name == name))
        .or_else(|| {
            profiles
                .iter()
                .any(|p| p.name == config.profile)
                .then(|| config.profile.clone())
        })
        .unwrap_or_else(|| "default".into());
    (profiles, default_profile)
}

/// Register the application key bindings (shared by `main` and tests).
pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("cmd-t", NewTab, None),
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
        KeyBinding::new("cmd-,", OpenSettings, None),
        KeyBinding::new("cmd-w", ClosePane, None),
        KeyBinding::new("cmd-shift-w", CloseTab, None),
        KeyBinding::new("cmd-d", SplitRight, None),
        KeyBinding::new("cmd-shift-d", SplitDown, None),
        KeyBinding::new("cmd-[", PreviousPane, None),
        KeyBinding::new("cmd-]", NextPane, None),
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
    pane_bounds: HashMap<usize, Rc<RefCell<Bounds<Pixels>>>>,
    pane_metrics: HashMap<usize, Rc<RefCell<CellMetrics>>>,
    _subscriptions: Vec<Subscription>,
    shell_integration: Option<Installed>,
    command: Option<Vec<String>>,
    default_cwd: Option<PathBuf>,
    marked_range: Option<Range<usize>>,
    marked_string: String,
    search: Option<SearchUi>,
    context_menu: Option<ContextMenuState>,
    /// (pane id, annotation index) under the pointer.
    hovered_annotation: Option<(usize, usize)>,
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
                    eprintln!("gpterm: {err:#}");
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
                    eprintln!("gpterm: shell integration unavailable: {err:#}");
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

        // Register the optional global hotkey (hotkey window toggle).
        let mut hotkey_manager = None;
        let hotkey_id = Arc::new(AtomicU32::new(0));
        if !cfg!(test) {
            if let Some(spec) = config.hotkey.clone() {
                match crate::hotkey::parse_hotkey(&spec) {
                    Some(hotkey) => match GlobalHotKeyManager::new() {
                        Ok(manager) => match manager.register(hotkey) {
                            Ok(()) => {
                                hotkey_id.store(hotkey.id(), Ordering::Relaxed);
                                hotkey_manager = Some(manager);
                            }
                            Err(err) => {
                                eprintln!("gpterm: failed to register hotkey '{spec}': {err}");
                            }
                        },
                        Err(err) => {
                            eprintln!("gpterm: failed to initialize global hotkeys: {err}");
                        }
                    },
                    None => eprintln!("gpterm: invalid hotkey '{spec}'"),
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
            pane_bounds: HashMap::new(),
            pane_metrics: HashMap::new(),
            _subscriptions: Vec::new(),
            shell_integration,
            command: cli.command,
            default_cwd,
            marked_range: None,
            marked_string: String::new(),
            search: None,
            context_menu: None,
            hovered_annotation: None,
            scrollbar_drag: None,
            divider_drag: None,
            last_title: String::new(),
            exited_check: false,
            window_handle: None,
            _hotkey_manager: hotkey_manager,
            hotkey_id,
            tmux: None,
            settings_open: open_settings,
            font_choices,
            theme_choices,
            hotkey_choices,
        }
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

    pub fn start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let cwd = self.default_cwd.clone();
        let profile = self.default_profile_obj().clone();
        let session = self.spawn_session(cwd, &profile, window, cx);
        let pane_id = self.alloc_pane_id();
        self.tabs.push(Tab::single(pane_id, session.clone(), profile));
        self.active = 0;
        self.sync_chrome_theme();
        self.observe_session(&session, cx);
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
        // Forward global hotkey presses to the foreground executor; the
        // dedicated thread keeps listening even while the app is hidden, and
        // the shared atomic lets the settings UI re-register hotkeys later.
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
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    // ------------------------------------------------------------------
    // Settings (Cmd+,)
    // ------------------------------------------------------------------

    fn reregister_hotkey(&mut self) {
        if cfg!(test) {
            return;
        }
        self._hotkey_manager = None;
        self.hotkey_id.store(0, Ordering::Relaxed);
        let Some(spec) = self.config.hotkey.clone() else {
            return;
        };
        match crate::hotkey::parse_hotkey(&spec) {
            Some(hotkey) => match GlobalHotKeyManager::new() {
                Ok(manager) => match manager.register(hotkey) {
                    Ok(()) => {
                        self.hotkey_id.store(hotkey.id(), Ordering::Relaxed);
                        self._hotkey_manager = Some(manager);
                    }
                    Err(err) => eprintln!("gpterm: failed to register hotkey '{spec}': {err}"),
                },
                Err(err) => eprintln!("gpterm: failed to initialize global hotkeys: {err}"),
            },
            None => eprintln!("gpterm: invalid hotkey '{spec}'"),
        }
    }

    fn window_background_appearance(&self) -> gpui::WindowBackgroundAppearance {
        use gpui::WindowBackgroundAppearance;
        if self.config.background_blur {
            WindowBackgroundAppearance::Blurred
        } else if self.config.background_opacity < 0.999 {
            WindowBackgroundAppearance::Transparent
        } else {
            WindowBackgroundAppearance::Opaque
        }
    }

    fn step_background_opacity(&mut self, delta: f32, window: &mut Window, cx: &mut Context<Self>) {
        let value = (self.config.background_opacity + delta).clamp(0.2, 1.0);
        self.config.background_opacity = (value * 100.0).round() / 100.0;
        self.apply_config_change(window, cx);
    }

    fn toggle_background_blur(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.config.background_blur = !self.config.background_blur;
        self.apply_config_change(window, cx);
    }

    /// Apply the current config to all panes and persist it.
    fn apply_config_change(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.set_background_appearance(self.window_background_appearance());
        if !cfg!(test) {
            if let Err(err) = self.config.save() {
                eprintln!("gpterm: failed to save config: {err:#}");
            }
        }
        self.reregister_hotkey();
        let available = cx.text_system().all_font_names();
        let (profiles, default_name) = build_profiles(&self.config, &CliOptions::default(), &available);
        self.profiles = profiles;
        self.default_profile = default_name;
        for tab in &mut self.tabs {
            for pane in &mut tab.panes {
                let profile = self
                    .profiles
                    .iter()
                    .find(|p| p.name == pane.profile.name)
                    .or_else(|| self.profiles.iter().find(|p| p.name == self.default_profile))
                    .or_else(|| self.profiles.first())
                    .cloned();
                if let Some(profile) = profile {
                    pane.profile = profile.clone();
                    pane.session.update(cx, |session, cx| {
                        session.theme = profile.theme.clone();
                        session.cursor_blink = profile.cursor_blink;
                        cx.notify();
                    });
                }
            }
        }
        self.sync_chrome_theme();
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    fn cycle_theme(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        if self.theme_choices.is_empty() {
            return;
        }
        let current = self
            .config
            .theme
            .clone()
            .unwrap_or_else(|| "iterm2-dark".into());
        let idx = self
            .theme_choices
            .iter()
            .position(|(_, spec)| spec == &current)
            .unwrap_or(0) as isize;
        let len = self.theme_choices.len() as isize;
        let next = ((idx + delta).rem_euclid(len)) as usize;
        self.config.theme = Some(self.theme_choices[next].1.clone());
        self.apply_config_change(window, cx);
    }

    fn cycle_font(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        if self.font_choices.is_empty() {
            return;
        }
        let current = self
            .config
            .font_family
            .clone()
            .unwrap_or_else(|| self.font_choices[0].clone());
        let idx = self
            .font_choices
            .iter()
            .position(|f| f == &current)
            .unwrap_or(0) as isize;
        let len = self.font_choices.len() as isize;
        let next = ((idx + delta).rem_euclid(len)) as usize;
        self.config.font_family = Some(self.font_choices[next].clone());
        self.apply_config_change(window, cx);
    }

    fn step_font_size(&mut self, delta: f32, window: &mut Window, cx: &mut Context<Self>) {
        self.config.font_size = (self.config.font_size + delta).clamp(6.0, 48.0);
        self.apply_config_change(window, cx);
    }

    fn step_line_height(&mut self, delta: f32, window: &mut Window, cx: &mut Context<Self>) {
        let value = (self.config.line_height + delta).clamp(0.8, 2.2);
        self.config.line_height = (value * 100.0).round() / 100.0;
        self.apply_config_change(window, cx);
    }

    fn step_padding(&mut self, delta: f32, window: &mut Window, cx: &mut Context<Self>) {
        self.config.padding = (self.config.padding + delta).clamp(0.0, 40.0);
        self.apply_config_change(window, cx);
    }

    fn step_scrollback(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        let value = (self.config.scrollback as isize + delta).clamp(100, 200_000);
        self.config.scrollback = value as usize;
        self.apply_config_change(window, cx);
    }

    fn cycle_default_profile(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        if self.profiles.is_empty() {
            return;
        }
        let current = self.config.profile.clone();
        let idx = self
            .profiles
            .iter()
            .position(|p| p.name == current)
            .unwrap_or(0) as isize;
        let len = self.profiles.len() as isize;
        let next = ((idx + delta).rem_euclid(len)) as usize;
        self.config.profile = self.profiles[next].name.clone();
        self.apply_config_change(window, cx);
    }

    fn cycle_hotkey(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        if self.hotkey_choices.is_empty() {
            return;
        }
        let current = self.config.hotkey.clone();
        let idx = self
            .hotkey_choices
            .iter()
            .position(|c| *c == current)
            .unwrap_or(0) as isize;
        let len = self.hotkey_choices.len() as isize;
        let next = ((idx + delta).rem_euclid(len)) as usize;
        self.config.hotkey = self.hotkey_choices[next].clone();
        self.apply_config_change(window, cx);
    }

    fn toggle_cursor_blink(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.config.cursor_blink = !self.config.cursor_blink;
        self.apply_config_change(window, cx);
    }

    fn toggle_copy_on_select(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.config.copy_on_select = !self.config.copy_on_select;
        self.apply_config_change(window, cx);
    }

    fn toggle_option_as_meta(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.config.option_as_meta = !self.config.option_as_meta;
        self.apply_config_change(window, cx);
    }

    fn act_open_settings(&mut self, _: &OpenSettings, window: &mut Window, cx: &mut Context<Self>) {
        self.settings_open = !self.settings_open;
        if self.settings_open {
            self.context_menu = None;
            self.search = None;
            self.clear_marked(window);
            self.marked_range = None;
            self.marked_string.clear();
        }
        window.focus(&self.focus_handle, cx);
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

        // A session that started `tmux -CC` switches the window into tmux
        // control-mode integration.
        if self.tmux.is_none() {
            let found = self.tabs.iter().find_map(|tab| {
                tab.panes
                    .iter()
                    .find(|pane| pane.session.read(cx).is_control_mode())
                    .map(|pane| (pane.session.clone(), pane.profile.clone()))
            });
            if let Some((controller, profile)) = found {
                self.enter_tmux_mode(controller, profile, cx);
            }
        }
        if let Some(mut tmux) = self.tmux.take() {
            let events = tmux.controller.update(cx, |session, _| session.take_tmux_events());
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
            cx.quit();
            return;
        }
        if changed {
            self.marked_range = None;
            self.marked_string.clear();
            self.search = None;
            self.sync_chrome_theme();
        }
        self.exited_check = false;
        cx.notify();
    }

    // ------------------------------------------------------------------
    // tmux control-mode integration
    // ------------------------------------------------------------------

    fn enter_tmux_mode(
        &mut self,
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
        for tab in self.tabs.drain(..) {
            for pane in &tab.panes {
                self.pane_bounds.remove(&pane.id);
                self.pane_metrics.remove(&pane.id);
            }
        }
        self.active = 0;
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
        });
    }

    fn leave_tmux_mode(&mut self, cx: &mut Context<Self>) {
        let Some(mut tmux) = self.tmux.take() else {
            return;
        };
        for tab in self.tabs.drain(..) {
            for pane in &tab.panes {
                self.pane_bounds.remove(&pane.id);
                self.pane_metrics.remove(&pane.id);
            }
        }
        for (_, entry) in tmux.panes.drain() {
            self.pane_bounds.remove(&entry.native_id);
            self.pane_metrics.remove(&entry.native_id);
        }
        tmux.pending_output.clear();
        tmux.controller.update(cx, |session, _| session.exit_tmux_control());
        self.active = 0;
        self.marked_range = None;
        self.marked_string.clear();
        self.search = None;
        let pane_id = self.alloc_pane_id();
        self.tabs.push(Tab::single(
            pane_id,
            tmux.controller.clone(),
            tmux.profile.clone(),
        ));
        self.sync_chrome_theme();
    }

    fn process_tmux_events(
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
                        tmux.pending_output.entry(pane).or_default().extend_from_slice(&data);
                    }
                }
                TmuxEvent::ResponseLine(line) => {
                    let mut tokens = line.split_whitespace();
                    let Some(window_token) = tokens.next() else {
                        continue;
                    };
                    let Some(window_id) = window_token.strip_prefix('@').and_then(|s| s.parse::<u32>().ok()) else {
                        continue;
                    };
                    let Some(second) = tokens.next() else {
                        continue;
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
                        let name = if name.is_empty() { "tmux".to_string() } else { name };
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

    fn rebuild_tmux_tabs(&mut self, tmux: &mut TmuxState, cx: &mut Context<Self>) {
        let mut new_tabs: Vec<Tab> = Vec::new();
        let mut new_dims: HashMap<usize, (usize, usize)> = HashMap::new();
        let mut window_ids: Vec<u32> = Vec::new();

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
                    (native_id, session)
                };
                let (native_id, session) = entry;
                session.update(cx, |session, cx| {
                    session.title = window.name.clone();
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
            new_tabs.push(Tab {
                root,
                panes,
                active_pane,
            });
            window_ids.push(window.id);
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
        self.active = active_window
            .and_then(|id| window_ids.iter().position(|w| *w == id))
            .unwrap_or(0)
            .min(new_tabs.len().saturating_sub(1));
        self.tabs = new_tabs;
        tmux.pane_dims = new_dims;
        self.sync_chrome_theme();
    }

    fn tmux_send(&self, command: &str) {
        if let Some(tmux) = &self.tmux {
            let _ = tmux.control_tx.send(format!("{command}\n").into_bytes());
        }
    }

    fn tmux_pane_number(&self, native_pane_id: usize) -> Option<u32> {
        self.tmux.as_ref().and_then(|tmux| {
            tmux.panes
                .iter()
                .find(|(_, entry)| entry.native_id == native_pane_id)
                .map(|(pane, _)| *pane)
        })
    }

    fn tmux_active_pane_number(&self) -> Option<u32> {
        let tab = self.tabs.get(self.active)?;
        self.tmux_pane_number(tab.active_pane)
    }

    fn tmux_window_id_for_tab(&self, tab_index: usize) -> Option<u32> {
        let tmux = self.tmux.as_ref()?;
        tmux.windows
            .iter()
            .filter(|w| w.layout.is_some())
            .nth(tab_index)
            .map(|w| w.id)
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
        let tab = self.tabs.get(self.active.min(self.tabs.len().saturating_sub(1)))?;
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
        if self.tmux.is_some() {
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
            self.tabs.get(self.active).and_then(|tab| tab.active_session().read(cx).cwd.clone())
        };
        let session = self.spawn_session(cwd, &profile, window, cx);
        let pane_id = self.alloc_pane_id();
        self.tabs.push(Tab::single(pane_id, session.clone(), profile));
        self.active = self.tabs.len() - 1;
        self.observe_session(&session, cx);
        self.sync_chrome_theme();
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    /// Open a new tab using the named profile (gpterm or imported iTerm2).
    fn new_tab_with_profile(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.tmux.is_some() {
            self.tmux_send("new-window");
            return;
        }
        let Some(profile) = self.profile_by_name(name).cloned() else {
            return;
        };
        self.clear_marked(window);
        self.search = None;
        let cwd = profile.default_directory.clone().or_else(|| {
            self.tabs.get(self.active).and_then(|tab| tab.active_session().read(cx).cwd.clone())
        });
        let session = self.spawn_session(cwd, &profile, window, cx);
        let pane_id = self.alloc_pane_id();
        self.tabs.push(Tab::single(pane_id, session.clone(), profile));
        self.active = self.tabs.len() - 1;
        self.observe_session(&session, cx);
        self.sync_chrome_theme();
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
        self.clear_marked(window);
        self.search = None;
        self.sync_chrome_theme();
        if let Some(pane) = self.tmux_pane_number(pane_id) {
            self.tmux_send(&format!("select-pane -t %{pane}"));
        }
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    fn session_by_id(&self, pane_id: usize) -> Option<Entity<TerminalSession>> {
        self.tabs.get(self.active).and_then(|tab| tab.session(pane_id))
    }

    fn split_active(&mut self, dir: SplitDir, window: &mut Window, cx: &mut Context<Self>) {
        if self.tmux.is_some() {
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
            tab.panes.push(Pane { id: new_id, session: session.clone(), profile });
            tab.active_pane = new_id;
            self.observe_session(&session, cx);
            self.clear_marked(window);
            self.search = None;
            self.sync_chrome_theme();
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
        if self.tmux.is_some() {
            let tab = &self.tabs[self.active.min(self.tabs.len() - 1)];
            if tab.panes.len() > 1 {
                if let Some(pane) = self.tmux_pane_number(tab.active_pane) {
                    self.tmux_send(&format!("kill-pane -t %{pane}"));
                }
            } else if let Some(window_id) = self.tmux_window_id_for_tab(self.active) {
                self.tmux_send(&format!("kill-window -t @{window_id}"));
            }
            return;
        }
        self.clear_marked(window);
        self.search = None;
        let tab_idx = self.active.min(self.tabs.len() - 1);
        let pane_id = self.tabs[tab_idx].active_pane;
        let empty = {
            let tab = &mut self.tabs[tab_idx];
            tab.root.remove_leaf(pane_id);
            tab.panes.retain(|pane| pane.id != pane_id);
            if !tab.panes.is_empty() && !tab.panes.iter().any(|p| p.id == tab.active_pane) {
                tab.active_pane = tab.panes[0].id;
            }
            tab.panes.is_empty()
        };
        self.pane_bounds.remove(&pane_id);
        self.pane_metrics.remove(&pane_id);
        if empty {
            self.tabs.remove(tab_idx);
            if self.tabs.is_empty() {
                window.remove_window();
                return;
            }
            self.active = self.active.min(self.tabs.len() - 1);
        }
        self.sync_chrome_theme();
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
        let current = ids.iter().position(|id| *id == tab.active_pane).unwrap_or(0) as isize;
        let next = ids[((current + delta).rem_euclid(ids.len() as isize)) as usize];
        tab.active_pane = next;
        self.clear_marked(window);
        self.search = None;
        self.sync_chrome_theme();
        if let Some(pane) = self.tmux_pane_number(next) {
            self.tmux_send(&format!("select-pane -t %{pane}"));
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
            self.clear_marked(window);
            self.search = None;
            self.sync_chrome_theme();
            if let Some(pane) = self.tmux_pane_number(id) {
                self.tmux_send(&format!("select-pane -t %{pane}"));
            }
            window.focus(&self.focus_handle, cx);
            cx.notify();
        }
    }

    fn close_tab(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if index >= self.tabs.len() {
            return;
        }
        if self.tmux.is_some() {
            if let Some(window_id) = self.tmux_window_id_for_tab(index) {
                self.tmux_send(&format!("kill-window -t @{window_id}"));
            }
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
            window.remove_window();
            return;
        }
        if self.active > index || self.active >= self.tabs.len() {
            self.active = self.active.saturating_sub(1);
        }
        self.active = self.active.min(self.tabs.len() - 1);
        self.sync_chrome_theme();
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    fn select_tab(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if index < self.tabs.len() {
            self.clear_marked(window);
            self.search = None;
            self.active = index;
            self.sync_chrome_theme();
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
        if let Some(window_id) = self.tmux_window_id_for_tab(self.active) {
            self.tmux_send(&format!("select-window -t @{window_id}"));
        }
        window.focus(&self.focus_handle, cx);
        cx.notify();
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
        let Some(session) = self.active_session(cx) else {
            return;
        };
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
        let Some(session) = self.active_session(cx) else {
            return;
        };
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
        let Some(session) = self.active_session(cx) else {
            return;
        };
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
    fn act_prev_pane(&mut self, _: &PreviousPane, window: &mut Window, cx: &mut Context<Self>) {
        self.cycle_pane(-1, window, cx);
    }
    fn act_next_pane(&mut self, _: &NextPane, window: &mut Window, cx: &mut Context<Self>) {
        self.cycle_pane(1, window, cx);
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

    // ------------------------------------------------------------------
    // Keyboard
    // ------------------------------------------------------------------

    fn on_key_down(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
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
        if m.platform && !m.control && !m.alt {
            match (key, m.shift) {
                ("t", false) | ("w", _) | ("c", false) | ("v", false) | ("k", false)
                | ("f", false) | ("d", _) | (",", false) | ("=", _) | ("+", _)
                | ("-", false) | ("0", false) | ("[", _) | ("]", _) => {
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
            option_as_meta: self.active_profile().map(|p| p.option_as_meta).unwrap_or(true),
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
        self.divider_drag = Some(DividerDrag { tab: tab_index, split_id, dir, start, start_ratio, span });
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

    fn on_root_mouse_up(&mut self, _event: &MouseUpEvent, _window: &mut Window, cx: &mut Context<Self>) {
        if self.divider_drag.take().is_some() {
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
            self.context_menu = Some(ContextMenuState { x: event.position.x, y: event.position.y });
            cx.notify();
            return;
        }
        if event.button == MouseButton::Left
            && self.scrollbar_hit(pane_id, event.position, cx)
        {
            self.scrollbar_drag = Some(pane_id);
            if let Some(offset) = self.scrollbar_offset_at(pane_id, f32::from(event.position.y), cx)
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
            let link = session.read(cx).link_at(event.position, bounds);
            if let Some(url) = link {
                cx.open_url(&url);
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
            if let Some(offset) = self.scrollbar_offset_at(pane_id, f32::from(event.position.y), cx)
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

    // ------------------------------------------------------------------
    // Rendering
    // ------------------------------------------------------------------

    fn render_tab_bar(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme.clone();
        let tabs: Vec<(String, bool, Option<crate::term::Progress>, Option<Rgb>)> = self
            .tabs
            .iter()
            .enumerate()
            .map(|(i, tab)| {
                let session = tab.active_session();
                let session = session.read(cx);
                let mut title = session.display_title();
                if tab.panes.len() > 1 {
                    title = format!("{title} ({})", tab.panes.len());
                }
                (title, i == self.active, session.progress, session.tab_color)
            })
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

        for (i, (title, active, progress, tab_color)) in tabs.into_iter().enumerate() {
            let bg = tab_color.unwrap_or(if active { theme.tab_active_background } else { theme.tab_inactive_background });
            let fg = if active { theme.tab_text } else { theme.tab_inactive_text };
            let close_fg = theme.tab_inactive_text;
            let progress_bar = progress.map(|progress| {
                use rio_vt::event::ProgressState;
                let (frac, color) = match progress.state {
                    ProgressState::Remove => return div().into_any_element(),
                    ProgressState::Set => (
                        progress.percent.unwrap_or(0).min(100) as f32 / 100.0,
                        theme.mark_prompt,
                    ),
                    ProgressState::Error => (
                        progress.percent.unwrap_or(100).min(100) as f32 / 100.0,
                        theme.ansi[1],
                    ),
                    ProgressState::Pause => (
                        progress.percent.unwrap_or(100).min(100) as f32 / 100.0,
                        theme.ansi[3],
                    ),
                    ProgressState::Indeterminate => (1.0, theme.mark_prompt),
                };
                div()
                    .absolute()
                    .bottom_0()
                    .left_0()
                    .h(px(2.0))
                    .w(relative(frac.max(0.03)))
                    .bg(rgb(color.to_hex()))
                    .into_any_element()
            });
            let mut tab = div()
                .id(("tab", i))
                .relative()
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
            if let Some(bar_el) = progress_bar {
                tab = tab.child(bar_el);
            }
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

    fn render_settings(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.settings_open {
            return None;
        }
        let theme = self.theme.clone();
        let text_color = rgb(theme.tab_text.to_hex());
        let dim_color = rgb(theme.tab_inactive_text.to_hex());
        let panel_bg = rgb(theme.tab_bar_background.to_hex());
        let btn_bg = rgb(theme.tab_active_background.to_hex());
        let hover_bg = rgb(theme.background.lerp(theme.foreground, 0.28).to_hex());
        let accent = rgb(theme.mark_prompt.to_hex());
        let border = rgb(theme.tab_active_background.to_hex());
        let on_text = rgb(theme.background.to_hex());

        let row = |label: &str, controls: AnyElement| {
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .min_h(px(30.0))
                .child(div().text_sm().text_color(text_color).child(label.to_string()))
                .child(controls)
        };
        let value_text = |value: String| {
            div()
                .min_w(px(150.0))
                .text_sm()
                .text_color(accent)
                .child(value)
        };
        let stepper = |value: String, dec: AnyElement, inc: AnyElement| {
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .child(dec)
                .child(value_text(value))
                .child(inc)
                .into_any_element()
        };

        // Current values for display.
        let current_theme = self
            .config
            .theme
            .clone()
            .unwrap_or_else(|| "iterm2-dark".to_string());
        let theme_display = self
            .theme_choices
            .iter()
            .find(|(_, spec)| spec == &current_theme)
            .map(|(display, _)| display.clone())
            .unwrap_or(current_theme);
        let theme_prev = settings_button(("set-dec", 0), "◀", btn_bg, hover_bg, text_color, cx.listener(|this, _e: &ClickEvent, window, cx| {
            cx.stop_propagation();
            this.cycle_theme(-1, window, cx);
        }));
        let theme_next = settings_button(("set-inc", 0), "▶", btn_bg, hover_bg, text_color, cx.listener(|this, _e: &ClickEvent, window, cx| {
            cx.stop_propagation();
            this.cycle_theme(1, window, cx);
        }));

        let font_display = self.config.font_family.clone().unwrap_or_else(|| "Menlo".into());
        let font_prev = settings_button(("set-dec", 1), "◀", btn_bg, hover_bg, text_color, cx.listener(|this, _e: &ClickEvent, window, cx| {
            cx.stop_propagation();
            this.cycle_font(-1, window, cx);
        }));
        let font_next = settings_button(("set-inc", 1), "▶", btn_bg, hover_bg, text_color, cx.listener(|this, _e: &ClickEvent, window, cx| {
            cx.stop_propagation();
            this.cycle_font(1, window, cx);
        }));

        let size_dec = settings_button(("set-dec", 2), "−", btn_bg, hover_bg, text_color, cx.listener(|this, _e: &ClickEvent, window, cx| {
            cx.stop_propagation();
            this.step_font_size(-1.0, window, cx);
        }));
        let size_inc = settings_button(("set-inc", 2), "+", btn_bg, hover_bg, text_color, cx.listener(|this, _e: &ClickEvent, window, cx| {
            cx.stop_propagation();
            this.step_font_size(1.0, window, cx);
        }));

        let lh_dec = settings_button(("set-dec", 3), "−", btn_bg, hover_bg, text_color, cx.listener(|this, _e: &ClickEvent, window, cx| {
            cx.stop_propagation();
            this.step_line_height(-0.05, window, cx);
        }));
        let lh_inc = settings_button(("set-inc", 3), "+", btn_bg, hover_bg, text_color, cx.listener(|this, _e: &ClickEvent, window, cx| {
            cx.stop_propagation();
            this.step_line_height(0.05, window, cx);
        }));

        let pad_dec = settings_button(("set-dec", 4), "−", btn_bg, hover_bg, text_color, cx.listener(|this, _e: &ClickEvent, window, cx| {
            cx.stop_propagation();
            this.step_padding(-1.0, window, cx);
        }));
        let pad_inc = settings_button(("set-inc", 4), "+", btn_bg, hover_bg, text_color, cx.listener(|this, _e: &ClickEvent, window, cx| {
            cx.stop_propagation();
            this.step_padding(1.0, window, cx);
        }));

        let sb_dec = settings_button(("set-dec", 5), "−", btn_bg, hover_bg, text_color, cx.listener(|this, _e: &ClickEvent, window, cx| {
            cx.stop_propagation();
            this.step_scrollback(-1000, window, cx);
        }));
        let sb_inc = settings_button(("set-inc", 5), "+", btn_bg, hover_bg, text_color, cx.listener(|this, _e: &ClickEvent, window, cx| {
            cx.stop_propagation();
            this.step_scrollback(1000, window, cx);
        }));

        let profile_display = self.config.profile.clone();
        let prof_prev = settings_button(("set-dec", 6), "◀", btn_bg, hover_bg, text_color, cx.listener(|this, _e: &ClickEvent, window, cx| {
            cx.stop_propagation();
            this.cycle_default_profile(-1, window, cx);
        }));
        let prof_next = settings_button(("set-inc", 6), "▶", btn_bg, hover_bg, text_color, cx.listener(|this, _e: &ClickEvent, window, cx| {
            cx.stop_propagation();
            this.cycle_default_profile(1, window, cx);
        }));

        let hotkey_display = self.config.hotkey.clone().unwrap_or_else(|| "Off".into());
        let hk_prev = settings_button(("set-dec", 7), "◀", btn_bg, hover_bg, text_color, cx.listener(|this, _e: &ClickEvent, window, cx| {
            cx.stop_propagation();
            this.cycle_hotkey(-1, window, cx);
        }));
        let hk_next = settings_button(("set-inc", 7), "▶", btn_bg, hover_bg, text_color, cx.listener(|this, _e: &ClickEvent, window, cx| {
            cx.stop_propagation();
            this.cycle_hotkey(1, window, cx);
        }));

        let blink_on = self.config.cursor_blink;
        let copy_on = self.config.copy_on_select;
        let meta_on = self.config.option_as_meta;
        let blink_btn = settings_button(
            ("set-toggle", 0),
            if blink_on { "On" } else { "Off" },
            if blink_on { accent } else { btn_bg },
            hover_bg,
            if blink_on { on_text } else { text_color },
            cx.listener(|this, _e: &ClickEvent, window, cx| {
                cx.stop_propagation();
                this.toggle_cursor_blink(window, cx);
            }),
        );
        let copy_btn = settings_button(
            ("set-toggle", 1),
            if copy_on { "On" } else { "Off" },
            if copy_on { accent } else { btn_bg },
            hover_bg,
            if copy_on { on_text } else { text_color },
            cx.listener(|this, _e: &ClickEvent, window, cx| {
                cx.stop_propagation();
                this.toggle_copy_on_select(window, cx);
            }),
        );
        let blur_on = self.config.background_blur;
        let opacity_dec = settings_button(("set-dec", 8), "−", btn_bg, hover_bg, text_color, cx.listener(|this, _e: &ClickEvent, window, cx| {
            cx.stop_propagation();
            this.step_background_opacity(-0.05, window, cx);
        }));
        let opacity_inc = settings_button(("set-inc", 8), "+", btn_bg, hover_bg, text_color, cx.listener(|this, _e: &ClickEvent, window, cx| {
            cx.stop_propagation();
            this.step_background_opacity(0.05, window, cx);
        }));
        let blur_btn = settings_button(
            ("set-toggle", 3),
            if blur_on { "On" } else { "Off" },
            if blur_on { accent } else { btn_bg },
            hover_bg,
            if blur_on { on_text } else { text_color },
            cx.listener(|this, _e: &ClickEvent, window, cx| {
                cx.stop_propagation();
                this.toggle_background_blur(window, cx);
            }),
        );
        let meta_btn = settings_button(
            ("set-toggle", 2),
            if meta_on { "On" } else { "Off" },
            if meta_on { accent } else { btn_bg },
            hover_bg,
            if meta_on { on_text } else { text_color },
            cx.listener(|this, _e: &ClickEvent, window, cx| {
                cx.stop_propagation();
                this.toggle_option_as_meta(window, cx);
            }),
        );

        let panel = div()
            .id("settings-panel")
            .occlude()
            .relative()
            .flex()
            .flex_col()
            .gap_0()
            .w(px(560.0))
            .px_5()
            .py_3()
            .rounded_lg()
            .border_1()
            .border_color(border)
            .bg(panel_bg)
            .shadow_xl()
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .mb_1()
                    .child(div().text_lg().text_color(text_color).child("Settings"))
                    .child(settings_button(
                        ("settings-done", 0),
                        "Done",
                        accent,
                        hover_bg,
                        on_text,
                        cx.listener(|this, _e: &ClickEvent, window, cx| {
                            cx.stop_propagation();
                            this.settings_open = false;
                            window.focus(&this.focus_handle, cx);
                            cx.notify();
                        }),
                    )),
            )
            .child(row("Theme", stepper(theme_display, theme_prev.into_any_element(), theme_next.into_any_element())))
            .child(row("Font", stepper(font_display, font_prev.into_any_element(), font_next.into_any_element())))
            .child(row("Font size", stepper(format!("{:.0} px", self.config.font_size), size_dec.into_any_element(), size_inc.into_any_element())))
            .child(row("Line height", stepper(format!("{:.2}", self.config.line_height), lh_dec.into_any_element(), lh_inc.into_any_element())))
            .child(row("Padding", stepper(format!("{:.0} px", self.config.padding), pad_dec.into_any_element(), pad_inc.into_any_element())))
            .child(row("Scrollback", stepper(format!("{} lines", self.config.scrollback), sb_dec.into_any_element(), sb_inc.into_any_element())))
            .child(row("Default profile", stepper(profile_display, prof_prev.into_any_element(), prof_next.into_any_element())))
            .child(row("Hotkey", stepper(hotkey_display, hk_prev.into_any_element(), hk_next.into_any_element())))
            .child(row("Opacity", stepper(format!("{:.0}%", self.config.background_opacity * 100.0), opacity_dec.into_any_element(), opacity_inc.into_any_element())))
            .child(row("Blur", blur_btn.into_any_element()))
            .child(row("Cursor blink", blink_btn.into_any_element()))
            .child(row("Copy on select", copy_btn.into_any_element()))
            .child(row("Option as Meta", meta_btn.into_any_element()))
            .child(
                div()
                    .mt_2()
                    .text_xs()
                    .text_color(dim_color)
                    .child("Changes apply immediately and are saved to ~/.config/gpterm/config.toml. Scrollback applies to new panes."),
            );

        let backdrop = div()
            .id("settings-backdrop")
            .occlude()
            .absolute()
            .inset_0()
            .bg(gpui::rgba(0x00000080))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.settings_open = false;
                    window.focus(&this.focus_handle, cx);
                    cx.notify();
                }),
            );

        Some(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .child(backdrop)
                .child(panel)
                .into_any_element(),
        )
    }

    fn render_context_menu(&mut self, window_bounds: Bounds<Pixels>, cx: &mut Context<Self>) -> Option<AnyElement> {
        let menu = self.context_menu?;
        let max_x = f32::from(window_bounds.size.width) - 214.0;
        let extra_profiles = self.profiles.len().saturating_sub(1);
        let menu_height = 26.0 * (7 + extra_profiles) as f32 + 48.0;
        let max_y = f32::from(window_bounds.size.height) - menu_height;
        let menu_x = px(f32::from(menu.x).min(max_x.max(0.0)));
        let menu_y = px(f32::from(menu.y).min(max_y.max(0.0)));
        let theme = self.theme.clone();
        let text_color = rgb(theme.tab_text.to_hex());
        let hover_bg = rgb(theme.tab_active_background.to_hex());
        let bg = rgb(theme.tab_bar_background.to_hex());
        let border = rgb(theme.tab_active_background.to_hex());
        let separator = rgb(theme.tab_active_background.to_hex());
        let disabled_color = rgb(theme.tab_inactive_text.to_hex());

        let item = |id: &'static str, label: &str, enabled: bool| {
            let color = if enabled { text_color } else { disabled_color };
            let mut el = div()
                .id(id)
                .flex()
                .items_center()
                .h(px(26.0))
                .px_3()
                .text_sm()
                .text_color(color)
                .child(label.to_string());
            if enabled {
                el = el.cursor_pointer().hover(move |style| style.bg(hover_bg));
            }
            el
        };
        let sep = || div().h(px(1.0)).w_full().my_1().bg(separator);
        let has_selection = self
            .tabs
            .get(self.active)
            .and_then(|tab| {
                let s = tab.active_session();
                let text = s.read(cx).copy_selection();
                text
            })
            .is_some_and(|t| !t.is_empty());

        let menu_el = div()
            .id("context-menu")
            .occlude()
            .absolute()
            .left(menu_x)
            .top(menu_y)
            .flex()
            .flex_col()
            .w(px(210.0))
            .py_1()
            .rounded_md()
            .border_1()
            .border_color(border)
            .bg(bg)
            .shadow_lg()
            .child(item("ctx-copy", "Copy", has_selection).on_click(cx.listener(
                |this, _event: &ClickEvent, window, cx| {
                    cx.stop_propagation();
                    this.context_menu = None;
                    this.copy(cx);
                    window.focus(&this.focus_handle, cx);
                    cx.notify();
                },
            )))
            .child(item("ctx-paste", "Paste", true).on_click(cx.listener(
                |this, _event: &ClickEvent, window, cx| {
                    cx.stop_propagation();
                    this.context_menu = None;
                    this.paste(cx);
                    window.focus(&this.focus_handle, cx);
                    cx.notify();
                },
            )))
            .child(sep())
            .child(item("ctx-clear", "Clear Buffer", true).on_click(cx.listener(
                |this, _event: &ClickEvent, window, cx| {
                    cx.stop_propagation();
                    this.context_menu = None;
                    this.clear_buffer(cx);
                    window.focus(&this.focus_handle, cx);
                    cx.notify();
                },
            )))
            .child(sep())
            .child(
                item("ctx-split-right", "Split Vertically", true).on_click(cx.listener(
                    |this, _event: &ClickEvent, window, cx| {
                        cx.stop_propagation();
                        this.context_menu = None;
                        this.split_active(SplitDir::Row, window, cx);
                    },
                )),
            )
            .child(
                item("ctx-split-down", "Split Horizontally", true).on_click(cx.listener(
                    |this, _event: &ClickEvent, window, cx| {
                        cx.stop_propagation();
                        this.context_menu = None;
                        this.split_active(SplitDir::Column, window, cx);
                    },
                )),
            )
            .child(item("ctx-close-pane", "Close Pane", true).on_click(cx.listener(
                |this, _event: &ClickEvent, window, cx| {
                    cx.stop_propagation();
                    this.context_menu = None;
                    this.close_active_pane(window, cx);
                },
            )))
            .child(sep())
            .child(item("ctx-find", "Find…", true).on_click(cx.listener(
                |this, _event: &ClickEvent, window, cx| {
                    cx.stop_propagation();
                    this.context_menu = None;
                    this.open_search(window, cx);
                },
            )));
        let profile_names: Vec<String> = self
            .profiles
            .iter()
            .map(|p| p.name.clone())
            .filter(|name| name != "default")
            .collect();
        let mut menu_el = menu_el;
        if !profile_names.is_empty() {
            menu_el = menu_el.child(sep());
            for (idx, name) in profile_names.iter().enumerate() {
                let label = format!("New Tab: {name}");
                let name = name.clone();
                menu_el = menu_el.child(
                    div()
                        .id(("ctx-profile", idx))
                        .flex()
                        .items_center()
                        .h(px(26.0))
                        .px_3()
                        .text_sm()
                        .text_color(text_color)
                        .cursor_pointer()
                        .hover(move |style| style.bg(hover_bg))
                        .on_click(cx.listener(move |this, _event: &ClickEvent, window, cx| {
                            cx.stop_propagation();
                            this.context_menu = None;
                            this.new_tab_with_profile(&name, window, cx);
                        }))
                        .child(label),
                );
            }
        }

        let backdrop = div()
            .id("context-menu-backdrop")
            .occlude()
            .absolute()
            .inset_0()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.context_menu = None;
                    window.focus(&this.focus_handle, cx);
                    cx.notify();
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.context_menu = None;
                    window.focus(&this.focus_handle, cx);
                    cx.notify();
                }),
            );

        Some(
            div()
                .absolute()
                .inset_0()
                .child(backdrop)
                .child(menu_el)
                .into_any_element(),
        )
    }

    fn render_terminal(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let tab_index = self.active.min(self.tabs.len().saturating_sub(1));
        let Some(root) = self.tabs.get(tab_index).map(|tab| tab.root.clone()) else {
            return div().flex_1().into_any_element();
        };
        let layout = self.render_layout(&root, tab_index, cx);
        div()
            .flex()
            .flex_col()
            .flex_1()
            .w_full()
            .min_h_0()
            .child(layout)
            .into_any_element()
    }

    fn render_layout(
        &mut self,
        node: &LayoutNode,
        tab_index: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match node {
            LayoutNode::Leaf(pane_id) => self.render_pane(tab_index, *pane_id, cx),
            LayoutNode::Split { id, dir, ratio, first, second } => {
                let divider_color = rgb(self.theme.tab_bar_background.to_hex());
                let hover_color = rgb(self.theme.mark_prompt.to_hex());
                let first_el = self.render_layout(first, tab_index, cx);
                let second_el = self.render_layout(second, tab_index, cx);
                let r1 = *ratio;
                let r2 = 1.0 - *ratio;
                let split_id = *id;
                match dir {
                    SplitDir::Row => {
                        let divider = div()
                            .id(("divider", split_id))
                            .w(px(4.0))
                            .h_full()
                            .flex_none()
                            .bg(divider_color)
                            .cursor(CursorStyle::ResizeLeftRight)
                            .hover(move |style| style.bg(hover_color))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, event: &MouseDownEvent, _window, cx| {
                                    this.start_divider_drag(
                                        tab_index,
                                        split_id,
                                        SplitDir::Row,
                                        event.position,
                                        cx,
                                    );
                                }),
                            );
                        div()
                            .flex()
                            .flex_row()
                            .flex_1()
                            .w_full()
                            .min_w_0()
                            .min_h_0()
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .flex_grow(r1)
                                    .flex_basis(px(0.0))
                                    .min_w_0()
                                    .min_h_0()
                                    .h_full()
                                    .child(first_el),
                            )
                            .child(divider)
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .flex_grow(r2)
                                    .flex_basis(px(0.0))
                                    .min_w_0()
                                    .min_h_0()
                                    .h_full()
                                    .child(second_el),
                            )
                            .into_any_element()
                    }
                    SplitDir::Column => {
                        let divider = div()
                            .id(("divider", split_id))
                            .h(px(4.0))
                            .w_full()
                            .flex_none()
                            .bg(divider_color)
                            .cursor(CursorStyle::ResizeUpDown)
                            .hover(move |style| style.bg(hover_color))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, event: &MouseDownEvent, _window, cx| {
                                    this.start_divider_drag(
                                        tab_index,
                                        split_id,
                                        SplitDir::Column,
                                        event.position,
                                        cx,
                                    );
                                }),
                            );
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .w_full()
                            .min_w_0()
                            .min_h_0()
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .flex_grow(r1)
                                    .flex_basis(px(0.0))
                                    .min_w_0()
                                    .min_h_0()
                                    .w_full()
                                    .child(first_el),
                            )
                            .child(divider)
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .flex_grow(r2)
                                    .flex_basis(px(0.0))
                                    .min_w_0()
                                    .min_h_0()
                                    .w_full()
                                    .child(second_el),
                            )
                            .into_any_element()
                    }
                }
            }
        }
    }

    fn render_pane(
        &mut self,
        tab_index: usize,
        pane_id: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(session) = self.tabs.get(tab_index).and_then(|tab| tab.session(pane_id)) else {
            return div().into_any_element();
        };
        let Some(profile) = self.tabs.get(tab_index).and_then(|tab| tab.profile_of(pane_id)) else {
            return div().into_any_element();
        };
        let is_active = self.active == tab_index
            && self
                .tabs
                .get(tab_index)
                .is_some_and(|tab| tab.active_pane == pane_id);
        let tmux_pane_dims = self
            .tmux
            .as_ref()
            .and_then(|tmux| tmux.pane_dims.get(&pane_id).copied());
        let tmux_client = if is_active {
            self.tmux
                .as_ref()
                .map(|tmux| (tmux.client_size.clone(), tmux.control_tx.clone()))
        } else {
            None
        };
        let theme = profile.theme.clone();
        let focus = self.focus_handle.clone();
        let font_family = profile.font_family.clone();
        let fallbacks = profile.fallbacks.clone();
        let preedit = if is_active
            && self.search.is_none()
            && self.marked_range.is_some()
            && !self.marked_string.is_empty()
        {
            Some(self.marked_string.clone())
        } else {
            None
        };
        let search_overlay = if is_active {
            self.search
                .as_ref()
                .map(|s| (s.matches.clone(), s.current))
        } else {
            None
        };
        let hovered_annotation = if is_active {
            self.hovered_annotation
                .filter(|(id, _)| *id == pane_id)
                .map(|(_, idx)| idx)
        } else {
            None
        };
        let font_size = px(profile.font_size);
        let line_height = profile.line_height;
        let padding = profile.padding;
        let background_alpha = self.config.background_opacity.clamp(0.2, 1.0);
        let bounds_store = self
            .pane_bounds
            .entry(pane_id)
            .or_insert_with(|| Rc::new(RefCell::new(Bounds::default())))
            .clone();
        let metrics_store = self
            .pane_metrics
            .entry(pane_id)
            .or_insert_with(|| Rc::new(RefCell::new(CellMetrics {
                width: px(8.0),
                height: px(16.0),
                font_size,
                scale: 2.0,
            })))
            .clone();
        let entity = cx.entity();
        let canvas_session = session.clone();

        let canvas = canvas(
            move |_bounds, _window, _cx| {},
            move |bounds, _state, window, cx| {
                let metrics =
                    term::compute_cell_metrics(window, &font_family, font_size, line_height);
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
                let cols = ((f32::from(inner.size.width) / f32::from(metrics.width)).floor()
                    as usize)
                    .max(2);
                let rows = ((f32::from(inner.size.height) / f32::from(metrics.height)).floor()
                    as usize)
                    .max(1);
                let focused = is_active && focus.is_focused(window);
                let overlay = search_overlay.as_ref().map(|(matches, current)| {
                    render::SearchOverlay {
                        matches: matches.as_slice(),
                        current: *current,
                    }
                });
                canvas_session.update(cx, |s, cx| {
                    let (grid_cols, grid_rows) = tmux_pane_dims.unwrap_or((cols, rows));
                    s.resize(
                        grid_cols,
                        grid_rows,
                        f32::from(metrics.width),
                        f32::from(metrics.height),
                        metrics.scale,
                    );
                    render::paint_terminal(
                        s,
                        inner,
                        metrics,
                        &font_family,
                        &fallbacks,
                        preedit.as_deref(),
                        overlay,
                        hovered_annotation,
                        background_alpha,
                        focused,
                        window,
                        cx,
                    );
                });
                if let Some((client_size, control_tx)) = &tmux_client {
                    let win = window.bounds();
                    let w = (f32::from(win.size.width) - 2.0 * padding - 2.0).max(1.0);
                    let h = (f32::from(win.size.height) - 32.0 - 2.0 * padding - 2.0).max(1.0);
                    let overall_cols = ((w / f32::from(metrics.width)).floor() as usize).max(2);
                    let overall_rows = ((h / f32::from(metrics.height)).floor() as usize).max(1);
                    let mut current = client_size.borrow_mut();
                    if *current != (overall_cols, overall_rows) {
                        *current = (overall_cols, overall_rows);
                        let _ = control_tx
                            .send(format!("refresh-client -C {overall_cols},{overall_rows}\n").into_bytes());
                    }
                }
                if is_active {
                    window.handle_input(
                        &focus,
                        ElementInputHandler::new(bounds, entity.clone()),
                        cx,
                    );
                }
            },
        );

        let border_color = if is_active {
            rgb(theme.mark_prompt.to_hex())
        } else {
            rgb(theme.tab_bar_background.to_hex())
        };

        div()
            .id(("pane", pane_id))
            .relative()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .border_1()
            .border_color(border_color)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    this.on_pane_mouse_down(pane_id, event, window, cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    this.on_pane_mouse_down(pane_id, event, window, cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Middle,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    this.on_pane_mouse_down(pane_id, event, window, cx);
                }),
            )
            .on_mouse_move(cx.listener(move |this, event: &MouseMoveEvent, window, cx| {
                this.on_pane_mouse_move(pane_id, event, window, cx);
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseUpEvent, window, cx| {
                    this.on_pane_mouse_up(pane_id, event, window, cx);
                }),
            )
            .on_mouse_up(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseUpEvent, window, cx| {
                    this.on_pane_mouse_up(pane_id, event, window, cx);
                }),
            )
            .on_mouse_up(
                MouseButton::Middle,
                cx.listener(move |this, event: &MouseUpEvent, window, cx| {
                    this.on_pane_mouse_up(pane_id, event, window, cx);
                }),
            )
            .on_scroll(cx.listener(move |this, event: &ScrollEvent, window, cx| {
                this.on_pane_scroll(pane_id, event, window, cx);
            }))
            .child(canvas.size_full())
            .into_any_element()
    }
}

fn settings_button(
    id: (&'static str, usize),
    label: &str,
    bg: gpui::Rgba,
    hover_bg: gpui::Rgba,
    text_color: gpui::Rgba,
    handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .px_2()
        .py_1()
        .rounded_sm()
        .bg(bg)
        .text_sm()
        .text_color(text_color)
        .cursor_pointer()
        .hover(move |style| style.bg(hover_bg))
        .on_click(handler)
        .child(label.to_string())
}

fn build_font_choices(available: &[String], current: Option<&str>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let preferred = [
        "Menlo",
        "SF Mono",
        "Monaco",
        "FiraCode Nerd Font Mono",
        "FiraCode Nerd Font",
        "JetBrainsMono Nerd Font Mono",
        "JetBrainsMono Nerd Font",
        "MesloLGS NF",
        "Hack Nerd Font Mono",
        "Hack Nerd Font",
        "Cascadia Code",
        "Source Code Pro",
    ];
    for name in preferred {
        if available.iter().any(|f| f == name) && !out.iter().any(|f| f == name) {
            out.push(name.to_string());
        }
    }
    let mut nerd: Vec<String> = available
        .iter()
        .filter(|f| f.to_lowercase().contains("nerd font"))
        .cloned()
        .collect();
    nerd.sort();
    for name in nerd {
        if !out.contains(&name) {
            out.push(name);
        }
    }
    if let Some(current) = current {
        if !out.iter().any(|f| f == current) {
            out.insert(0, current.to_string());
        }
    }
    if out.is_empty() {
        out.push("Menlo".into());
    }
    out
}

fn build_theme_choices(current: Option<&str>) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = vec![(
        "iterm2-dark".to_string(),
        "iterm2-dark".to_string(),
    )];
    let mut dirs = vec![Config::config_dir()];
    if let Some(home) = std::env::var_os("HOME") {
        dirs.push(
            PathBuf::from(home).join("Library/Application Support/iTerm2/ColorPresets"),
        );
    }
    for dir in dirs {
        if let Ok(entries) = std::fs::read_dir(&dir) {
            let mut files: Vec<PathBuf> = entries
                .filter_map(|entry| entry.ok().map(|e| e.path()))
                .filter(|path| {
                    path.extension()
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("itermcolors"))
                })
                .collect();
            files.sort();
            for file in files {
                let display = file
                    .file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "theme".into());
                let spec = file.to_string_lossy().into_owned();
                if !out.iter().any(|(_, s)| s == &spec) {
                    out.push((display, spec));
                }
            }
        }
    }
    if let Some(current) = current {
        if !out.iter().any(|(_, spec)| spec == current) {
            out.push((current.to_string(), current.to_string()));
        }
    }
    out
}

fn build_hotkey_choices(current: Option<&str>) -> Vec<Option<String>> {
    let mut out: Vec<Option<String>> = vec![
        None,
        Some("alt+space".into()),
        Some("cmd+alt+g".into()),
        Some("ctrl+space".into()),
        Some("cmd+shift+space".into()),
    ];
    if let Some(current) = current {
        if !out.iter().any(|choice| choice.as_deref() == Some(current)) {
            out.push(Some(current.to_string()));
        }
    }
    out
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
            .map(|t| t.active_session().read(cx).display_title())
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
        let window_bounds = window.bounds();
        let context_menu = self.render_context_menu(window_bounds, cx);
        let settings = self.render_settings(cx);

        div()
            .id("gpterm-root")
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .text_color(rgb(theme.foreground.to_hex()))
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key_down))
            .on_key_up(cx.listener(Self::on_key_up))
            .on_mouse_move(cx.listener(Self::on_root_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_root_mouse_up))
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
            .on_action(cx.listener(Self::act_close_pane))
            .on_action(cx.listener(Self::act_split_right))
            .on_action(cx.listener(Self::act_split_down))
            .on_action(cx.listener(Self::act_prev_pane))
            .on_action(cx.listener(Self::act_next_pane))
            .on_action(cx.listener(Self::act_open_settings))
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
            .children(context_menu)
            .children(settings)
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
            if let Some(session) = self.active_session(cx) {
                session.update(cx, |s, cx| {
                    s.paste(&text);
                    cx.notify();
                });
            }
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
        let metrics = active_pane.map(|id| self.pane_metrics_of(id)).unwrap_or(CellMetrics {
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

#[cfg(test)]
mod tests {
    use super::{AppView, CliOptions, SplitDir};
    use crate::config::Config;
    use crate::term::Progress;
    use crate::theme::Rgb;
    use rio_vt::event::ProgressState;
    use gpui::{
        AppContext, Entity, EntityInputHandler, Modifiers, MouseButton, TestAppContext,
        VisualTestContext, WindowOptions, point, px,
    };
    use rio_vt::crosswords::square::Wide;
    use std::time::Duration;

    /// Many tests spawn real PTYs; serialize them so parallel test threads
    /// don't hit transient process/fd limits.
    static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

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
            let Some(tab) = view.tabs.first() else {
                return String::new();
            };
            let session = tab.active_session().read(cx);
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

    fn pane_screen_text(view: &Entity<AppView>, pane_id: usize, cx: &mut TestAppContext) -> String {
        view.read_with(cx, |view, cx| {
            let Some(session) = view.tabs.first().and_then(|tab| tab.session(pane_id)) else {
                return String::new();
            };
            let session = session.read(cx);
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

    fn wait_for_pane(
        view: &Entity<AppView>,
        pane_id: usize,
        cx: &mut TestAppContext,
        needle: &str,
    ) -> String {
        let mut text = String::new();
        for _ in 0..300 {
            text = pane_screen_text(view, pane_id, cx);
            if text.contains(needle) {
                return text;
            }
            std::thread::sleep(Duration::from_millis(20));
            cx.run_until_parked();
        }
        text
    }

    fn wait_for(view: &Entity<AppView>, cx: &mut TestAppContext, needle: &str) -> String {
        let mut text = String::new();
        for _ in 0..300 {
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
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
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
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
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
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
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
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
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
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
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
            let session = view.read(cx).tabs[0].active_session();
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
                let session = view.tabs[0].active_session().read(cx);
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
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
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
            let session = view.read(cx).tabs[0].active_session();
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
    async fn split_panes_shortcuts_and_typing(cx: &mut TestAppContext) {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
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
        std::thread::sleep(Duration::from_millis(100));
        vcx.run_until_parked();

        let state = |view: &Entity<AppView>, cx: &mut TestAppContext| -> (usize, usize, usize) {
            view.read_with(cx, |view, _| {
                let tab = &view.tabs[view.active];
                (view.tabs.len(), tab.panes.len(), tab.active_pane)
            })
        };
        let (_, _, p0) = state(&view, &mut vcx);

        // Cmd+D: split side by side; the new pane becomes active.
        vcx.simulate_keystrokes("cmd-d");
        let (tabs, panes, p1) = state(&view, &mut vcx);
        assert_eq!((tabs, panes), (1, 2));
        assert_ne!(p1, p0);

        // Typing goes to the new pane only.
        vcx.simulate_keystrokes("r i g h t");
        let text1 = wait_for_pane(&view, p1, &mut vcx, "right");
        assert!(text1.contains("right"), "new pane screen:\n{text1}");
        let text0 = pane_screen_text(&view, p0, &mut vcx);
        assert!(!text0.contains("right"), "other pane got input:\n{text0}");

        // Cmd+Shift+D: split the active pane horizontally (stacked).
        vcx.simulate_keystrokes("cmd-shift-d");
        let (tabs, panes, p2) = state(&view, &mut vcx);
        assert_eq!((tabs, panes), (1, 3));
        assert_ne!(p2, p1);
        assert_ne!(p2, p0);
        vcx.simulate_keystrokes("d o w n");
        let text2 = wait_for_pane(&view, p2, &mut vcx, "down");
        assert!(text2.contains("down"), "third pane screen:\n{text2}");

        // Cmd+Option+Left moves focus to the left pane (p0).
        vcx.simulate_keystrokes("cmd-alt-left");
        let (_, _, active) = state(&view, &mut vcx);
        assert_eq!(active, p0, "focus should move left to the first pane");
        vcx.simulate_keystrokes("l e f t");
        let text0 = wait_for_pane(&view, p0, &mut vcx, "left");
        assert!(text0.contains("left"), "first pane screen:\n{text0}");

        // Cmd+Option+Right moves focus to a pane on the right.
        vcx.simulate_keystrokes("cmd-alt-right");
        let (_, _, active) = state(&view, &mut vcx);
        assert_ne!(active, p0, "focus should move right");

        // Cmd+] cycles to another pane.
        let before = active;
        vcx.simulate_keystrokes("cmd-]");
        let (_, _, after) = state(&view, &mut vcx);
        assert_ne!(after, before);

        // Cmd+W closes the active pane; the remaining panes stay.
        vcx.simulate_keystrokes("cmd-w");
        let (tabs, panes, active) = state(&view, &mut vcx);
        assert_eq!((tabs, panes), (1, 2));
        assert_ne!(active, after);
        vcx.simulate_keystrokes("cmd-w");
        let (tabs, panes, _) = state(&view, &mut vcx);
        assert_eq!((tabs, panes), (1, 1));
        // Closing the last pane closes the tab/window.
        vcx.simulate_keystrokes("cmd-w");
        let tabs = view.read_with(&vcx, |view, _| view.tabs.len());
        assert_eq!(tabs, 0);
    }

    #[gpui::test]
    async fn exiting_pane_is_removed_from_split(cx: &mut TestAppContext) {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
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
        std::thread::sleep(Duration::from_millis(100));
        vcx.run_until_parked();

        let p0 = view.read_with(&vcx, |view, _| view.tabs[0].active_pane);
        vcx.simulate_keystrokes("cmd-d");
        let (panes, p1) = view.read_with(&vcx, |view, _| {
            (view.tabs[0].panes.len(), view.tabs[0].active_pane)
        });
        assert_eq!(panes, 2);
        assert_ne!(p1, p0);

        // Ctrl+D makes cat exit; its pane disappears and focus returns to p0.
        vcx.simulate_keystrokes("ctrl-d");
        let mut settled = false;
        for _ in 0..100 {
            std::thread::sleep(Duration::from_millis(20));
            vcx.run_until_parked();
            let (tabs, panes, active) = view.read_with(&vcx, |view, _| {
                let tab = &view.tabs[view.active];
                (view.tabs.len(), tab.panes.len(), tab.active_pane)
            });
            if tabs == 1 && panes == 1 && active == p0 {
                settled = true;
                break;
            }
        }
        assert!(settled, "exited pane was not removed from the split");
    }

    #[gpui::test]
    async fn drag_selection_copies_on_select(cx: &mut TestAppContext) {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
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
        std::thread::sleep(Duration::from_millis(100));
        vcx.run_until_parked();

        let p0 = view.read_with(&vcx, |view, _| view.tabs[0].active_pane);
        vcx.update(|_, cx| {
            let session = view.read(cx).tabs[0].active_session();
            session.update(cx, |session, cx| {
                session.feed(b"hello world\r\n", cx);
                cx.notify();
            });
        });
        vcx.run_until_parked();

        let bounds = view.read_with(&vcx, |view, _| view.pane_bounds(p0));
        let metrics = view.read_with(&vcx, |view, _| view.pane_metrics_of(p0));
        assert!(bounds.size.width > px(0.0), "pane bounds not laid out: {bounds:?}");
        let cell_pos = |col: usize, row: usize| {
            bounds.origin
                + gpui::point(
                    px((col as f32 + 0.5) * f32::from(metrics.width)),
                    px((row as f32 + 0.5) * f32::from(metrics.height)),
                )
        };
        // Drag from column 1 to column 5 on the first line ("hello").
        vcx.simulate_mouse_down(cell_pos(1, 0), MouseButton::Left, gpui::Modifiers::default());
        vcx.simulate_mouse_move(cell_pos(5, 0), Some(MouseButton::Left), gpui::Modifiers::default());
        vcx.simulate_mouse_up(cell_pos(5, 0), MouseButton::Left, gpui::Modifiers::default());

        let copied = vcx.update(|_, cx| {
            cx.read_from_clipboard().and_then(|item| item.text())
        });
        let copied = copied.expect("selection should be copied on mouse up");
        assert!(
            copied.contains("ello") || copied.contains("hello"),
            "unexpected clipboard content: {copied:?}"
        );
    }

    #[gpui::test]
    async fn right_click_opens_context_menu(cx: &mut TestAppContext) {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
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
        std::thread::sleep(Duration::from_millis(100));
        vcx.run_until_parked();

        let p0 = view.read_with(&vcx, |view, _| view.tabs[0].active_pane);
        let bounds = view.read_with(&vcx, |view, _| view.pane_bounds(p0));
        let pos = bounds.origin + gpui::point(px(30.0), px(20.0));
        vcx.simulate_mouse_down(pos, MouseButton::Right, gpui::Modifiers::default());
        assert!(view.read_with(&vcx, |view, _| view.context_menu.is_some()));
        // Escape dismisses the menu.
        vcx.simulate_keystrokes("escape");
        assert!(view.read_with(&vcx, |view, _| view.context_menu.is_none()));
        // Right-click again and dismiss by clicking the backdrop.
        vcx.simulate_mouse_down(pos, MouseButton::Right, gpui::Modifiers::default());
        assert!(view.read_with(&vcx, |view, _| view.context_menu.is_some()));
        vcx.simulate_mouse_down(
            bounds.origin + gpui::point(px(5.0), px(5.0)),
            MouseButton::Left,
            gpui::Modifiers::default(),
        );
        assert!(view.read_with(&vcx, |view, _| view.context_menu.is_none()));
    }

    #[gpui::test]
    async fn cursor_blinks_when_idle_and_resets_on_input(cx: &mut TestAppContext) {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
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

        let blink_state = |view: &Entity<AppView>, cx: &mut TestAppContext| {
            view.read_with(cx, |view, cx| {
                let s = view.tabs[0].active_session();
                let s = s.read(cx);
                (s.cursor_blink, s.blink_on)
            })
        };
        assert_eq!(blink_state(&view, &mut vcx), (true, true));
        // Advance the test clock past the 530ms blink interval.
        vcx.executor().advance_clock(Duration::from_millis(600));
        vcx.run_until_parked();
        assert!(!blink_state(&view, &mut vcx).1, "cursor should blink off after idle");
        // Typing resets the blink phase so the cursor is solid again.
        vcx.simulate_keystrokes("a");
        assert!(blink_state(&view, &mut vcx).1);
    }

    #[gpui::test]
    async fn copy_to_clipboard_and_annotations(cx: &mut TestAppContext) {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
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
        std::thread::sleep(Duration::from_millis(100));
        vcx.run_until_parked();

        // CopyToClipboard ... EndCopy: text goes to the clipboard, not the screen.
        vcx.update(|_, cx| {
            let session = view.read(cx).tabs[0].active_session();
            session.update(cx, |session, cx| {
                session.feed(
                    b"\x1b]1337;CopyToClipboard=\x07secret text\r\nline2\x1b]1337;EndCopy\x07visible\r\n",
                    cx,
                );
                cx.notify();
            });
        });
        vcx.run_until_parked();
        let copied = vcx
            .update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()))
            .expect("clipboard should be set");
        assert_eq!(copied, "secret text\nline2");
        let text = screen_text(&view, &mut vcx);
        assert!(text.contains("visible"), "screen was:\n{text}");
        assert!(!text.contains("secret text"), "captured text leaked to screen:\n{text}");

        // Annotations: AddAnnotation opens a popup, AddHiddenAnnotation does not.
        vcx.update(|_, cx| {
            let session = view.read(cx).tabs[0].active_session();
            session.update(cx, |session, cx| {
                session.feed(
                    b"\x1b]1337;AddAnnotation=visible note | 6 | 0 | 1\x07\x1b]1337;AddHiddenAnnotation=hidden note\x07",
                    cx,
                );
                cx.notify();
            });
        });
        vcx.run_until_parked();
        let (annotations, open) = view.read_with(&vcx, |view, cx| {
            let session = view.tabs[0].active_session();
            let session = session.read(cx);
            (
                session
                    .annotations
                    .iter()
                    .map(|a| (a.message.clone(), a.length, a.hidden))
                    .collect::<Vec<_>>(),
                session.open_annotation,
            )
        });
        assert_eq!(annotations.len(), 2);
        assert_eq!(annotations[0], ("visible note".to_string(), 6, false));
        assert_eq!(annotations[1].0, "hidden note");
        assert!(annotations[1].1 >= 1);
        assert!(annotations[1].2);
        assert_eq!(open, Some(0), "AddAnnotation should open its popup");

        // Escape closes the annotation popup.
        vcx.simulate_keystrokes("escape");
        let open = view.read_with(&vcx, |view, cx| {
            view.tabs[0].active_session().read(cx).open_annotation
        });
        assert_eq!(open, None);
    }

    #[gpui::test]
    async fn scrollbar_drag_scrolls_history(cx: &mut TestAppContext) {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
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
        std::thread::sleep(Duration::from_millis(100));
        vcx.run_until_parked();

        let p0 = view.read_with(&vcx, |view, _| view.tabs[0].active_pane);
        vcx.update(|_, cx| {
            let session = view.read(cx).tabs[0].active_session();
            session.update(cx, |session, cx| {
                for i in 0..120 {
                    session.feed(format!("history line {i}\r\n").as_bytes(), cx);
                }
                cx.notify();
            });
        });
        vcx.run_until_parked();

        let (history, bounds, metrics) = view.read_with(&vcx, |view, cx| {
            let session = view.tabs[0].active_session();
            let session = session.read(cx);
            (session.term.history_size(), view.pane_bounds(p0), view.pane_metrics_of(p0))
        });
        assert!(history > 20, "expected scrollback history, got {history}");
        let _ = metrics;

        // Press near the top of the scrollbar track: jumps to the top.
        let top_pos = bounds.origin
            + gpui::point(bounds.size.width - px(4.0), px(2.0));
        vcx.simulate_mouse_down(top_pos, MouseButton::Left, Modifiers::default());
        let offset_top = view.read_with(&vcx, |view, cx| {
            view.tabs[0].active_session().read(cx).term.display_offset()
        });
        assert!(
            offset_top + 2 >= history,
            "clicking the top of the scrollbar should show the top of history (offset {offset_top}, history {history})"
        );
        assert!(view.read_with(&vcx, |view, _| view.scrollbar_drag == Some(p0)));

        // Drag to the bottom: returns to the live screen.
        let bottom_pos = bounds.origin
            + gpui::point(bounds.size.width - px(4.0), bounds.size.height - px(2.0));
        vcx.simulate_mouse_move(bottom_pos, Some(MouseButton::Left), Modifiers::default());
        let offset_bottom = view.read_with(&vcx, |view, cx| {
            view.tabs[0].active_session().read(cx).term.display_offset()
        });
        assert!(
            offset_bottom <= 1,
            "dragging to the bottom should show the live screen (offset {offset_bottom})"
        );

        vcx.simulate_mouse_up(bottom_pos, MouseButton::Left, Modifiers::default());
        assert!(view.read_with(&vcx, |view, _| view.scrollbar_drag.is_none()));
    }

    #[gpui::test]
    async fn divider_drag_resizes_split_panes(cx: &mut TestAppContext) {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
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
        std::thread::sleep(Duration::from_millis(100));
        vcx.run_until_parked();

        // Split side by side and drag the divider 120px to the right.
        vcx.simulate_keystrokes("cmd-d");
        // A no-op mouse move forces the window to redraw so pane bounds
        // reflect the new layout.
        vcx.simulate_mouse_move(point(px(1.0), px(1.0)), None, Modifiers::default());
        let (split_id, p0, p1) = view.read_with(&vcx, |view, _| {
            let tab = &view.tabs[0];
            let (id, dir, _) = tab.root.first_split().expect("split exists");
            assert_eq!(dir, SplitDir::Row);
            let ids = tab.leaf_ids();
            (id, ids[0], ids[1])
        });
        let (b0, b1) = view.read_with(&vcx, |view, _| (view.pane_bounds(p0), view.pane_bounds(p1)));
        assert!(b0.size.width > px(0.0) && b1.size.width > px(0.0));
        let mid_x = px((f32::from(b0.right()) + f32::from(b1.left())) / 2.0);
        let mid_y = px(f32::from(b0.origin.y) + f32::from(b0.size.height) / 2.0);
        let start = point(mid_x, mid_y);

        vcx.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
        assert!(
            view.read_with(&vcx, |view, _| view.divider_drag.is_some()),
            "mouse down on the divider should start a drag"
        );
        let end = point(mid_x + px(120.0), mid_y);
        vcx.simulate_mouse_move(end, Some(MouseButton::Left), Modifiers::default());
        let ratio = view.read_with(&vcx, |view, _| {
            view.tabs[0].root.split_ratio(split_id).unwrap()
        });
        assert!(
            ratio > 0.55,
            "ratio should increase after dragging right (got {ratio}, panes {:?} / {:?})",
            b0.size,
            b1.size
        );

        vcx.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
        assert!(view.read_with(&vcx, |view, _| view.divider_drag.is_none()));
        let (b0b, b1b) = view.read_with(&vcx, |view, _| (view.pane_bounds(p0), view.pane_bounds(p1)));
        assert!(
            b0b.size.width > b0.size.width && b1b.size.width < b1.size.width,
            "panes should resize after the drag"
        );
    }

    #[gpui::test]
    async fn osc1337_setcolors_reports_and_progress(cx: &mut TestAppContext) {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        cx.executor().allow_parking();
        cx.update(|cx| crate::app::bind_keys(cx));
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

        vcx.update(|_, cx| {
            let session = view.read(cx).tabs[0].active_session();
            session.update(cx, |session, cx| {
                session.feed(
                    b"\x1b]1337;SetColors=fg=ff0000,bg=001122,black=102030,curbg=i:3,tab=336699\x07",
                    cx,
                );
                session.feed(b"\x1b]9;4;1;42\x07", cx);
                cx.notify();
            });
        });
        vcx.run_until_parked();
        let (overrides, tab_color, progress) = view.read_with(&vcx, |view, cx| {
            let session = view.tabs[0].active_session();
            let session = session.read(cx);
            (
                session.color_overrides.clone(),
                session.tab_color,
                session.progress,
            )
        });
        assert_eq!(overrides.get("fg"), Some(&Rgb::new(255, 0, 0)));
        assert_eq!(overrides.get("bg"), Some(&Rgb::new(0, 17, 34)));
        assert_eq!(overrides.get("black"), Some(&Rgb::new(0x10, 0x20, 0x30)));
        assert_eq!(overrides.get("curbg"), Some(&Rgb::new(0xc7, 0xc4, 0x00)));
        assert_eq!(tab_color, Some(Rgb::new(0x33, 0x66, 0x99)));
        assert_eq!(
            progress,
            Some(Progress { state: ProgressState::Set, percent: Some(42) })
        );

        // Reset tab color and clear progress.
        vcx.update(|_, cx| {
            let session = view.read(cx).tabs[0].active_session();
            session.update(cx, |session, cx| {
                session.feed(b"\x1b]1337;SetColors=tab=default\x07", cx);
                session.feed(b"\x1b]9;4;0\x07", cx);
                cx.notify();
            });
        });
        vcx.run_until_parked();
        let (tab_color, progress) = view.read_with(&vcx, |view, cx| {
            let session = view.tabs[0].active_session();
            let session = session.read(cx);
            (session.tab_color, session.progress)
        });
        assert_eq!(tab_color, None);
        assert_eq!(progress, None);

        // ReportCellSize / ReportVariable replies reach the PTY (cat -v shows them).
        vcx.update(|_, cx| {
            let session = view.read(cx).tabs[0].active_session();
            session.update(cx, |session, cx| {
                session.feed(b"\x1b]1337;ReportCellSize\x07", cx);
                session.feed(b"\x1b]1337;ReportVariable=c2Vzc2lvbi5jb2x1bW5z\x07", cx);
                session.feed(b"\x1b]1337;StealFocus\x07", cx);
            });
        });
        let text = wait_for(&view, &mut vcx, "ReportVariable=");
        assert!(text.contains("ReportCellSize="), "screen was:\n{text}");
        assert!(text.contains("ReportVariable="), "screen was:\n{text}");
    }

    #[gpui::test]
    async fn profiles_apply_per_tab_and_split(cx: &mut TestAppContext) {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        cx.executor().allow_parking();
        cx.update(|cx| crate::app::bind_keys(cx));
        let config: Config = toml::from_str(
            r#"
            font_size = 13.0
            [profiles.big]
            font_size = 22.0
            scrollback = 1234
            option_as_meta = false
            "#,
        )
        .unwrap();
        let mut cli = test_cli();
        cli.profile = Some("big".into());
        let window = cx
            .update(|cx| {
                cx.open_window(WindowOptions::default(), |window, cx| {
                    let view = cx.new(|cx| AppView::new_with_config(cli, config, window, cx));
                    view.update(cx, |view, cx| view.start(window, cx));
                    view
                })
            })
            .await
            .unwrap();
        let handle: gpui::AnyWindowHandle = window.into();
        let mut vcx = VisualTestContext::from_window(handle, cx);
        let view = window.root(&mut vcx).unwrap();
        std::thread::sleep(Duration::from_millis(100));
        vcx.run_until_parked();
        // Force a draw so pane metrics are computed.
        vcx.simulate_mouse_move(point(px(1.0), px(1.0)), None, Modifiers::default());

        // The first tab uses the requested profile.
        let (name, size, meta) = view.read_with(&vcx, |view, _| {
            let p = view.tabs[0].active_profile();
            let pane = view.tabs[0].active_pane;
            (p.name.clone(), p.font_size, view.pane_metrics_of(pane))
        });
        assert_eq!(name, "big");
        assert_eq!(size, 22.0);
        assert!(f32::from(meta.height) > 20.0, "big profile should have larger cells: {meta:?}");

        // Typing works with the profile's font.
        vcx.simulate_keystrokes("x");
        let text = wait_for(&view, &mut vcx, "x");
        assert!(text.contains("x"), "screen was:\n{text}");

        // New tab with the default profile has smaller cells.
        vcx.update_window(handle, |_, window, cx| {
            view.update(cx, |view, cx| view.new_tab_with_profile("default", window, cx));
        })
        .unwrap();
        vcx.run_until_parked();
        vcx.simulate_mouse_move(point(px(1.0), px(1.0)), None, Modifiers::default());
        let (name, size, meta) = view.read_with(&vcx, |view, _| {
            let tab = &view.tabs[view.active];
            let p = tab.active_profile();
            (p.name.clone(), p.font_size, view.pane_metrics_of(tab.active_pane))
        });
        assert_eq!(name, "default");
        assert_eq!(size, 13.0);
        assert!(f32::from(meta.height) < 20.0, "default profile should have smaller cells: {meta:?}");

        // Splitting inherits the active pane's profile.
        vcx.simulate_keystrokes("cmd-d");
        let (name, panes) = view.read_with(&vcx, |view, _| {
            let tab = &view.tabs[view.active];
            (tab.active_profile().name.clone(), tab.panes.len())
        });
        assert_eq!(panes, 2);
        assert_eq!(name, "default");

        // Switching to the "big" tab and splitting keeps the "big" profile.
        vcx.simulate_keystrokes("cmd-1");
        vcx.simulate_keystrokes("cmd-d");
        let (name, size, panes) = view.read_with(&vcx, |view, _| {
            let tab = &view.tabs[view.active];
            let p = tab.active_profile();
            (p.name.clone(), p.font_size, tab.panes.len())
        });
        assert_eq!(panes, 2);
        assert_eq!(name, "big");
        assert_eq!(size, 22.0);

        // Cmd+= bumps the active pane's profile font size.
        vcx.simulate_keystrokes("cmd-=");
        let size = view.read_with(&vcx, |view, _| {
            view.tabs[view.active].active_profile().font_size
        });
        assert_eq!(size, 23.0);
    }

    struct TmuxServerGuard(String);
    impl Drop for TmuxServerGuard {
        fn drop(&mut self) {
            let _ = std::process::Command::new("tmux")
                .args(["-L", &self.0, "kill-server"])
                .output();
        }
    }

    #[gpui::test]
    async fn tmux_control_mode_mirrors_windows_and_panes(cx: &mut TestAppContext) {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        cx.executor().allow_parking();
        cx.update(|cx| crate::app::bind_keys(cx));
        let server = format!("gpterm_it_{}", std::process::id());
        let _server_guard = TmuxServerGuard(server.clone());
        let _ = std::process::Command::new("tmux")
            .args(["-L", &server, "kill-server"])
            .output();
        let cli = CliOptions {
            command: Some(vec![
                "tmux".into(),
                "-L".into(),
                server.clone(),
                "-CC".into(),
                "new".into(),
                "-s".into(),
                "itest".into(),
                "-x".into(),
                "80".into(),
                "-y".into(),
                "24".into(),
                "/bin/sh".into(),
                "-c".into(),
                "echo TMUX_READY; cat".into(),
            ]),
            font_family: Some("Menlo".into()),
            ..Default::default()
        };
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

        let mut tmux_ready = false;
        for _ in 0..300 {
            std::thread::sleep(Duration::from_millis(20));
            vcx.run_until_parked();
            if view.read_with(&vcx, |view, _| {
                view.tmux.is_some() && !view.tabs.is_empty()
            }) {
                tmux_ready = true;
                break;
            }
        }
        assert!(tmux_ready, "tmux control mode did not start");
        let text = wait_for(&view, &mut vcx, "TMUX_READY");
        assert!(text.contains("TMUX_READY"), "tmux pane output missing:\n{text}");

        // Typing is forwarded to the tmux pane with send-keys.
        vcx.simulate_keystrokes("h e l l o");
        let text = wait_for(&view, &mut vcx, "hello");
        assert!(text.contains("hello"), "typed input did not reach tmux pane:\n{text}");

        // Cmd+D asks tmux to split the window; the layout is mirrored.
        vcx.simulate_keystrokes("cmd-d");
        let mut split = false;
        for _ in 0..300 {
            std::thread::sleep(Duration::from_millis(20));
            vcx.run_until_parked();
            if view.read_with(&vcx, |view, _| {
                view.tabs.first().is_some_and(|tab| tab.panes.len() == 2)
            }) {
                split = true;
                break;
            }
        }
        assert!(split, "tmux split was not mirrored as a native split");

        // Cmd+T asks tmux for a new window; it appears as a new native tab.
        vcx.simulate_keystrokes("cmd-t");
        let mut new_tab = false;
        for _ in 0..300 {
            std::thread::sleep(Duration::from_millis(20));
            vcx.run_until_parked();
            if view.read_with(&vcx, |view, _| view.tabs.len() == 2) {
                new_tab = true;
                break;
            }
        }
        assert!(new_tab, "tmux new-window was not mirrored as a native tab");

        // Cmd+W closes the active pane (or window when it is the last pane).
        vcx.simulate_keystrokes("cmd-w");
        let mut closed = false;
        for _ in 0..300 {
            std::thread::sleep(Duration::from_millis(20));
            vcx.run_until_parked();
            if view.read_with(&vcx, |view, _| view.tabs.len() == 1) {
                closed = true;
                break;
            }
        }
        assert!(closed, "killing the tmux window did not close the native tab");
    }

    #[gpui::test]
    async fn settings_overlay_changes_config_and_applies(cx: &mut TestAppContext) {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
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
        let handle: gpui::AnyWindowHandle = window.into();
        let mut vcx = VisualTestContext::from_window(handle, cx);
        let view = window.root(&mut vcx).unwrap();
        std::thread::sleep(Duration::from_millis(100));
        vcx.run_until_parked();

        // Open the settings overlay via the Cmd+, shortcut.
        vcx.simulate_keystrokes("cmd-,");
        vcx.simulate_mouse_move(point(px(1.0), px(1.0)), None, Modifiers::default());
        assert!(view.read_with(&vcx, |view, _| view.settings_open));

        // Font size stepper updates the config and the active pane profile.
        vcx.update_window(handle, |_, window, cx| {
            view.update(cx, |view, cx| view.step_font_size(2.0, window, cx));
        })
        .unwrap();
        vcx.run_until_parked();
        let (size, pane_size) = view.read_with(&vcx, |view, _| {
            (view.config.font_size, view.tabs[0].active_profile().font_size)
        });
        assert_eq!(size, 15.0);
        assert_eq!(pane_size, 15.0);

        // Toggles propagate to the config and the pane profile/session.
        vcx.update_window(handle, |_, window, cx| {
            view.update(cx, |view, cx| {
                view.toggle_copy_on_select(window, cx);
                view.toggle_cursor_blink(window, cx);
            });
        })
        .unwrap();
        assert!(!view.read_with(&vcx, |view, _| view.config.copy_on_select));
        assert!(!view.read_with(&vcx, |view, _| view.tabs[0].active_profile().copy_on_select));
        let blink = view.read_with(&vcx, |view, cx| {
            view.tabs[0].active_session().read(cx).cursor_blink
        });
        assert!(!blink);

        // Background opacity and blur settings.
        vcx.update_window(handle, |_, window, cx| {
            view.update(cx, |view, cx| {
                view.step_background_opacity(-0.2, window, cx);
                view.toggle_background_blur(window, cx);
            });
        })
        .unwrap();
        let (opacity, blur) = view.read_with(&vcx, |view, _| {
            (view.config.background_opacity, view.config.background_blur)
        });
        assert!((opacity - 0.8).abs() < 0.001, "opacity {opacity}");
        assert!(blur);

        // Hotkey cycles through the preset list.
        vcx.update_window(handle, |_, window, cx| {
            view.update(cx, |view, cx| view.cycle_hotkey(1, window, cx));
        })
        .unwrap();
        assert_eq!(
            view.read_with(&vcx, |view, _| view.config.hotkey.clone()),
            Some("alt+space".to_string())
        );

        // Font cycles to another installed choice.
        vcx.update_window(handle, |_, window, cx| {
            view.update(cx, |view, cx| view.cycle_font(1, window, cx));
        })
        .unwrap();
        assert!(view.read_with(&vcx, |view, _| view.config.font_family.is_some()));

        // Escape closes the overlay.
        vcx.simulate_keystrokes("escape");
        assert!(!view.read_with(&vcx, |view, _| view.settings_open));

        // Cmd+, reopens it.
        vcx.simulate_keystrokes("cmd-,");
        assert!(view.read_with(&vcx, |view, _| view.settings_open));
        vcx.simulate_keystrokes("escape");
        assert!(!view.read_with(&vcx, |view, _| view.settings_open));
    }

    #[gpui::test]
    async fn paste_uses_bracketed_paste_when_enabled(cx: &mut TestAppContext) {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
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
            let session = view.read(cx).tabs[0].active_session();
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
