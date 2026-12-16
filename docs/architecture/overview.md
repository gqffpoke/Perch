# 責務と依存方向

Rust 2024 stable、Cargo Workspace resolver 3。workspace.package、dependencies、lints を継承し全内部パッケージは publish=false。Cargo.lock を管理する。選択機能は desktop-notifications、inline-images、syntax-highlighting、system-keyring。配布時は全機能を含める。

設計上の責務の流れ（Cargoパッケージの直接依存とは区別する）。

```mermaid
flowchart TD
  bin[perch] --> tui[perch-tui]
  bin --> app[perch-app]
  bin --> storage[perch-storage]
  bin --> fetch[perch-fetch]
  bin --> platform[perch-platform]
  tui --> app
  storage --> app
  fetch --> app
  platform --> app
  app --> core[perch-core]
```

初回実装では 具体的な services と TUI・CLI の変換を実行ファイルクレートが所有する。Rustの直接依存では perch-app・perch-storage・perch-tui が perch-core を利用する。perch-fetch と perch-platform は相互にも perch-app にも依存しない。複製した境界traitを先に設けず、実際に代替実装が必要な境界だけを公開する。

| 層 | 責務 |
|---|---|
| perch | clap derive、プロファイル解決、依存の組立、終了処理 |
| perch-core | 型付きID、状態遷移、正規化、検索AST、ルール。Workspace依存なし |
| perch-app | Command、Query、更新予定、Undo、必要な境界のtrait |
| perch-tui | Ratatui + Crossterm、UI状態、レイアウト、入力 |
| perch-storage | bundled rusqlite、SQL生成、マイグレーション、復元 |
| perch-fetch | reqwest、feed-rs、共通配信モデルへの変換 |
| perch-platform | 資格情報、通知、ブラウザ、クリップボード、IPC |

UI状態の所有者は1つ。入力→Action→Update→状態変更→描画の単方向。I/OはTokio、同期DBと重い解析処理は別の実行主体に隔離。画面に本文を全件展開しない。イベント駆動、最大60FPS。要求IDを用いて古い検索・プレビュー結果を破棄する。

[記事の自動既読](../adr/005-cursor-dwell.md)はTUIが現在の選択と単調時計の期限を1件だけ所有する。入力待ちの上限にその期限を反映し、移動ごとのスレッドやタスクを作らない。時刻到来時も対象の選択とモードを再確認し、取消可能な要求を既存ワーカーへ送る。サービスで書込可否と有効な設定を再確認し、単一Writerで条件付き更新する。画面はコミット前に既読を仮表示せず、成功後も一覧の対象・順序は組み直さない。

上限付きチャネルで重複取得や不要な再描画を集約。保存要求は落とさない。ユーザーの書込、画面読取、検索、手動更新、定期更新、先読み、画像、保守の順に優先し飢餓を防ぐ。単一Writerのコミット後に記事・状態・取得・設定イベントを配信する。イベントは永続状態の代替にしない。

thiserror で再試行、認証、設定などを識別し、anyhow は最上位で文脈を付加。tracing はTUIでローテーション付きファイル、CLIでstderr。JSON選択可。秘密値、本文、検索語を記録しない。終了・panic時はraw mode、マウス、代替画面、カーソルを可能な限り復元。
