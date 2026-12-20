# 設定経路の監査

型・JSON Schema だけでは合格にしない。読み込み、型と範囲の検証、継承、反映箇所を別々に追う。本表の「接続」はソース上の経路を確認した意味であり、実機確認の代わりではない。未確認の要件は[検証結果](release-verification.md)にも残す。

## 共通の経路

- 設定型・既定値: [model.rs](../../crates/perch-app/src/config/model.rs)、[設定一覧](../user/configuration.md)。
- 探索順: [paths.rs](../../crates/perch-app/src/config/paths.rs)。CLI、環境、XDG／Windows 基本パス、プロファイル、portable の矛盾検出。それぞれ隔離したテストで検証。
- 読み込み: [config.rs](../../crates/perch-app/src/config.rs)。基底→派生を葉単位でマージし、配列は置換。明示された設定の出所を保持。設定ファイル群は合計16MiB、一つのファイルは4MiB。スキーマバージョンとファイル名を検査。
- 検証: [validate.rs](../../crates/perch-app/src/config/validate.rs)。未知キー、範囲・単位、規則・検索式、許可オリジン、テーマ参照、エイリアス循環を検査。実際の認証・外部ツール・CAの可用性は利用時に確かめる。
- 公開: 300ms安定したファイル群を型検証し、候補として待機させる。候補は有効設定ではない。DBの保存方針と期限の適用、事前準備したログ・通信設定の公開が完了してから世代を切り替える。無効な候補は最後の有効値を変更しない。TUIには初回の復旧と実行中のプライバシー保護（データを表示しない）を区別して伝える。編集中はコメントを保ち、保存直前に候補のファイル群と対象の元データを再照合する。アプリ外の非協調プロセスとの完全な同期を保証するものではない。
- 取引・異常時の詳細: [ADR 003](../adr/003-transactional-config-reload.md)。ステージング、未適用値の非公開、書込競合と失敗、再編集なしの再試行、無効な候補への入替中の制限維持を区別する。
- 基本の自動試験: [設定](../../crates/perch-app/src/config/tests.rs)、[実プロセス復旧](../../crates/perch/tests/tui_ipc_flow.rs)、[実CLI](../../crates/perch/tests/cli_flow.rs)。ファイル単独ではなく設定群、同時編集、復旧、隔離環境で検証する。

## 項目ごとの接続

| 設定の葉（すべて config.toml） | 読み込み後の反映箇所 | 再読込／検証 |
|---|---|---|
| schema_version、extends | Snapshot の版・継承。継承解決後の設定に extends は含まない | 構文・未知キー・循環・上書き・出所の試験 |
| general.offline | Engine の取得可否、予約、明示画像、TUI状態表示 | 制限を強める候補はネットワークを安全側で止め、世代公開まで旧有効値と区別。予約済み・取得中の結果も世代と許可を再確認する |
| general.remember_ui | UI 状態の保存と復元 | 保存先と有効／無効、破損、読取専用、プロファイル間境界を実行入口で検証する |
| ui.theme、ui.icons | TUI render::Look、組込・カスタムテーマ、アイコンの種類（subdued・border・preview_metadata・preview_continuation・code_fence・table_header の専用指定・共通指定・継承解決を含む） | オプション世代と同時に反映。配色や幅は端末差あり |
| ui.confirm_quit | TUI 終了確認ダイアログの要否（既定 true） | 次回の終了要求から適用。連打抑止・更新中案内を含め自動試験 |
| ui.keybindings.guide_delay、timeout | TUI マルチキーコンボのガイド遅延（既定 300ms）とタイムアウト（既定 10s、0で無期限） | 正の timeout では guide_delay < timeout を検証。コンボ開始時に固定し次のコンボから反映 |
| ui.layout.mode、sidebar_width、preview_width | TUI View のレイアウトとペイン幅 | 比率／固定列。幅変更とリサイズの自動試験 |
| ui.articles.density、feed_max_width、sort、order | 行密度、フィード列の最大表示幅（既定 16、0で非表示）、初期一覧の並び順（既定 published 降順） | 新規一覧と現在の安定スナップショットのどちらに適用されるか区別する。狭幅での単調省略と単一フィード省略を検証 |
| ui.articles.auto_mark_read、auto_mark_read_delay | TUIの選択期限とWriterの設定世代。真偽値と期間文字列。既定・境界・無効時の検証は[設定仕様](../design/configuration.md) | 未指定の旧設定、継承、無効化・再有効化・時間変更、別設定の変更、不正候補の拒否を区別。TUIとIPCで有効値を照合する |
| ui.sidebar.hide_empty | アダプタの未読集計と TUI のフィード表示 | ピン留めを含む。集計完了までの暫定表示は別 |
| ui.datetime.timezone、article_list、article_detail | TUI 絶対日時、検索の日付境界、静音時間 | 有効なIANA名、日時フォーマット、日跨ぎのテスト。CLI JSONの機械表現と別 |
| ui.mouse.enabled、scroll_lines、list_scroll_lines、ui.status、ui.guide | マウス捕捉・スクロール量・各表示領域 | UI設定として接続。実端末のマウス／可変幅は別 |
| reader.images.protocol、reader.code.highlight | 明示画像ビュー、コードの強調 | 対応するCargo featureが必要。Sixelの実機は別 |
| refresh.startup、interval | 起動時の期限到来処理と次回取得予定。feed_schedule は最終取得の事実から間隔・サーバー制約を合成 | startup は起動時のみ。起動時や間隔変更では予定専用の投影、変更のない行は非書込。手動からの復帰でもHTTP freshness、RSS TTL/skip、Retry-After を無視しない。DBのある明示読取専用所有者は予定の新候補を適用しない |
| refresh.concurrency、per_host、host_interval | Admission と取得処理の並列度・間隔 | 新世代でAdmissionを入替。開始時の世代の要求は公開前後の設定で再確認し、失効した取得や応答は適用しない |
| refresh.stale_after、surge_threshold | 停滞・急増の診断。feed_validation がフィード別の値と継承を区別 | 次の判定に反映。試験を下段のフィード設定と連携 |
| network.connect_timeout、timeout、redirects、user_agent | fetch Transport と展開制限 | 次の取得に反映。ダミーサーバーで送信内容・リダイレクトを検証 |
| network.proxy.mode、url、network.tls.ca_file | Global＋フィード別プロキシ、OS 信頼ストアと追加CA | 次の取得に反映。CAファイルの実行時エラーを区別 |
| auth.NAME.kind、origins、secret、url_ref、header、username、store_content | 明示オリジン、参照解決、送信制限、非永続化・切替時の保存範囲 | 認証情報なしでは失敗。保存許可の撤回中は読取と通信を保護。設定世代が変わる前に本文・派生索引と検証子を整合させ、旧応答で再保存させない |
| auth.NAME.authorization_url、token_url、device_url、client_id、redirect_uri、scopes | OAuth 認証開始・交換・更新 | 前段のURL検証とダミー交換。実OS Keyringは別。127.0.0.1コールバックを明示 |
| storage.retention、max_entries、unread_on_update | 保守時の期限／件数・保護条件、取り込み時の再未読 | フィード別の継承、無制限、未読等保護を組合せて検証 |
| search.debounce、history_limit | 増分検索のタイマーと履歴保持 | 固定値ではなく有効設定を使う経路を検証。上限0の挙動も対象 |
| notifications.enabled、suppress_focused、allow_duplicates、allow_read、aggregate_window、aggregate_count、quiet_start、quiet_end、quiet_days | 通知コントローラ、ルール、DB履歴 | 抑止と集約は仮想時計。OSの配送とクリックは別 |
| backup.daily、generations、max_size、include_history、include_ui_state | 自動保守・専用ディレクトリと所有マーカー、任意の履歴と限定UI状態 | 実ファイルの世代数・累積容量・破損当日分に関する隔離試験で最新正常世代を検証。手動・移行前退避は対象外。履歴とUI状態は既定除外 |
| cache.max_size | 画像などの再生成可能データのみ。完了後・再読込時の容量管理 | バイト単位の検証。キャッシュ削除失敗や読取専用への移行は運用試験 |
| browser.command、external.editor | OSブラウザーと明示引数、待機型の設定エディター | 呼び出し時の設定を使用。シェル式として解釈しない |
| logging.level、json | ファイルログ初期化と LoggingControl。環境変数がレベルを上書き | Engine::poll_config が有効世代の切替時にコントローラへレベル／JSON形式を適用。保護値をログに出さないことは別検証 |
| commands.aliases | TUIコマンドの継続実行とエイリアス解決 | 手動実行、キーバインド、文脈、引数境界、循環の確認 |

| 別ファイルのキー | 反映先と検証 |
|---|---|
| rules.toml: schema_version、rules[].id／name／enabled／condition／on／actions | 安定ID、順序、Query AST、原因と差分、手動上書き、再評価と Undo。自動アクションは取り込みと手動適用を区別 |
| searches.toml: schema_version、searches[].id／name／query／group／sort／order | Query AST、ツリーの一段グループと一覧順序。TUIとCLI経路を区別 |
| keymap.toml: context、key、command／args／配列、unbind | TUIのコンテキスト上書きとモード。解析で受理された文脈と実際の入力経路は別に確認 |
| themes/NAME.toml: inherits、palette、styles.*.fg／bg／bold／italic／underline | Lookのテーマ選択と意味別スタイル。意味名は描画で利用されるものを確認 |

本表の出所ラベルには値を格納しない。入力した値の正規化やフィード側・CLI側の一時的な指定は、ファイル由来の有効値と同一ではない。

## 自動既読の確認経路

[設定テスト](../../crates/perch-app/src/config/tests.rs)の `auto_mark_read_` 系で、既定値・Schema・生成したTOML、無効時も含む期間検証、継承・編集・原子的な再読込を追う。生成Schemaの真偽値・文字列と既定値は入出力型の契約で、期間の100ms〜10分の上下限はアプリの読み込み時に判定する。[実TUIと別CLI](../../crates/perch/tests/tui_ipc_flow/dwell.rs)では `config validate`、`config show` の `--defaults`／`--effective`／`--diff` と設定画面での保存を、実際の既読動作に対応させる。

## 第3次作業: フィード別の有効値と出所

CLI の feed edit は KEY=JSON と KEY=inherit を区別し、feed_validation の共通定義で検証する。内部の永続化キーを利用者のCLI名として編集させない。feed show の effective_settings が値と出所（feed、inherited、authentication policy）を返す。スケジュールを読むだけの経路は現在時刻で投影を計算し、プロファイルを直接書き換えない。

| フィード別設定 | 反映と境界 |
|---|---|
| interval | manual、1分以上の間隔、継承。再起動・設定更新・停止解除で次回予定を再計算する。 |
| persist_content | 保存許可。認証プロファイルが本文の保存を許可しない場合はフィード別 true で回避できない。 |
| priority、score | 代表配信元・既定得点。順序索引と再取り込みの検証を個別に行う。 |
| mark_unread_on_update | true、false、継承の3通り。別設定の編集によって欠落値をfalseへ固定しない。 |
| ignore_external_id、fixed_url、encoding | フィード内の同一性、URL固定、文字コード上書き。変更前後の入力と取り込みに反映する。 |
| retention_days、max_articles | 整数、明示null（無制限）、継承を区別。保護条件は保持個数の上限より強い。 |
| proxy | 明示的な無効／OS設定／指定URL／継承。URLに秘密値を埋め込まず、他の取得との設定混入を防ぐ。 |
| auto_move | 検証済みの恒久的リダイレクト。認証付きは除外し、同一オリジンだけ自動切替可。それ以外の候補を明示確認と区別する。 |
| stale_after、surge_threshold | 期間またはoff、件数または0。変更・継承・不正値、停滞と急増診断への接続を個別に確認。 |

型、上書きの取り消し、手動／定期更新、サーバー側の制約と出所は、それぞれ feed_validation、feed_schedule と実CLIの試験で照合する。
