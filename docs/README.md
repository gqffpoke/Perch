# Perch 設計資料

以下は実装予定の仕様。検証済みの範囲は[実測記録](benchmarks/search.md)に限定する。

| 読む目的 | 参照先 |
|---|---|
| 利用者・範囲・受け入れ条件 | [要求仕様](requirements/product.md) |
| 責務と並行処理 | [アーキテクチャ](architecture/overview.md) |
| 取得・認証・通知 | [フィード](design/feeds.md) |
| 記事・状態・保持・復元 | [永続化](design/storage.md) |
| 検索と自動化 | [検索・ルール](design/search.md) |
| ファイル構成とCLI | [設定](design/configuration.md)・[CLIとIPC](design/cli.md) |
| 画面設計・操作 | [画面](ui/screens.md)・[キーとマウス](ui/keybindings.md) |
| 実装の合否 | [テスト](testing/strategy.md)・[性能](testing/performance.md) |
| 開発・配布 | [開発とリリース](development/release.md) |
| 選定根拠と変更履歴 | [ADR](adr/README.md)・[ラウンド別決定](planning/decisions.md) |
| 後続作業 | [実装計画](planning/implementation-plan.md)・[検証残件](planning/verification.md) |

同じ内容を複数箇所で管理しない。要求IDは目的と合否を参照するために使用し、詳細な動作は各分野の文書を正とする。Q番号は過去の議論を追跡するための識別子。
