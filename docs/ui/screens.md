# 画面仕様と文字モック

起動時は All Unread、初回取得日時の降順、中央にフォーカス。スプラッシュなし。160×45を基準に、左20%、中央40%、右40%。最小幅22/36/40列と境界を確保できなければプレビューから畳む。横並び、左＋上下、2ペイン、単一を選べる。フォーカス・選択記事を保持。

```text
Feeds             │ All Unread                         │ Preview
All Unread    128 │ ● ★ 2026-12-16 09:32  Rust release │ Rust release
Starred        24 │ ●   2026-12-16 09:25  非同期処理   │ Rust Blog
Read Later     12 │ ↻   2026-12-16 09:10  Update       │ 2026-12-16 09:32:15 +09:00
Updated         4 │                                    │
Smart Feeds       │                                    │ Article body …
Pinned            │                                    │
Feeds / Tags      │                                    │
Hidden / Archived │                                    │
128 unread | 12 new | Last refresh 2026-12-16 09:45:02 | NORMAL
?:Help  Enter:Open  o:Browser  m:Read  R:Reload  q:Quit
```

列は未読、フラグ、取得日時、フィード名、タイトル。タイトル優先でフィード名、日時を順に省略。Compact、Comfortable、Expanded。日時は全画面で絶対表記。フィード選択100〜150ms、本文未キャッシュ50〜100ms待機。旧本文と新タイトルを混在させない。移動だけでは既読化しない。

| 画面 | テキストモック | 確定・戻り |
|---|---|---|
| 初回 | No subscriptions yet · a Add · i Import · , Settings | 明示追加。サンプルなし |
| 未読なし | No unread articles · Last refresh · Next refresh | Rで再構築 |
| 追加 | URL → Available feeds → Folder → Add | 候補と認証参照を確認 |
| Reader | Title / Published / Fetched / Body / Links | Enterで既読、Escで位置復元 |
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
