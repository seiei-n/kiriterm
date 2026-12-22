<p align="center">
  <img src="assets/icon-1024.png" width="120" height="120" alt="KiriTerm icon" />
</p>

<h1 align="center">KiriTerm</h1>

<p align="center">
  <strong>A GPU-accelerated macOS terminal emulator with deep iTerm2 compatibility.</strong><br />
  <sub><em>Kiri (霧 / 切り)</em> — frosted glass &amp; crisp split panes, powered by <a href="https://www.gpui.rs/">GPUI</a> and <a href="https://crates.io/crates/rio-vt">rio-vt</a>.</sub>
</p>

<p align="center">
  <a href="https://github.com/seiei-n/kiriterm/actions/workflows/ci.yml"><img src="https://github.com/seiei-n/kiriterm/actions/workflows/ci.yml/badge.svg" alt="CI" /></a>
  <img src="https://img.shields.io/badge/macOS-14%2B%20Apple%20Silicon-black?logo=apple&logoColor=white" alt="macOS 14+ Apple Silicon" />
  <img src="https://img.shields.io/badge/built%20with-Rust%20%2B%20GPUI-DEA584?logo=rust&logoColor=white" alt="Rust + GPUI" />
  <a href="LICENSE-MIT"><img src="https://img.shields.io/badge/license-MIT%20%2F%20Apache--2.0-blue" alt="License" /></a>
</p>

<p align="center">
  <a href="#features">Features</a> •
  <a href="#benchmarks">Benchmarks</a> •
  <a href="#quick-start">Quick Start</a> •
  <a href="#configuration">Configuration</a> •
  <a href="#key-bindings">Key Bindings</a> •
  <a href="README.ja.md">日本語</a>
</p>

---

## Features

### Drop-in iTerm2 Compatibility
Switch without giving up your workflow. KiriTerm automatically imports your existing **iTerm2 profiles** (`com.googlecode.iterm2.plist` & `DynamicProfiles/*.json`), loads **`.itermcolors`** themes, and implements iTerm2's proprietary `OSC 1337` & `OSC 133` protocols — inline images (`imgcat`), prompt marks, annotations, badges, dynamic colors, clipboard capture, and default macOS keymaps.

### Native `tmux -CC` Control Mode
Run `tmux -CC` and get native tabs for tmux windows and native split panes for tmux splits — while keeping all your other non-tmux tabs untouched. Attaching to an existing session automatically restores pane contents, scrollback, ANSI colors, and cursor position via `capture-pane -p -e`.

### GPU-Accelerated Rendering & Craft
Built on Zed's [GPUI](https://www.gpui.rs/) framework with batched PTY I/O, on-demand cursor blink, and binary-searched search overlays:
- **24-bit truecolor**, bold/italic/curly underline/strikethrough, dim, inverse
- **Automatic Nerd Font fallback** (prioritizing Mono variants) + Emoji & CJK wide glyphs
- **Inline IME composition** for Japanese / CJK input with caret & underline at the cursor
- **Frosted glass translucency & blur** (`NSVisualEffectView`), tunable live in Settings
- **Low, bounded memory footprint** — ~**42 MB** physical footprint idle, ~**45 MB** (+3 MB) with a full 10,000-line scrollback ring
- **Inline graphics**: `OSC 1337` (single & multipart), Sixel, and Kitty graphics protocol

### Modern macOS Desktop Ergonomics
- **Unified macOS titlebar** with integrated tabs, live command status dots (running / succeeded / failed), and native window dragging
- **Vertical tab & workspace sidebar (`Cmd+Shift+B`)** — browse tabs with live **Git branch** (`.git/HEAD`, zero subprocess overhead), working directory, pane count, and command status dots
- **Command blocks (`OSC 133`)** — subtle right-aligned **duration & exit-status badges** (`✓ 1.4s` / `✗ 1 · 12s`) on every completed command, plus **one-key copy of the last command's output (`Cmd+Shift+C`)**
- **Built for CLI AI agents & daily coding** — paste macOS screenshots (`Cmd+V`) or drop files from Finder to insert shell-escaped paths directly into the terminal, and **`Cmd+Click` any `file:line[:col]`** compiler/test output to jump straight to that line in Zed / Cursor / VS Code
- **Multiple windows (`Cmd+N`)**, tabs, **draggable split panes**, **pane zoom (`Cmd+Shift+Enter`)**, and **inactive pane dimming**
- **Command Palette (`Cmd+Shift+P`)** — keyboard-first access to actions, open tabs, profiles, themes, and live toggles
- **Automatic session restoration** — saves open windows, tabs, split layouts/ratios, profiles, and working directories across restarts (`restore_session = true`)
- **Live GUI Settings (`Cmd+,`)** — tweak theme, font, opacity, blur, sidebar, inactive dim, notification threshold, hotkey, and profiles with instant preview
- **Global hotkey window** (`alt+space`, etc.) to summon or hide KiriTerm from anywhere
- **Scrollback regex search (`Cmd+F`)** with IME support, match counter, and auto-scroll
- **Smart macOS notifications** — automatic notifications + Dock bounce when background commands run longer than `notify_after_secs` (via `OSC 133`), plus `OSC 9` / `OSC 777` and `RequestAttention`
- **Built-in self-updater** — checks GitHub Releases automatically on launch (or via **KiriTerm → Check for Updates…**, Settings, or `kiriterm --update`), verifies code signature, swaps `KiriTerm.app` safely, and restarts

<details>
<summary><strong>Full iTerm2 &amp; Terminal Protocol Support Matrix</strong></summary>

| Protocol / Feature | Details |
|---|---|
| `OSC 1337` Inline Images (`File=`) | PNG / JPEG / GIF / WebP / BMP, grid-aligned, scroll & resize tracking |
| `OSC 1337` Multipart Images | `MultipartFile=` / `FilePart=` / `FileEnd` reassembly |
| `OSC 1337` `SetMark` & `OSC 133` `A`/`B`/`C`/`D` | Gutter & scrollbar marks, `Cmd+↑/↓` prompt navigation, exit status |
| `OSC 1337` `CurrentDir` / `RemoteHost` / `SetUserVar` | Working directory tracking, tab titles, session metadata |
| `OSC 1337` `Copy` & `CopyToClipboard`…`EndCopy` | Direct clipboard write & silent output capture |
| `OSC 1337` `AddAnnotation` / `AddHiddenAnnotation` | Gutter markers, range underlines, hover & immediate popups |
| `OSC 1337` `SetColors` & `OSC 9;4` Progress | Runtime palette/tab colors and tab progress bars (normal/error/pause/indeterminate) |
| `OSC 1337` `Badge` / `HighlightCursorLine` / `CursorShape` | Corner badge, cursor line highlight, block/beam/underline shapes |
| `OSC 1337` `Capabilities` / `ReportCellSize` / `ReportVariable` / `StealFocus` | Full feature reporting & session queries (`TERM_PROGRAM=iTerm.app`) |
| `OSC 1337` `RequestAttention` & `OSC 9` / `777` | Dock icon bounce (`Critical` / `Informational` / `Cancel`), tab dot, macOS notifications |
| `OSC 8` / `OSC 52` / Kitty Keyboard / Mouse | `Cmd+Click` links, clipboard sync, CSI u, X10/SGR/UTF-8 mouse, bracketed paste |
| Sixel & Kitty Graphics | Rendered natively via `rio-vt` |

</details>

---

## Benchmarks

End-to-end throughput measured in real GUI windows using DSR (`ESC[6n`) synchronization so the timer covers full PTY ingestion and VT processing, not just kernel buffer writes (Apple M5 Pro, median of 5 runs after warmup):

| Workload | KiriTerm | iTerm2 | vs iTerm2 |
|---|---:|---:|---:|
| ASCII flood (120k lines, 8.9 MB) | **50 ms** (178 MB/s) | 89 ms (101 MB/s) | **1.8× faster** |
| 24-bit Truecolor SGR (40k lines, 3.7 MB) | **20 ms** (186 MB/s) | 96 ms (38 MB/s) | **4.9× faster** |
| Mixed SGR Attributes (25k lines, 2.3 MB) | **12 ms** (181 MB/s) | 106 ms (22 MB/s) | **8.5× faster** |
| Japanese CJK + Emoji (40k lines, 3.9 MB) | **23 ms** (170 MB/s) | 388 ms (10 MB/s) | **16.9× faster** |

#### Memory Footprint

Measured with macOS `footprint` (`phys_footprint`, the same metric shown in Activity Monitor):

| State | Physical Footprint | RSS |
|---|---:|---:|
| KiriTerm (1 tab, idle) | **42 MB** | 106 MB |
| KiriTerm (1 tab, full 10,000-line scrollback) | **45 MB** (+3 MB) | 108 MB |

Because `rio-vt` stores cells in a fixed-size ring buffer without extra DOM/index layers, memory stays flat even during long sessions and heavy output (compared to typical long-running iTerm2 sessions that commonly grow to 150–400+ MB).

Reproduce on your own machine:

```sh
python3 scripts/bench.py compare --runs 5
# Or benchmark only the current terminal:
python3 scripts/bench.py run --runs 5
```

---

## Quick Start

### Install via Homebrew (Recommended)

```sh
brew install --cask seiei-n/tap/kiriterm
```

> **Note:** Until notarized with an Apple Developer ID certificate, if macOS Gatekeeper blocks the first launch, run:
> ```sh
> xattr -cr /Applications/KiriTerm.app
> ```

### Download `.dmg`

Grab the latest `KiriTerm-<version>-macos-arm64.dmg` from [GitHub Releases](https://github.com/seiei-n/kiriterm/releases/latest) and drag **KiriTerm.app** into **Applications**.

### Build from Source

Prerequisites: **macOS 14+** (Apple Silicon), **Rust** ([`rust-toolchain.toml`](rust-toolchain.toml)), **Xcode** + **Metal Toolchain** (`xcodebuild -downloadComponent MetalToolchain`).

```sh
git clone https://github.com/seiei-n/kiriterm.git
cd kiriterm

# Build KiriTerm.app and install to /Applications
scripts/bundle.sh release
cp -R target/KiriTerm.app /Applications/

# Optional: build a drag-and-drop .dmg
scripts/dmg.sh
```

### Run from Source

```sh
cargo run
cargo run -- --opacity 0.85 --blur
cargo run -- --theme ~/Downloads/SolarizedDark.itermcolors
cargo run -- -d ~/src
```

### Signing & Notarization

```sh
CODESIGN_IDENTITY="Developer ID Application: Your Name (TEAMID)" \
NOTARY_PROFILE="kiriterm-notary" \
scripts/release.sh
```

---

## Configuration

Open the built-in **Settings overlay (`Cmd+,`)** or edit `~/.config/kiriterm/config.toml`:

```toml
font_family = "Menlo"            # e.g. "FiraCode Nerd Font Mono"
font_fallbacks = []              # Installed Nerd Fonts are detected automatically
font_size = 13.0
line_height = 1.25
theme = "iterm2-dark"            # Or path to any .itermcolors preset
option_as_meta = true
scrollback = 10000
shell_integration = true
shell = "/bin/zsh"
cursor_blink = true
copy_on_select = true
default_directory = "~/src"
padding = 8.0
use_iterm2_profiles = true       # Auto-import iTerm2 profiles
profile = "default"              # Default profile (KiriTerm or iTerm2)
hotkey = "alt+space"             # Global hotkey toggle (optional)
background_opacity = 0.90        # 0.2..=1.0
background_blur = true           # Frosted glass blur
inactive_pane_dim = 0.22         # 0.0..=0.6 dimming on inactive split panes
notify_after_secs = 10           # Auto-notify long background commands (0 = off)
show_sidebar = false             # Show vertical tab & workspace sidebar (Cmd+Shift+B)
# editor = "zed"                 # Editor for Cmd+Click on file:line (auto-detected if unset)
auto_check_updates = true        # Check GitHub Releases on launch
restore_session = true           # Restore windows, tabs, splits & cwds on launch

[profiles.dev]
font_family = "FiraCode Nerd Font Mono"
font_size = 15.0
theme = "~/Downloads/SolarizedDark.itermcolors"
scrollback = 20000
default_directory = "~/src"
```

<details>
<summary><strong>CLI Options</strong></summary>

```text
--profile <NAME>              Profile for the initial tab (KiriTerm or iTerm2)
--list-profiles               List available profiles (including imported iTerm2 profiles)
--hotkey <COMBO>              Global hotkey to toggle window (e.g. 'alt+space')
--settings                    Open the settings overlay on launch
--opacity <0.2-1.0>           Terminal background opacity
--blur                        Blur behind translucent window
--theme <NAME|PATH>           Theme name or .itermcolors file path
--font-family <NAME>          Monospace font family
--font-size <PX>              Font size in pixels
-d, --working-directory <DIR> Start directory
-e, --command <CMD> [ARGS...] Run a command instead of the login shell
--check-update                Check GitHub Releases for a newer version
--update                      Download and install the latest KiriTerm.app
-h, --help / -V, --version
```

</details>

---

## Key Bindings

| Shortcut | Action |
|---|---|
| `Cmd+N` | New window |
| `Cmd+T` | New tab |
| `Cmd+D` / `Cmd+Shift+D` | Split pane vertically / horizontally |
| `Cmd+Shift+Enter` | Toggle zoom on active split pane |
| `Cmd+Shift+P` | Open Command Palette |
| `Cmd+Shift+B` | Toggle vertical tab & workspace sidebar |
| `Cmd+Shift+C` | Copy last command output (`OSC 133`) |
| `Cmd+W` / `Cmd+Shift+W` | Close active pane / close tab |
| `Cmd+Option+Arrow` | Move focus between panes directionally |
| `Cmd+[` / `Cmd+]` | Previous / next pane |
| `Cmd+Shift+[` / `]` · `Ctrl+Tab` | Previous / next tab |
| `Cmd+1..9` | Jump to tab |
| `Cmd+F` | Regex search (`Enter`/`↓`/`Cmd+G` next, `Shift+Enter`/`↑`/`Cmd+Shift+G` prev) |
| `Cmd+,` | Settings overlay |
| `Cmd+C` / `Cmd+V` | Copy / paste text, Finder files, or screenshots (saves temp PNG path) |
| `Cmd+K` | Clear buffer & scrollback |
| `Cmd+=` / `Cmd+-` / `Cmd+0` | Zoom font in / out / reset |
| `Cmd+↑` / `Cmd+↓` | Jump to previous / next prompt mark |
| `Cmd+←` / `Cmd+→` / `Cmd+⌫` | Line start (`Ctrl-A`) / end (`Ctrl-E`) / kill to start (`Ctrl-U`) |
| `Option+←` / `Option+→` / `Option+⌫` | Word back (`Esc b`) / forward (`Esc f`) / kill word (`Ctrl-W`) |
| `Shift+Enter` | Insert newline (`ESC CR`, for TUI apps such as Claude Code) |

---

## Shell Integration

- **zsh**: Bootstrapped automatically via `ZDOTDIR` — no changes to your dotfiles.
- **bash**: Add `source ~/.config/kiriterm/shell-integration/kiriterm.bash` to `~/.bashrc`.
- **fish**: Add `source ~/.config/kiriterm/shell-integration/kiriterm.fish` to `~/.config/fish/config.fish`.
- Official iTerm2 shell integration scripts also work out of the box.

---

## Development & Architecture

```sh
cargo test   # 70 unit, GPUI E2E, and live tmux integration tests
```

<details>
<summary><strong>Source Layout</strong></summary>

```text
src/
  main.rs              Entry point, CLI, actions, menus, multi-window launcher
  macos.rs             Native macOS notifications (OSC 9/777) & Dock attention
  app/
    mod.rs             Root AppView, tabs/panes/input/IME, shared global hotkey
    layout.rs          Binary split-pane tree (LayoutNode), Tab, Pane
    palette.rs         Command Palette (Cmd+Shift+P)
    profile.rs         Profile resolution & Nerd Font fallback detection
    tmux_ui.rs         tmux -CC integration (tab isolation & attach restore)
    search.rs          Scrollback regex search (Cmd+F)
    settings.rs        Live GUI settings overlay (Cmd+,)
    render_ui.rs       Tab bar, context menu, split layout & canvas wiring
    tests.rs           GPUI E2E and live tmux integration tests
  config.rs            TOML configuration loader/saver
  theme.rs             Theme & .itermcolors parser
  iterm2.rs            Order-preserving streaming OSC 1337 / 133 / 9 filter
  iterm_profiles.rs    iTerm2 plist / DynamicProfiles importer & CoreText lookup
  hotkey.rs            Global hotkey string parser
  tmux.rs              tmux control-mode protocol & layout parser
  updater.rs           GitHub Releases self-updater (check, verify, atomic swap, relaunch)
  session.rs           Session persistence (windows, tabs, split layouts, cwds)
  shell_integration.rs Bundled shell integration installer & zsh bootstrap
  term/
    mod.rs             PTY session (batched reads, rio-vt, on-demand blink)
    input.rs           GPUI Keystroke -> xterm / iTerm2 / Kitty encoder
    render.rs          GPUI renderer (batched text runs, images, search overlay)
```

</details>

## License

Dual-licensed under either [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.
