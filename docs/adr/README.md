# 設計判断記録

| ADR | 状態 | 背景・採用理由・代償 |
|---|---|---|
| 001 RustとTUI | 採用 | Windows/Linuxで単一バイナリ。RatatuiとCrosstermを活用し独自描画を抑える。端末固有機能は実機確認が必要 |
| 002 Workspace | 採用 | 単一パッケージより依存境界を明確にする7分割。契約が必要な箇所だけtrait化 |
| 003 Tokio | 採用 | HTTPとIPCを共通基盤で扱う。同期DB・重い計算は隔離 |
| 004 SQLite | 採用 | 外部DB不要、関連と原子更新を扱う。単一Writerの待ち時間を検証 |
| 005 記事統合 | 採用 | 重複処理を減らすため状態を共有。配信内容を保持し誤統合は手動分離 |
| 006 検索 | 暫定 | 逐次検索は0件時に遅い。FTS5＋Bigramを比較し容量・書込コスト次第でTantivy検討 |
| 007 IPC | 採用 | 常駐サービスを避けTUI起動時は処理集約。版交渉と排他管理が必要 |
| 008 設定 | 採用 | dotfiles共有のためWindowsもXDG_CONFIG_HOMEと ~/.config を尊重。可変データは別管理 |
| 009 nextest | 採用 | 開発・CIの通常試験を統一。stableのdoctestだけCargo併用 |
| 010 配布 | 採用 | 初回はZIPとtar.gzのみ。パッケージ登録と自己更新を保守対象から除外 |

設計段階の一覧。実装時に具体化した根拠と代償は下記の個別ADRに残す。[要求ID別の検証記録](../testing/release-verification.md)、[検索の予備調査](../benchmarks/search.md)、[テスト方針](../testing/strategy.md)、[決定履歴](../planning/decisions.md)を参照。


- [ADR 001 — 初回実装の実行モデル](001-runtime-foundation.md)

- [ADR 002 — フィード設定の継承と更新期限](002-feed-overrides-and-refresh.md)

- [ADR 003 — 設定のステージングと原子的な反映](003-transactional-config-reload.md)

- [ADR 004 — 同一読取時点での一覧の先行表示](004-progressive-browse.md)

- [ADR 005 — 記事一覧のカーソル滞在と条件付き既読](005-cursor-dwell.md)

- [ADR 006 — 日常操作の確認と記事の読みやすさ](006-reader-workflow.md)

- [ADR 007 — Preview と Reader の描画に Ratatui の標準機能を使う](007-reader-widgets.md)
- [ADR 008 — 一覧、購読追加と本文のマウス操作](008-reader-interaction.md)
