//! Command Palette (`Cmd+Shift+P`) overlay for fast keyboard-driven actions,
//! tab switching, profile launching, theme selection, and setting toggles.

use gpui::prelude::*;
use gpui::*;

use crate::OpenCommandPalette;
use super::layout::SplitDir;
use super::AppView;

#[derive(Default)]
pub(super) struct PaletteUi {
    pub(super) query: String,
    pub(super) selected: usize,
}

#[derive(Clone)]
pub(super) enum PaletteAction {
    NewWindow,
    NewTab,
    SplitRight,
    SplitDown,
    ToggleZoom,
    ZoomWindow,
    ToggleFullScreen,
    ToggleSidebar,
    CopyLastOutput,
    ClosePane,
    CloseTab,
    ClearBuffer,
    Find,
    OpenSettings,
    CheckForUpdates,
    ToggleBlur,
    ToggleCursorBlink,
    ToggleCopyOnSelect,
    ToggleRestoreSession,
    SelectTab(usize),
    NewTabProfile(String),
    SelectTheme(String),
}

#[derive(Clone)]
pub(super) struct PaletteItem {
    pub(super) label: String,
    pub(super) category: &'static str,
    pub(super) shortcut: &'static str,
    pub(super) action: PaletteAction,
}

impl AppView {
    pub(super) fn act_open_palette(
        &mut self,
        _: &OpenCommandPalette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.palette.is_some() {
            self.close_palette(window, cx);
        } else {
            self.open_palette(window, cx);
        }
    }

    pub(super) fn open_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.palette = Some(PaletteUi::default());
        self.settings_open = false;
        self.context_menu = None;
        self.search = None;
        self.clear_marked(window);
        window.notify_text_input_changed(&self.focus_handle);
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    pub(super) fn close_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.palette.take().is_some() {
            self.marked_range = None;
            self.marked_string.clear();
            window.notify_text_input_changed(&self.focus_handle);
            window.focus(&self.focus_handle, cx);
            cx.notify();
        }
    }

    pub(super) fn palette_items(&self, cx: &App) -> Vec<PaletteItem> {
        let mut items = vec![
            PaletteItem {
                label: "New Tab".into(),
                category: "Shell",
                shortcut: "⌘T",
                action: PaletteAction::NewTab,
            },
            PaletteItem {
                label: "New Window".into(),
                category: "Shell",
                shortcut: "⌘N",
                action: PaletteAction::NewWindow,
            },
            PaletteItem {
                label: "Split Vertically".into(),
                category: "Pane",
                shortcut: "⌘D",
                action: PaletteAction::SplitRight,
            },
            PaletteItem {
                label: "Split Horizontally".into(),
                category: "Pane",
                shortcut: "⇧⌘D",
                action: PaletteAction::SplitDown,
            },
            PaletteItem {
                label: "Toggle Pane Zoom".into(),
                category: "Pane",
                shortcut: "⇧⌘↩",
                action: PaletteAction::ToggleZoom,
            },
            PaletteItem {
                label: "Zoom / Fill Window".into(),
                category: "Window",
                shortcut: "",
                action: PaletteAction::ZoomWindow,
            },
            PaletteItem {
                label: "Toggle Full Screen".into(),
                category: "Window",
                shortcut: "⌃⌘F",
                action: PaletteAction::ToggleFullScreen,
            },
            PaletteItem {
                label: "Toggle Vertical Tab Sidebar".into(),
                category: "View",
                shortcut: "⇧⌘B",
                action: PaletteAction::ToggleSidebar,
            },
            PaletteItem {
                label: "Copy Last Command Output".into(),
                category: "Edit",
                shortcut: "⇧⌘C",
                action: PaletteAction::CopyLastOutput,
            },
            PaletteItem {
                label: "Close Pane".into(),
                category: "Pane",
                shortcut: "⌘W",
                action: PaletteAction::ClosePane,
            },
            PaletteItem {
                label: "Close Tab".into(),
                category: "Shell",
                shortcut: "⇧⌘W",
                action: PaletteAction::CloseTab,
            },
            PaletteItem {
                label: "Clear Buffer".into(),
                category: "Shell",
                shortcut: "⌘K",
                action: PaletteAction::ClearBuffer,
            },
            PaletteItem {
                label: "Find in Scrollback…".into(),
                category: "Edit",
                shortcut: "⌘F",
                action: PaletteAction::Find,
            },
            PaletteItem {
                label: "Open Settings…".into(),
                category: "App",
                shortcut: "⌘,",
                action: PaletteAction::OpenSettings,
            },
            PaletteItem {
                label: "Check for Updates…".into(),
                category: "App",
                shortcut: "",
                action: PaletteAction::CheckForUpdates,
            },
            PaletteItem {
                label: format!(
                    "Background Blur: {}",
                    if self.config.background_blur { "On → Off" } else { "Off → On" }
                ),
                category: "Toggle",
                shortcut: "",
                action: PaletteAction::ToggleBlur,
            },
            PaletteItem {
                label: format!(
                    "Cursor Blink: {}",
                    if self.config.cursor_blink { "On → Off" } else { "Off → On" }
                ),
                category: "Toggle",
                shortcut: "",
                action: PaletteAction::ToggleCursorBlink,
            },
            PaletteItem {
                label: format!(
                    "Copy on Select: {}",
                    if self.config.copy_on_select { "On → Off" } else { "Off → On" }
                ),
                category: "Toggle",
                shortcut: "",
                action: PaletteAction::ToggleCopyOnSelect,
            },
            PaletteItem {
                label: format!(
                    "Restore Session: {}",
                    if self.config.restore_session { "On → Off" } else { "Off → On" }
                ),
                category: "Toggle",
                shortcut: "",
                action: PaletteAction::ToggleRestoreSession,
            },
        ];

        // Dynamic open tabs.
        if self.tabs.len() > 1 {
            for (i, tab) in self.tabs.iter().enumerate() {
                let title = tab.active_session().read(cx).display_title();
                items.push(PaletteItem {
                    label: format!("Switch to Tab {}: {title}", i + 1),
                    category: "Tab",
                    shortcut: "",
                    action: PaletteAction::SelectTab(i),
                });
            }
        }

        // Dynamic profiles (KiriTerm & imported iTerm2).
        for profile in &self.profiles {
            items.push(PaletteItem {
                label: format!("New Tab with Profile: {}", profile.name),
                category: "Profile",
                shortcut: "",
                action: PaletteAction::NewTabProfile(profile.name.clone()),
            });
        }

        // Dynamic themes.
        for (display, spec) in &self.theme_choices {
            items.push(PaletteItem {
                label: format!("Theme: {display}"),
                category: "Theme",
                shortcut: "",
                action: PaletteAction::SelectTheme(spec.clone()),
            });
        }

        items
    }

    pub(super) fn filtered_palette_items(&self, cx: &App) -> Vec<PaletteItem> {
        let query = self
            .palette
            .as_ref()
            .map(|p| format!("{}{}", p.query, self.marked_string))
            .unwrap_or_default();
        let tokens: Vec<String> = query
            .split_whitespace()
            .map(|t| t.to_lowercase())
            .collect();
        let all = self.palette_items(cx);
        if tokens.is_empty() {
            return all;
        }
        all.into_iter()
            .filter(|item| {
                let hay = format!("{} {}", item.category, item.label).to_lowercase();
                tokens.iter().all(|tok| hay.contains(tok))
            })
            .collect()
    }

    pub(super) fn execute_palette_action(
        &mut self,
        action: PaletteAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_palette(window, cx);
        match action {
            PaletteAction::NewWindow => {
                let cwd = self.active_cwd(cx);
                crate::open_terminal_window(
                    super::CliOptions {
                        cwd,
                        ..Default::default()
                    },
                    cx,
                );
            }
            PaletteAction::NewTab => self.new_tab(window, cx),
            PaletteAction::SplitRight => self.split_active(SplitDir::Row, window, cx),
            PaletteAction::SplitDown => self.split_active(SplitDir::Column, window, cx),
            PaletteAction::ToggleZoom => self.toggle_zoom_pane(window, cx),
            PaletteAction::ZoomWindow => window.zoom_window(),
            PaletteAction::ToggleFullScreen => window.toggle_fullscreen(),
            PaletteAction::ToggleSidebar => self.toggle_sidebar(window, cx),
            PaletteAction::CopyLastOutput => self.copy_last_output(cx),
            PaletteAction::ClosePane => self.close_active_pane(window, cx),
            PaletteAction::CloseTab => self.close_tab(self.active, window, cx),
            PaletteAction::ClearBuffer => self.clear_buffer(cx),
            PaletteAction::Find => self.open_search(window, cx),
            PaletteAction::OpenSettings => {
                self.settings_open = true;
                window.focus(&self.focus_handle, cx);
                cx.notify();
            }
            PaletteAction::CheckForUpdates => {
                self.settings_open = true;
                self.start_update_check(true, cx);
                window.focus(&self.focus_handle, cx);
                cx.notify();
            }
            PaletteAction::ToggleBlur => self.toggle_background_blur(window, cx),
            PaletteAction::ToggleCursorBlink => self.toggle_cursor_blink(window, cx),
            PaletteAction::ToggleCopyOnSelect => self.toggle_copy_on_select(window, cx),
            PaletteAction::ToggleRestoreSession => self.toggle_restore_session(window, cx),
            PaletteAction::SelectTab(idx) => self.select_tab(idx, window, cx),
            PaletteAction::NewTabProfile(name) => self.new_tab_with_profile(&name, window, cx),
            PaletteAction::SelectTheme(spec) => {
                self.config.theme = Some(spec);
                self.apply_config_change(window, cx);
            }
        }
    }

    pub(super) fn handle_palette_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ks = &event.keystroke;
        let m = &ks.modifiers;
        let key = ks.key.as_str();
        cx.stop_propagation();

        if m.platform && m.shift && key == "p" {
            self.close_palette(window, cx);
            return;
        }

        let items = self.filtered_palette_items(cx);
        let count = items.len();

        match key {
            "escape" => {
                self.close_palette(window, cx);
                return;
            }
            "enter" | "return" => {
                if let Some(p) = &self.palette {
                    if let Some(item) = items.get(p.selected.min(count.saturating_sub(1))) {
                        self.execute_palette_action(item.action.clone(), window, cx);
                    }
                }
                return;
            }
            "down" | "tab" if !m.shift => {
                if count > 0 {
                    if let Some(p) = self.palette.as_mut() {
                        p.selected = (p.selected + 1) % count;
                    }
                    cx.notify();
                }
                return;
            }
            "n" if m.control => {
                if count > 0 {
                    if let Some(p) = self.palette.as_mut() {
                        p.selected = (p.selected + 1) % count;
                    }
                    cx.notify();
                }
                return;
            }
            "up" | "tab" => {
                if count > 0 {
                    if let Some(p) = self.palette.as_mut() {
                        p.selected = (p.selected + count - 1) % count;
                    }
                    cx.notify();
                }
                return;
            }
            "p" if m.control => {
                if count > 0 {
                    if let Some(p) = self.palette.as_mut() {
                        p.selected = (p.selected + count - 1) % count;
                    }
                    cx.notify();
                }
                return;
            }
            "backspace" => {
                if let Some(p) = self.palette.as_mut() {
                    if m.control || m.alt {
                        let trimmed = p.query.trim_end();
                        let cut = trimmed
                            .rfind(|c: char| c.is_whitespace())
                            .map(|i| i + 1)
                            .unwrap_or(0);
                        p.query.truncate(cut);
                    } else {
                        p.query.pop();
                    }
                    p.selected = 0;
                }
                cx.notify();
                return;
            }
            "u" if m.control => {
                if let Some(p) = self.palette.as_mut() {
                    p.query.clear();
                    p.selected = 0;
                }
                cx.notify();
                return;
            }
            _ => {}
        }

        if !m.platform && !m.control {
            if let Some(ch) = ks.key_char.as_deref() {
                if !ch.is_empty() && !ch.chars().any(|c| c.is_control()) {
                    if let Some(p) = self.palette.as_mut() {
                        p.query.push_str(ch);
                        p.selected = 0;
                    }
                    cx.notify();
                }
            }
        }
    }

    pub(super) fn render_command_palette(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let palette = self.palette.as_ref()?;
        let items = self.filtered_palette_items(cx);
        let selected = palette.selected.min(items.len().saturating_sub(1));
        let query_empty = palette.query.is_empty() && self.marked_string.is_empty();
        let query_text = if query_empty {
            "Type a command, tab, profile, or theme…".to_string()
        } else {
            format!("{}{}", palette.query, self.marked_string)
        };

        let theme = self.theme.clone();
        let panel_bg = rgb(theme.tab_bar_background.to_hex());
        let selected_bg = rgb(theme.tab_active_background.to_hex());
        let border = rgb(theme.tab_active_background.to_hex());
        let text_color = rgb(theme.tab_text.to_hex());
        let dim_color = rgb(theme.tab_inactive_text.to_hex());
        let accent = rgb(theme.mark_prompt.to_hex());

        // Show up to 10 visible items centered around `selected`.
        let max_visible = 10usize;
        let window_start = if selected >= max_visible {
            selected + 1 - max_visible
        } else {
            0
        };
        let visible_slice = items
            .iter()
            .enumerate()
            .skip(window_start)
            .take(max_visible);

        let mut list = div().flex().flex_col().py_1();
        if items.is_empty() {
            list = list.child(
                div()
                    .px_3()
                    .py_2()
                    .text_sm()
                    .text_color(dim_color)
                    .child("No matching commands"),
            );
        } else {
            for (idx, item) in visible_slice {
                let is_sel = idx == selected;
                let action = item.action.clone();
                let mut row = div()
                    .id(("palette-item", idx))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .h(px(30.0))
                    .px_3()
                    .text_sm()
                    .cursor_pointer()
                    .hover(move |s| s.bg(selected_bg))
                    .on_click(cx.listener(move |this, _e: &ClickEvent, window, cx| {
                        cx.stop_propagation();
                        this.execute_palette_action(action.clone(), window, cx);
                    }));
                if is_sel {
                    row = row.bg(selected_bg);
                }
                row = row
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .min_w_0()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(accent)
                                    .min_w(px(52.0))
                                    .child(item.category),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_color(text_color)
                                    .child(item.label.clone()),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(dim_color)
                            .child(item.shortcut),
                    );
                list = list.child(row);
            }
        }

        let panel = div()
            .id("command-palette")
            .occlude()
            .relative()
            .flex()
            .flex_col()
            .w(px(520.0))
            .mt(px(64.0))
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
                    .h(px(38.0))
                    .px_3()
                    .border_b_1()
                    .border_color(border)
                    .text_sm()
                    .text_color(if query_empty { dim_color } else { text_color })
                    .child(query_text),
            )
            .child(list);

        let backdrop = div()
            .id("palette-backdrop")
            .occlude()
            .absolute()
            .inset_0()
            .bg(gpui::rgba(0x00000060))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.close_palette(window, cx);
                }),
            );

        Some(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_start()
                .justify_center()
                .child(backdrop)
                .child(panel)
                .into_any_element(),
        )
    }
}
