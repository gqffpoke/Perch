# テスト戦略・完了条件

以下は本番Workspace作成後のコマンド。通常テストはcargo-nextest必須。[nextestのdoctest制約](https://nexte.st/docs/listing/)を考慮しRustdocは別に実行する。

```powershell
cargo fmt --all --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo nextest run --workspace --all-features
cargo test --workspace --all-features --doc
cargo build --workspace --release
```

デフォルトと --no-default-features でもビルド・nextest。変更に応じ設定検証、マイグレーション、CLIスナップショット、Rustdocリンク、性能試験を追加する。

| 対象 | 必須の確認 |
|---|---|
| core | proptest候補。正規化の冪等性、重複再取込、Undo/Redo、手動優先、スコア再評価、停止、通知抑制、プレビューと適用結果 |
| search | SQLと独立した逐次参照評価でID集合・順序・欠落確認。複数配信元、記号、1〜2文字、0件、複合条件 |
| fetch | ローカルHTTP、全対象形式、文字コード、不正日時、圧縮、切断、リダイレクト、304、4xx、5xx。仮想時間で時計変更・夏時間・復帰 |
| storage | SQLite実体で制約・検索。ファイルDBでWAL、競合、異常終了、全旧版からの移行、別プロファイルへ復元し論理比較 |
| tui | TestBackendとinsta候補。入力列、IME、結合文字、全半角、絵文字、日英混在。40×10、80×24、100×30、120×35、160×45、200×60、300×100 |
| cli/platform | 実プロセス間の切断・競合・非互換、終了コード、各出力形式、PowerShell、日本語、非対話 |
| 実機 | Windows Terminal、IME、Sixel、通知、クリップボード、マウス、端末復元、LinuxとSSH |

テストデータは一時領域とダミー資格情報に隔離。ログ・OPML・バックアップ・索引・キャッシュへの機密混入と、他オリジンへの送信を検査。実ディスク枯渇を起こさず失敗を模擬。自動化できない場合は再現手順を残す。

行カバレッジ努力目標は全体80%、core・移行90%、検索・ルール・同一性95%、サービス・ストレージ・TUI遷移85%。データ消失・誤処理を防ぐ分岐は数値によらず検証。
