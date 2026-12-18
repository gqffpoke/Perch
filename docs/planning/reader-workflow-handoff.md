# 使用後レビューの実装引き継ぎ

調査基準はローカル `main` の **`cabc608de3b352a3ff09f3cb0decdd6ca8c813b4`**。作成時点で `origin/main` より1コミット先にある。別環境では最初に次を確認する。終了コードが 0 以外なら、指定コミットを含む作業ツリーを確認してから着手する。未コミット変更は保護する。

```powershell
git status -sb
git log -5 --oneline
git merge-base --is-ancestor cabc608de3b352a3ff09f3cb0decdd6ca8c813b4 HEAD
git show --stat cabc608de3b352a3ff09f3cb0decdd6ca8c813b4
```

Q131 で仕様策定は終了。次の作業は残りの実装と検証。[設計の目次](../README.md)から[受け入れ仕様](../ui/reader-workflow.md)、[設定](../design/configuration.md)、[ADR 006](../adr/006-reader-workflow.md)、[ADR 007](../adr/007-reader-widgets.md)を読む。ここに記載する進捗は上記コミット時点の観察。後続コミットがある場合は差分を確認する。

## 最重要の変更点

**プレビューと Reader には ADR 007 と更新後の受け入れ仕様を適用する。** 以前のチャットの Q1〜Q131 のまとめには変更前の表示案が残っている。

| 対象 | 現在の方針 |
|---|---|
| 見出し・引用・リスト | 見出しに `#` を足さず、強調・罫線・List で構造を示す。引用は左罫線。プレーンテキストは原文を保つ。 |
| コード | 画面では言語名付きの角丸 Block とインライン装飾。全文コピーでは言語名と衝突しない長さのフェンスを出力する。 |
| スクロール | 本文右端に矢印なしの Scrollbar。旧案の上下中央の `⋮` 用の行を追加しない。未処理分は概算。表の行・リストの項目単位の移動も許容し、画面より高い内容も最後まで読めること。 |
| 表 | Ratatui Table、標準の列制約、段階的なセルの折り返しを維持する。列配置と文字位置の対応を壊さない。 |
| コピー | 部分選択は本文とリスト記号を含め、装飾や操作番号・自動折り返しを除く。全文は Markdown 風で URL と表を保持。保存原文、索引、ルール評価は不変。 |

実装の入口は [document.rs](../../crates/perch-tui/src/document.rs) の構造化と `Document::text`、[layout.rs](../../crates/perch-tui/src/document/layout.rs) の `ensure`、`reflow`、`link_at`、`copy_range`、[widgets.rs](../../crates/perch-tui/src/document/layout/widgets.rs) の描画。描画・選択・検索・リンク判定で同じ原文位置を使う。標準ウィジェット側で再度折り返すと当たり判定がずれる。

## 既存の実装を維持する範囲

- `0401bdc` でメインの終了確認、連打対策、`ui.confirm_quit`、`ui.keybindings.guide_delay`（300ms）と `timeout`（10秒、0で無期限）、入力待ちの解除と自動既読の取消を導入。確認・入力・終了時の順次実行停止も一部あり。時間設定の再読込は次のコンボから反映する。
- `6c03291` で依存更新済み。vt100 の端末寸法は非ゼロ型。Linux の資格情報は初期化失敗後の再試行のためにストアを直接利用する。依存更新は互換範囲外だけを理由に見送らず、必要機能の維持を判断基準にする。
- `8dc95a6` で改行を Git 属性で統一済み。配布物検証に CRLF 回避処理を戻さない。
- `cabc608` で上記の本文描画、長いタイトルの折り返し、日時の1行表示、リンクの押下・解放とドラッグの区別、表、スクロール、部分・全文コピーの実装が入った。以前の進捗表で未着手扱いだった部分。後述の境界条件は追加照合が必要。

## 残作業と着手順の提案

以下の順序は実装上の提案。各項目で最初に既存テストを読み、現状との差を再現するテストを追加する。仕様の詳細は[受け入れ仕様](../ui/reader-workflow.md)の同名の節に従う。

### 1. ガイドと操作対象

**最初の再現ケース**は、記事を1件以上残して Feeds にフォーカスし、`m` を押すこと。既定では記事変更要求を出さず、フッターにも表示しない。Articles に戻すと現在の状態に応じて Mark read / Mark unread を表示する。キー解除・変更、読み取り専用、対象なしでも確認する。

- [actions.rs](../../crates/perch-tui/src/actions.rs) の `disabled`、`invoke`、コンテキストメニュー、[keys.rs](../../crates/perch-tui/src/keys.rs) の割り当て、[input.rs](../../crates/perch-tui/src/input.rs) の `invoke_bindings` と部分一致、[render.rs](../../crates/perch-tui/src/render.rs) の固定フッターを照合。現在記事が存在してもフォーカスによって操作対象が変わる。記事側での配信元参照・移動は許可する。
- 表示名・可否・理由を各経路で共有。フッター、右クリック、コンボは実行可能なものだけ。ヘルプには条件と全割り当て、パレットには無効理由。代表キー、狭幅の項目単位省略、複数列ガイド、画面高の約半分の上限、超過件数と `?` の優先順位を実装する。
- 無効な後続しかない場合の待機を防ぐ。直接入力・別名・複数コマンドの途中でも再判定し、失敗・実行不可で後続を止める。非同期の要求送出と成功確定を区別する。

### 2. 確認とフィード追加

- 現在も `actions.rs` に `Add feed?`、`Save setting?` と配置後の認証入力がある。URL 段階で任意認証、認証要求から再試行、候補1件の自動選択、重複時は既存購読へ案内、Esc で入力を保って前段へ。配置確定で追加する。設定は Enter で検証・保存し、失敗や外部競合の保護を維持。
- 購読解除・フォルダー削除・記事削除は対象名や件数付きの既定 No。一括処理、インポート、ルール適用のプレビューは残す。CLI・IPC の安全フラグは維持する。
- [TUI テスト](../../crates/perch-tui/src/tests.rs) の `settings_save_discard_cancel_only_writes_after_explicit_save`、候補選択・設定拒否の試験、[端末統合テスト](../../crates/perch/tests/tui_ipc_flow.rs) の入力列も更新対象。不要になった肯定キーが次のコマンドに漏れないことを確認する。

### 3. フォルダーの寿命と入力

- [feeds.rs](../../crates/perch-storage/src/feeds.rs) の `folder`、`persist`、`folders`、`remove_folder`、追加・移動・解除、OPML の各経路を確認。必要な階層の生成と不要な祖先の整理を同じ取引で行う。停止中・子孫の購読は維持。アーカイブのみは通常一覧と候補から隠し、旧所属を再購読の初期値にする。今回の明示配置とルート指定を優先する。
- `fn`、`folder_add`、`perch feed folder add` を廃止。専用の互換処理は不要。[cli.rs](../../crates/perch/src/cli.rs)、[engine.rs](../../crates/perch/src/engine.rs)、[ui.rs](../../crates/perch/src/ui.rs)、TUI の API・入力・設定検証・ヘルプ・既存テストも検索する。明示削除は既存の親への移動を活用し、`fd` を対象別に分岐。非表示の同名階層を含め、衝突時は全体を中止。CLI の `--unfile` は残す。
- 追加・移動は入力欄から開始。候補未選択と先頭候補を区別し、↓ → Enter で直接確定、Tab は編集継続、空ならルート。パスの候補順位はコマンド検索と異なる。移動後の展開・選択、削除後の祖先への復帰、意図しない既読化も試験する。

### 4. コマンド検索

`actions.rs` の `suggest` は現在 `contains(&q)`。1 のコマンド情報を使い、内部名・表示名・説明・別名を横断して空白 AND、縦棒 OR、飛び飛び一致、誤字許容、安定した順位と強調を実装。Ctrl+P は最上位選択、`:` は完全一致または明示選択で実行。引数付き入力、未完成の OR、未知コマンドの訂正、無効候補での誤実行防止、削除確認をテストする。記事検索の文法には混ぜない。

### 5. 記事一覧と永続化

- [設定モデル](../../crates/perch-app/src/config/model.rs) はまだ `fetched`。既定を `published` 降順へ。保存済み検索、CLI、TUI のフォールバックを照合し、既存の明示指定を保持する。[query.rs](../../crates/perch-storage/src/query.rs) では日時欠損時の並び・カーソルと「古い記事」の比較に差がある。第1日時は公開日時または初回取得日時。同日時は初回取得日時・安定 ID で整列し、古い記事の判定は第1日時だけ。ページ境界・単一フィードの最適化・複数配信元・選択復元・大規模一覧も確認する。
- `render.rs` は現在14列で切り詰め。新設する `ui.articles.feed_max_width` は既定16、0で非表示。対象の最長表示幅まで空白埋めし、省略記号も上限内。単一フィードとその範囲内検索では全密度で省略。複数フィードでの重複表示、狭幅、ページ追加や既読変更時の位置ずれを検証。幅決定のために全記事を走査しない。

### 6. ADR 007 の上に残る表示調整

- **日時の要検証点**。現状は `render.rs` が `/ui/datetime/article_detail` の有無で明示書式を判定する。一方 `ui.rs` の `ui_options` は既定値を含む設定を JSON 化する。未指定でも明示扱いとなり短縮候補を飛ばす可能性がある。実設定の読込から未指定・明示指定・公開日時なし・狭幅を再現して判断する。タイトルの詳細全文、低い画面でも本文領域が残ることも確認。
- `look.subdued` が日時と境界線で共用されている。全テーマと継承の分離を仕上げる。[設定資料](../design/configuration.md)に残る `preview_continuation`、`code_fence` の用途は ADR 007 のスクロールバーとコード枠・言語名に対応付け、資料との整合を取る。旧装飾は追加しない。
- 回帰試験の起点は `reader_widgets_render_and_reflow`、`reader_click_opens_same_link_but_drag_does_not`、`reader_link_words_share_one_destination_and_copy`、`copy_uses_source_structure`、`table_layout_is_incremental_and_preserves_logical_cells`。折り返しと表内リンク、押下中の記事変更・スクロール、既読状態、横移動、背の高い行、コピーから装飾を除く条件を照合。不足分だけ補う。[性能計測の条件と再現方法](../testing/performance.md#preview-と-reader-のウィジェット描画)も参照。

## 検証と完了時の更新

引き継ぎ作成時に Windows で `cargo nextest run --locked -p perch-tui --all-features --no-fail-fast` を実行し、113件成功、2件スキップ。これは TUI の現状確認に限る。改行統一時のワークスペース全体の結果は `cabc608` より前のもの。

- [作業規約](../../AGENTS.md)と[品質基準](../testing/strategy.md)に従う。通常のプロファイル、資格情報、通知先は使わない。不具合は先に再現テストを追加。Windows 11 x86_64 を優先し、Linux x86_64 GNU も検証する。ローカルでは PATH に nextest がない場合、既存の `target/tools/cargo-nextest.exe` をプロセス内の PATH に追加できる。
- 対象テストの後に fmt、Clippy、nextest（既定・全機能・既定機能なし）、Rustdoc、release build。CLI・キー・設定変更時は [CI](../../.github/workflows/quality.yml) の手順で `config_reference`、`scripts/reference.py`、必要ならライセンスを再生成。利用ガイド、既定設定、スキーマ、CLI 契約、配布物の smoke まで揃える。旧仕様の期待値だけを直し、検証の削除や警告抑制で通さない。
- 追加の仕様変更は ADR に理由を残す。完了時には実装範囲、実行済み試験とスキップ、残課題を分けて報告する。公開・外部送信・個人用 dotfiles の編集には個別の許可が必要。

## 2026-12-19 作業ツリーでの実装完了・回帰検証

基準 `cabc608` → `1cc79d0` → 作業ツリー（受け入れ仕様・ADR 007 準拠）。Windows 11 x86_64 と Linux x86_64 GNU（WSL2）の両環境で残件実装と全検証を完了した。

| 項目 | 実装・修正内容 | 検証結果 |
|---|---|---|
| ガイドと対象 | 全操作の可否・表示名・説明・利用条件の統一、単一コマンドのユーザー指定キー優先、`R Reload` のフッター反映、多段別名解決と失敗・不可時の確定的な順次実行停止（`open_url` の `Idle` 継続含む）、ヘルプへの条件・Reader 割り当て表示、右クリックメニューのフォルダー対応と空メニュー抑止 | TUI 単体試験・実プロセス PTY 試験で検証済み |
| 確認と追加 | `import_preview`・`rule_test` の二重確認を廃止しプレビュー確定で即時実行、単一候補からの重複検出・アーカイブ復元の候補保持、`feed_add` の重複案内と候補変化時の再試行、`Enter` 保存と `Esc` 破棄・候補復帰 | TUI 単体試験・`ui.rs` 統合試験・PTY 試験で検証済み |
| 配置とフォルダー | `fn` / `folder_add` / `perch feed folder add` 廃止、`folder_remove` 内部コマンド分離、同名子階層（`A/A`）を含む削除の原子的昇格、非表示ブランチ衝突時の中止と改名案内、既存空階層の整理、末尾削除後の `All Unread` 復帰と展開・選択復元 | `perch-storage` ライフサイクル試験・TUI 単体試験で検証済み |
| コマンド検索 | 全登録コマンドの表示名・説明網羅、フィールド別ランキング（完全・前方・単語・部分・飛び飛び・誤字）、`:` の引数付き入力維持と実行、無効理由を除いた一致強調 | TUI 単体試験で検証済み |
| 記事一覧と永続化 | `published` 降順既定と欠損補完、保存済み検索の明示ソート上書き（`ui.rs` の既定照合修正）、公開日時順先頭ページの二経路最適化、フォルダー範囲別のフィード列幅計算と狭幅での単調劣化（フィード縮小→フィード省略→日時省略） | `perch-storage`・`ui.rs`・TUI 単体試験・大規模先頭50件計測で検証済み |
| Reader / Preview（ADR 007） | 日時の全フォールバック段階（公開＋取得・取得のみ・明示書式・狭幅非表示）、`table_header` 継承保護と `monochrome` の日時控えめ表示、`Document::text` の同一 URL 重複回避とバッククォート言語名衝突回避、横スクロール時の押下リンク解除 | TUI 単体試験・`document.rs` 試験・`reader_widget_timings` で検証済み |

### 実行済み検証

- **フォーマット・リント・Rustdoc**：`cargo fmt --all --check`、`cargo clippy --workspace --locked --all-targets --all-features -- -D warnings`、`RUSTDOCFLAGS="-D rustdoc::broken_intra_doc_links" cargo doc --workspace --locked --all-features --no-deps`、`cargo test --workspace --locked --all-features --doc`（21件成功）すべて合格。
- **Windows 11 x86_64**：
  - `cargo nextest run --workspace --locked`：394成功、0失敗、19スキップ
  - `cargo nextest run --workspace --locked --all-features`：394成功、0失敗、19スキップ
  - `cargo nextest run --workspace --locked --no-default-features`：389成功、0失敗、19スキップ
  - `cargo build --workspace --release --locked --all-features`、`config_reference`、`scripts/reference.py`、`scripts/licenses.py --check`、`test_soak_audit.py`（8件）、`test_windows_desktop_fixture.py`（3件）、`scripts/package.py`、`scripts/smoke.py` すべて合格。
  - release `reader_widget_timings`（合成本文 102,213 バイト、TestBackend 100×32）：解析 p50 4.671 / p95 7.163 ms、解析＋描画 p50 4.982 / p95 7.647 ms、スクロール＋描画 p50 0.278 / p95 0.400 ms。
- **Linux x86_64 GNU（WSL2）**：
  - `cargo clippy --workspace --locked --all-targets --all-features -- -D warnings` 合格
  - `cargo nextest run --workspace --locked`：396成功、0失敗、21スキップ
  - `cargo nextest run --workspace --locked --all-features`：396成功、0失敗、21スキップ
  - `cargo nextest run --workspace --locked --no-default-features`：391成功、0失敗、19スキップ
  - `cargo test --workspace --locked --all-features --doc`、`cargo build --workspace --release --locked --all-features`、`scripts/package.py`、`scripts/smoke.py` すべて合格。
- **スキップ内訳・残課題**：スキップされた19〜21件はいずれも手動の大規模フィクスチャ／性能・実機／OS 固有の `#[ignore]` 試験。物理端末での配色・文字属性・IME・Sixel・実デスクトップ通知・クリップボードの最終目視確認は実機確認の対象として残る。
