//! In-terminal regex search (Cmd+F) state, key handling, and bar rendering.

use std::rc::Rc;

use gpui::prelude::*;
use gpui::*;

use crate::Find;
use crate::term::SearchMatch;
use super::AppView;

/// In-terminal search state (Cmd+F).
#[derive(Default)]
pub(super) struct SearchUi {
    pub(super) query: String,
    pub(super) matches: Rc<Vec<SearchMatch>>,
    pub(super) current: Option<usize>,
    pub(super) invalid: bool,
}

impl AppView {
    pub(super) fn open_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.search.is_none() {
            self.search = Some(SearchUi::default());
            self.marked_range = None;
            self.marked_string.clear();
            window.notify_text_input_changed(&self.focus_handle);
            window.focus(&self.focus_handle, cx);
            cx.notify();
        }
    }

    pub(super) fn close_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
    pub(super) fn update_search(&mut self, cx: &mut Context<Self>) {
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
                    Some(
                        matches
                            .iter()
                            .position(|m| m.abs_start >= view_top)
                            .unwrap_or(0),
                    )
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

    pub(super) fn scroll_to_current_match(&mut self, cx: &mut Context<Self>) {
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

    pub(super) fn search_step(&mut self, forward: bool, cx: &mut Context<Self>) {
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

    pub(super) fn act_find(&mut self, _: &Find, window: &mut Window, cx: &mut Context<Self>) {
        self.open_search(window, cx);
    }

    pub(super) fn handle_search_key(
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

    pub(super) fn render_search_bar(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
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
            format!(
                "{}/{}",
                search.current.map(|i| i + 1).unwrap_or(0),
                search.matches.len()
            )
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
}
