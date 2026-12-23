mod app;
mod config;
mod hotkey;
mod iterm2;
mod iterm_profiles;
mod macos;
mod session;
mod shell_integration;
mod term;
mod theme;
mod tmux;
mod updater;

use std::path::PathBuf;

use gpui::prelude::*;
use gpui::*;

use app::{AppView, CliOptions, GlobalHotkeyState};
use config::Config;
use session::{SavedSession, SavedWindow};

actions!(
    kiriterm,
    [
        NewWindow,
        NewTab,
        CloseTab,
        ClosePane,
        SplitRight,
        SplitDown,
        ZoomPane,
        PreviousPane,
        NextPane,
        Copy,
        CopyLastOutput,
        Paste,
        ClearBuffer,
        IncreaseFontSize,
        DecreaseFontSize,
        ResetFontSize,
        PreviousTab,
        NextTab,
        Find,
        ToggleSidebar,
        OpenCommandPalette,
        OpenSettings,
        CheckForUpdates,
        MinimizeWindow,
        ZoomWindow,
        ToggleFullScreen,
        Quit,
    ]
);

/// Open a KiriTerm window restored from a saved session snapshot.
pub fn open_saved_window(saved: SavedWindow, cli: CliOptions, cx: &mut App) {
    let bounds = Bounds::new(
        point(px(saved.x), px(saved.y)),
        size(
            px(saved.width.clamp(320.0, 6000.0)),
            px(saved.height.clamp(200.0, 4000.0)),
        ),
    );
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: Some(TitlebarOptions {
            title: Some("KiriTerm".into()),
            appears_transparent: true,
            traffic_light_position: Some(point(px(12.0), px(12.0))),
        }),
        app_owns_titlebar_drag: true,
        ..Default::default()
    };
    cx.open_window(options, move |window, cx| {
        let view = cx.new(|cx| AppView::new(cli, window, cx));
        view.update(cx, |view, cx| view.start_from_saved(saved, window, cx));
        view
    })
    .detach_and_log_err(cx);
}

/// Catch SIGHUP with a no-op handler in GUI mode so closing a parent terminal
/// (such as iTerm2 when launching `kiriterm` from a shell) does not terminate
/// KiriTerm. Unlike `SIG_IGN`, a caught signal handler is reset to `SIG_DFL`
/// across `execve()`, so spawned child shells keep standard SIGHUP semantics.
#[cfg(unix)]
fn shield_gui_from_parent_sighup() {
    const SIGHUP: i32 = 1;
    extern "C" fn ignore_sighup(_: i32) {}
    unsafe extern "C" {
        fn signal(sig: i32, handler: extern "C" fn(i32)) -> usize;
    }
    unsafe {
        signal(SIGHUP, ignore_sighup);
    }
}

#[cfg(not(unix))]
fn shield_gui_from_parent_sighup() {}
/// Open a new KiriTerm terminal window. When other windows are already open,
/// cascades the new window slightly down-right so it doesn't completely hide
/// the existing window.
pub fn open_terminal_window(cli: CliOptions, cx: &mut App) {
    let existing = cx.windows().len();
    let offset = px((existing % 8) as f32 * 24.0);
    let mut bounds = Bounds::centered(None, size(px(1000.0), px(680.0)), cx);
    bounds.origin.x += offset;
    bounds.origin.y += offset;
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: Some(TitlebarOptions {
            title: Some("KiriTerm".into()),
            appears_transparent: true,
            traffic_light_position: Some(point(px(12.0), px(12.0))),
        }),
        app_owns_titlebar_drag: true,
        ..Default::default()
    };
    cx.open_window(options, move |window, cx| {
        let view = cx.new(|cx| AppView::new(cli, window, cx));
        view.update(cx, |view, cx| view.start(window, cx));
        view
    })
    .detach_and_log_err(cx);
}

fn print_help() {
    println!(
        "KiriTerm {} — an iTerm2-compatible macOS terminal emulator built with GPUI

USAGE:
    kiriterm [OPTIONS] [-- COMMAND [ARGS...]]

OPTIONS:
    --profile <NAME>            Profile to use for the first tab (KiriTerm
                                [profiles.*] or an imported iTerm2 profile)
    --list-profiles             List available profiles (including iTerm2's)
    --hotkey <COMBO>            Global hotkey to show/hide the window
                                (e.g. 'alt+space', 'cmd+alt+g')
    --settings                  Open the settings overlay on launch
    --opacity <0.2-1.0>         Terminal background opacity (translucent window)
    --blur                      Blur the content behind the window
    --theme <NAME|PATH>         Theme name (iterm2-dark) or a path to an
                                iTerm2 .itermcolors color preset
    --font-family <NAME>        Monospace font family (default: Menlo)
    --font-size <PX>            Font size in pixels (default: 13)
    -d, --working-directory <DIR>  Start directory
    -e, --command <CMD> [ARGS...]  Run a command instead of the login shell
    --check-update              Check GitHub Releases for a newer version
    --update                    Download and install the latest KiriTerm.app
    -h, --help                  Show this help
    -V, --version               Show version

CONFIG:
    ~/.config/kiriterm/config.toml

KEY BINDINGS (iTerm2-style defaults):
    Cmd+N                       New window
    Cmd+T / Cmd+W               New tab / close pane or tab
    Cmd+Shift+P                 Command palette
    Cmd+Shift+B                 Toggle vertical tab sidebar
    Cmd+Shift+C                 Copy last command output (OSC 133)
    Cmd+Shift+Enter             Toggle zoom on active split pane
    Cmd+Shift+[ / ]             Previous / next tab
    Cmd+1..9                    Select tab
    Cmd+C / Cmd+V               Copy / paste (bracketed paste aware)
    Cmd+K                       Clear buffer
    Cmd+= / Cmd+- / Cmd+0       Font bigger / smaller / reset
    Cmd+Up / Cmd+Down           Jump to previous / next prompt mark
    Cmd+Left / Cmd+Right        Beginning / end of line (Ctrl-A / Ctrl-E)
    Cmd+Backspace               Kill to line start (Ctrl-U)
    Option as Meta (ESC prefix), Option+Left/Right = Esc b/f, Option+Delete = Ctrl-W

ITERM2 COMPATIBILITY:
    OSC 1337 inline images (File=, MultipartFile/FilePart/FileEnd), SetMark,
    CurrentDir, RemoteHost, SetUserVar, ShellIntegrationVersion,
    ClearScrollback, Copy, Badge, RequestAttention, HighlightCursorLine,
    CursorShape, Capabilities (feature reporting); OSC 133 shell integration
    marks (A/B/C/D) with prompt navigation and exit status; .itermcolors
    import; OSC 52 clipboard; Sixel and Kitty graphics; iTerm2 default keys.

VERSION: {}",
        env!("CARGO_PKG_VERSION"),
        env!("CARGO_PKG_VERSION")
    );
}

fn list_profiles() {
    let config = match Config::load() {
        Ok(c) => c,
        Err(err) => {
            eprintln!("kiriterm: {err:#}");
            Config::default()
        }
    };
    let mut names = vec!["default".to_string()];
    let mut extra: Vec<String> = config.profiles.keys().cloned().collect();
    extra.sort();
    names.extend(extra);
    if config.use_iterm2_profiles {
        for profile in iterm_profiles::load_iterm2_profiles() {
            if !names.contains(&profile.name) {
                names.push(profile.name);
            }
        }
    }
    let default = if names.contains(&config.profile) {
        config.profile.clone()
    } else {
        "default".to_string()
    };
    for name in names {
        if name == default {
            println!("{name} (default)");
        } else {
            println!("{name}");
        }
    }
}

fn main() {
    let mut cli = CliOptions::default();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                print_help();
                return;
            }
            "-V" | "--version" => {
                println!("kiriterm {}", env!("CARGO_PKG_VERSION"));
                return;
            }
            "--profile" => {
                cli.profile = args.next();
            }
            "--list-profiles" => {
                list_profiles();
                return;
            }
            "--check-update" => {
                match updater::check_for_updates() {
                    Ok(updater::UpdateCheck::UpToDate { current }) => {
                        println!("KiriTerm {current} is up to date.");
                    }
                    Ok(updater::UpdateCheck::Available(rel)) => {
                        println!(
                            "Update available: KiriTerm {} (current: {})\nRelease: {}\nRun `kiriterm --update` to install.",
                            rel.version,
                            updater::CURRENT_VERSION,
                            rel.html_url
                        );
                    }
                    Err(err) => {
                        eprintln!("kiriterm: {err:#}");
                        std::process::exit(1);
                    }
                }
                return;
            }
            "--update" => {
                match updater::check_for_updates() {
                    Ok(updater::UpdateCheck::UpToDate { current }) => {
                        println!("KiriTerm {current} is already up to date.");
                    }
                    Ok(updater::UpdateCheck::Available(rel)) => {
                        println!("Downloading KiriTerm {}…", rel.version);
                        match updater::install_update(&rel) {
                            Ok(path) => {
                                println!(
                                    "Updated {} to KiriTerm {}. Restart KiriTerm to use the new version.",
                                    path.display(),
                                    rel.version
                                );
                            }
                            Err(err) => {
                                eprintln!("kiriterm: {err:#}");
                                std::process::exit(1);
                            }
                        }
                    }
                    Err(err) => {
                        eprintln!("kiriterm: {err:#}");
                        std::process::exit(1);
                    }
                }
                return;
            }
            "--hotkey" => {
                cli.hotkey = args.next();
            }
            "--settings" => {
                cli.open_settings = true;
            }
            "--opacity" => {
                cli.background_opacity = args.next().and_then(|s| s.parse::<f32>().ok());
            }
            "--blur" => {
                cli.background_blur = Some(true);
            }
            "--theme" => {
                cli.theme = args.next();
            }
            "--font-family" => {
                cli.font_family = args.next();
            }
            "--font-size" => {
                cli.font_size = args.next().and_then(|s| s.parse::<f32>().ok());
            }
            "-d" | "--working-directory" | "--cwd" => {
                cli.cwd = args.next().map(PathBuf::from);
            }
            "-e" | "--command" | "--" => {
                let command: Vec<String> = args.collect();
                if !command.is_empty() {
                    cli.command = Some(command);
                }
                break;
            }
            other => {
                eprintln!("kiriterm: unknown argument '{other}'\n");
                print_help();
                std::process::exit(2);
            }
        }
    }

    shield_gui_from_parent_sighup();
    let app = gpui_platform::application();
    app.run(move |cx| {
        cx.on_action(|_: &Quit, cx| {
            app::save_all_windows(cx);
            cx.quit();
        });
        cx.on_app_quit(|cx| {
            app::save_all_windows(cx);
            async {}
        })
        .detach();
        cx.on_action(|_: &NewWindow, cx| {
            // Inherit the active window's working directory if available.
            let cwd = cx
                .active_window()
                .and_then(|handle| handle.downcast::<AppView>())
                .and_then(|handle| handle.read_with(cx, |view, cx| view.active_cwd(cx)).ok())
                .flatten();
            open_terminal_window(CliOptions { cwd, ..Default::default() }, cx);
        });
        app::bind_keys(cx);
        let initial_config = Config::load().unwrap_or_default();
        let initial_hotkey = cli.hotkey.clone().or_else(|| initial_config.hotkey.clone());
        GlobalHotkeyState::init(initial_hotkey.as_deref(), cx);
        cx.set_menus([
            Menu::new("KiriTerm").items([
                MenuItem::action("Settings…", OpenSettings),
                MenuItem::action("Check for Updates…", CheckForUpdates),
                MenuItem::separator(),
                MenuItem::action("Quit KiriTerm", Quit),
            ]),
            Menu::new("Shell").items([
                MenuItem::action("New Window", NewWindow),
                MenuItem::action("New Tab", NewTab),
                MenuItem::action("Close Pane", ClosePane),
                MenuItem::action("Close Tab", CloseTab),
                MenuItem::separator(),
                MenuItem::action("Split Vertically", SplitRight),
                MenuItem::action("Split Horizontally", SplitDown),
                MenuItem::action("Zoom Pane", ZoomPane),
                MenuItem::separator(),
                MenuItem::action("Previous Pane", PreviousPane),
                MenuItem::action("Next Pane", NextPane),
                MenuItem::separator(),
                MenuItem::action("Clear Buffer", ClearBuffer),
            ]),
            Menu::new("Edit").items([
                MenuItem::action("Copy", Copy),
                MenuItem::action("Copy Last Command Output", CopyLastOutput),
                MenuItem::action("Paste", Paste),
                MenuItem::separator(),
                MenuItem::action("Find…", Find),
            ]),
            Menu::new("View").items([
                MenuItem::action("Command Palette…", OpenCommandPalette),
                MenuItem::action("Toggle Sidebar", ToggleSidebar),
                MenuItem::separator(),
                MenuItem::action("Increase Font Size", IncreaseFontSize),
                MenuItem::action("Decrease Font Size", DecreaseFontSize),
                MenuItem::action("Reset Font Size", ResetFontSize),
            ]),
            Menu::new("Window").items([
                MenuItem::action("Minimize", MinimizeWindow),
                MenuItem::action("Zoom", ZoomWindow),
                MenuItem::separator(),
                MenuItem::action("Toggle Full Screen", ToggleFullScreen),
            ]),
        ]);

        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();

        let explicit_launch =
            cli.command.is_some() || cli.cwd.is_some() || cli.profile.is_some();
        let restored = if !explicit_launch && initial_config.restore_session {
            match SavedSession::load() {
                Ok(Some(saved)) if !saved.windows.is_empty() => {
                    for win in saved.windows {
                        open_saved_window(win, cli.clone(), cx);
                    }
                    true
                }
                Ok(_) => false,
                Err(err) => {
                    eprintln!("kiriterm: failed to restore session: {err:#}");
                    false
                }
            }
        } else {
            false
        };
        if !restored {
            open_terminal_window(cli.clone(), cx);
        }
        cx.activate(true);
    });
}
