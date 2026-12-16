# 検索とルール

## 条件式

通常検索・仮想フィード・ルールは共通AST。括弧 > NOT（短縮形 -）> AND（空白も可）> OR。大文字演算子を予約し引用符でフレーズ指定。比較、両端を含む範囲、明示した /pattern/i に対応。Rust regex の範囲を採用し先読み・後方参照は対象外。

| 種類 | フィールド |
|---|---|
| 配信情報 | title、body、summary、author、url、domain、feed、folder、feedtag |
| 記事状態 | tag、is、score、has |
| 日時 | published、fetched、updated、read |

無指定はタイトル・概要・本文。例は `(title:Rust OR tag:rust) is:unread score:>=50`、`fetched:>=-7d`、`published:today`。相対指定は条件内のみ。画面は絶対日時。通常検索だけ search:ID で保存済み検索を参照できる。Hidden・アーカイブは明示条件で表示。Starred・Read Later専用一覧では解除済み記事も対象。

配信元と本文の積条件は同一entryで満たす。各entryの一致を記事IDで統合して一致箇所を提示。記事共通の状態は各entryから参照。英字大小、全半角を吸収し記号・アクセント・ひらがなとカタカナの差を残す。C#、.NET、結合文字、互換文字で検証。入力補完・履歴・位置つきエラーを提供。

検索開始は150〜250ms待機。無指定の1文字はタイトルのみと明示しEnterで全文。body指定は優先。2文字は本文・概要のBigram候補、3文字以上はFTS5 trigram候補。元文字列と正規化値を区別。位置情報省略時には全trigramのANDで絞り原文相当の正規化テキストで再確認。短語は逐次検索でも正確性を保つ。検索方式は[検証中](../benchmarks/search.md)。結果は先頭ページを優先し総数は非同期。暗黙の打切りなし。一括操作は範囲確定後。[ADR 004](../adr/004-progressive-browse.md) は採用方式、同じ時点での結果確定、時間／一時容量の明示的な失敗と再試行の境界を記録する。

## 評価手順

1. new_article、article_updated、new_source、manual から対象を選ぶ。設定変更時は全既存記事への自動再適用なし。
2. 原情報、フィード設定、手動タグ・上書きを基準にスナップショットを作成。前回の自動分類と加算スコアを除外する。通常検索は現在の有効値を見る。
3. 定義順に同じ基準状態を評価。stop_processingは直ちに停止。状態・タグごとに最後の指示を採用。配信元基本スコアの最大値に記事あたり各ルール1回の加減算を適用。広い整数で計算後i32の範囲検証。
4. 手動変更を優先し、自動管理へ戻す操作を用意。自動タグ・Hidden・スコアは再計算。既読、Starred、Read Laterは条件が外れただけでは戻さない。複数の付与理由を保持。
5. 通知要求は記事単位で集約し抑制を優先。コミット後に外部処理。手動再適用で既定通知なし。プレビュー、一致理由、内訳、変更差分、Undoに対応。

アクションは mark_read、mark_unread、star、unstar、read_later、remove_read_later、hide、unhide、add_tag、remove_tag、add_score、notify、suppress_notification、stop_processing。任意のシェル実行は対象外。
