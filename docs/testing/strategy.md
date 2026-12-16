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

## FR-ARTICLE-001：連続滞在の回帰試験

| 層 | 判定の分け方 |
|---|---|
| 時刻・入力 | 注入した単調時刻で期限直前／ちょうど／通過後を進め、要求は1回だけ。A→B→A、未確定ページ、クリック・ホイール、同時入力、手動未読・Undo／Redo、モード／フォーカス、更新・復帰・時計の飛びを[画面仕様](../ui/screens.md)と照合する。 |
| 設定・永続化 | [設定経路](configuration-audit.md)と[DB移行・同時変更](../design/storage.md)を分ける。設定世代の変更、別CLI、更新・代表変更・分離、削除、空き容量制限・復旧、終了、Writer待ち中の選択取消、commit失敗を検査。未読件数、更新未確認、保護、他の状態と履歴の不変も確認する。 |
| 実プロセス | Windows ConPTYとLinux PTYの[共通シナリオ](../../crates/perch/tests/tui_ipc_flow/dwell.rs)で設定なしの未読行を選ぶ。3秒未満の別CLI照合後は入力せず、画面と未読件数の変化を待ち、同じIDを再照合。`m` で未読にして3秒超維持、往復後の再計時、再起動後の永続性まで観測する。無効・短時間、設定画面、再読込失敗、読取専用も独立に扱う。 |
| 実機 | [Windowsデスクトップ](windows-desktop.md)などで、端末がフォーカス変化を伝えるかと、受信時の処理を区別する。疑似端末だけで物理的な切替を合格にしない。 |

未読の固定が前提の既存シナリオだけは隔離した設定で無効化し、件数・履歴・端末復元の照合を残す。従来の[長時間負荷](soak-phase5.md)を既定有効の検査や第6次の完走実績に数えない。
