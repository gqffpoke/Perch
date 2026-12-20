# 設定の管理

両OSで --config-dir → PERCH_CONFIG_DIR → XDG_CONFIG_HOME/perch → ~/.config/perch。既定プロファイルは直下、追加分は profiles/<name>/。Windowsのその他のデータは %LOCALAPPDATA%/perch/{data,state,cache,logs,backups}、LinuxはXDGの各基準ディレクトリ。DBはperch.db。PERCH_DATA_DIR、PERCH_STATE_DIR、PERCH_CACHE_DIR、PERCH_PROFILE、PERCH_LOGに対応。明示的なportableと個別指定の矛盾は診断する。

CLI一時指定、フィード差分、プロファイル固有、明示継承ファイル、組込値の順。DBは独立。UI状態の自動保存でdotfilesを書き換えない。既存同名ソフトのファイルは上書きしない。

| 設定 | 内容 |
|---|---|
| config.toml | general、ui.keybindings/layout/articles/sidebar/datetime/mouse、reader.images/code、refresh、network.proxy/tls、storage、search、notifications、backup、cache、browser、external、logging、commands.aliases |
| keymap.toml | コンテキスト別の差分、unbind、引数付きコマンド、順次実行する配列 |
| rules.toml | 安定ID、名前、enabled、condition、on、actions。記述順を維持 |
| searches.toml | 安定ID、名前、query、1段のgroup、sort、order |
| themes/*.toml | 組込テーマの継承、パレットと意味別スタイル |

全ファイル省略可。以下は仕様例。利用者が明示した場合だけ、config init で実ファイルを作成する。

```toml
schema_version = 1
[refresh]
interval = "15m"
[ui]
confirm_quit = true
[ui.keybindings]
guide_delay = "300ms"
timeout = "10s"
[ui.layout]
mode = "horizontal"
sidebar_width = "20%"
preview_width = "40%"
[ui.articles]
sort = "published"
order = "desc"
feed_max_width = 16
auto_mark_read = true
auto_mark_read_delay = "3s"
[ui.datetime]
timezone = "local"
article_list = "%Y-%m-%d %H:%M"
article_detail = "%Y-%m-%d %H:%M:%S"

[ui.mouse]
scroll_lines = 3
list_scroll_lines = 1
[storage]
retention = "90d"
[cache]
max_size = "500MiB"
[notifications]
enabled = false
```

```toml
# rules.toml
schema_version = 1
[[rules]]
id = "rust-release"
name = "Rust releases"
condition = 'title:Rust title:Announcing'
actions = [{type="add_tag", tag="release"}, {type="add_score", value=100}]
```

```toml
# keymap.toml
[articles]
"Alt+s" = [{command="star"}, {command="move_next"}]
"x" = "unbind"
```

単位はms/s/m/h/d/wとB/KiB/MiB/GiB。manual、unlimitedは対応する項目のみ。timezoneはlocal、UTC、IANA名。日付境界と静音時間も同じ設定を参照。

`[ui.articles]` の `auto_mark_read` は真偽値、`auto_mark_read_delay` は整数と単位を連結した期間文字列。既定は `true` と `"3s"`。設定なし・従来の設定・明示継承の各場合に未指定の葉だけを補う。`"100ms"`～`"10m"`（100～600,000 ms、両端を含む）を許可し、`"500ms"`、`"1s"`、`"1m"` などを使える。0は即時既読でも無効でもない。`"0ms"`、負数、範囲超過、オーバーフロー、不正単位、小数、空文字、単位なし、TOMLの整数は拒否。無効時も期間を検証する。明示的な無効化には `auto_mark_read = false` を使う。

反映時は有効フラグと正規化した待ち時間の変更だけを自動既読の設定変更として扱う。無効化なら保留中の要求を取り消す。有効化・時間変更では適格な選択に新しい待ち時間を最初から適用し、以前の時間は持ち越さない。無関係な設定の反映や不正候補の拒否だけでは計り直さない。手動未読による抑制は設定変更で解除しない。[選択の成立条件](../ui/screens.md)も参照。

serde・tomlで型付き検証、toml_editでコメントを保持。ファイル監視は300ms集約して変更群全体を検証後に切替。未知キーと位置・候補を表示。失敗時は以前の正常値を維持、初回は復旧モードで自動取得・削除・通知等を停止。外部変更競合を検出しリンク先を尊重した安全な置換。設定ファイル自体のスキーマ移行は明示操作。[SQLiteの移行](storage.md#v4からv5への移行と復旧)はこれとは別。JSON Schema、既定例、リファレンスは型定義から生成する。実際の反映と検証範囲は[設定経路の監査](../testing/configuration-audit.md)を参照。

## 操作と表示の設定

[受け入れ仕様](../ui/reader-workflow.md)の既定値は上記の仕様例に従う。confirm_quit は次回の終了要求から適用。guide_delay の 0s は即時、timeout の 0s は無期限。正の timeout では guide_delay がそれ未満であること。時間は次のコンボから適用。feed_max_width は端末表示列の上限で0は非表示。列幅とテーマは再描画時に反映する。

全組み込みテーマで subdued（補助文字）、border（境界線）、preview_metadata（日時）、preview_continuation（本文右端のスクロールバー）、code_fence（コード枠と言語名）、table_header（表見出し）を分ける。専用指定、明示された対応共通指定、継承元の専用指定、既定の順。日時は補助文字より控えめにし、高コントラストでは視認性を優先する。

## 第2回レビューによる互換性の変更

既存の ui.mouse.scroll_lines は Preview と Reader の本文行数。Feeds と Articles は ui.mouse.list_scroll_lines（既定1、正の整数）を使う。いずれも端末イベント単位。既存ファイルは変更しない。ui.datetime.article_detail の既定から時差表記を除いた。明示書式でも幅に応じて公開・取得ラベルを付ける。時差を表示するには書式末尾に ` %:z` を指定する。
