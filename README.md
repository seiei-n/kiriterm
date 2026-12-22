# KiriTerm

An **iTerm2-compatible macOS terminal emulator** built with [GPUI](https://www.gpui.rs/) (Zed's GPU-accelerated UI framework) and [rio-vt](https://crates.io/crates/rio-vt).

*[日本語 README はこちら](README.ja.md)*

> **Why KiriTerm?**
> Existing GPUI-based terminals lacked deep iTerm2 compatibility — inline images (`OSC 1337`), native `tmux -CC` control mode, iTerm2 profile & `.itermcolors` imports, annotations, shell integration marks, and iTerm2 keymaps. KiriTerm brings GPU-accelerated rendering together with a low-friction migration path from iTerm2.

## Highlights

- **GPU-accelerated rendering with GPUI** — crisp text shaping, 24-bit truecolor, Nerd Font auto-fallback (Mono variants prioritized), emoji & CJK wide glyphs, and full Japanese/CJK IME inline preedit.
- **Drop-in iTerm2 compatibility**
  - **Automatic iTerm2 profile import** from `com.googlecode.iterm2.plist` and `DynamicProfiles/*.json` (fonts resolved via CoreText, colors, scrollback, Option key, badges, custom commands, working directories).
  - **`.itermcolors` color presets**, runtime `OSC 1337;SetColors`, `OSC 9;4` tab progress bars, `OSC 1337;Badge`, and `OSC 8` clickable hyperlinks.
  - **Inline graphics**: `OSC 1337` images (`File=` & `MultipartFile` / `FilePart` / `FileEnd`), plus Sixel and Kitty graphics via `rio-vt`.
  - **Shell integration**: `OSC 133` prompt/command marks (`A`/`B`/`C`/`D`) and `OSC 1337` `SetMark`, `CurrentDir`, `RemoteHost`, `SetUserVar`, `Copy`, `CopyToClipboard`/`EndCopy`, `AddAnnotation`/`AddHiddenAnnotation`, `RequestAttention` (Dock bounce + background tab indicator), and `OSC 9`/`777` native macOS notifications.
- **Native `tmux -CC` control-mode integration**
  - Mirrors tmux windows as native tabs and splits as native panes while preserving all other non-tmux tabs.
  - Restores pre-existing pane contents, scrollback, ANSI colors, and cursor position on attach via `capture-pane -p -e`.
  - Translates native shortcuts (`Cmd+T`, `Cmd+D`, `Cmd+Shift+D`, `Cmd+W`, pane/tab switching, resizes) into tmux control commands.
- **Modern macOS desktop ergonomics**
  - **Multiple windows (`Cmd+N`)**, tabs, split panes with draggable dividers, scrollback regex search (`Cmd+F`, IME-aware), right-click context menu, copy-on-select, and scrollbar dragging.
  - **Frosted glass transparency & blur** (`NSVisualEffectView`), configurable live from the **GUI Settings overlay (`Cmd+,`)**.
  - **Global hotkey window** (`hotkey = "alt+space"`) to toggle KiriTerm from anywhere.

## iTerm2 Compatibility Matrix

| Feature | Status |
|---|---|
| `OSC 1337` inline images (`File=`, PNG/JPEG/GIF/WebP/BMP) | Supported (grid-aligned, scroll & resize tracking) |
| `OSC 1337` multipart transfers (`MultipartFile` / `FilePart` / `FileEnd`) | Supported |
| `OSC 1337` `SetMark` & `OSC 133` `A`/`B`/`C`/`D` | Supported (gutter + scrollbar marks, `Cmd+↑/↓` jump, exit codes) |
| `OSC 1337` `CurrentDir` / `RemoteHost` / `SetUserVar` | Supported |
| `OSC 1337` `ClearScrollback` / `Copy` / `CopyToClipboard`…`EndCopy` | Supported |
| `OSC 1337` `AddAnnotation` / `AddHiddenAnnotation` / `AddNote` | Supported (gutter markers, underlines, popups) |
| `OSC 1337` `Badge` / `HighlightCursorLine` / `CursorShape` | Supported |
| `OSC 1337` `SetColors` (`fg`/`bg`/`tab=`/ANSI) & `OSC 9;4` progress | Supported |
| `OSC 1337` `Capabilities` / `ReportCellSize` / `ReportVariable` / `StealFocus` | Supported |
| `OSC 1337` `RequestAttention` & `OSC 9` / `OSC 777` notifications | Supported (Dock bounce, tab dot, macOS notifications) |
| `.itermcolors` presets & iTerm2 profile import | Supported |
| `tmux -CC` control mode | Supported (window/pane mirroring, attach screen restore) |
| `OSC 8` hyperlinks, `OSC 52` clipboard, Sixel & Kitty graphics | Supported |

## Requirements & Build

- **macOS 14+** (Apple Silicon)
- **Rust** (pinned via `rust-toolchain.toml`)
- **Xcode** and the **Metal Toolchain** (`xcodebuild -downloadComponent MetalToolchain`)

```sh
# Run directly
cargo run
cargo run -- --opacity 0.85 --blur
cargo run -- --theme ~/Downloads/SolarizedDark.itermcolors
cargo run -- -d ~/src

# Run the full test suite (56 unit, E2E, and live tmux integration tests)
cargo test

# Build KiriTerm.app bundle (ad-hoc signed by default)
scripts/bundle.sh release
cp -R target/KiriTerm.app /Applications/

# Optional: expose `kiriterm` on your PATH
mkdir -p ~/.local/bin
printf '#!/bin/sh\nexec "/Applications/KiriTerm.app/Contents/MacOS/kiriterm" "$@"\n' > ~/.local/bin/kiriterm
chmod +x ~/.local/bin/kiriterm
```

### Code Signing & Notarization (for distribution)

```sh
CODESIGN_IDENTITY="Developer ID Application: Your Name (TEAMID)" \
NOTARY_PROFILE="kiriterm-notary" \
scripts/release.sh
```

Store credentials beforehand via `xcrun notarytool store-credentials <profile> ...`.

## Configuration

Settings live in `~/.config/kiriterm/config.toml` and can also be edited live via **`Cmd+,`** (or `kiriterm --settings`):

```toml
font_family = "Menlo"            # e.g. "FiraCode Nerd Font Mono"
font_fallbacks = []              # Installed Nerd Fonts are auto-detected
font_size = 13.0
line_height = 1.25
theme = "iterm2-dark"            # Or path to any .itermcolors file
option_as_meta = true
scrollback = 10000
shell_integration = true
shell = "/bin/zsh"
cursor_blink = true
copy_on_select = true
default_directory = "~/src"
padding = 8.0
use_iterm2_profiles = true       # Auto-import iTerm2 profiles
profile = "default"              # Default profile (KiriTerm or iTerm2 name)
hotkey = "alt+space"             # Global hotkey toggle (optional)
background_opacity = 1.0         # 0.2..=1.0
background_blur = false          # Frosted glass blur

[profiles.dev]
font_family = "FiraCode Nerd Font Mono"
font_size = 15.0
theme = "~/Downloads/SolarizedDark.itermcolors"
scrollback = 20000
default_directory = "~/src"
```

### CLI Options

```
--profile <NAME>              Profile to use for the first tab
--list-profiles               List available profiles (including iTerm2's)
--hotkey <COMBO>              Global hotkey to show/hide window (e.g. 'alt+space')
--settings                    Open the settings overlay on launch
--opacity <0.2-1.0>           Terminal background opacity
--blur                        Blur behind translucent window
--theme <NAME|PATH>           Theme name or .itermcolors file path
--font-family <NAME>          Monospace font family
--font-size <PX>              Font size in pixels
-d, --working-directory <DIR> Start directory
-e, --command <CMD> [ARGS...] Run a command instead of the login shell
-h, --help / -V, --version
```

## Key Bindings

| Shortcut | Action |
|---|---|
| `Cmd+N` | New window |
| `Cmd+T` | New tab |
| `Cmd+D` / `Cmd+Shift+D` | Split pane vertically / horizontally |
| `Cmd+W` | Close active pane (or tab if last pane) |
| `Cmd+Shift+W` | Close tab |
| `Cmd+Option+Arrow` | Focus pane in direction |
| `Cmd+[` / `Cmd+]` | Previous / next pane |
| `Cmd+Shift+[` / `]` / `Ctrl+Tab` | Previous / next tab |
| `Cmd+1..9` | Select tab |
| `Cmd+C` / `Cmd+V` | Copy / paste (bracketed-paste aware) |
| `Cmd+K` | Clear screen and scrollback |
| `Cmd+F` | Regex search (`Enter`/`↓`/`Cmd+G` next, `Shift+Enter`/`↑`/`Cmd+Shift+G` prev, `Esc` close) |
| `Cmd+,` | Open settings overlay |
| `Cmd+=` / `Cmd+-` / `Cmd+0` | Increase / decrease / reset font size |
| `Cmd+↑` / `Cmd+↓` | Jump to previous / next prompt mark |
| `Cmd+←` / `Cmd+→` / `Cmd+⌫` | Line start (`Ctrl-A`) / end (`Ctrl-E`) / kill to start (`Ctrl-U`) |
| `Option+←` / `Option+→` / `Option+⌫` | Word back (`Esc b`) / forward (`Esc f`) / kill word (`Ctrl-W`) |
| `Shift+Enter` | Insert newline (`ESC CR`, for TUI apps like Claude Code) |

## Shell Integration

- **zsh**: Automatically bootstrapped via `ZDOTDIR` without modifying your dotfiles (`~/.config/kiriterm/shell-integration/kiriterm.zsh`).
- **bash**: Add `source ~/.config/kiriterm/shell-integration/kiriterm.bash` to `~/.bashrc`.
- **fish**: Add `source ~/.config/kiriterm/shell-integration/kiriterm.fish` to `~/.config/fish/config.fish`.
- Official iTerm2 shell integration scripts (`iterm2_shell_integration.zsh`) also work out of the box.

## Architecture

```
src/
  main.rs              Entry point, CLI parsing, actions, menus, window creation
  macos.rs             Native macOS notifications (OSC 9/777) and Dock attention
  app/
    mod.rs             Root AppView, tabs/panes/input/IME, shared global hotkey
    layout.rs          Binary split-pane LayoutNode, Tab, Pane
    profile.rs         Profile resolution, Nerd Font fallback detection
    tmux_ui.rs         tmux -CC integration (tab isolation, attach screen restore)
    search.rs          Scrollback regex search (Cmd+F)
    settings.rs        Live GUI settings overlay (Cmd+,)
    render_ui.rs       Tab bar, context menu, split panes rendering
    tests.rs           GPUI E2E and live tmux integration tests
  config.rs            TOML configuration
  theme.rs             Theme and .itermcolors parser
  iterm2.rs            Order-preserving streaming OSC 1337 / 133 / 9 filter
  iterm_profiles.rs    iTerm2 plist / DynamicProfiles importer & CoreText lookup
  hotkey.rs            Global hotkey string parser
  tmux.rs              tmux control-mode protocol & layout parser
  shell_integration.rs Bundled shell integration installer & zsh bootstrap
  term/
    mod.rs             PTY session (batched reads, rio-vt, on-demand blink)
    input.rs           GPUI Keystroke -> xterm / iTerm2 / Kitty keyboard encoding
    render.rs          GPUI terminal painter (text runs, images, search binary search)
```

## License

Dual-licensed under either [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.
