# 設定の管理

両OSで --config-dir → PERCH_CONFIG_DIR → XDG_CONFIG_HOME/perch → ~/.config/perch。既定プロファイルは直下、追加分は profiles/<name>/。Windowsのその他のデータは %LOCALAPPDATA%/perch/{data,state,cache,logs,backups}、LinuxはXDGの各基準ディレクトリ。DBはperch.db。PERCH_DATA_DIR、PERCH_STATE_DIR、PERCH_CACHE_DIR、PERCH_PROFILE、PERCH_LOGに対応。明示的なportableと個別指定の矛盾は診断する。

CLI一時指定、フィード差分、プロファイル固有、明示継承ファイル、組込値の順。DBは独立。UI状態の自動保存でdotfilesを書き換えない。既存同名ソフトのファイルは上書きしない。

| 設定 | 内容 |
|---|---|
| config.toml | general、ui.layout/articles/sidebar/datetime/mouse、reader.images/code、refresh、network.proxy/tls、storage、search、notifications、backup、cache、browser、external、logging、commands.aliases |
| keymap.toml | コンテキスト別の差分、unbind、引数付きコマンド、順次実行する配列 |
| rules.toml | 安定ID、名前、enabled、condition、on、actions。記述順を維持 |
| searches.toml | 安定ID、名前、query、1段のgroup、sort、order |
| themes/*.toml | 組込テーマの継承、パレットと意味別スタイル |

全ファイル省略可。以下は仕様例。利用者が明示した場合だけ、config init で実ファイルを作成する。

```toml
schema_version = 1
[refresh]
interval = "15m"
[ui.layout]
mode = "horizontal"
sidebar_width = "20%"
preview_width = "40%"
[ui.datetime]
timezone = "local"
article_list = "%Y-%m-%d %H:%M"
article_detail = "%Y-%m-%d %H:%M:%S %:z"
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

serde・tomlで型付き検証、toml_editでコメントを保持。ファイル監視は300ms集約して変更群全体を検証後に切替。未知キーと位置・候補を表示。失敗時は以前の正常値を維持、初回は復旧モードで自動取得・削除・通知等を停止。外部変更競合を検出しリンク先を尊重した安全な置換。スキーマ移行は明示操作。JSON Schema、既定例、リファレンスは型定義から生成する。実際の反映と検証範囲は[設定経路の監査](../testing/configuration-audit.md)を参照。
