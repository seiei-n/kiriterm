# gpterm — iTerm2-compatible terminal emulator built with GPUI

GPUI (Zed の UI フレームワーク) と [rio-vt](https://crates.io/crates/rio-vt) で作った、
iTerm2 互換プロトコルに対応する macOS 向けターミナルエミュレータです。

## 既存実装の調査結果（作る前に調べたこと）

GPUI 製のターミナルは既に複数ありますが、**iTerm2 固有プロトコルまで対応したものはありませんでした**。

| プロジェクト | 内容 | iTerm2 互換 |
|---|---|---|
| [torneos/gpui-term](https://github.com/torneos/gpui-term) | GPUI ウィジェット。alacritty_terminal ベース。マウス・Kitty キーボード・SSH 対応 | OSC 1337 画像 / OSC 133 / `.itermcolors` / iTerm2 キーマップなし |
| [zortax/gpui-terminal](https://github.com/zortax/gpui-terminal) | GPUI コンポーネント。alacritty_terminal ベース | 選択・スクロールバック未実装。iTerm2 拡張なし |
| [timwuhaotian/kil](https://github.com/timwuhaotian/kil) | GPUI 製 macOS アプリ。セッション永続化が売り | iTerm2 の代替だが OSC 1337 等は非対応 |
| [contember/okena](https://github.com/contember/okena) | GPUI Fast 製マルチプレクサ | alacritty_terminal ベース。iTerm2 拡張なし |
| [danielss-dev/spectra](https://github.com/danielss-dev/spectra) | GPUI 製クロスプラットフォーム端末 | iTerm2 拡張なし |
| Zed 内蔵ターミナル | GPUI + alacritty_terminal | アプリ内蔵で単体利用不可。iTerm2 拡張なし |

そこで、iTerm2 の画像プロトコル (OSC 1337)・シェル統合マーク (OSC 133)・Sixel/Kitty グラフィックスを
内蔵する `rio-vt` を VT エンジンに、描画と入力・タブ管理を GPUI で新規実装しました。

## 機能

### ターミナル
- 24-bit トゥルーカラー / 256 色 / ANSI 16 色、bold・italic・underline・strikethrough・inverse・dim・hidden
- 全角文字 (CJK)・絵文字・結合文字・ゼロ幅文字
- **Nerd Font アイコンの自動フォールバック**（インストール済み Nerd Font を検出。Mono 版を優先）＋ 絵文字・CJK フォールバック
- スクロールバック (デフォルト 10,000 行)、スクロールバック表示、スクロールバーのクリック／ドラッグで履歴移動
- マウス選択（クリック / ダブルクリック単語 / トリプルクリック行 / Option+Ctrl ブロック選択）
- **選択時の自動コピー**（`copy_on_select = true`、デフォルト有効）
- **カーソル点滅**（`cursor_blink = true`、入力・出力でリセット。非フォーカス時は枠線表示）
- **右クリックコンテキストメニュー**（Copy / Paste / Clear Buffer / Split Vertically / Split Horizontally / Close Pane / Find…。Esc またはメニュー外クリックで閉じる。マウスレポート中のアプリには右クリックをそのまま通知）
- マウスレポート (X10 / SGR / UTF-8、1000 / 1002 / 1003 / 1006)、オルタネートスクロール
- クリップボード (Cmd+C / Cmd+V、ブラケットペースト、OSC 52)
- Cmd+クリックで URL / OSC 8 ハイパーリンクを開く
- タブ（新規・閉じる・切替・クリックで選択）、ウィンドウタイトル同期
- **プロファイル**：gpterm の `[profiles.*]` に加え、**iTerm2 のプロファイルを自動インポート**
  - `~/Library/Preferences/com.googlecode.iterm2.plist` の `New Bookmarks` と
    `~/Library/Application Support/iTerm2/DynamicProfiles/*.json` を読み込み
  - フォント（PostScript 名を CoreText でファミリ名に解決、サイズも反映）、配色（プロファイル内の色定義
    または `ColorPresets/<名前>.itermcolors`）、スクロールバック、Option キー設定、カーソル点滅、
    選択時コピー、バッジ、作業ディレクトリ、カスタムコマンドを反映
  - iTerm2 の tmux コントロールモード (`tmux -CC ...`) は **tmux ネイティブ統合** として動作
  - `--profile <NAME>` で初期プロファイルを指定、`--list-profiles` で一覧表示、右クリックメニューの
    「New Tab: <プロファイル名>」からそのプロファイルで新規タブを開けます
  - 新しいタブ・分割ペインはアクティブなペインのプロファイルを引き継ぎます
- **tmux ネイティブ統合 (`tmux -CC`)**：tmux の control mode を検出し、tmux のウィンドウをネイティブのタブ、
  ペインをネイティブの分割ペインとしてミラー（他の通常タブはそのまま保持）
  - 既存セッションへアタッチした際も `capture-pane -p -e` で既存の画面・スクロールバック・カーソル位置を復元
  - `%layout-change` を解析して分割構成・比率を同期、`%output` を各ペインの端末エミュレータへ供給
  - キー入力・ペースト・IME は `send-keys -H` で tmux へ、`Cmd+T` は `new-window`、`Cmd+D` / `Cmd+Shift+D` は
    `split-window -h/-v`、`Cmd+W` は `kill-pane` / `kill-window`、タブ・ペイン切替は `select-window` / `select-pane`
  - ウィンドウサイズ変更は `refresh-client -C` で tmux に通知
  - tmux 終了時は元のシェルに戻る（プロファイルのコマンドとして起動した場合はそのタブだけ閉じる）
- **複数ウィンドウ (`Cmd+N`)**：アクティブウィンドウの作業ディレクトリを引き継いで独立したウィンドウを開き、グローバルホットキーも全ウィンドウで共有して動作
- **設定画面 (Cmd+, / `--settings`)**：シンプルなオーバーレイUIで
  テーマ / フォント / フォントサイズ / 行間 / パディング / スクロールバック / 既定プロファイル / ホットキー /
  背景の不透明度・ブラー / カーソル点滅 / 選択時コピー / Option as Meta を変更可能。変更は即座に反映され
  `~/.config/gpterm/config.toml` に保存されます（Esc・Done・背景クリックで閉じる）
- **背景の透過・ブラー**：設定画面の Opacity（20%〜100%）と Blur、または `background_opacity` / `background_blur`、
  `--opacity 0.8 --blur` で指定。ウィンドウが半透明になり、Blur 有効時は背後がぼかされます（macOS の NSVisualEffectView）
- **ホットキーウィンドウ**：`hotkey = "alt+space"`（または `--hotkey "cmd+alt+g"`）でグローバルホットキーを登録。
  押すたびにウィンドウの表示／非表示をトグル（アクティブならアプリを隠し、非アクティブなら前面に呼び出す）
- **分割ペイン**（Cmd+D で左右、Cmd+Shift+D で上下に分割。**罫線をドラッグして比率を変更**（8%〜92%）。Cmd+Option+矢印 / Cmd+[ ] でペイン間移動、Cmd+W でアクティブペインを閉じる。アクティブペインは枠線とカーソルで表示。シェルが終了したペインは自動で閉じて残りにフォーカス）
- **検索 (Cmd+F)**：スクロールバック全体を正規表現検索（大文字を含まなければ大文字小文字を無視）、全マッチをハイライト、現在のマッチを強調表示して自動スクロール、`n/m` 件数表示、IME 入力対応
- 日本語 IME 入力（未確定文字列はカーソル位置に下線付きでインライン表示し、確定時に PTY へ送出）
- フォーカスレポート (mode 1004)、Kitty キーボードプロトコル（CSI u / イベント種別 / 代替キー）、アプリカーソル / テンキーモード

### iTerm2 互換
| 機能 | 状態 |
|---|---|
| OSC 1337 インライン画像 `File=...` (PNG/JPEG/GIF/WebP/BMP) | ✅ グリッド配置・スクロール追従・リサイズ追従 |
| OSC 1337 マルチパート転送 `MultipartFile=` / `FilePart=` / `FileEnd` | ✅ 結合して画像表示 |
| OSC 1337 `SetMark` | ✅ 左端とスクロールバーのマーク表示、Cmd+Up/Down で移動 |
| OSC 1337 `CurrentDir` | ✅ 作業ディレクトリ追跡・タブ名に反映 |
| OSC 1337 `RemoteHost` / `SetUserVar` / `ShellIntegrationVersion` | ✅ 保持 |
| OSC 1337 `ClearScrollback` | ✅ |
| OSC 1337 `Copy=:base64` | ✅ クリップボードへコピー |
| OSC 1337 `CopyToClipboard=name` … `EndCopy` | ✅ 間のテキストを画面に出さずクリップボードへ（`\r\n` は `\n` に正規化） |
| OSC 1337 `AddAnnotation` / `AddHiddenAnnotation` / `AddNote` | ✅ 行末マーカー＋注釈範囲の下線＋ポップアップ（`AddAnnotation` は即表示、Hidden はホバーで表示、Esc で閉じる） |
| OSC 1337 `Badge=base64` | ✅ 右下にバッジ描画 |
| OSC 1337 `RequestAttention` | ✅ Dock アイコンバウンス（Critical / Informational / Cancel）＋裏タブ通知ドット表示 |
| OSC 1337 `HighlightCursorLine=yes/no` | ✅ カーソル行ハイライト |
| OSC 1337 `CursorShape=n` | ✅ ブロック / バー / 下線 |
| OSC 1337 `Capabilities` (Feature Reporting) | ✅ `TERM_FEATURES` も設定 |
| OSC 1337 `SetColors=key=value,...` | ✅ fg / bg / bold / curbg / curfg / selbg / selfg / black〜br_white（`RRGGBB`・`RGB`・`cs:...`・`i:N`）、`tab=` でタブ色（`default` で解除） |
| OSC 1337 `ReportCellSize` / `ReportVariable` / `StealFocus` | ✅ セルサイズ・主要セッション変数（name/path/columns/rows/width/height）を応答、フォーカス要求 |
| OSC 9;4 進捗バー | ✅ タブ下部に進捗バー表示（通常 / エラー赤 / 一時停止黄 / 不定） |
| OSC 133 シェル統合 `A` / `B` / `C` / `D[;exit]` | ✅ プロンプトマーク・終了コード・プロンプトジャンプ |
| OSC 9 / OSC 777 デスクトップ通知 | ✅ macOS ネイティブ通知を非同期送信 |
| `.itermcolors` カラープリセット読み込み | ✅ `--theme path.itermcolors` または設定 |
| iTerm2 デフォルトキーマップ | ✅ Option as Meta、Cmd+←/→ = Ctrl-A/E、Cmd+⌫ = Ctrl-U、Option+←/→ = Esc b/f、Option+⌫ = Ctrl-W |
| OSC 8 ハイパーリンク | ✅ Cmd+クリックで開く |
| Sixel / Kitty グラフィックス | ✅ rio-vt 経由で描画 |
| iTerm2 公式シェル統合スクリプト | ✅ 出力する OSC 133 / 1337 を解釈 |

### 未対応（今後の余地）
- tmux のステータスバーやコピーモード UI 自体のネイティブ化

## ビルドと実行

必要環境: macOS 14+ / Apple Silicon、Rust 1.100（`rust-toolchain.toml` で固定）、Xcode と Metal Toolchain
（`xcodebuild -downloadComponent MetalToolchain`）。

```sh
cargo run                          # ログインシェルを起動
cargo run -- --theme ~/Downloads/SolarizedDark.itermcolors
cargo run -- --command /bin/bash script.sh
cargo run -- -d ~/src              # 作業ディレクトリを指定

cargo test                         # ユニットテスト (OSC パーサ / .itermcolors / キーエンコード等)
scripts/bundle.sh release          # target/gpterm.app を生成 (アイコン同梱、デフォルト ad-hoc 署名)
open target/gpterm.app
cp -R target/gpterm.app /Applications/   # /Applications へ配置
ln -sf /Applications/gpterm.app/Contents/MacOS/gpterm ~/.local/bin/gpterm   # gpterm コマンドをPATHへ
```

### 署名・公証（配布する場合）
```sh
# Developer ID Application 証明書で署名 + notarization + staple
CODESIGN_IDENTITY="Developer ID Application: Your Name (TEAMID)" \
NOTARY_PROFILE="gpterm-notary" \
scripts/release.sh
```
`NOTARY_PROFILE` は事前に `xcrun notarytool store-credentials <profile> --apple-id ... --team-id ... --password ...` で作成します。
証明書がない場合は ad-hoc 署名のままビルドされ、ローカル利用に限定されます。

### コマンドラインオプション
```
--profile <NAME>              最初のタブで使うプロファイル (gpterm / iTerm2)
--list-profiles               利用可能なプロファイル一覧 (iTerm2 のものも含む)
--hotkey <COMBO>              ウィンドウ表示切替のグローバルホットキー (例: 'alt+space')
--settings                    起動時に設定画面を開く
--opacity <0.2-1.0>           背景の不透明度（半透明ウィンドウ）
--blur                        背景をぼかす（すりガラス）
--theme <NAME|PATH>           テーマ名 (iterm2-dark) または .itermcolors ファイル
--font-family <NAME>          等幅フォント (デフォルト: Menlo)
--font-size <PX>              フォントサイズ (デフォルト: 13)
-d, --working-directory <DIR> 開始ディレクトリ
-e, --command <CMD> [ARGS...] シェルの代わりにコマンドを実行
-h, --help / -V, --version
```

### 設定ファイル `~/.config/gpterm/config.toml`
```toml
font_family = "Menlo"            # 例: "FiraCode Nerd Font Mono"
font_fallbacks = []              # Nerd Font は自動検出。追加のフォールバック
font_size = 13.0
line_height = 1.25
theme = "iterm2-dark"            # または "~/Downloads/Foo.itermcolors"
option_as_meta = true
scrollback = 10000
shell_integration = true
shell = "/bin/zsh"
cursor_blink = true
copy_on_select = true
default_directory = "~/src"
padding = 8.0
use_iterm2_profiles = true      # iTerm2 のプロファイルを自動インポート
profile = "default"             # 既定プロファイル（iTerm2 の名前も指定可）
hotkey = "alt+space"            # グローバルホットキーでウィンドウ表示切替（未指定なら無効）
background_opacity = 1.0        # 背景の不透明度 (0.2〜1.0)
background_blur = false         # 背景をぼかす

# 名前付きプロファイル（指定した項目だけトップレベル設定を上書き）
[profiles.dev]
font_family = "FiraCode Nerd Font Mono"
font_size = 15.0
theme = "~/Downloads/SolarizedDark.itermcolors"
shell = "/bin/zsh"
scrollback = 20000
option_as_meta = true
copy_on_select = true
cursor_blink = true
default_directory = "~/src"
# command = ["/usr/bin/vim"]    # シェルの代わりに実行するコマンド
```

## キーバインド
| キー | 動作 |
|---|---|
| Cmd+N | 新規ウィンドウ |
| Cmd+T | 新規タブ |
| Cmd+D / Cmd+Shift+D | アクティブペインを左右 / 上下に分割 |
| Cmd+W | アクティブペインを閉じる（最後のペインならタブを閉じる） |
| Cmd+Shift+W | タブを閉じる |
| Cmd+Option+←→↑↓ | 方向指定でペイン間を移動 |
| Cmd+[ / Cmd+] | 前 / 次のペイン |
| Cmd+Shift+[ / ] | 前 / 次のタブ |
| Cmd+1..9 | タブ選択 |
| Cmd+C / Cmd+V | コピー / ペースト（ブラケットペースト対応） |
| Cmd+K | バッファ（画面 + スクロールバック）をクリア |
| Cmd+F | 検索バーを開く（Enter / ↓ / Cmd+G = 次、Shift+Enter / ↑ / Cmd+Shift+G = 前、Esc = 閉じる） |
| Cmd+= / Cmd+- / Cmd+0 | フォント拡大 / 縮小 / リセット |
| Cmd+↑ / Cmd+↓ | 前 / 次のプロンプトマークへジャンプ |
| Cmd+← / Cmd+→ | 行頭 / 行末へ (Ctrl-A / Ctrl-E) |
| Cmd+⌫ | カーソルより前を行頭まで削除 (Ctrl-U) |
| Option+← / Option+→ | 単語単位で移動 (Esc b / Esc f) |
| Option+⌫ | 単語削除 (Ctrl-W) |
| Shift+Enter | 改行を挿入 (ESC CR、Claude Code 等の TUI 向け) |
| Ctrl+Tab / Ctrl+Shift+Tab | タブ切替 |

## シェル統合
- **zsh**: 起動時に自動で組み込み（`~/.config/gpterm/shell-integration/zsh-zdotdir/.zshenv` を `ZDOTDIR`
  経由で読み込み、ユーザーの `.zshenv` / `.zprofile` / `.zshrc` はそのまま実行）。dotfiles は変更しません。
- **bash**: `~/.config/gpterm/shell-integration/gpterm.bash` を `~/.bashrc` から `source`
- **fish**: `~/.config/gpterm/shell-integration/gpterm.fish` を `config.fish` から `source`
- iTerm2 公式の `iterm2_shell_integration.zsh` を source しても動作します。

シェルには `TERM_PROGRAM=iTerm.app` / `LC_TERMINAL=iTerm2` / `TERM_FEATURES` を設定するため、
iTerm2 を検出して動作を変えるツール（imgcat など）もそのまま動きます。

## 構成
```
src/
  main.rs             エントリポイント、CLI、アクション、メニュー、ウィンドウ生成
  macos.rs            macOS ネイティブ通知（OSC 9 / 777）と Dock アテンション
  app/
    mod.rs            ルートビュー（AppView、タブ/ペイン/キー/マウス/IME、共有ホットキー）
    layout.rs         分割レイアウトツリー（LayoutNode）・Tab・Pane
    profile.rs        プロファイル解決・フォントフォールバック検出・設定選択肢
    tmux_ui.rs        tmux -CC 統合（タブ分離・アタッチ時画面復元・イベント処理）
    search.rs         端末内正規表現検索（Cmd+F）
    settings.rs       GUI 設定オーバーレイ（Cmd+,）
    render_ui.rs      タブバー・右クリックメニュー・分割ペイン描画
    tests.rs          GPUI E2E / 統合テスト
  config.rs           設定ファイル
  theme.rs            テーマと .itermcolors パーサ
  iterm2.rs           OSC 1337 / OSC 133 / OSC 9 のストリーミングフィルタ（順序保持）
  iterm_profiles.rs   iTerm2 プロファイルのインポート（plist / DynamicProfiles / フォント解決）
  hotkey.rs           グローバルホットキー文字列のパース
  tmux.rs             tmux control mode プロトコル・レイアウト文字列のパーサ
  shell_integration.rs 組み込みシェル統合スクリプトのインストールと zsh ブートストラップ
  term/
    mod.rs            セッション（PTY バッチ読み取り、rio-vt、点滅制御、イベント処理、マウス、キー入力、画像）
    input.rs          GPUI Keystroke → xterm / iTerm2 / Kitty キーエンコード
    render.rs         GPUI 描画（セル、テキスト、カーソル、検索二分探索、画像、マーク、スクロールバー）
shell-integration/    zsh / bash / fish 用スクリプト
scripts/bundle.sh     gpterm.app 生成（アイコン・Info.plist・署名）
scripts/release.sh    release ビルド＋署名＋任意で公証
assets/               アプリアイコン (icon-1024.png / AppIcon.icns)
```

### 仕組みのポイント
- **OSC 1337 フィルタ**: `rio-vt` は `OSC 1337;File=` 画像と `OSC 133` を解釈しますが、その他の
  iTerm2 コマンドは捨ててしまいます。そこで VT パーサの手前にストリーミングフィルタを置き、
  `SetMark` / `CurrentDir` 等をイベント化しつつ、`File=` だけを rio-vt に通します。
  出力は「バイト列」と「イベント」の順序付きセグメントなので、プロンプトマークが同じ読み取りに
  含まれるプロンプト文字列とずれることはありません。
- **マーク位置**: `lines_evicted + history_size + line` の絶対行番号で管理し、スクロールバックの
  リングバッファから溢れた行のマークは自動的に破棄します。
- **画像**: `RioEvent::UpdateGraphics` で受け取った RGBA/RGB ピクセルを BGRA に変換して GPUI の
  `RenderImage` にし、`atlas_overlay_geometry` でビューポート上の位置を毎フレーム計算します。
- **描画**: 等幅 ASCII は連続セルをランにまとめて `shape_line` で一括シェーピングし、全角文字や
  結合文字は自前の原点で描画して行がずれないようにしています。
- **入力**: 印刷可能キーは `key_char`、修飾キー付きは xterm シーケンス、Kitty プロトコル有効時は
  CSI u でエンコードします。

## テスト
`cargo test` で 56 件のテストを実行します。OSC 1337 フィルタの分割読み取り・マルチパート結合・順序保持、
`.itermcolors` パース、設定パース、キーエンコード（iTerm2 キーマップ / Kitty プロトコル）、シェル統合スクリプトに加え、
GPUI のテストウィンドウ上で実際にキー入力をシミュレートして PTY への入力・エコー・タブ操作・IME の未確定/確定・
ブラケットペースト、特殊キー（Cmd+←/→、Option+←、Ctrl+Space、矢印、Shift+Tab、Backspace、UTF-8）の
PTY 到達、検索（ヒストリ全体のマッチ・スクロール・前後移動・無効な正規表現・IME 検索）を検証する
E2E テスト、分割ペイン（作成・入力の振り分け・フォーカス移動・閉じる・終了ペインの自動除去）、
選択時自動コピー、右クリックメニュー、カーソル点滅、`CopyToClipboard`/`EndCopy`、注釈、スクロールバードラッグ、分割罫線のドラッグリサイズ、`SetColors`・セルサイズ/変数レポート・進捗バー、プロファイルの適用と
iTerm2 プロファイルのパース（plist / DynamicProfiles JSON）、tmux control mode のプロトコル・レイアウト解析、
実際の tmux を使ったウィンドウ／分割／入力／新規タブ／クローズの統合テスト、設定画面の変更適用テストを
含みます。
