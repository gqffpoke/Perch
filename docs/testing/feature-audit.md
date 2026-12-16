# 詳細仕様の再監査

製品仕様の代わりではない。第4・5次の監査と第6次で変わる自動既読の範囲を分ける。要求ID別の採否は[検証記録](release-verification.md)、全設定は[設定経路](configuration-audit.md)、性能は[SQLite実測](../../crates/perch-storage/VERIFICATION.md)と[実行時計測](runtime-probes.md)、実機手順は[Windowsデスクトップ](windows-desktop.md)を参照。

| 判定 | 意味 |
|---|---|
| **実装済み・検証済み** | 表に記載した利用経路と結果を確認。より広い環境は別行で判定する。 |
| **実装済み・追加検証が必要** | 実装は確認したが、利用条件の一部や全境界の検証が残る。 |
| **実装済み・実機環境待ち** | 実装・隔離試験とは別に、実デスクトップや物理装置の観測が残る。 |
| **部分実装**／**未実装** | 設計された機能の一部だけ使える／利用経路がない。試験不足とは分ける。 |
| **評価して非採用**／**当初の要求範囲外** | 比較の上で不採用／製品の必須条件ではない。 |

## フィード・取得

| 詳細 | 判定と根拠 |
|---|---|
| RSS 2.0／RDF／Atom／JSON Feed、文字コードと異常入力 | **実装済み・検証済み**: fetchの `rss_content_identity_url_and_schedule` と文書fixtures、`one_broken_item_does_not_hide_healthy_xml_siblings`、`http_charset_is_honored_even_when_bytes_are_also_valid_utf8`、実CLIの合成RSS。BOM・Shift_JIS系、破損項目から同胞を切り離す動作。 |
| HTML候補、OPML階層・重複・無効行 | **実装済み・検証済み**: `discovery_resolves_without_fetching`／`public_hierarchical_opml_roundtrip`、番号選択とCLI dry-run、`rule_and_opml_confirmation_cannot_apply_a_different_preview`。固定したプレビューと同じOPMLだけを適用し、通常ファイル以外・確認の再利用は拒否。 |
| オフライン追加予約 | **実装済み・検証済み**: 展開した配布物から `feed add --offline` と `feed list`。実購読へのアクセスなし。 |
| フィード上書き・継承・解除・時刻再計算 | **実装済み・検証済み**: `feed edit --setting` と `feed show` で値・出所・予定理由。配布物テストで manual→1m、明示false→inherit、off／0。 `per_feed_diagnostic_settings_cli_accepts_values_and_rejects_invalid_input`、`inherited_update_policy_reloads_and_survives_restart_preserving_ack_semantics`、`in_flight_edits_and_offline_restart_keep_server_deadlines`。 |
| HTTP・RSSヒント、304、強制、停止と急増 | **実装済み・検証済み**: `conditional_get_cache_and_force`、`failures_preserve_validators_and_retry_headers`、`skip_calendar_and_permanent_closures`、`surge_staleness_and_permanent_move_are_public_and_verified`。Retry-After、HTTP freshness、RSS ttl／skipHours／skipDays、停止・急増の出所を個別確認。あらゆるサーバー実装・ヒントの組合せまでは含まない。 |
| 301／308 移転 | **実装済み・検証済み**: 保留した恒久移転を確認適用、同一オリジンの明示的な自動移転、保護URL・一時リダイレクトとの差、CLIと診断パネル。 |
| 抽選・ホスト制御、取得履歴、失敗再試行 | **実装済み・検証済み**: Admission、仮想時刻、`fetch_history_and_delivery_selection`、`queued_feed_edits_recheck_the_durable_subscription_before_connecting`、`queued_same_host_request_does_not_connect_after_offline_reload`。失敗フィード専用の再試行は次行。 |
| 失敗分だけの専用再試行 | **実装済み・Windows/WSL実端末で検証済み**: `tui_re_retries_only_recorded_failures_respecting_server_and_pause_boundaries`。隔離プロファイルの13購読で `rd` と `re` の実入力・受信URL・取得履歴を照合。200/304とアーカイブを除外し、タイムアウト・500・401・403/404・410・解析失敗と手動停止の扱いを確認。503/429は期限前には未送信、試験DB上で待機期限が経過した後のみ再試行。410からの再開と、手動再取得で停止を解除しないことも確認。OAuthの鍵保存は合成ストアを使用し、401からの更新・再認証・Retry-After付きの401で更新も行わないことを別試験で確認。 |
| Windowsの物理スリープと復帰 | **実装済み・実機環境待ち**: 静止した期間を扱う仮想時刻、期限・復帰ユニット試験と物理電源から復帰する試験は別。 |

## 記事・検索・ルール

| 詳細 | 判定と根拠 |
|---|---|
| カーソル滞在による自動既読（第6次） | **実装済み・追加検証が必要**: [期限と入力](../../crates/perch-tui/src/dwell.rs)、[設定・実TUI＋IPC](../../crates/perch/tests/tui_ipc_flow/dwell.rs)、[DB v5の世代・競合と移行](../../crates/perch-storage/tests/dwell.rs)。`dwell_commit_failure_rolls_back_state_and_generation` で確定失敗を検査。自動試験の結果は[第6次の判定](release-verification.md)、端末のフォーカス通知と物理スリープは実機で別判定。 |
| 初見、既読、スター、後読、非表示、更新確認、Undo／Redo | **実装済み・検証済み**: DBのライフサイクル、`real_reader_forwards_cli_changes_and_restores_terminal`、`visible_row_edits_survive_resize_and_filter_without_losing_selection`、取消とcommit障害で状態・Undoを再照合。 |
| 複数配信元、分離／再取込、代表選択、保護コンテンツと公開 | **実装済み・検証済み**: `indexed_order_tracks_mutations_without_changing_frozen_ordinals`、`migrate_and_restore_legacy_archived_choices_using_a_live_source`、`restricted_sources_do_not_pollute_public_content_or_indices`。配信元を除外しても対応する公開本文と索引を別判定。 |
| 保持期限と保護 | **実装済み・検証済み**: `retention_precedence_and_protection_matrix`／`maintenance_honors_finite_feed_override_while_global_is_unlimited_and_offline`。既読期限、未読・スター・手動タグ等、全体／フィードの無制限・上限とオフライン時のフィード指定。長時間の非累積は別。 |
| 構文、正規化、位置付きエラー、配信元の同一entry条件、保存検索 | **実装済み・検証済み**: `independent_sequential_oracle_covers_japanese_symbols_and_multi_source`、`compound_hints_respect_or_not_tags_keyset_and_timezone`、`saved_search_is_scoped_and_nonrecursive`、`invalid_input_is_bounded_and_diagnostics_are_positioned`。TUI上の入力・一致表示は次行。 |
| 一致箇所提示、入力補完、履歴 | **実装済み・検証済み**: `literal_marks_wide_combined_halfwidth_and_zwj_clusters` で全角英数、半角カナ、結合アクセント、ZWJ、`boolean_projection_does_not_mark_a_false_branch_or_negative_term` で偽のOR分岐と否定、`dense_and_sparse_tag_pages_keep_exact_ids_and_field_explanations` でDB→表示用対象の一致。 `painted_unicode_query_spans_cover_wide_combining_and_emoji_clusters_only_on_matching_rows` は画面セルの下線を照合し、本文のみに一致する行と非表示フィールドを誤強調しない。 `search_runtime_settings_cancel_stale_queries_and_cap_history` で候補／履歴を区別。第5次の `phase5_search_completion_respects_the_paste_limit_in_utf8_bytes` ではTab補完が64KiBの上限を超えた場合に、入力とカーソルを変えない。上限ちょうどは受理する。物理画面・IMEは別行。 |
| 分類、差分、スコア、手動優先とUndo | **実装済み・検証済み**: CLI／TUIの差分と由来、`tag_equality_and_last_action_wins_across_rules`、`rule_and_opml_confirmation_cannot_apply_a_different_preview` と `stream_rule_application_is_cancelled_atomically_and_preserves_redo`。対象の再計算時に旧確認を流用せず、適用とUndoの両方を検査。 |
| 一覧の固定、ページ移動と別CLI／並行更新 | **実装済み・検証済み**: `holes_are_not_replaced_and_status_cancellation_has_no_side_effects`、`frozen_unseen_pages_exclude_new_arrivals_from_bulk_until_rebuilt`、`bulk_shortcuts_distinguish_frozen_age_list_feed_and_global_scopes`。新着、既存行の変更、代表変更と一括作用範囲、再構築を分ける。先頭表示の時間・大規模の合否は[実行時計測](runtime-probes.md)。 |
| 先頭ページの先行表示と総数未確定 | **実装済み・検証済み**: `progressive_prefix_and_tail_share_read_time_despite_concurrent_writer`、`progressive_scopes_and_searches_match_independent_order_oracle`、`early_page_same_token_live_state_frozen_arrival_and_bulk_gate`。先頭と完全なID列を同一読取時点・同一トークンに結び、既に見える記事は開ける。`progressive_deferred_page_does_not_cancel_scan_and_waits_for_exact_total` と `progressive_cancel_and_replacement_reject_stale_completions` で次ページと古い応答を分離。[第5次の30万／100万件の実ConPTY反復](browse-phase5.md)で、取得・再読込・別CLI・故障・終了・再起動を重ねた結果も確認。`deep_saved_position_does_not_delay_first_page_and_resume_yields_to_user_navigation` で、保存位置が深い場合も先頭を表示し、全件確定後の復元を利用者の移動より優先しない。 |
| 時間制限、一時容量、取消 | **実装済み・検証済み（障害注入）**: `bounded_build_distinguishes_timeout_space_and_operator_stop`／`early_prefix_is_not_a_complete_snapshot_when_scratch_fills`。先頭を受け取った後でもタイムアウト・容量不足・取消を完了と見なさず、一括操作・末尾移動を拒否。完全な結果の代替として切り詰めた一覧を返さない。 |

## TUI

| 詳細 | 判定と根拠 |
|---|---|
| 小さい画面・Visual・ペイン・マウス | **実装済み・検証済み**: `responsive_mixed_script_snapshots`、`terminal_smaller_than_minimum_never_panics`、`pointer_select_drag_double_click_and_resize`、`context_menu` と可変幅、`million_selection_uses_constant_request_and_random_access` の範囲操作。実マウス／物理画面は別行。 |
| 全既定キーとコンテキストの対応 | **実装済み・検証済み**: [生成済みのキー表](../user/keys.md)の Normal/Reader 定義を `every_default_command_is_executable_or_has_a_specific_disabled_reason` で全走査し、未接続の Unknown command が返らないことを確認。文脈やfeatureによる無効応答を含む。 `context_keymap_covers_normal_global_reader_and_input` と `visual_uses_pane_binding_then_its_override_and_dialog_chord_does_not_leak` で上書き・モードの分離。全キー×全画面×全外部作用を実端末で網羅した意味ではない。 |
| 設定出所と Save／Discard／Cancel | **実装済み・検証済み**: `settings_save_discard_cancel_only_writes_after_explicit_save` で変更確認の取消は編集に戻る、破棄は現在設定に復帰、Saveで1件の保存要求。 `staged_save_failure_and_new_cross_file_conflict_do_not_replace` でディスク側の失敗は別検査、ネイティブPTYで設定値・再読み込み・復旧の経路を検査。第5次の `phase5_rejected_setting_keeps_live_layout_and_cannot_replay_confirmation` は保存失敗で配置を変更せず、旧確認を再実行しない。破損TOMLの構文は対話端末の外部エディターで修復。 |
| タグの混在状態 | **実装済み・検証済み**: `tt` の固定した選択で未表示ページも含め All／Some／None を表示。 `tag_picker_counts_all_some_none_across_the_frozen_selection`（DB→TUI用表示）、`tag_matrix_off_page_counts_and_commits_one_atomic_patch`（画面→単一変更要求）、`mixed_tag_edit_and_delete_cancellation`（DBの原子性）。ルール試行と診断は各フィード・ルールの行を参照。 |
| Reader本文、リンク、範囲コピー、コード横移動 | **実装済み・検証済み（自動範囲）**: 合成HTMLの変換・制御文字排除、実PTYでReaderとリンク選択、`reader_copy_includes_whole_wide_grapheme_under_partial_selection`。OSのクリップボード書込み・実表示は別。 |
| 画像の取得・表示・保存・URLコピー | **実装済み・検証済み（自動範囲）**: Readerの`I`→対象の明示取得→対応ビルドのViewer、`s`は `image_save_requires_explicit_path_and_does_not_overwrite` で原形式・明示パス・上書き拒否、`full_screen_image_y_copies_its_url_without_a_second_fetch` で `y` のURLコピー要求が再取得を生まないことを確認。未許可の認証付き配信元をファイルキャッシュへ保存しない。物理Sixelは別行。 |
| 画像のビットマップをOSクリップボードへコピー | **当初の要求範囲外**: 要件は画像の取得・表示・保存・URLのテキストコピー。 |
| 進捗・取消・イベント順序 | **実装済み・検証済み**: `stale_results_and_cancelled_work_never_replace_current_selection`、`bulk_cancellation_invalidates_the_preview_and_does_not_commit`、`old_poll_does_not_enqueue_old_page_refresh_under_replacement_serial`、`refresh_must_match_requested_snapshot_and_may_not_invent_removals`。既に確定した取得や起動済み外部アプリの取り消しとは別。 |
| 実日本語IME・端末描画・マウス・Sixel・実クリップボード | **実装済み・実機環境待ち**: ConPTYは入力イベントとANSI出力を再現する試験で、Windows Terminalの表示、物理IME、Sixel、GUI OSのクリップボードは[専用手順](windows-desktop.md)。 |

## CLI・IPC・バックアップ

| 詳細 | 判定と根拠 |
|---|---|
| サブコマンド、出力形式と終了コード | **実装済み・検証済み（代表条件）**: [第5次CLI・IPC統合](cli-phase5.md)で全70ヘルプ節と5シェル補完、5出力形式、終了コード0〜8、Unicode・日時・CSV式対策、標準出力と診断を確認。コマンド×全形式×全失敗の機械的網羅ではない。 |
| 非対話、読取専用、同一ユーザー、IPC互換性 | **実装済み・検証済み**: `separate_process_same_profile_and_clean_shutdown`、`oversized_request_does_not_reach_handler`、プロトコル不一致、`recovery_rejects_forwarded_edits_until_valid_configuration_is_loaded`。非対話時は明示フラグなしでもエディターと認証を起動しない。終了中の不完全フレームを拒否し、CLIから送信済みの要求は再送しない。異なるOSユーザーの実機境界は別試験。 |
| 大量の同期IPC一覧 | **実装済み・検証済み**: TUI転送した `search`／`article list` は一致10,000件または動的な投影メタデータ4MiBの超過を終了2で拒否し、切り詰めない。小結果・指定上限・正確な件数・単体CLI非適用を[両OSで検証](cli-phase5.md)。IPCフレーム上限・OSメモリ上限とは別。 |
| ジョブの待機・取消・結果・上限、終了と排他 | **実装済み・検証済み**: `bounded_background_jobs_and_exclusive_commands` の更新、OPML、ルール、バックアップ、検索、整合性と結果、復元との排他、`a_full_queue_refuses_further_work_and_drain_retains_results`／`a_result_over_the_history_bound_cannot_fill_memory`。読取プロファイルの通常CLIと、書込みを伴うジョブを分ける。外部HTTP実部署の長時間安定性、未対応の全コマンドを含めない。 |
| 設定候補と有効世代、障害時 | **実装済み・検証済み（隔離）**: `staged_generation_retries_without_publishing_failed_application`／`superseding_invalid_bundle_keeps_safety_holds_without_publishing`。未適用の値と既存世代、コミット前のファイル群の再照合、不正な新候補に入れ替わっても制限維持、再編集なしの再試行を検査。[ADR 003](../adr/003-transactional-config-reload.md)にDB・ログ・通信と端末の境界。 |
| 復元・移行の排他 | **実装済み・検証済み**: 第5次までのv4ストレージと `migrate_legacy_representatives_and_restore_verified_keys`、`migrate_and_restore_legacy_archived_choices_using_a_live_source`、`migration_ddl_failure_rolls_back_and_keeps_recovery_copy`。v2/v3を含む旧DBの移行、旧バックアップのv4復元、書込一時失敗の退避。 |
| 別プロファイル復元、設定、履歴、UI | **実装済み・検証済み**: `secret_free_profile_backup_and_tampered_restore`、`backup_does_not_follow_configuration_links`、`opt_in_backup_and_restore_ui_and_history` と配布物。履歴とUIは既定除外し明示で保存、機密値を持ち出さず、展開した実行ファイルから別ルートで一致を確認。第5次は `invalid_or_inactive_config_cannot_publish_or_rotate_restorable_backups` で不正／未反映設定を含む復元不能な候補を公開せず、旧正常世代を消さない。 |
| 自動世代、容量、最新正常の保護 | **実装済み・検証済み**: `daily_backups` は専用フォルダーに所有マーカーを必要とし、当日分を作成・SQLite整合性検査後にだけ旧世代を整理する。最新分が上限超過でも保持、サイズと世代数の上限は旧世代に適用。 `rotation_only_selects_exact_dated_automatic_filenames` で正確な自動命名を確認。 `automatic_backup_rotates_real_generations_and_keeps_latest_over_capacity` と `corrupt_today_does_not_rotate_the_previous_valid_automatic_backup` をWindows／WSL2で実行し、正常DBの世代・容量、当日破損時の旧正常世代、将来名・不正名、専用フォルダー外の手動・移行前退避のバイト不変を確認。 |
| 圧縮・索引の除外 | **評価して非採用**: 第2次の隔離した合成2,500件、各5回で形式比較。SQLite12.84 MB、全体gzip1.62 MB（−87.4%）、FTS索引の一部を省いたgzip1.43 MB（gzipよりさらに−11.6%）。省略時は展開・再索引の中央値326 msが必要で、再索引前は構造検査を通っても期待147件の検索が0件。0.1.0は索引を含むネイティブSQLiteを採用し、gzip・索引省略を利用者向け機能として提供しない。 |
| 容量不足、失敗の縮退・検査付き再開 | **実装済み・検証済み（障害注入）**: `gradual_pressure_gates_operations_and_explicit_resume`、`cache_pressure_removes_only_owned_image_files`、`sqlite_full_aborts_growth_and_recovers_after_quota_released`、`write_io_failure_aborts_all_changes_at_commit`、`backup_and_restore_faults_preserve_previous_profile`。 `failed_compensation_quarantines_live_and_reopened_writer`／`stale_restore_marker_blocks_writers_but_not_readonly_recovery` で自動継続の禁止。物理ディスクを満杯にする試験ではない。 |

## OS連携・プライバシー

| 詳細 | 判定と根拠 |
|---|---|
| Linux実Secret Serviceとヘッドレス | **実装済み・検証済み**: 独立DBusと一時gnome-keyring-daemonでダミーの書込・再読出・更新・削除、ログ非混入。サービス不在時に平文へフォールバックしない。普段の資格情報は扱わない。 |
| Windows Credential Manager | **実装済み・実機環境待ち**: ネイティブビルドと `credential_references_do_not_fall_back_to_plaintext`、fixture CLIで環境変数経由の認証・拒否までは検証。実ストアへの書込・読出・削除は隔離ログオン環境が必要。 |
| SSHと端末の復元 | **実装済み・検証済み（隔離）**: 実Linux OpenSSH `ssh -tt` からループバック合成サーバー／新規鍵・個別HOMEに接続。113×35→101×29、PTYの描画と終了コード0、代替画面とtermiosの復元を確認。実ネットワーク遅延、中継、Windows端末、実Remote SSHホスト構成は追加検証。 |
| OAuth・更新・認証範囲 | **実装済み・検証済み**: `pkce_state_check_rotation_and_no_auth_redirects`／`device_authorization_uses_provider_response`、PKCE state、更新と失敗、ループバック、`custom_auth_cookie_and_basic_are_origin_scoped`、TLSの個別CA。実サービスのアカウント・プロバイダーは使用しない。 |
| 通知抑制・集約・履歴とクリック回路 | **実装済み・検証済み（隔離）**: `crossing_midnight_uses_start_weekday_and_timezone`／`batch_flushes_on_count_or_age`、DB更新、Linuxの隔離通知サービスで ActionInvoked→アプリのクリック処理。通知UIの実画面を代替しない。 |
| 実Windowsトースト・クリックと実Linuxデスクトップ | **実装済み・実機環境待ち**: 状態とコールバックを実機の横断結果として扱わない。Windowsは[専用手順](windows-desktop.md)。 |
| 認証付きの保存、URL、ログ、OPML、バックアップ | **実装済み・検証済み**: `revoked_content_and_signed_attachment_urls_are_not_searchable`、`credential_profile_reload_drops_old_response_and_disables_private_validators`、`nested_secrets_and_token_fragments_do_not_cross_opml`、`proxy_and_ca_settings_do_not_disclose_credential_values`。SQLiteの不用意な公開を防ぐ試験に加え、`a_privacy_epoch_invalidates_a_finished_search_and_stops_pending_reads` で古い検索ジョブ結果と保護中の再読出を制限。`entering_recovery_scrubs_private_state_and_rejects_old_results_until_reloaded` でTUIの保持内容を破棄する。既存のバックアップや過去の媒体は消去しない。 |
| TUI終了後の内部処理・外部アプリ | **実装済み・検証済み（自動範囲）**: `broken_terminal_cancels_after_work_started_and_joins_before_return`、`graceful_shutdown_drains_accepted_requests`、実PTYのlock・termios復元、取得途中の終了を確認。起動済み外部アプリを終了させる仕様ではない。 |
| 7日間完走・定常時の資源非累積 | **実装済み・追加検証が必要**: 第2・3・5次は[計画中断](long-run.md)。第6次では未実施・再試験保留。短時間試験から完走や定常期の資源非累積を推定しない。 |
