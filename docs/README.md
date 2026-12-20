# Perch 設計資料

ここは Perch の仕様と設計の入口。初回リリースに向けたローカル候補を検証中。仕様に記載があることと、実装・検証の合格は別。現在の判定は[検証記録](testing/release-verification.md)を参照。

| 読む目的 | 参照先 |
|---|---|
| 利用者・範囲・受け入れ条件 | [要求仕様](requirements/product.md) |
| 責務と並行処理 | [アーキテクチャ](architecture/overview.md) |
| 取得・認証・通知 | [フィード](design/feeds.md) |
| 記事・状態・保持・復元 | [永続化](design/storage.md) |
| 検索と自動化 | [検索・ルール](design/search.md) |
| ファイル構成とCLI | [設定](design/configuration.md)・[CLIとIPC](design/cli.md) |
| 第2回使用後レビュー | [一覧と本文の操作](ui/reader-workflow.md)・[ADR 008](adr/008-reader-interaction.md) |
| 使用後レビューの確定仕様 | [操作・閲覧の受け入れ仕様](ui/reader-workflow.md)・[ADR 006](adr/006-reader-workflow.md) |
| 使用後レビューの残りを実装する | [実装引き継ぎ](planning/reader-workflow-handoff.md)・[ADR 007（プレビューの更新）](adr/007-reader-widgets.md) |
| 画面設計・操作 | [画面](ui/screens.md)・[キーとマウス](ui/keybindings.md)・[滞在による自動既読](adr/005-cursor-dwell.md) |
| 実装の合否 | [要求ID別結果](testing/release-verification.md)・[詳細監査](testing/feature-audit.md)・[CLI・IPC統合検証](testing/cli-phase5.md)・[大規模一覧の反復・障害試験](testing/browse-phase5.md)・[全設定の反映経路](testing/configuration-audit.md)・[試験方針](testing/strategy.md)・[性能目標](testing/performance.md)・[実行時計測](testing/runtime-probes.md)・[起動16工程](testing/startup-stages.md)・[7日間試験と証跡の監査](testing/long-run.md)・[第5次の負荷と監視](testing/soak-phase5.md)・[Windows実機の隔離手順](testing/windows-desktop.md) |
| 開発・配布 | [開発とリリース](development/release.md) |
| 選定根拠と変更履歴 | [ADR](adr/README.md)・[ラウンド別決定](planning/decisions.md) |
| 後続作業 | [実装計画](planning/implementation-plan.md)・[検証残件](planning/verification.md) |

同じ内容を複数箇所で管理しない。要求IDは目的と合否を参照するために使用し、詳細な動作は各分野の文書を正とする。Q番号は過去の議論を追跡するための識別子。
