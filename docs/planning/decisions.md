# ラウンド別決定履歴

全問の逐語録ではなく変更点と仕様の参照先を残す。最新の範囲指定を優先する。

| Round / Q | 決定の要約 | 参照 |
|---|---|---|
| 1 / 1–12 | トリアージと監視。詳細設計後に全体実装 | [目的](../requirements/product.md) |
| 2 / 13–30 | 既読・自動化。Q21の5分を後に15分へ変更 | [取得](../design/feeds.md) |
| 3 / 31–56 | 初回すべて未読、Cookie/OAuth、横3ペイン、ドラッグ | [画面](../ui/screens.md) |
| 4 / 57–90 | Q82は絶対日時のみ。入力とOS連携 | [操作](../ui/keybindings.md) |
| 5 / 91–123 | URL統合、更新、手動優先、検索とルール共通化 | [検索](../design/search.md) |
| 6 / 124–158 | SQLite、バックアップ、CLI並行利用 | [永続化](../design/storage.md) |
| 7 / 159–196 | Rustと7層の責務。OSはWindows 11/Linuxのx86_64限定 | [構成](../architecture/overview.md) |
| 8 / 197–231 | Windows設定もLinux式、Workspace、開発規約 | [設定](../design/configuration.md) |
| 9 / 232–267 | 既定プロファイル階層省略、配信情報分離、Undo | [永続化](../design/storage.md) |
| 10 / 268–303 | 操作モード、キーバインド、マウス | [操作](../ui/keybindings.md) |
| 11 / 304–345 | TOML、継承、コマンド、ホットリロード | [設定](../design/configuration.md) |
| 12 / 346–381 | 性能目標と独立試験の許可 | [性能](../testing/performance.md) |
| 13 / 382–411 | SQLite物理方針、バックアップ暗号化なし | [永続化](../design/storage.md) |
| 14 / 412–444 | nextest必須、参照評価、統合試験 | [品質](../testing/strategy.md) |
| 15 / 445–476 | Perch、GitHub、MIT予定、Windows ZIP・Linux tar.gz限定 | [配布](../development/release.md) |
| 16 / 477–500 | Perch統一、Q480 Chrome UA、技術判断は原則自律 | [後続計画](implementation-plan.md) |

Q497・Q500の後に範囲変更。このチャットはリポジトリ内の資料作成で終了。dotsへの依頼は保留、サブエージェントでUltraを使わない。追加の最終承認ラウンドは設けない。
