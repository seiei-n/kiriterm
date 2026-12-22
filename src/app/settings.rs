//! GUI settings overlay (Cmd+,) and live configuration updates.

use std::sync::atomic::Ordering;

use global_hotkey::GlobalHotKeyManager;
use gpui::prelude::*;
use gpui::*;

use crate::{CheckForUpdates, OpenSettings};
use crate::updater::{self, UpdateCheck, UpdateStatus};
use super::profile::build_profiles;
use super::{AppView, CliOptions};

impl AppView {
    pub(super) fn reregister_hotkey(&mut self, cx: &mut Context<Self>) {
        if cfg!(test) {
            return;
        }
        if cx.has_global::<super::GlobalHotkeyState>() {
            cx.global_mut::<super::GlobalHotkeyState>()
                .reregister(self.config.hotkey.as_deref());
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
                    Err(err) => eprintln!("kiriterm: failed to register hotkey '{spec}': {err}"),
                },
                Err(err) => eprintln!("kiriterm: failed to initialize global hotkeys: {err}"),
            },
            None => eprintln!("kiriterm: invalid hotkey '{spec}'"),
        }
    }

    pub(super) fn window_background_appearance(&self) -> gpui::WindowBackgroundAppearance {
        use gpui::WindowBackgroundAppearance;
        if self.config.background_blur {
            WindowBackgroundAppearance::Blurred
        } else if self.config.background_opacity < 0.999 {
            WindowBackgroundAppearance::Transparent
        } else {
            WindowBackgroundAppearance::Opaque
        }
    }

    pub(super) fn step_background_opacity(
        &mut self,
        delta: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let value = (self.config.background_opacity + delta).clamp(0.2, 1.0);
        self.config.background_opacity = (value * 100.0).round() / 100.0;
        self.apply_config_change(window, cx);
    }

    pub(super) fn toggle_background_blur(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.config.background_blur = !self.config.background_blur;
        self.apply_config_change(window, cx);
    }

    /// Apply the current config to all panes and persist it.
    pub(super) fn apply_config_change(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.set_background_appearance(self.window_background_appearance());
        if !cfg!(test) {
            if let Err(err) = self.config.save() {
                eprintln!("kiriterm: failed to save config: {err:#}");
            }
        }
        self.reregister_hotkey(cx);
        let available = cx.text_system().all_font_names();
        let (profiles, default_name) =
            build_profiles(&self.config, &CliOptions::default(), &available);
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
                        session.set_cursor_blink(profile.cursor_blink, cx);
                        session.notify_after_secs = self.config.notify_after_secs;
                        cx.notify();
                    });
                }
            }
        }
        self.sync_chrome_theme();
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    pub(super) fn cycle_theme(
        &mut self,
        delta: isize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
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

    pub(super) fn cycle_font(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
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

    pub(super) fn step_font_size(
        &mut self,
        delta: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.config.font_size = (self.config.font_size + delta).clamp(6.0, 48.0);
        self.apply_config_change(window, cx);
    }

    pub(super) fn step_line_height(
        &mut self,
        delta: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let value = (self.config.line_height + delta).clamp(0.8, 2.2);
        self.config.line_height = (value * 100.0).round() / 100.0;
        self.apply_config_change(window, cx);
    }

    pub(super) fn step_padding(
        &mut self,
        delta: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.config.padding = (self.config.padding + delta).clamp(0.0, 40.0);
        self.apply_config_change(window, cx);
    }

    pub(super) fn step_scrollback(
        &mut self,
        delta: isize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let value = (self.config.scrollback as isize + delta).clamp(100, 200_000);
        self.config.scrollback = value as usize;
        self.apply_config_change(window, cx);
    }

    pub(super) fn cycle_default_profile(
        &mut self,
        delta: isize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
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

    pub(super) fn cycle_hotkey(
        &mut self,
        delta: isize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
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

    pub(super) fn toggle_cursor_blink(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.config.cursor_blink = !self.config.cursor_blink;
        self.apply_config_change(window, cx);
    }

    pub(super) fn toggle_copy_on_select(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.config.copy_on_select = !self.config.copy_on_select;
        self.apply_config_change(window, cx);
    }

    pub(super) fn toggle_option_as_meta(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.config.option_as_meta = !self.config.option_as_meta;
        self.apply_config_change(window, cx);
    }

    pub(super) fn toggle_auto_check_updates(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.config.auto_check_updates = !self.config.auto_check_updates;
        self.apply_config_change(window, cx);
    }

    pub(super) fn step_inactive_pane_dim(
        &mut self,
        delta: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let value = (self.config.inactive_pane_dim + delta).clamp(0.0, 0.6);
        self.config.inactive_pane_dim = (value * 100.0).round() / 100.0;
        self.apply_config_change(window, cx);
    }

    pub(super) fn cycle_notify_after_secs(
        &mut self,
        delta: isize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        const CHOICES: [u64; 5] = [0, 5, 10, 30, 60];
        let idx = CHOICES
            .iter()
            .position(|&v| v == self.config.notify_after_secs)
            .unwrap_or(2) as isize;
        let next = ((idx + delta).rem_euclid(CHOICES.len() as isize)) as usize;
        self.config.notify_after_secs = CHOICES[next];
        self.apply_config_change(window, cx);
    }

    pub(super) fn toggle_sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.config.show_sidebar = !self.config.show_sidebar;
        self.apply_config_change(window, cx);
    }

    pub(super) fn toggle_restore_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.config.restore_session = !self.config.restore_session;
        if !self.config.restore_session && !cfg!(test) {
            crate::session::SavedSession::clear();
        } else {
            self.schedule_session_save(cx);
        }
        self.apply_config_change(window, cx);
    }

    pub(super) fn act_check_for_updates(
        &mut self,
        _: &CheckForUpdates,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.settings_open = true;
        self.context_menu = None;
        self.search = None;
        self.clear_marked(window);
        self.start_update_check(true, cx);
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    /// Run a non-blocking update check on a background thread. When `interactive`
    /// is false (startup check), errors and "up to date" stay quiet.
    pub(super) fn start_update_check(&mut self, interactive: bool, cx: &mut Context<Self>) {
        if matches!(
            self.update_status,
            UpdateStatus::Checking | UpdateStatus::Installing(_) | UpdateStatus::Restarting(_)
        ) {
            return;
        }
        if interactive {
            self.update_status = UpdateStatus::Checking;
            cx.notify();
        }
        let (tx, rx) = flume::bounded(1);
        std::thread::spawn(move || {
            let _ = tx.send(updater::check_for_updates());
        });
        cx.spawn(async move |this, cx| {
            if let Ok(result) = rx.recv_async().await {
                let _ = this.update(cx, |app, cx| {
                    match result {
                        Ok(UpdateCheck::Available(rel)) => {
                            app.update_status = UpdateStatus::Available(rel);
                        }
                        Ok(UpdateCheck::UpToDate { .. }) => {
                            if interactive {
                                app.update_status = UpdateStatus::UpToDate;
                            }
                        }
                        Err(err) => {
                            if interactive {
                                app.update_status = UpdateStatus::Error(format!("{err:#}"));
                            }
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Download and install the available update in the background, then
    /// relaunch KiriTerm.app.
    pub(super) fn install_available_update(&mut self, cx: &mut Context<Self>) {
        let release = match &self.update_status {
            UpdateStatus::Available(rel) => rel.clone(),
            _ => return,
        };
        if release.download_url.is_none() || updater::current_app_bundle().is_none() {
            cx.open_url(&release.html_url);
            return;
        }
        let version = release.version.clone();
        self.update_status = UpdateStatus::Installing(version.clone());
        cx.notify();
        let (tx, rx) = flume::bounded(1);
        std::thread::spawn(move || {
            let _ = tx.send(updater::install_update(&release));
        });
        cx.spawn(async move |this, cx| {
            if let Ok(result) = rx.recv_async().await {
                let _ = this.update(cx, |app, cx| match result {
                    Ok(app_path) => {
                        app.update_status = UpdateStatus::Restarting(version);
                        cx.notify();
                        super::save_all_windows(cx);
                        if updater::schedule_relaunch(&app_path).is_ok() {
                            cx.quit();
                        }
                    }
                    Err(err) => {
                        app.update_status = UpdateStatus::Error(format!("{err:#}"));
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    pub(super) fn act_open_settings(
        &mut self,
        _: &OpenSettings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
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

    pub(super) fn render_settings(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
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
        let theme_prev = settings_button(
            ("set-dec", 0),
            "◀",
            btn_bg,
            hover_bg,
            text_color,
            cx.listener(|this, _e: &ClickEvent, window, cx| {
                cx.stop_propagation();
                this.cycle_theme(-1, window, cx);
            }),
        );
        let theme_next = settings_button(
            ("set-inc", 0),
            "▶",
            btn_bg,
            hover_bg,
            text_color,
            cx.listener(|this, _e: &ClickEvent, window, cx| {
                cx.stop_propagation();
                this.cycle_theme(1, window, cx);
            }),
        );

        let font_display = self
            .config
            .font_family
            .clone()
            .unwrap_or_else(|| "Menlo".into());
        let font_prev = settings_button(
            ("set-dec", 1),
            "◀",
            btn_bg,
            hover_bg,
            text_color,
            cx.listener(|this, _e: &ClickEvent, window, cx| {
                cx.stop_propagation();
                this.cycle_font(-1, window, cx);
            }),
        );
        let font_next = settings_button(
            ("set-inc", 1),
            "▶",
            btn_bg,
            hover_bg,
            text_color,
            cx.listener(|this, _e: &ClickEvent, window, cx| {
                cx.stop_propagation();
                this.cycle_font(1, window, cx);
            }),
        );

        let size_dec = settings_button(
            ("set-dec", 2),
            "−",
            btn_bg,
            hover_bg,
            text_color,
            cx.listener(|this, _e: &ClickEvent, window, cx| {
                cx.stop_propagation();
                this.step_font_size(-1.0, window, cx);
            }),
        );
        let size_inc = settings_button(
            ("set-inc", 2),
            "+",
            btn_bg,
            hover_bg,
            text_color,
            cx.listener(|this, _e: &ClickEvent, window, cx| {
                cx.stop_propagation();
                this.step_font_size(1.0, window, cx);
            }),
        );

        let lh_dec = settings_button(
            ("set-dec", 3),
            "−",
            btn_bg,
            hover_bg,
            text_color,
            cx.listener(|this, _e: &ClickEvent, window, cx| {
                cx.stop_propagation();
                this.step_line_height(-0.05, window, cx);
            }),
        );
        let lh_inc = settings_button(
            ("set-inc", 3),
            "+",
            btn_bg,
            hover_bg,
            text_color,
            cx.listener(|this, _e: &ClickEvent, window, cx| {
                cx.stop_propagation();
                this.step_line_height(0.05, window, cx);
            }),
        );

        let pad_dec = settings_button(
            ("set-dec", 4),
            "−",
            btn_bg,
            hover_bg,
            text_color,
            cx.listener(|this, _e: &ClickEvent, window, cx| {
                cx.stop_propagation();
                this.step_padding(-1.0, window, cx);
            }),
        );
        let pad_inc = settings_button(
            ("set-inc", 4),
            "+",
            btn_bg,
            hover_bg,
            text_color,
            cx.listener(|this, _e: &ClickEvent, window, cx| {
                cx.stop_propagation();
                this.step_padding(1.0, window, cx);
            }),
        );

        let sb_dec = settings_button(
            ("set-dec", 5),
            "−",
            btn_bg,
            hover_bg,
            text_color,
            cx.listener(|this, _e: &ClickEvent, window, cx| {
                cx.stop_propagation();
                this.step_scrollback(-1000, window, cx);
            }),
        );
        let sb_inc = settings_button(
            ("set-inc", 5),
            "+",
            btn_bg,
            hover_bg,
            text_color,
            cx.listener(|this, _e: &ClickEvent, window, cx| {
                cx.stop_propagation();
                this.step_scrollback(1000, window, cx);
            }),
        );

        let profile_display = self.config.profile.clone();
        let prof_prev = settings_button(
            ("set-dec", 6),
            "◀",
            btn_bg,
            hover_bg,
            text_color,
            cx.listener(|this, _e: &ClickEvent, window, cx| {
                cx.stop_propagation();
                this.cycle_default_profile(-1, window, cx);
            }),
        );
        let prof_next = settings_button(
            ("set-inc", 6),
            "▶",
            btn_bg,
            hover_bg,
            text_color,
            cx.listener(|this, _e: &ClickEvent, window, cx| {
                cx.stop_propagation();
                this.cycle_default_profile(1, window, cx);
            }),
        );

        let hotkey_display = self.config.hotkey.clone().unwrap_or_else(|| "Off".into());
        let hk_prev = settings_button(
            ("set-dec", 7),
            "◀",
            btn_bg,
            hover_bg,
            text_color,
            cx.listener(|this, _e: &ClickEvent, window, cx| {
                cx.stop_propagation();
                this.cycle_hotkey(-1, window, cx);
            }),
        );
        let hk_next = settings_button(
            ("set-inc", 7),
            "▶",
            btn_bg,
            hover_bg,
            text_color,
            cx.listener(|this, _e: &ClickEvent, window, cx| {
                cx.stop_propagation();
                this.cycle_hotkey(1, window, cx);
            }),
        );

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
        let opacity_dec = settings_button(
            ("set-dec", 8),
            "−",
            btn_bg,
            hover_bg,
            text_color,
            cx.listener(|this, _e: &ClickEvent, window, cx| {
                cx.stop_propagation();
                this.step_background_opacity(-0.05, window, cx);
            }),
        );
        let opacity_inc = settings_button(
            ("set-inc", 8),
            "+",
            btn_bg,
            hover_bg,
            text_color,
            cx.listener(|this, _e: &ClickEvent, window, cx| {
                cx.stop_propagation();
                this.step_background_opacity(0.05, window, cx);
            }),
        );
        let dim_dec = settings_button(
            ("set-dec", 9),
            "−",
            btn_bg,
            hover_bg,
            text_color,
            cx.listener(|this, _e: &ClickEvent, window, cx| {
                cx.stop_propagation();
                this.step_inactive_pane_dim(-0.05, window, cx);
            }),
        );
        let dim_inc = settings_button(
            ("set-inc", 9),
            "+",
            btn_bg,
            hover_bg,
            text_color,
            cx.listener(|this, _e: &ClickEvent, window, cx| {
                cx.stop_propagation();
                this.step_inactive_pane_dim(0.05, window, cx);
            }),
        );
        let notify_display = if self.config.notify_after_secs == 0 {
            "Off".to_string()
        } else {
            format!("{}s", self.config.notify_after_secs)
        };
        let notify_dec = settings_button(
            ("set-dec", 10),
            "◀",
            btn_bg,
            hover_bg,
            text_color,
            cx.listener(|this, _e: &ClickEvent, window, cx| {
                cx.stop_propagation();
                this.cycle_notify_after_secs(-1, window, cx);
            }),
        );
        let notify_inc = settings_button(
            ("set-inc", 10),
            "▶",
            btn_bg,
            hover_bg,
            text_color,
            cx.listener(|this, _e: &ClickEvent, window, cx| {
                cx.stop_propagation();
                this.cycle_notify_after_secs(1, window, cx);
            }),
        );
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
        let auto_update_on = self.config.auto_check_updates;
        let auto_update_btn = settings_button(
            ("set-toggle", 4),
            if auto_update_on { "On" } else { "Off" },
            if auto_update_on { accent } else { btn_bg },
            hover_bg,
            if auto_update_on { on_text } else { text_color },
            cx.listener(|this, _e: &ClickEvent, window, cx| {
                cx.stop_propagation();
                this.toggle_auto_check_updates(window, cx);
            }),
        );
        let sidebar_on = self.config.show_sidebar;
        let sidebar_btn = settings_button(
            ("set-toggle", 6),
            if sidebar_on { "On" } else { "Off" },
            if sidebar_on { accent } else { btn_bg },
            hover_bg,
            if sidebar_on { on_text } else { text_color },
            cx.listener(|this, _e: &ClickEvent, window, cx| {
                cx.stop_propagation();
                this.toggle_sidebar(window, cx);
            }),
        );
        let restore_on = self.config.restore_session;
        let restore_btn = settings_button(
            ("set-toggle", 5),
            if restore_on { "On" } else { "Off" },
            if restore_on { accent } else { btn_bg },
            hover_bg,
            if restore_on { on_text } else { text_color },
            cx.listener(|this, _e: &ClickEvent, window, cx| {
                cx.stop_propagation();
                this.toggle_restore_session(window, cx);
            }),
        );
        let update_controls = {
            let (status_label, action_btn) = match &self.update_status {
                UpdateStatus::Idle => (
                    format!("v{}", updater::CURRENT_VERSION),
                    Some(settings_button(
                        ("set-update", 0),
                        "Check",
                        btn_bg,
                        hover_bg,
                        text_color,
                        cx.listener(|this, _e: &ClickEvent, _window, cx| {
                            cx.stop_propagation();
                            this.start_update_check(true, cx);
                        }),
                    )),
                ),
                UpdateStatus::Checking => ("Checking…".to_string(), None),
                UpdateStatus::UpToDate => (
                    format!("v{} (Up to date)", updater::CURRENT_VERSION),
                    Some(settings_button(
                        ("set-update", 1),
                        "Check",
                        btn_bg,
                        hover_bg,
                        text_color,
                        cx.listener(|this, _e: &ClickEvent, _window, cx| {
                            cx.stop_propagation();
                            this.start_update_check(true, cx);
                        }),
                    )),
                ),
                UpdateStatus::Available(rel) => (
                    format!("v{} available", rel.version),
                    Some(settings_button(
                        ("set-update", 2),
                        "Update & Restart",
                        accent,
                        hover_bg,
                        on_text,
                        cx.listener(|this, _e: &ClickEvent, _window, cx| {
                            cx.stop_propagation();
                            this.install_available_update(cx);
                        }),
                    )),
                ),
                UpdateStatus::Installing(ver) => (format!("Updating to v{ver}…"), None),
                UpdateStatus::Restarting(ver) => (format!("Restarting v{ver}…"), None),
                UpdateStatus::Error(msg) => {
                    let short: String = msg.chars().take(36).collect();
                    (
                        short,
                        Some(settings_button(
                            ("set-update", 3),
                            "Retry",
                            btn_bg,
                            hover_bg,
                            text_color,
                            cx.listener(|this, _e: &ClickEvent, _window, cx| {
                                cx.stop_propagation();
                                this.start_update_check(true, cx);
                            }),
                        )),
                    )
                }
            };
            let mut box_el = div()
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .child(div().text_sm().text_color(accent).child(status_label));
            if let Some(btn) = action_btn {
                box_el = box_el.child(btn);
            }
            box_el.into_any_element()
        };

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
            .child(row(
                "Theme",
                stepper(
                    theme_display,
                    theme_prev.into_any_element(),
                    theme_next.into_any_element(),
                ),
            ))
            .child(row(
                "Font",
                stepper(
                    font_display,
                    font_prev.into_any_element(),
                    font_next.into_any_element(),
                ),
            ))
            .child(row(
                "Font size",
                stepper(
                    format!("{:.0} px", self.config.font_size),
                    size_dec.into_any_element(),
                    size_inc.into_any_element(),
                ),
            ))
            .child(row(
                "Line height",
                stepper(
                    format!("{:.2}", self.config.line_height),
                    lh_dec.into_any_element(),
                    lh_inc.into_any_element(),
                ),
            ))
            .child(row(
                "Padding",
                stepper(
                    format!("{:.0} px", self.config.padding),
                    pad_dec.into_any_element(),
                    pad_inc.into_any_element(),
                ),
            ))
            .child(row(
                "Scrollback",
                stepper(
                    format!("{} lines", self.config.scrollback),
                    sb_dec.into_any_element(),
                    sb_inc.into_any_element(),
                ),
            ))
            .child(row(
                "Default profile",
                stepper(
                    profile_display,
                    prof_prev.into_any_element(),
                    prof_next.into_any_element(),
                ),
            ))
            .child(row(
                "Hotkey",
                stepper(
                    hotkey_display,
                    hk_prev.into_any_element(),
                    hk_next.into_any_element(),
                ),
            ))
            .child(row(
                "Opacity",
                stepper(
                    format!("{:.0}%", self.config.background_opacity * 100.0),
                    opacity_dec.into_any_element(),
                    opacity_inc.into_any_element(),
                ),
            ))
            .child(row("Blur", blur_btn.into_any_element()))
            .child(row(
                "Inactive pane dim",
                stepper(
                    format!("{:.0}%", self.config.inactive_pane_dim * 100.0),
                    dim_dec.into_any_element(),
                    dim_inc.into_any_element(),
                ),
            ))
            .child(row(
                "Notify long cmds",
                stepper(
                    notify_display,
                    notify_dec.into_any_element(),
                    notify_inc.into_any_element(),
                ),
            ))
            .child(row("Cursor blink", blink_btn.into_any_element()))
            .child(row("Copy on select", copy_btn.into_any_element()))
            .child(row("Option as Meta", meta_btn.into_any_element()))
            .child(row("Vertical sidebar", sidebar_btn.into_any_element()))
            .child(row("Restore session", restore_btn.into_any_element()))
            .child(row("Auto-check updates", auto_update_btn.into_any_element()))
            .child(row("Updates", update_controls))
            .child(
                div()
                    .mt_2()
                    .text_xs()
                    .text_color(dim_color)
                    .child("Changes apply immediately and are saved to ~/.config/kiriterm/config.toml. Scrollback applies to new panes."),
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
