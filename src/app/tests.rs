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
    let server = format!("kiriterm_it_{}", std::process::id());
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

#[gpui::test]
async fn blink_timer_only_runs_for_active_focused_pane_and_toggles_live(cx: &mut TestAppContext) {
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
    std::thread::sleep(Duration::from_millis(80));
    vcx.run_until_parked();

    // Initial active pane has a blink timer.
    assert!(view.read_with(&vcx, |view, cx| {
        view.tabs[0].active_session().read(cx).has_blink_task()
    }));

    // Opening a second tab pauses the background tab's blink timer.
    vcx.simulate_keystrokes("cmd-t");
    let (tab0_task, tab1_task) = view.read_with(&vcx, |view, cx| {
        (
            view.tabs[0].active_session().read(cx).has_blink_task(),
            view.tabs[1].active_session().read(cx).has_blink_task(),
        )
    });
    assert!(!tab0_task, "background tab should not run a blink timer");
    assert!(tab1_task, "active tab should run a blink timer");

    // Splitting pauses the inactive sibling pane's blink timer.
    vcx.simulate_keystrokes("cmd-d");
    let (p0_task, p1_task) = view.read_with(&vcx, |view, cx| {
        let tab = &view.tabs[1];
        (
            tab.panes[0].session.read(cx).has_blink_task(),
            tab.panes[1].session.read(cx).has_blink_task(),
        )
    });
    assert!(!p0_task, "inactive split pane should not run a blink timer");
    assert!(p1_task, "active split pane should run a blink timer");

    // Toggling cursor_blink off in settings cancels the timer; toggling it
    // back on restarts blinking immediately.
    vcx.update_window(handle, |_, window, cx| {
        view.update(cx, |view, cx| view.toggle_cursor_blink(window, cx));
    })
    .unwrap();
    assert!(!view.read_with(&vcx, |view, cx| {
        view.tabs[1].active_session().read(cx).has_blink_task()
    }));

    vcx.update_window(handle, |_, window, cx| {
        view.update(cx, |view, cx| view.toggle_cursor_blink(window, cx));
    })
    .unwrap();
    assert!(view.read_with(&vcx, |view, cx| {
        view.tabs[1].active_session().read(cx).has_blink_task()
    }));
    vcx.executor().advance_clock(Duration::from_millis(600));
    vcx.run_until_parked();
    assert!(!view.read_with(&vcx, |view, cx| {
        view.tabs[1].active_session().read(cx).blink_on
    }));

    // Unfocusing the window stops the blink timer; refocusing restarts it.
    vcx.update(|_, cx| {
        view.update(cx, |view, cx| view.notify_focus(false, cx));
    });
    assert!(!view.read_with(&vcx, |view, cx| {
        view.tabs[1].active_session().read(cx).has_blink_task()
    }));
    vcx.update(|_, cx| {
        view.update(cx, |view, cx| view.notify_focus(true, cx));
    });
    assert!(view.read_with(&vcx, |view, cx| {
        view.tabs[1].active_session().read(cx).has_blink_task()
    }));
}

#[gpui::test]
async fn tmux_attach_preserves_existing_tabs_and_restores_screen(cx: &mut TestAppContext) {
    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    cx.executor().allow_parking();
    cx.update(|cx| crate::app::bind_keys(cx));

    // Create a detached tmux session that already rendered content BEFORE
    // KiriTerm ever attaches to it.
    let server = format!("kiriterm_attach_{}", std::process::id());
    let _server_guard = TmuxServerGuard(server.clone());
    let _ = std::process::Command::new("tmux")
        .args(["-L", &server, "kill-server"])
        .output();
    let status = std::process::Command::new("tmux")
        .args([
            "-L",
            &server,
            "new-session",
            "-d",
            "-s",
            "preexist",
            "-x",
            "80",
            "-y",
            "24",
            "/bin/sh",
            "-c",
            "printf 'PRE_EXISTING_BANNER\\nSECOND_EXISTING_LINE\\n'; cat",
        ])
        .status()
        .expect("tmux must be available");
    assert!(status.success(), "failed to start detached tmux session");
    std::thread::sleep(Duration::from_millis(250));

    // Configure a second profile that attaches to the detached tmux session.
    let config: Config = toml::from_str(&format!(
        r#"
        [profiles.tmux_attach]
        command = ["tmux", "-L", "{server}", "-CC", "attach", "-t", "preexist"]
        "#
    ))
    .unwrap();
    let window = cx
        .update(|cx| {
            cx.open_window(WindowOptions::default(), |window, cx| {
                let view = cx.new(|cx| AppView::new_with_config(test_cli(), config, window, cx));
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

    // Tab 0 is a normal tab; type into it so we can confirm it survives tmux mode.
    vcx.simulate_keystrokes("N O R M A L _ O K");
    let tab0_text = wait_for(&view, &mut vcx, "NORMAL_OK");
    assert!(tab0_text.contains("NORMAL_OK"));

    // Open Tab 1 with the tmux attach profile.
    vcx.update_window(handle, |_, window, cx| {
        view.update(cx, |view, cx| {
            // Clear CLI command override so the profile's command runs.
            view.command = None;
            view.new_tab_with_profile("tmux_attach", window, cx);
        });
    })
    .unwrap();

    // Wait for tmux mode to initialize AND restore the pre-existing screen!
    let mut restored = false;
    for _ in 0..300 {
        std::thread::sleep(Duration::from_millis(20));
        vcx.run_until_parked();
        let state = view.read_with(&vcx, |view, cx| {
            let tabs = view.tabs.len();
            let active_is_tmux = view.tabs.get(view.active).is_some_and(|t| t.is_tmux());
            let tmux_text = view
                .tabs
                .get(view.active)
                .map(|t| {
                    t.active_session()
                        .read(cx)
                        .term
                        .visible_rows()
                        .iter()
                        .map(|r| r.inner.iter().map(|s| s.c()).collect::<String>())
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .unwrap_or_default();
            (tabs, active_is_tmux, tmux_text)
        });
        if state.0 == 2 && state.1 && state.2.contains("PRE_EXISTING_BANNER") {
            restored = true;
            break;
        }
    }
    assert!(
        restored,
        "tmux attach should preserve Tab 0 and restore PRE_EXISTING_BANNER into Tab 1"
    );

    // Tab 0 is still intact and NOT a tmux tab!
    let (tab0_is_tmux, tab0_still_has_text) = view.read_with(&vcx, |view, cx| {
        let t0 = &view.tabs[0];
        let text: String = t0
            .active_session()
            .read(cx)
            .term
            .visible_rows()
            .iter()
            .map(|r| r.inner.iter().map(|s| s.c()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        (t0.is_tmux(), text.contains("NORMAL_OK"))
    });
    assert!(!tab0_is_tmux, "Tab 0 must remain a normal non-tmux tab");
    assert!(tab0_still_has_text, "Tab 0 content must survive entering tmux mode");

    // Killing the tmux server exits tmux mode cleanly while keeping Tab 0 alive.
    let _ = std::process::Command::new("tmux")
        .args(["-L", &server, "kill-server"])
        .output();
    let mut left_tmux = false;
    for _ in 0..200 {
        std::thread::sleep(Duration::from_millis(20));
        vcx.run_until_parked();
        if view.read_with(&vcx, |view, _| view.tmux.is_none() && view.tabs.len() == 1) {
            left_tmux = true;
            break;
        }
    }
    assert!(left_tmux, "exiting tmux should leave Tab 0 intact");
}

#[gpui::test]
async fn desktop_notification_and_request_attention_flags(cx: &mut TestAppContext) {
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

    // Open a second tab so Tab 0 is in the background.
    vcx.simulate_keystrokes("cmd-t");
    assert_eq!(view.read_with(&vcx, |view, _| view.active), 1);

    // Feed OSC 9, OSC 777, and RequestAttention=yes to background Tab 0.
    vcx.update(|_, cx| {
        let s0 = view.read(cx).tabs[0].active_session();
        s0.update(cx, |s, cx| {
            s.feed(b"\x1b]777;notify;Build Done;All 56 tests passed\x07", cx);
            s.feed(b"\x1b]1337;RequestAttention=yes\x07", cx);
            cx.notify();
        });
    });
    vcx.run_until_parked();

    let (notif, attn) = view.read_with(&vcx, |view, cx| {
        let s0 = view.tabs[0].active_session();
        let s0 = s0.read(cx);
        (s0.last_notification.clone(), s0.attention)
    });
    assert_eq!(
        notif,
        Some(("Build Done".to_string(), "All 56 tests passed".to_string()))
    );
    assert!(attn);

    // RequestAttention=no clears the flag.
    vcx.update(|_, cx| {
        let s0 = view.read(cx).tabs[0].active_session();
        s0.update(cx, |s, cx| {
            s.feed(b"\x1b]1337;RequestAttention=no\x07", cx);
            cx.notify();
        });
    });
    assert!(!view.read_with(&vcx, |view, cx| {
        view.tabs[0].active_session().read(cx).attention
    }));

    // Setting attention again and switching to Tab 0 clears it automatically.
    vcx.update(|_, cx| {
        let s0 = view.read(cx).tabs[0].active_session();
        s0.update(cx, |s, cx| {
            s.feed(b"\x1b]1337;RequestAttention=once\x07", cx);
            cx.notify();
        });
    });
    assert!(view.read_with(&vcx, |view, cx| {
        view.tabs[0].active_session().read(cx).attention
    }));
    vcx.simulate_keystrokes("cmd-1");
    assert!(!view.read_with(&vcx, |view, cx| {
        view.tabs[0].active_session().read(cx).attention
    }));
}

#[gpui::test]
async fn multi_window_new_window_and_independent_close(cx: &mut TestAppContext) {
    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    cx.executor().allow_parking();
    cx.update(|cx| {
        crate::app::bind_keys(cx);
        cx.on_action(|_: &crate::NewWindow, cx| {
            crate::open_terminal_window(test_cli(), cx);
        });
    });
    let window1 = cx
        .update(|cx| {
            cx.open_window(WindowOptions::default(), |window, cx| {
                let view = cx.new(|cx| AppView::new(test_cli(), window, cx));
                view.update(cx, |view, cx| view.start(window, cx));
                view
            })
        })
        .await
        .unwrap();
    let mut vcx = VisualTestContext::from_window(window1.into(), cx);
    let view1 = window1.root(&mut vcx).unwrap();
    std::thread::sleep(Duration::from_millis(80));
    vcx.run_until_parked();

    assert_eq!(vcx.update(|_, cx| cx.windows().len()), 1);

    // Cmd+N opens a second independent terminal window.
    vcx.simulate_keystrokes("cmd-n");
    vcx.run_until_parked();
    assert_eq!(
        vcx.update(|_, cx| cx.windows().len()),
        2,
        "Cmd+N should open a second window"
    );

    // Close the second window via its only pane exiting; Window 1 must remain.
    let window2 = vcx.update(|_, cx| cx.windows()[1]);
    vcx.update_window(window2, |_, window, _| {
        window.remove_window();
    })
    .unwrap();
    vcx.run_until_parked();
    assert_eq!(vcx.update(|_, cx| cx.windows().len()), 1);

    // Window 1 still accepts input normally.
    vcx.simulate_keystrokes("o k");
    let text = wait_for(&view1, &mut vcx, "ok");
    assert!(text.contains("ok"), "Window 1 should remain usable:\n{text}");
}

#[gpui::test]
async fn session_snapshot_and_restore_preserves_tabs_splits_and_cwds(cx: &mut TestAppContext) {
    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    cx.executor().allow_parking();
    cx.update(|cx| crate::app::bind_keys(cx));
    let window1 = cx
        .update(|cx| {
            cx.open_window(WindowOptions::default(), |window, cx| {
                let view = cx.new(|cx| AppView::new(test_cli(), window, cx));
                view.update(cx, |view, cx| view.start(window, cx));
                view
            })
        })
        .await
        .unwrap();
    let handle1: gpui::AnyWindowHandle = window1.into();
    let mut vcx = VisualTestContext::from_window(handle1, cx);
    let view1 = window1.root(&mut vcx).unwrap();
    std::thread::sleep(Duration::from_millis(80));
    vcx.run_until_parked();

    // Create a 2nd tab, split it side by side, customize ratio and cwds.
    vcx.simulate_keystrokes("cmd-t");
    vcx.simulate_keystrokes("cmd-d");
    vcx.update_window(handle1, |_, _window, cx| {
        view1.update(cx, |view, cx| {
            view.tabs[0].panes[0].session.update(cx, |s, _| {
                s.cwd = Some(std::path::PathBuf::from("/tmp"));
            });
            view.tabs[1].panes[0].session.update(cx, |s, _| {
                s.cwd = Some(std::path::PathBuf::from("/usr"));
            });
            view.tabs[1].panes[1].session.update(cx, |s, _| {
                s.cwd = Some(std::path::PathBuf::from("/var"));
            });
            let (split_id, _, _) = view.tabs[1].root.first_split().expect("split exists");
            view.tabs[1].root.set_split_ratio(split_id, 0.35);
        });
    })
    .unwrap();

    let snapshot = vcx
        .update_window(handle1, |_, window, cx| {
            view1.read(cx).snapshot_window(window, cx)
        })
        .unwrap()
        .expect("window snapshot should exist");
    assert_eq!(snapshot.tabs.len(), 2);
    assert_eq!(snapshot.active_tab, 1);

    // Restore into a brand-new window and verify layout, ratio, and cwds.
    let window2 = cx
        .update(|cx| {
            cx.open_window(WindowOptions::default(), |window, cx| {
                let view = cx.new(|cx| AppView::new(test_cli(), window, cx));
                view.update(cx, |view, cx| view.start_from_saved(snapshot, window, cx));
                view
            })
        })
        .await
        .unwrap();
    let mut vcx2 = VisualTestContext::from_window(window2.into(), cx);
    let view2 = window2.root(&mut vcx2).unwrap();
    vcx2.run_until_parked();

    let (tab_count, active_tab, split_info, cwds) = view2.read_with(&vcx2, |view, cx| {
        let split_info = view.tabs[1].root.first_split();
        let cwds = vec![
            view.tabs[0].panes[0].session.read(cx).cwd.clone(),
            view.tabs[1].panes[0].session.read(cx).cwd.clone(),
            view.tabs[1].panes[1].session.read(cx).cwd.clone(),
        ];
        (view.tabs.len(), view.active, split_info, cwds)
    });
    assert_eq!(tab_count, 2);
    assert_eq!(active_tab, 1);
    let (_, dir, ratio) = split_info.expect("restored split exists");
    assert_eq!(dir, SplitDir::Row);
    assert!((ratio - 0.35).abs() < 0.001, "restored ratio was {ratio}");
    assert_eq!(cwds[0], Some(std::path::PathBuf::from("/tmp")));
    assert_eq!(cwds[1], Some(std::path::PathBuf::from("/usr")));
    assert_eq!(cwds[2], Some(std::path::PathBuf::from("/var")));
}

#[gpui::test]
async fn command_palette_filters_and_executes_actions(cx: &mut TestAppContext) {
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

    // Open Command Palette via Cmd+Shift+P.
    vcx.simulate_keystrokes("cmd-shift-p");
    assert!(view.read_with(&vcx, |view, _| view.palette.is_some()));

    // Filter to "split vert" and press Enter -> splits the active pane.
    vcx.simulate_keystrokes("s p l i t space v e r t enter");
    assert!(view.read_with(&vcx, |view, _| view.palette.is_none()));
    assert_eq!(view.read_with(&vcx, |view, _| view.tabs[0].panes.len()), 2);

    // Use Command Palette to toggle pane zoom.
    vcx.simulate_keystrokes("cmd-shift-p");
    vcx.simulate_keystrokes("z o o m enter");
    assert!(view.read_with(&vcx, |view, _| view.tabs[0].zoomed));

    // Escape closes the palette without executing.
    vcx.simulate_keystrokes("cmd-shift-p");
    assert!(view.read_with(&vcx, |view, _| view.palette.is_some()));
    vcx.simulate_keystrokes("escape");
    assert!(view.read_with(&vcx, |view, _| view.palette.is_none()));
}

#[gpui::test]
async fn pane_zoom_toggles_and_resets_on_pane_switch(cx: &mut TestAppContext) {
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

    // Single pane cannot zoom.
    vcx.simulate_keystrokes("cmd-shift-enter");
    assert!(!view.read_with(&vcx, |view, _| view.tabs[0].zoomed));

    // Split and toggle zoom with Cmd+Shift+Enter.
    vcx.simulate_keystrokes("cmd-d");
    vcx.simulate_keystrokes("cmd-shift-enter");
    assert!(view.read_with(&vcx, |view, _| view.tabs[0].zoomed));

    // Switching panes automatically unzooms.
    vcx.simulate_keystrokes("cmd-[");
    assert!(!view.read_with(&vcx, |view, _| view.tabs[0].zoomed));
}

#[gpui::test]
async fn osc133_tab_status_and_long_command_auto_notification(cx: &mut TestAppContext) {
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

    // Open a 2nd tab so Tab 0 is in the background.
    vcx.simulate_keystrokes("cmd-t");

    // Start a command in background Tab 0 and simulate 15 seconds elapsed.
    vcx.update(|_, cx| {
        let s0 = view.read(cx).tabs[0].active_session();
        s0.update(cx, |s, cx| {
            s.feed(b"\x1b]133;C\x07", cx);
            assert_eq!(s.tab_status, Some(crate::term::TabStatus::Running));
            s.command_started_at = Some(std::time::Instant::now() - Duration::from_secs(15));
            s.feed(b"\x1b]133;D;2\x07", cx);
            cx.notify();
        });
    });
    vcx.run_until_parked();

    let (status, attention, notif) = view.read_with(&vcx, |view, cx| {
        let s0 = view.tabs[0].active_session();
        let s0 = s0.read(cx);
        (s0.tab_status, s0.attention, s0.last_notification.clone())
    });
    assert_eq!(status, Some(crate::term::TabStatus::Error(2)));
    assert!(attention, "long background command should raise attention");
    let (title, _) = notif.expect("long background command should notify");
    assert!(title.contains("failed") && title.contains("2"), "title was: {title}");

    // Switching to Tab 0 clears attention and the completed status dot.
    vcx.simulate_keystrokes("cmd-1");
    let (status, attention) = view.read_with(&vcx, |view, cx| {
        let s0 = view.tabs[0].active_session();
        let s0 = s0.read(cx);
        (s0.tab_status, s0.attention)
    });
    assert_eq!(status, None);
    assert!(!attention);
}

#[test]
fn shell_escape_path_handles_spaces_and_quotes() {
    assert_eq!(super::shell_escape_path("/tmp/foo.txt"), "/tmp/foo.txt");
    assert_eq!(
        super::shell_escape_path("/Users/me/My File.png"),
        "'/Users/me/My File.png'"
    );
    assert_eq!(
        super::shell_escape_path("/tmp/it's here.txt"),
        "'/tmp/it'\\''s here.txt'"
    );
}

#[gpui::test]
async fn vertical_sidebar_toggles_and_detects_git_branch(cx: &mut TestAppContext) {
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

    assert!(!view.read_with(&vcx, |view, _| view.config.show_sidebar));
    vcx.simulate_keystrokes("cmd-shift-b");
    assert!(view.read_with(&vcx, |view, _| view.config.show_sidebar));

    // Setting cwd to this repository populates `git_branch` from `.git/HEAD`.
    let repo_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    vcx.update(|_, cx| {
        let session = view.read(cx).tabs[0].active_session();
        session.update(cx, |s, cx| {
            s.set_cwd(Some(repo_dir.clone()));
            cx.notify();
        });
    });
    vcx.run_until_parked();
    let branch = view.read_with(&vcx, |view, cx| {
        view.tabs[0].active_session().read(cx).git_branch.clone()
    });
    assert!(
        branch.is_some(),
        "expected git branch to be detected for {}",
        repo_dir.display()
    );

    vcx.simulate_keystrokes("cmd-shift-b");
    assert!(!view.read_with(&vcx, |view, _| view.config.show_sidebar));
}

#[gpui::test]
async fn copy_last_command_output_and_records_block_duration(cx: &mut TestAppContext) {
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
        session.update(cx, |s, cx| {
            s.feed(
                b"\x1b]133;A\x07$ echo hi\r\n\x1b]133;C\x07RESULT_LINE_1\r\nRESULT_LINE_2\r\n\x1b]133;D;0\x07\x1b]133;A\x07$ ",
                cx,
            );
            cx.notify();
        });
    });
    vcx.run_until_parked();

    let (block_count, exit_code, has_dur) = view.read_with(&vcx, |view, cx| {
        let s = view.tabs[0].active_session();
        let s = s.read(cx);
        let b = s.command_blocks.last().copied();
        (
            s.command_blocks.len(),
            b.and_then(|b| b.exit_code),
            b.and_then(|b| b.duration_ms).is_some(),
        )
    });
    assert_eq!(block_count, 1);
    assert_eq!(exit_code, Some(0));
    assert!(has_dur);

    // Cmd+Shift+C copies only the last command's output.
    vcx.simulate_keystrokes("cmd-shift-c");
    let copied = vcx
        .update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()))
        .expect("clipboard should hold command output");
    assert_eq!(copied, "RESULT_LINE_1\nRESULT_LINE_2");
}

#[gpui::test]
async fn clipboard_image_paste_saves_temp_png_and_inserts_path(cx: &mut TestAppContext) {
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

    let fake_png = gpui::Image::from_bytes(
        gpui::ImageFormat::Png,
        b"\x89PNG\r\n\x1a\nFAKE".to_vec(),
    );
    vcx.update(|_, cx| {
        cx.write_to_clipboard(gpui::ClipboardItem {
            entries: vec![gpui::ClipboardEntry::Image(fake_png)],
        });
    });

    vcx.simulate_keystrokes("cmd-v");
    let text = wait_for(&view, &mut vcx, "kiriterm-paste-");
    assert!(text.contains("kiriterm-paste-") && text.contains(".png"), "screen was:\n{text}");

    // Clean up the temporary pasted PNG file.
    if let Some(tok) = text
        .split_whitespace()
        .find(|t| t.contains("kiriterm-paste-") && t.ends_with(".png"))
    {
        let p = std::path::Path::new(tok.trim_matches('\''));
        assert!(p.is_file(), "pasted image file should exist at {}", p.display());
        let _ = std::fs::remove_file(p);
    }
}

#[test]
fn parse_file_target_resolves_relative_path_line_and_col() {
    let repo_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let row = "error at src/main.rs:42:10 in build";
    let col = row.find("src/main.rs").unwrap() + 4;
    let target = crate::term::parse_file_target_at(row, col, Some(repo_dir));
    assert_eq!(
        target,
        Some(crate::term::ClickTarget::File {
            path: repo_dir.join("src/main.rs"),
            line: Some(42),
            col: Some(10),
        })
    );

    // Non-existent paths should not match.
    let fake_row = "version v0.3.0 released in foo/bar/nope.rs:1";
    let fake_col = fake_row.find("foo/bar").unwrap() + 2;
    assert_eq!(
        crate::term::parse_file_target_at(fake_row, fake_col, Some(repo_dir)),
        None
    );
}

#[test]
fn find_url_at_handles_punctuation_box_borders_and_shortcuts() {
    // Japanese parens + trailing punctuation.
    let jp = "公開URL（https://github.com/seiei-n/kiriterm/releases/tag/v0.3.0）です";
    let idx = jp[..jp.find("https://").unwrap()].chars().count() + 10;
    let (url, _, _) = crate::term::find_url_at(jp, idx).expect("should match URL in Japanese parens");
    assert_eq!(url, "https://github.com/seiei-n/kiriterm/releases/tag/v0.3.0");

    // Box-drawing border and backticks.
    let boxed = "│`https://example.com/a?x=1&y=2`│";
    let idx = boxed[..boxed.find("https://").unwrap()].chars().count() + 5;
    let (url, _, _) = crate::term::find_url_at(boxed, idx).expect("should match URL in box/backticks");
    assert_eq!(url, "https://example.com/a?x=1&y=2");

    // Balanced parentheses preserved (Wikipedia style), unmatched trailing ')' trimmed.
    let wiki = "(see https://en.wikipedia.org/wiki/Rust_(programming_language)).";
    let idx = wiki[..wiki.find("https://").unwrap()].chars().count() + 12;
    let (url, _, _) = crate::term::find_url_at(wiki, idx).expect("should preserve balanced parens");
    assert_eq!(url, "https://en.wikipedia.org/wiki/Rust_(programming_language)");

    // www. and localhost:port shortcuts.
    let www = "visit www.example.com/docs today";
    let idx = www.find("www.").unwrap() + 3;
    let (url, _, _) = crate::term::find_url_at(www, idx).expect("should match www.");
    assert_eq!(url, "https://www.example.com/docs");

    let local = "listening on localhost:3000/api/health!";
    let idx = local.find("localhost:").unwrap() + 4;
    let (url, _, _) = crate::term::find_url_at(local, idx).expect("should match localhost:port");
    assert_eq!(url, "http://localhost:3000/api/health");

    // UTF-8 percent encoding for macOS open.
    assert_eq!(
        crate::macos::sanitize_url_for_open("https://ja.wikipedia.org/wiki/霧?q=a%20b"),
        "https://ja.wikipedia.org/wiki/%E9%9C%A7?q=a%20b"
    );
}

#[gpui::test]
async fn target_span_at_resolves_soft_wrapped_url_across_rows(cx: &mut TestAppContext) {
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
    std::thread::sleep(Duration::from_millis(80));
    vcx.run_until_parked();

    let long_url = "https://github.com/seiei-n/kiriterm/releases/tag/v0.3.0-long-url";
    let (r1, r2) = view.update(&mut vcx, |view, cx| {
        let session = view.tabs[0].active_session();
        session.update(cx, |s, cx| {
            s.resize(30, 10, 10.0, 20.0, 1.0);
            s.feed(format!("\x1b[2J\x1b[H{long_url}").as_bytes(), cx);
        });
        let bounds = gpui::Bounds::new(point(px(0.0), px(0.0)), gpui::size(px(300.0), px(200.0)));
        let s = session.read(cx);
        // Click row 0, col 5 (first wrapped line) and row 1, col 5 (second wrapped line).
        let t1 = s.target_span_at(point(px(55.0), px(10.0)), bounds);
        let t2 = s.target_span_at(point(px(55.0), px(30.0)), bounds);
        (t1, t2)
    });

    let (t1, spans1) = r1.expect("row 0 click should resolve full wrapped URL");
    let (t2, spans2) = r2.expect("row 1 click should resolve full wrapped URL");
    assert_eq!(t1, crate::term::ClickTarget::Url(long_url.to_string()));
    assert_eq!(t2, crate::term::ClickTarget::Url(long_url.to_string()));
    assert!(spans1.len() >= 2, "wrapped URL should span multiple rows: {spans1:?}");
    assert_eq!(spans1, spans2);
}

#[gpui::test]
async fn vertical_sidebar_resizes_terminal_width_and_cols(cx: &mut TestAppContext) {
    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    cx.executor().allow_parking();
    cx.update(|cx| crate::app::bind_keys(cx));
    let window = cx
        .update(|cx| {
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(gpui::WindowBounds::Windowed(gpui::Bounds::new(
                        point(px(0.0), px(0.0)),
                        gpui::size(px(1000.0), px(680.0)),
                    ))),
                    ..Default::default()
                },
                |window, cx| {
                    let view = cx.new(|cx| AppView::new(test_cli(), window, cx));
                    view.update(cx, |view, cx| view.start(window, cx));
                    view
                },
            )
        })
        .await
        .unwrap();
    let mut vcx = VisualTestContext::from_window(window.into(), cx);
    let view = window.root(&mut vcx).unwrap();
    let _ = vcx.refresh();
    vcx.run_until_parked();

    let (width_closed, cols_closed) = view.read_with(&vcx, |view, cx| {
        let pane_id = view.tabs[0].active_pane;
        let w = f32::from(view.pane_bounds(pane_id).size.width);
        let cols = view.tabs[0].active_session().read(cx).cols;
        (w, cols)
    });

    // Open vertical sidebar (220px wide): terminal bounds and cols must shrink.
    vcx.simulate_keystrokes("cmd-shift-b");
    let _ = vcx.refresh();
    vcx.run_until_parked();

    let (width_open, cols_open) = view.read_with(&vcx, |view, cx| {
        let pane_id = view.tabs[0].active_pane;
        let w = f32::from(view.pane_bounds(pane_id).size.width);
        let cols = view.tabs[0].active_session().read(cx).cols;
        (w, cols)
    });

    assert!(
        width_open < width_closed - 200.0,
        "terminal width should shrink by ~220px when sidebar opens: closed={width_closed}, open={width_open}"
    );
    assert!(
        cols_open < cols_closed,
        "terminal cols should shrink when sidebar opens: closed={cols_closed}, open={cols_open}"
    );

    // Close sidebar: width and cols should restore.
    vcx.simulate_keystrokes("cmd-shift-b");
    let _ = vcx.refresh();
    vcx.run_until_parked();

    let (width_restored, cols_restored) = view.read_with(&vcx, |view, cx| {
        let pane_id = view.tabs[0].active_pane;
        let w = f32::from(view.pane_bounds(pane_id).size.width);
        let cols = view.tabs[0].active_session().read(cx).cols;
        (w, cols)
    });
    assert!((width_restored - width_closed).abs() < 2.0);
    assert_eq!(cols_restored, cols_closed);
}

#[gpui::test]
async fn streaming_japanese_utf8_split_across_chunks_never_corrupts(cx: &mut TestAppContext) {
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
    std::thread::sleep(Duration::from_millis(80));
    vcx.run_until_parked();

    let sample = "日本語のストリーミング表示テスト：漢字・ひらがな・カタカナ・絵文字🚀";
    let payload = format!("\x1b[2J\x1b[H\x1b[38;2;200;220;255m{sample}\x1b[0m");
    view.update(&mut vcx, |view, cx| {
        let session = view.tabs[0].active_session();
        session.update(cx, |s, cx| {
            s.resize(100, 10, 10.0, 20.0, 1.0);
            // Feed 2 bytes at a time so every 3-byte Japanese character is split.
            for chunk in payload.as_bytes().chunks(2) {
                s.feed(chunk, cx);
            }
        });
    });
    let screen = screen_text(&view, &mut vcx);
    assert!(
        !screen.contains('\u{FFFD}'),
        "screen must not contain U+FFFD replacement chars:\n{screen}"
    );
    assert!(
        screen.contains(sample),
        "screen should preserve complete Japanese text:\n{screen}"
    );
}
