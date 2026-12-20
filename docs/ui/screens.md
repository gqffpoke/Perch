# 画面仕様と文字モック

起動時は All Unread、公開日時の降順（欠損時は初回取得日時）、中央にフォーカス。スプラッシュなし。160×45を基準に、左20%、中央40%、右40%。最小幅22/36/40列と境界を確保できなければプレビューから畳む。横並び、左＋上下、2ペイン、単一を選べる。フォーカス・選択記事を保持。

```text
             Feeds              │               All Unread            1/128 │ Rust release
  All Unread                128 │>● ★ 2026-12-16 09:32  Rust release       │ Rust Blog
  All Articles      128 / 1,234 │ ●   2026-12-16 09:25  Async processing   │ Published 2026-12-16 09:32:15 · Fetched 2026-12-16 09:33:00
  Starred                    24 │ ↻   2026-12-16 09:10  Update             │ https://example.org/rust/release
  Read Later                 12 │                                          │ ───────────────────────────────────────────────────────────
  Updated                     4 │                                          │ # Release notes
  Hidden                        │                                          │ ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
  Archived                      │                                          │
  ▾ Development      12 /   350 │                                          │ Article body …
      Rust Blog       8 /   120 │                                          │
128 unread | 12 new | Last refresh 2026-12-16 09:45:02 | NORMAL
?:Help  Enter:Open  o:Browser  m:Read  R:Reload  q:Quit
```

列は未読、フラグ、取得日時、フィード名、タイトル。タイトル優先でフィード名、日時を順に省略。Compact、Comfortable、Expanded。日時は全画面で絶対表記。フィード選択100〜150ms、本文未キャッシュ50〜100ms待機。旧本文と新タイトルを混在させない。

## 記事一覧の自動既読

| 表示・操作 | 計時と反映 |
|---|---|
| 通常モードで記事一覧にフォーカス | 利用者が明示的に選んだ非表示でない未読記事1件だけの連続滞在を計る。検索結果も同じ。プレビューの表示・非表示は問わない。有効時は既定3秒の経過後に1回だけ既読にする。 |
| 起動直後、保存位置の復元、フィード変更、検索・再構築、削除や更新での自動選択 | 表示・復元だけでは開始しない。別の記事に移ると前の時間を破棄する。元の行に戻っても合算しない。 |
| フィードツリーやプレビューへフォーカス移動、Visual・複数選択、検索・コマンドの入力、設定・ヘルプ・ダイアログ | 対象外。離れる前の時間は引き継がず、戻ってから改めて移動またはクリックする。Readerは明示閲覧として即時既読。 |
| 再描画、リサイズ、未読集計、総数確定、別の記事の変化、版や代表が変わらないメタデータ更新、プレビュー完了 | 同じ記事の同じ選択が有効な限り、計時は巻き戻さない。 |
| 非表示・削除、既読化、記事の版・代表配信元の変更や手動分離、読取専用・復旧・保護状態、終了 | 保留を取り消す。対象が手動やUndoで未読に戻るなど選択中の読取世代が変わった場合、別の記事へ移るまで同じ記事を再び自動既読にしない。 |
| 自動既読が確定 | 記事の未読印と、影響を受けるステータス・未読件数を更新する。アーカイブにしかない記事は全体の未読件数を減らさない。固定一覧の対象・順序とカーソルは維持し、次の記事を連鎖して既読にしない。`R` や別の一覧への切替で条件を改めて評価する。 |

[入力操作](keybindings.md)、[設定変更](../design/configuration.md)、[端末の制約と競合処理](../adr/005-cursor-dwell.md)を参照。

## 画面別の操作

| 画面 | テキストモック | 確定・戻り |
|---|---|---|
| 初回 | No subscriptions yet · a Add · i Import · , Settings | 明示追加。サンプルなし |
| 未読なし | No unread articles · Last refresh · Next refresh | Rで再構築 |
| 追加 | URL → 必要時のみ候補選択 → Folder | [配置の確定で追加](reader-workflow.md#確認と追加) |
| Reader | Title / Published / Fetched / URL / Body / Links | Enterで既読、Escで位置復元 |
| 全体検索 | Search > is:unread · Showing 1–50 of … | 補完、履歴、キャンセル |
| 絞り込み | Filter > tag:rust | 現在の範囲を維持 |
| タグ | Edit tags · [✓] All · [-] Some · [ ] None | Space変更、Enter差分適用 |
| パレット | Command > mark · Mark as read | 実行不可理由を表示 |
| 設定 | Setting / Value / Source | 未保存時 Save・Discard・Cancel |
| ルール | Condition / Actions / Preview / Matches | 適用前に対象件数と差分 |
| 診断 | Status / Last success / Next check / History | 認証情報は除外 |
| 通知履歴 | Time / Article / Reason / Result | 記事へ移動 |
| バックアップ | Time / Size / Version / Validate | 復元は排他操作 |
| ヘルプ | Key / Action / Context | 有効設定を参照 |
| 復旧 | File / Line / Error · Edit · Reload | 正常化まで自動処理停止 |

本文はHTML→幅非依存の文書→折返し→描画。見出し、強調、リスト、引用、コード、表、番号付きリンク、画像代替を保持。端末制御文字は無効化。結合文字・絵文字を分割しない。コード横スクロール、言語明示時のハイライト、長文の段階表示。画像は明示取得のみ。ratatui-image、Sixelを優先検証。未対応時は代替文字とリンク、任意で半ブロック・外部表示。全画面、保存、URLコピー。Faviconなし。

テーマはterminal既定、dark、light、monochrome、high-contrast。ANSI16/256/RGB、Unicode標準、ASCIIとNerd Fonts任意。フォーカス、複数選択、検索、スコア、記事状態、基本の順で属性を優先。通常通知3秒、警告8秒。色だけに依存しない。
