<p align="center">
  <img src="assets/icon-1024.png" width="120" height="120" alt="KiriTerm icon" />
</p>

<h1 align="center">KiriTerm</h1>

<p align="center">
  <strong>GPUI 製・iTerm2 互換の高速 macOS ターミナルエミュレータ。</strong><br />
  <sub><em>Kiri（霧 / 切り）</em> — すりガラスの透過とシャープなペイン分割。<a href="https://www.gpui.rs/">GPUI</a> と <a href="https://crates.io/crates/rio-vt">rio-vt</a> で構築。</sub>
</p>

<p align="center">
  <a href="https://github.com/seiei-n/kiriterm/actions/workflows/ci.yml"><img src="https://github.com/seiei-n/kiriterm/actions/workflows/ci.yml/badge.svg" alt="CI" /></a>
  <img src="https://img.shields.io/badge/macOS-14%2B%20Apple%20Silicon-black?logo=apple&logoColor=white" alt="macOS 14+ Apple Silicon" />
  <img src="https://img.shields.io/badge/built%20with-Rust%20%2B%20GPUI-DEA584?logo=rust&logoColor=white" alt="Rust + GPUI" />
  <a href="LICENSE-MIT"><img src="https://img.shields.io/badge/license-MIT%20%2F%20Apache--2.0-blue" alt="License" /></a>
</p>

<p align="center">
  <a href="#主な機能">主な機能</a> •
  <a href="#ベンチマーク">ベンチマーク</a> •
  <a href="#クイックスタート">クイックスタート</a> •
  <a href="#設定">設定</a> •
  <a href="#キーバインド">キーバインド</a> •
  <a href="README.md">English</a>
</p>

---

## 主な機能

### iTerm2 からそのまま移行できる互換性
ワークフローを崩さず乗り換えられます。既存の **iTerm2 プロファイル**（`com.googlecode.iterm2.plist` / `DynamicProfiles/*.json`）の自動取り込み、**`.itermcolors`** カラープリセット、さらに `OSC 1337` / `OSC 133` の独自プロトコル（`imgcat` インライン画像、プロンプトマーク、注釈、バッジ、動的カラー変更、クリップボードキャプチャ、iTerm2 標準キーマップ）まで幅広く対応しています。

### ネイティブ `tmux -CC` コントロールモード統合
`tmux -CC` を実行すると、tmux のウィンドウをネイティブタブ、分割をネイティブペインとしてシームレスにミラーします（他の通常タブはそのまま維持）。既存セッションにアタッチした際も、`capture-pane -p -e` により既存の画面・スクロールバック・ANSI 色・カーソル位置を自動で復元します。

### GPU アクセラレーション描画と操作感
Zed の [GPUI](https://www.gpui.rs/) フレームワークをベースに、PTY バッチ読み取り・オンデマンド点滅制御・二分探索ベースの検索ハイライトで軽快に動作します：
- **24-bit トゥルーカラー**、bold / italic / 波下線 / 打ち消し線 / dim / inverse
- **Nerd Font 自動フォールバック**（Mono 版優先）＋ 絵文字・CJK 全角文字のグリッド整列
- **日本語 IME インライン入力**（カーソル位置に未確定文字列を下線・キャレット付きで表示）
- **すりガラス透過・ブラー**（`NSVisualEffectView`）を設定画面からリアルタイム調整
- **低メモリ＆肥大化しにくい設計** — 1 タブ起動時で実メモリ約 **42 MB**、10,000 行スクロールバック満タンでも約 **45 MB**（+3 MB）で頭打ち
- **インライン画像**: `OSC 1337`（単発 / マルチパート）、Sixel、Kitty グラフィックス

### モダンな macOS デスクトップ体験
- **タイトルバー統合タブ** — 信号機ボタン横にタブバーを統合し、コマンド実行状態ドット（実行中・成功・失敗）とネイティブドラッグ移動に対応
- **縦タブ・ワークスペースサイドバー (`Cmd+Shift+B`)** — 各タブの **Git ブランチ**（`.git/HEAD` 直接読み取り・サブプロセス不要）・作業ディレクトリ・ペイン数・状態ドットを一覧表示
- **コマンドブロック体験 (`OSC 133`)** — 各コマンド右端に **実行時間＆終了コードバッジ**（`✓ 1.4s` / `✗ 1 · 12s`）を表示し、**直前コマンドの出力だけを 1 キーでコピー (`Cmd+Shift+C`)**
- **AI コーディング＆日々の開発に特化** — スクショの `Cmd+V` ペースト（自動 PNG 保存→パス挿入）、Finder からのドラッグ＆ドロップ、エラー出力の **`file:line[:col]` を `Cmd+クリック` で Zed / Cursor / VS Code の該当行へ直接ジャンプ**
- **複数ウィンドウ (`Cmd+N`)**、タブ、**罫線ドラッグ対応の分割ペイン**、**ペインズーム (`Cmd+Shift+Enter`)**、**非アクティブペインのディミング**
- **コマンドパレット (`Cmd+Shift+P`)** — アクション・タブ切替・プロファイル起動・テーマ切替・設定トグルをキーボードだけで即実行
- **セッション自動復元** — 終了時のウィンドウ位置・タブ・分割構成/比率・プロファイル・作業ディレクトリを次回起動時に自動復元（`restore_session = true`）
- **GUI 設定オーバーレイ (`Cmd+,`)** — テーマ・フォント・不透明度・ブラー・サイドバー・非アクティブ暗転・通知閾値・ホットキー・プロファイルを即座に反映
- **グローバルホットキーウィンドウ**（`alt+space` 等）でどこからでも表示／非表示をトグル
- **スクロールバック正規表現検索 (`Cmd+F`)**（IME 対応・件数表示・自動スクロール）
- **長時間コマンド自動通知** — 裏タブで `notify_after_secs` 秒以上かかったコマンド完了時に自動通知＋Dock バウンス（`OSC 133` 連携）、さらに `OSC 9` / `OSC 777`・`RequestAttention` にも対応
- **セルフアップデート機能** — 起動時に GitHub Releases を自動チェック（またはメニュー **KiriTerm → Check for Updates…**・設定画面・`kiriterm --update` から実行）、署名検証・安全な差し替え・自動再起動まで完結

<details>
<summary><strong>対応プロトコル・iTerm2 互換機能一覧</strong></summary>

| 機能 / プロトコル | 対応内容 |
|---|---|
| `OSC 1337` インライン画像 (`File=`) | PNG / JPEG / GIF / WebP / BMP、グリッド配置・スクロール／リサイズ追従 |
| `OSC 1337` マルチパート画像 | `MultipartFile=` / `FilePart=` / `FileEnd` 結合表示 |
| `OSC 1337` `SetMark` & `OSC 133` `A`/`B`/`C`/`D` | 左端・スクロールバーのマーク表示、`Cmd+↑/↓` ジャンプ、終了コード追跡 |
| `OSC 1337` `CurrentDir` / `RemoteHost` / `SetUserVar` | 作業ディレクトリ追跡・タブ名同期・セッション変数保持 |
| `OSC 1337` `Copy` & `CopyToClipboard`…`EndCopy` | クリップボード直接書込・画面出力なしのサイレントキャプチャ |
| `OSC 1337` `AddAnnotation` / `AddHiddenAnnotation` | 右端マーカー・範囲下線・即時／ホバーポップアップ |
| `OSC 1337` `SetColors` & `OSC 9;4` 進捗バー | ランタイム配色／タブ色変更、タブ下部の進捗バー表示（通常/エラー/一時停止/不定） |
| `OSC 1337` `Badge` / `HighlightCursorLine` / `CursorShape` | 右下バッジ、カーソル行ハイライト、ブロック/バー/下線カーソル |
| `OSC 1337` `Capabilities` / `ReportCellSize` / `ReportVariable` / `StealFocus` | Feature Reporting・セルサイズ／変数応答（`TERM_PROGRAM=iTerm.app`） |
| `OSC 1337` `RequestAttention` & `OSC 9` / `777` | Dock バウンス（Critical / Informational / Cancel）、裏タブ通知ドット、macOS 通知 |
| `OSC 8` / `OSC 52` / Kitty キーボード / マウス | `Cmd+クリック` リンク、クリップボード連携、CSI u、X10/SGR/UTF-8 マウス、ブラケットペースト |
| Sixel / Kitty グラフィックス | `rio-vt` 経由でネイティブ描画 |

</details>

---

## ベンチマーク

実ウィンドウ上で DSR（`ESC[6n`）同期を使って、カーネルバッファへの書き込み完了ではなく **PTY 読み取り＋VT 処理の完了まで** を計測した結果です（Apple M5 Pro、ウォームアップ後 5 回の中央値）：

| ワークロード | KiriTerm | iTerm2 | iTerm2 比 |
|---|---:|---:|---:|
| ASCII 大量出力（12万行 / 8.9 MB） | **50 ms** (178 MB/s) | 89 ms (101 MB/s) | **1.8× 高速** |
| 24-bit Truecolor SGR（4万行 / 3.7 MB） | **20 ms** (186 MB/s) | 96 ms (38 MB/s) | **4.9× 高速** |
| 複合 SGR 属性（2.5万行 / 2.3 MB） | **12 ms** (181 MB/s) | 106 ms (22 MB/s) | **8.5× 高速** |
| 日本語 CJK ＋ 絵文字（4万行 / 3.9 MB） | **23 ms** (170 MB/s) | 388 ms (10 MB/s) | **16.9× 高速** |

#### メモリ使用量

macOS 標準 `footprint`（アクティビティモニタの「メモリ」列と同じ `phys_footprint`）での実測値：

| 状態 | 実メモリ (`phys_footprint`) | RSS |
|---|---:|---:|
| KiriTerm（1 タブ・起動直後） | **42 MB** | 106 MB |
| KiriTerm（1 タブ・10,000 行スクロールバック満タン） | **45 MB** (+3 MB) | 108 MB |

`rio-vt` の固定サイズリングバッファでセルをコンパクトに保持しているため、大量出力や長時間の稼働でもメモリが肥大化しにくいのが強みです（長時間の iTerm2 セッションでは実メモリ 150〜400 MB 以上まで膨らみやすいのに対し、低消費のまま安定します）。

手元の環境で同じベンチマークを再現できます：

```sh
python3 scripts/bench.py compare --runs 5
# 現在のターミナル単体で計測する場合：
python3 scripts/bench.py run --runs 5
```

---

## クイックスタート

### Homebrew でインストール（おすすめ）

```sh
brew install --cask seiei-n/tap/kiriterm
```

> **補足:** Apple Developer ID による公証前のビルドで初回起動が Gatekeeper に止められる場合は、以下を実行してください：
> ```sh
> xattr -cr /Applications/KiriTerm.app
> ```

### `.dmg` をダウンロード

[GitHub Releases](https://github.com/seiei-n/kiriterm/releases/latest) から最新の `KiriTerm-<version>-macos-arm64.dmg` をダウンロードし、**KiriTerm.app** を **Applications** へドラッグします。

### ソースからビルド

必要環境：**macOS 14+**（Apple Silicon）、**Rust**（[`rust-toolchain.toml`](rust-toolchain.toml)）、**Xcode** ＋ **Metal Toolchain**（`xcodebuild -downloadComponent MetalToolchain`）。

```sh
git clone https://github.com/seiei-n/kiriterm.git
cd kiriterm

# KiriTerm.app をビルドして /Applications へ配置
scripts/bundle.sh release
cp -R target/KiriTerm.app /Applications/

# 任意: 配布用 .dmg を生成
scripts/dmg.sh
```

### ソースから直接起動

```sh
cargo run
cargo run -- --opacity 0.85 --blur
cargo run -- --theme ~/Downloads/SolarizedDark.itermcolors
cargo run -- -d ~/src
```

### 署名・公証（配布用）

```sh
CODESIGN_IDENTITY="Developer ID Application: Your Name (TEAMID)" \
NOTARY_PROFILE="kiriterm-notary" \
scripts/release.sh
```

---

## 設定

**GUI 設定画面 (`Cmd+,`)** または `~/.config/kiriterm/config.toml` で設定できます：

```toml
font_family = "Menlo"            # 例: "FiraCode Nerd Font Mono"
font_fallbacks = []              # インストール済み Nerd Font は自動検出
font_size = 13.0
line_height = 1.25
theme = "iterm2-dark"            # または .itermcolors ファイルのパス
option_as_meta = true
scrollback = 10000
shell_integration = true
shell = "/bin/zsh"
cursor_blink = true
copy_on_select = true
default_directory = "~/src"
padding = 8.0
use_iterm2_profiles = true       # iTerm2 プロファイルを自動インポート
profile = "default"              # 既定プロファイル（KiriTerm / iTerm2 名）
hotkey = "alt+space"             # グローバルホットキー（任意）
background_opacity = 0.90        # 0.2〜1.0
background_blur = true           # すりガラスブラー
inactive_pane_dim = 0.22         # 非アクティブペインの暗転度 (0.0〜0.6)
notify_after_secs = 10           # 裏タブの長時間コマンド完了自動通知の閾値秒 (0 = 無効)
show_sidebar = false             # 縦タブ・ワークスペースサイドバー表示 (Cmd+Shift+B)
# editor = "zed"                 # file:line の Cmd+クリックで開くエディタ（未指定時は自動検出）
auto_check_updates = true        # 起動時に GitHub Releases の更新をチェック
restore_session = true           # ウィンドウ・タブ・分割・作業ディレクトリを自動復元

[profiles.dev]
font_family = "FiraCode Nerd Font Mono"
font_size = 15.0
theme = "~/Downloads/SolarizedDark.itermcolors"
scrollback = 20000
default_directory = "~/src"
```

<details>
<summary><strong>コマンドラインオプション</strong></summary>

```text
--profile <NAME>              最初のタブで使うプロファイル（KiriTerm / iTerm2）
--list-profiles               利用可能なプロファイル一覧（iTerm2 含む）
--hotkey <COMBO>              ウィンドウ表示切替のグローバルホットキー（例: 'alt+space'）
--settings                    起動時に設定画面を開く
--opacity <0.2-1.0>           背景の不透明度
--blur                        半透明ウィンドウの背景をぼかす
--theme <NAME|PATH>           テーマ名または .itermcolors ファイルパス
--font-family <NAME>          等幅フォント名
--font-size <PX>              フォントサイズ（px）
-d, --working-directory <DIR> 開始ディレクトリ
-e, --command <CMD> [ARGS...] シェルの代わりにコマンドを実行
--check-update                GitHub Releases の最新版を確認
--update                      最新の KiriTerm.app をダウンロードして更新
-h, --help / -V, --version
```

</details>

---

## キーバインド

| キー | 動作 |
|---|---|
| `Cmd+N` | 新規ウィンドウ |
| `Cmd+T` | 新規タブ |
| `Cmd+D` / `Cmd+Shift+D` | ペインを左右 / 上下に分割 |
| `Cmd+Shift+Enter` | アクティブペインの一時最大化（ズーム）切替 |
| `Cmd+Shift+P` | コマンドパレットを開く |
| `Cmd+Shift+B` | 縦タブ・ワークスペースサイドバー切替 |
| `Cmd+Shift+C` | 直前コマンドの出力だけをコピー (`OSC 133`) |
| `Cmd+W` / `Cmd+Shift+W` | アクティブペインを閉じる / タブを閉じる |
| `Cmd+Option+矢印` | 方向指定でペイン移動 |
| `Cmd+[` / `Cmd+]` | 前 / 次のペイン |
| `Cmd+Shift+[` / `]` ・ `Ctrl+Tab` | 前 / 次のタブ |
| `Cmd+1..9` | タブ選択 |
| `Cmd+F` | 正規表現検索（`Enter`/`↓`/`Cmd+G` 次、`Shift+Enter`/`↑`/`Cmd+Shift+G` 前） |
| `Cmd+,` | 設定オーバーレイ |
| `Cmd+C` / `Cmd+V` | コピー / ペースト（テキスト・Finder ファイル・スクショ画像のパス自動貼り付け） |
| `Cmd+K` | 画面＋スクロールバックをクリア |
| `Cmd+=` / `Cmd+-` / `Cmd+0` | フォント拡大 / 縮小 / リセット |
| `Cmd+↑` / `Cmd+↓` | 前 / 次のプロンプトマークへジャンプ |
| `Cmd+←` / `Cmd+→` / `Cmd+⌫` | 行頭 (`Ctrl-A`) / 行末 (`Ctrl-E`) / 行頭まで削除 (`Ctrl-U`) |
| `Option+←` / `Option+→` / `Option+⌫` | 単語移動 (`Esc b` / `Esc f`) / 単語削除 (`Ctrl-W`) |
| `Shift+Enter` | 改行挿入（`ESC CR`、Claude Code 等の TUI 向け） |

---

## シェル統合

- **zsh**: `ZDOTDIR` 経由で自動読み込み（ユーザーの dotfiles は変更しません）。
- **bash**: `~/.bashrc` に `source ~/.config/kiriterm/shell-integration/kiriterm.bash` を追加。
- **fish**: `~/.config/fish/config.fish` に `source ~/.config/kiriterm/shell-integration/kiriterm.fish` を追加。
- iTerm2 公式のシェル統合スクリプトもそのまま動作します。

---

## 開発・構成

```sh
cargo test   # ユニット・GPUI E2E・実 tmux 統合テスト（70 件）
```

<details>
<summary><strong>ディレクトリ構成</strong></summary>

```text
src/
  main.rs              エントリポイント、CLI、アクション、メニュー、ウィンドウ生成
  macos.rs             macOS ネイティブ通知（OSC 9 / 777）と Dock アテンション
  app/
    mod.rs             ルートビュー（AppView、タブ/ペイン/入力/IME、共有ホットキー）
    layout.rs          分割レイアウトツリー（LayoutNode）・Tab・Pane
    palette.rs         コマンドパレット（Cmd+Shift+P）
    profile.rs         プロファイル解決・Nerd Font フォールバック検出
    tmux_ui.rs         tmux -CC 統合（タブ分離・アタッチ時画面復元）
    search.rs          端末内正規表現検索（Cmd+F）
    settings.rs        GUI 設定オーバーレイ（Cmd+,）
    render_ui.rs       タブバー・右クリックメニュー・分割ペイン描画
    tests.rs           GPUI E2E / 実 tmux 統合テスト
  config.rs            TOML 設定読み書き
  theme.rs             テーマと .itermcolors パーサ
  iterm2.rs            順序保持ストリーミング OSC 1337 / 133 / 9 フィルタ
  iterm_profiles.rs    iTerm2 plist / DynamicProfiles インポート＆CoreText 解決
  hotkey.rs            グローバルホットキー文字列パーサ
  tmux.rs              tmux control mode プロトコル・レイアウトパーサ
  updater.rs           GitHub Releases セルフアップデータ（更新確認・署名検証・安全差し替え・再起動）
  session.rs           セッション永続化（ウィンドウ・タブ・分割レイアウト・CWD 復元）
  shell_integration.rs 組み込みシェル統合スクリプト配置・zsh ブートストラップ
  term/
    mod.rs             PTY セッション（バッチ読取・rio-vt・オンデマンド点滅）
    input.rs           GPUI Keystroke → xterm / iTerm2 / Kitty エンコーダ
    render.rs          GPUI 描画（テキストラン結合・画像・検索二分探索）
```

</details>

## ライセンス

[MIT](LICENSE-MIT) または [Apache-2.0](LICENSE-APACHE) のデュアルライセンスです。
