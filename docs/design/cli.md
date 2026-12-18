# CLI と IPC

引数なし、または perch tui で起動。--profile、--config-dir、--data-dir、--portable、--read-only、--non-interactive を提供。非対話時は入力待ちを作らない。`config edit` と `feed authenticate` は、明示フラグがなくても対話端末のない呼出しでは開始しない。破壊的操作は明示指定が必要。読取専用では閲覧既読化・更新・保守も停止。

| サブコマンド | 操作 |
|---|---|
| feed | add / list / show / edit / remove / pause / resume |
| article | list / show / read / unread / star / hide |
| search / unread | 式検索・件数、0件も成功 |
| update | 期限到来分、--all、--feed、--force |
| import / export | OPML |
| rule | list / test / apply |
| config | init [--full]、show [--effective / --defaults / --diff]、edit、validate |
| backup | create / list / restore |
| database | check / optimize / rebuild-search / stats |
| doctor / completions | 診断・PowerShell／Bash／Zsh／Fish／Elvishの補完 |
| job | 稼働中リーダーへの非同期依頼・状態・結果・取消 |

Table、Plain、JSON、JSONL、CSV。stdoutに結果、stderrに警告と進捗。JSONはsnake_case、日時はオフセット付き。終了コードは0成功、1一般、2引数、3設定、4DB、5通信、6認証、7一部成功、8使用中。

同一プロファイルのTUIは1つ。起動中はCLI要求を同一ユーザー限定のWindows名前付きパイプまたはLinux Unixドメインソケットから転送。JSON-RPC 2.0の外枠とPerch固有の互換版を使用。プロトコル版を確認し非互換・通信失敗時に直接書込へ移行しない。TUI不在で排他所有できる場合だけCLI単体実行。長時間ジョブは進捗、キャンセル、ホスト起動中の非同期依頼に対応。

バックアップ作成は稼働中も許可。実行中のリーダーへ `update --background` または `job start import|backup|rule-apply|search|integrity` で送信し、`job list/status/cancel/result` で確認する。更新はコミット済みのフィードを残す。背景の取り込み・ルール再適用は確定前の取消で全変更を取り消す。オンラインバックアップは検証完了後にのみ上書きなしに公開する。検索・メンテナンスの結果はサイズ制限を超えて保持しない。TUI経由の同期 `search` と `article list` は、投影行10,000件またはメタデータ4MiBを超えた場合に終了2で拒否し、部分一覧を成功として返さない。単体CLIと正確な `--count` は対象外。詳細は[第5次の統合試験](../testing/cli-phase5.md)を参照。復元、移行、DB完全再構築、プロファイル削除は排他操作。外部コマンドは引数単位でプレースホルダーを置換しシェルを経由しない。

[ADR 006](../adr/006-reader-workflow.md) により `feed folder add` を廃止。配置と公開日時順の規則は TUI と共有し、非対話処理の確認フラグと出力形式は維持する。
