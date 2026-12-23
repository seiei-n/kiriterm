//! Rendering helpers for `AppView`: tab bar, context menu, split layout, and terminal panes.

use std::cell::RefCell;
use std::rc::Rc;

use gpui::prelude::*;
use gpui::*;

use crate::term::{self, CellMetrics, TabStatus, render};
use crate::theme::Rgb;
use super::layout::{LayoutNode, SplitDir};
use super::AppView;

/// Right-click context menu position (window coordinates).
#[derive(Clone, Copy)]
pub(super) struct ContextMenuState {
    pub(super) x: Pixels,
    pub(super) y: Pixels,
}

impl AppView {
    pub(super) fn render_tab_bar(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme.clone();
        let tabs: Vec<(String, bool, Option<crate::term::Progress>, Option<Rgb>, Option<Rgb>)> =
            self.tabs
                .iter()
                .enumerate()
                .map(|(i, tab)| {
                    let session = tab.active_session();
                    let session = session.read(cx);
                    let mut title = session.display_title();
                    if tab.panes.len() > 1 {
                        if tab.zoomed {
                            title = format!("{title} ({} · ZOOM)", tab.panes.len());
                        } else {
                            title = format!("{title} ({})", tab.panes.len());
                        }
                    }
                    let is_active = i == self.active;
                    let any_attention = tab.panes.iter().any(|p| p.session.read(cx).attention);
                    let any_running = tab
                        .panes
                        .iter()
                        .any(|p| matches!(p.session.read(cx).tab_status, Some(TabStatus::Running)));
                    let any_error = tab
                        .panes
                        .iter()
                        .any(|p| matches!(p.session.read(cx).tab_status, Some(TabStatus::Error(_))));
                    let any_success = tab
                        .panes
                        .iter()
                        .any(|p| matches!(p.session.read(cx).tab_status, Some(TabStatus::Success)));

                    let dot_color = if !is_active && any_error {
                        Some(theme.ansi[1]) // red: background command failed
                    } else if !is_active && any_attention {
                        Some(theme.ansi[3]) // amber: attention / notification
                    } else if any_running {
                        Some(theme.mark_prompt) // blue: command currently running
                    } else if !is_active && any_success {
                        Some(theme.ansi[2]) // green: background command succeeded
                    } else {
                        None
                    };
                    (title, is_active, session.progress, session.tab_color, dot_color)
                })
                .collect();

        // Unified macOS titlebar: clear the traffic-light buttons on the left
        // and turn the trailing empty space into a native window drag region.
        let sidebar_on = self.config.show_sidebar;
        let sidebar_btn = div()
            .id("toggle-sidebar-btn")
            .px_2()
            .h(px(24.0))
            .mr_1()
            .rounded_sm()
            .flex()
            .items_center()
            .text_xs()
            .text_color(rgb(if sidebar_on {
                theme.mark_prompt.to_hex()
            } else {
                theme.tab_inactive_text.to_hex()
            }))
            .cursor_pointer()
            .hover(move |style| style.bg(rgb(theme.tab_active_background.to_hex())))
            .on_click(cx.listener(|this, _event: &ClickEvent, window, cx| {
                this.toggle_sidebar(window, cx);
            }))
            .child("◧");

        let mut bar = div()
            .id("tab-bar")
            .flex()
            .flex_row()
            .items_center()
            .h(px(38.0))
            .pl(px(76.0))
            .w_full()
            .flex_none()
            .bg(rgb(theme.tab_bar_background.to_hex()))
            .text_sm()
            .child(sidebar_btn);

        for (i, (title, active, progress, tab_color, dot_color)) in tabs.into_iter().enumerate() {
            let bg = tab_color.unwrap_or(if active {
                theme.tab_active_background
            } else {
                theme.tab_inactive_background
            });
            let fg = if active {
                theme.tab_text
            } else {
                theme.tab_inactive_text
            };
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
                }));
            if let Some(dot) = dot_color {
                tab = tab.child(
                    div()
                        .w(px(6.0))
                        .h(px(6.0))
                        .rounded_full()
                        .bg(rgb(dot.to_hex())),
                );
            }
            tab = tab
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

        // Draggable unified titlebar spacer. Supports native window dragging
        // (including macOS edge-drag tiling/auto-maximize via
        // `performWindowDragWithEvent:`) and double-click to Zoom / Fill.
        bar = bar.child(
            div()
                .id("titlebar-drag")
                .flex_1()
                .min_w(px(48.0))
                .h_full()
                .window_control_area(WindowControlArea::Drag)
                .on_mouse_down(MouseButton::Left, |event, window, cx| {
                    cx.stop_propagation();
                    if event.click_count == 2 {
                        window.titlebar_double_click();
                    } else if event.click_count == 1 {
                        window.start_window_move();
                    }
                }),
        );

        if let crate::updater::UpdateStatus::Available(rel) = &self.update_status {
            let label = format!("Update v{}", rel.version);
            bar = bar.child(
                div()
                    .id("update-pill")
                    .mr_2()
                    .px_2()
                    .py_0p5()
                    .rounded_sm()
                    .bg(rgb(theme.mark_prompt.to_hex()))
                    .text_xs()
                    .text_color(rgb(theme.background.to_hex()))
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _event: &ClickEvent, window, cx| {
                        this.settings_open = true;
                        this.context_menu = None;
                        window.focus(&this.focus_handle, cx);
                        cx.notify();
                    }))
                    .child(label),
            );
        }

        bar.into_any_element()
    }

    pub(super) fn render_sidebar(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.config.show_sidebar {
            return None;
        }
        let theme = self.theme.clone();
        let bg = rgb(theme.tab_bar_background.to_hex());
        let active_bg = rgb(theme.tab_active_background.to_hex());
        let border = rgb(theme.tab_active_background.to_hex());
        let text_color = rgb(theme.tab_text.to_hex());
        let dim_color = rgb(theme.tab_inactive_text.to_hex());
        let accent = rgb(theme.mark_prompt.to_hex());

        let home = std::env::var("HOME").ok();
        let rows: Vec<_> = self
            .tabs
            .iter()
            .enumerate()
            .map(|(i, tab)| {
                let session = tab.active_session();
                let s = session.read(cx);
                let title = s.display_title();
                let cwd = s.cwd.as_ref().map(|p| {
                    let full = p.to_string_lossy().into_owned();
                    if let Some(h) = &home {
                        if let Some(rest) = full.strip_prefix(h.as_str()) {
                            return if rest.is_empty() {
                                "~".to_string()
                            } else {
                                format!("~{rest}")
                            };
                        }
                    }
                    full
                });
                let branch = s.git_branch.clone();
                let is_active = i == self.active;
                let any_attention = tab.panes.iter().any(|p| p.session.read(cx).attention);
                let any_running = tab
                    .panes
                    .iter()
                    .any(|p| matches!(p.session.read(cx).tab_status, Some(TabStatus::Running)));
                let any_error = tab
                    .panes
                    .iter()
                    .any(|p| matches!(p.session.read(cx).tab_status, Some(TabStatus::Error(_))));
                let any_success = tab
                    .panes
                    .iter()
                    .any(|p| matches!(p.session.read(cx).tab_status, Some(TabStatus::Success)));
                let dot_color = if !is_active && any_error {
                    Some(theme.ansi[1])
                } else if !is_active && any_attention {
                    Some(theme.ansi[3])
                } else if any_running {
                    Some(theme.mark_prompt)
                } else if !is_active && any_success {
                    Some(theme.ansi[2])
                } else {
                    None
                };
                let pane_badge = if tab.panes.len() > 1 {
                    if tab.zoomed {
                        Some(format!("{} · ZOOM", tab.panes.len()))
                    } else {
                        Some(format!("{} panes", tab.panes.len()))
                    }
                } else {
                    None
                };
                (i, title, cwd, branch, is_active, dot_color, pane_badge)
            })
            .collect();

        let mut list = div().flex().flex_col().flex_1().gap_1().p_2().overflow_hidden();
        for (i, title, cwd, branch, is_active, dot_color, pane_badge) in rows {
            let mut card = div()
                .id(("sidebar-tab", i))
                .flex()
                .flex_col()
                .gap_0p5()
                .px_2()
                .py_1p5()
                .rounded_md()
                .cursor_pointer()
                .hover(move |style| style.bg(active_bg))
                .on_click(cx.listener(move |this, _e: &ClickEvent, window, cx| {
                    this.select_tab(i, window, cx);
                }));
            if is_active {
                card = card.bg(active_bg);
            }

            let mut top_row = div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap_1();
            let mut title_box = div()
                .flex()
                .flex_row()
                .items_center()
                .gap_1p5()
                .min_w_0();
            if let Some(dot) = dot_color {
                title_box = title_box.child(
                    div()
                        .w(px(6.0))
                        .h(px(6.0))
                        .flex_none()
                        .rounded_full()
                        .bg(rgb(dot.to_hex())),
                );
            }
            title_box = title_box.child(
                div()
                    .truncate()
                    .text_sm()
                    .text_color(if is_active { text_color } else { dim_color })
                    .child(title),
            );
            top_row = top_row.child(title_box).child(
                div()
                    .id(("sidebar-close", i))
                    .px_1()
                    .rounded_sm()
                    .text_xs()
                    .text_color(dim_color)
                    .hover(|s| s.bg(rgb(0x444444)))
                    .on_click(cx.listener(move |this, _e: &ClickEvent, window, cx| {
                        cx.stop_propagation();
                        this.close_tab(i, window, cx);
                    }))
                    .child("×"),
            );
            card = card.child(top_row);

            if branch.is_some() || pane_badge.is_some() {
                let mut meta = div().flex().flex_row().items_center().gap_2().text_xs();
                if let Some(br) = branch {
                    meta = meta.child(div().truncate().text_color(accent).child(format!("⎇ {br}")));
                }
                if let Some(badge) = pane_badge {
                    meta = meta.child(div().text_color(dim_color).child(badge));
                }
                card = card.child(meta);
            }
            if let Some(path) = cwd {
                card = card.child(div().truncate().text_xs().text_color(dim_color).child(path));
            }
            list = list.child(card);
        }

        let footer = div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .px_2()
            .py_2()
            .border_t_1()
            .border_color(border)
            .text_xs()
            .child(
                div()
                    .id("sidebar-new-tab")
                    .px_2()
                    .py_1()
                    .rounded_sm()
                    .text_color(text_color)
                    .cursor_pointer()
                    .hover(move |s| s.bg(active_bg))
                    .on_click(cx.listener(|this, _e: &ClickEvent, window, cx| {
                        this.new_tab(window, cx);
                    }))
                    .child("+ New Tab"),
            )
            .child(
                div()
                    .id("sidebar-palette")
                    .px_2()
                    .py_1()
                    .rounded_sm()
                    .text_color(dim_color)
                    .cursor_pointer()
                    .hover(move |s| s.bg(active_bg))
                    .on_click(cx.listener(|this, _e: &ClickEvent, window, cx| {
                        this.open_palette(window, cx);
                    }))
                    .child("⌘⇧P"),
            );

        Some(
            div()
                .id("vertical-sidebar")
                .flex()
                .flex_col()
                .flex_none()
                .w(px(220.0))
                .h_full()
                .bg(bg)
                .border_r_1()
                .border_color(border)
                .child(list)
                .child(footer)
                .into_any_element(),
        )
    }

    pub(super) fn render_toast(&self) -> Option<AnyElement> {
        let msg = self.toast.as_ref()?;
        let theme = &self.theme;
        Some(
            div()
                .absolute()
                .bottom(px(14.0))
                .right(px(18.0))
                .px_3()
                .py_1p5()
                .rounded_md()
                .border_1()
                .border_color(rgb(theme.mark_prompt.to_hex()))
                .bg(rgb(theme.tab_bar_background.to_hex()))
                .text_xs()
                .text_color(rgb(theme.tab_text.to_hex()))
                .shadow_lg()
                .child(msg.clone())
                .into_any_element(),
        )
    }

    pub(super) fn render_context_menu(
        &mut self,
        window_bounds: Bounds<Pixels>,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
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

    pub(super) fn render_terminal(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let tab_index = self.active.min(self.tabs.len().saturating_sub(1));
        let Some((root, zoomed, active_pane, pane_count)) = self
            .tabs
            .get(tab_index)
            .map(|tab| (tab.root.clone(), tab.zoomed, tab.active_pane, tab.panes.len()))
        else {
            return div().flex_1().into_any_element();
        };
        let layout = if zoomed && pane_count > 1 {
            self.render_pane(tab_index, active_pane, cx)
        } else {
            self.render_layout(&root, tab_index, cx)
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .w_full()
            .min_w_0()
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
            LayoutNode::Split {
                id,
                dir,
                ratio,
                first,
                second,
            } => {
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
        let Some(session) = self
            .tabs
            .get(tab_index)
            .and_then(|tab| tab.session(pane_id))
        else {
            return div().into_any_element();
        };
        let Some(profile) = self
            .tabs
            .get(tab_index)
            .and_then(|tab| tab.profile_of(pane_id))
        else {
            return div().into_any_element();
        };
        let is_tmux_tab = self
            .tabs
            .get(tab_index)
            .is_some_and(super::layout::Tab::is_tmux);
        let is_active = self.active == tab_index
            && self
                .tabs
                .get(tab_index)
                .is_some_and(|tab| tab.active_pane == pane_id);
        let inactive_dim = self
            .tabs
            .get(tab_index)
            .filter(|tab| !is_active && tab.panes.len() > 1 && !tab.zoomed)
            .map(|_| self.config.inactive_pane_dim.clamp(0.0, 0.6))
            .unwrap_or(0.0);
        let tmux_pane_dims = if is_tmux_tab {
            self.tmux
                .as_ref()
                .and_then(|tmux| tmux.pane_dims.get(&pane_id).copied())
        } else {
            None
        };
        let tmux_client = if is_active && is_tmux_tab {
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
        let has_split_panes = self
            .tabs
            .get(tab_index)
            .is_some_and(|tab| tab.panes.len() > 1 && !tab.zoomed);
        let sidebar_width = if self.config.show_sidebar { 220.0 } else { 0.0 };
        let hovered_link = self
            .hovered_link
            .as_ref()
            .filter(|(id, _)| *id == pane_id)
            .map(|(_, spans)| spans.clone());
        let has_hovered_link = hovered_link.is_some();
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
            .or_insert_with(|| {
                Rc::new(RefCell::new(CellMetrics {
                    width: px(8.0),
                    height: px(16.0),
                    font_size,
                    scale: 2.0,
                }))
            })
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
                        bounds,
                        inner,
                        metrics,
                        &font_family,
                        &fallbacks,
                        preedit.as_deref(),
                        overlay,
                        hovered_annotation,
                        hovered_link.as_deref(),
                        background_alpha,
                        inactive_dim,
                        focused,
                        window,
                        cx,
                    );
                });
                if let Some((client_size, control_tx)) = &tmux_client {
                    let win = window.bounds();
                    let w =
                        (f32::from(win.size.width) - sidebar_width - 2.0 * padding - 2.0).max(1.0);
                    let h = (f32::from(win.size.height) - 38.0 - 2.0 * padding - 2.0).max(1.0);
                    let overall_cols = ((w / f32::from(metrics.width)).floor() as usize).max(2);
                    let overall_rows = ((h / f32::from(metrics.height)).floor() as usize).max(1);
                    let mut current = client_size.borrow_mut();
                    if *current != (overall_cols, overall_rows) {
                        *current = (overall_cols, overall_rows);
                        let _ = control_tx.send(
                            format!("refresh-client -C {overall_cols},{overall_rows}\n")
                                .into_bytes(),
                        );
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
            .flex()
            .flex_col()
            .flex_1()
            .w_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .when(has_split_panes, |el| el.border_1().border_color(border_color))
            .when(has_hovered_link, |el| el.cursor_pointer())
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
            .on_drop(cx.listener(move |this, paths: &ExternalPaths, window, cx| {
                this.drop_paths_to_pane(pane_id, paths, window, cx);
            }))
            .child(canvas.size_full())
            .into_any_element()
    }
}
