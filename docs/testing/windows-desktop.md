# Windows デスクトップ実機の隔離確認

**通常のPCセッションでは実行しない。** ConPTYの自動試験は実CLI/TUI/IPCと端末制御を検査するが、Windows Terminalの実画面、IME、クリップボード、Credential Manager、通知UI、物理スリープを代替しない。Windows Sandboxが無効で独立したゲストも使えない場合、以下は未実施とする。ホスト機能の有効化、管理者設定、再起動は試験に含まない。

## 現環境での検証分類

第5次の読取専用確認では、Windows Terminal 1.25.3131.0のインストールを確認したが、Windows Sandboxはホスト機能が無効でゲスト未起動・デスクトップ未接続。Hyper-V管理コマンドも利用できず、試験専用として確認できる独立したWindowsデスクトップ環境はなかった。通常のアカウント・通知・クリップボード・電源には触れていない。

| 対象 | 現在確認した範囲 | 未確認・次に必要な条件 |
|---|---|---|
| ネイティブアプリ・CLI／IPC、リサイズ、キーストロークと端末復元 | **自動検証済み**: 専用プロファイルの実ConPTYと別CLI。fixtureはIPv4 loopbackに限定。 | 実Windows Terminalの描画はこの結果に含まない。 |
| Unicodeの幅・結合文字、マウス入力、画像の半ブロックと保存 | **模擬環境で検証済み**: 画面セル、合成入力、ANSI、画像バイトと文書。 | **実デスクトップ待ち**: Windows Terminalの実表示・フォントフォールバック・Sixel・物理マウス、OSクリップボードのコピー先を隔離ゲストで確認する。 |
| 日本語IME | **模擬環境で検証済み**: 入力イベント後の変換済みUnicode処理。 | **物理操作が必要**: 隔離ユーザーでIME変換候補を選択、未確定時に取消し、確定と通常キー復帰を目視する。 |
| Windows Credential Manager／トーストとクリック | **模擬環境で検証済み**: ダミー認証HTTP、資格情報がない場合の拒否、通知抑止・集約・クリックのアプリ側。Linuxの隔離D-Bus／Secret ServiceはWindowsの合格ではない。 | **実デスクトップ待ち**: 独立したWindowsログオン環境で実ストアへダミーを書込・再読出・削除。通知UIを実際に表示・クリックして転送先を照合。通常セッションは使わない。 |
| 物理スリープ復帰 | **模擬環境で検証済み**: 仮想時刻と期限・停止の単体試験。 | **専用Windows試験機待ち／物理操作が必要**: 実機をスリープさせ復帰後に操作。VM一時停止は別判定。 |

## 前提と隔離

1. Windows 11 x86_64の専用VMまたは試験機の使い捨てローカルアカウントを使う。既に有効なSandboxも画面・入力に使えるが、資格情報の持続性、電源復帰、Sixelの条件が不足する場合がある。共有クリップボード、同期、共有プロファイル、ホスト資格情報、外部ネットワークは使わない。物理スリープは隔離物理機でのみ合格判定し、VMの一時停止は別条件とする。
2. Windows ZIPを[検証記録](release-verification.md)のSHA-256と照合し展開。Python 3.11+、PowerShell 7、`scripts/windows_desktop_fixture.py`、Windows Terminal、日本語IMEとCJKフォントを隔離環境に用意。Sixelは対応する端末で別実施し、製品名・バージョンだけで描画能力を推定しない。実 OAuth アカウント、通知先、普段のブラウザは不要。
3. ゲストの最初のPowerShellで次を実行し、新しい絶対パスの `$r` を控える。fixtureは127.0.0.1の空きポートにだけ待ち受ける。

```powershell
$r = Join-Path $env:TEMP ("perch-desktop-" + [guid]::NewGuid().ToString("N"))
$null = New-Item -ItemType Directory -Path "$r\cfg","$r\data"
$r
python -B .\scripts\windows_desktop_fixture.py --announce "$r\origin.txt"
```

2画面目で初期化する。TUI中に別シェルから操作する場合は同じ `$r`・`$p`・`$base`・関数をそのシェルでも定義し、初期化や設定ファイルの上書きは繰り返さない。全プロファイルの指定はすべて試験ルート内。URLを開く操作は、通常ブラウザーではなく同じfixtureにだけ到達するプログラムへ接続する。

```powershell
$r = '上で表示された使い捨てディレクトリの絶対パス'
$p = (Resolve-Path .\perch.exe).Path
$base = (Get-Content -LiteralPath "$r\origin.txt" -Raw).Trim()
if ($base -notmatch '^http://127\.0\.0\.1:[0-9]+$') { throw "Not a loopback fixture" }
$python = (Get-Command python).Source
$browserArgs = ConvertTo-Json -Compress -InputObject @(
  $python, '-B', (Resolve-Path .\scripts\windows_desktop_fixture.py).Path,
  '--fixture-origin', $base, '--check-article', '{url}'
)
$marker = 'perch-desktop-' + [guid]::NewGuid().ToString('N')
@"
[network.proxy]
mode = "off"
[refresh]
startup = false
interval = "manual"
[reader.images]
protocol = "halfblocks"
[notifications]
enabled = false
suppress_focused = false
aggregate_count = 1
[browser]
command = $browserArgs
[auth.fixture]
kind = "oauth2"
origins = ["$base"]
secret = "keyring:$marker"
client_id = "perch-fixture"
authorization_url = "$base/verify"
token_url = "$base/oauth/token"
device_url = "$base/oauth/device"
"@ | Set-Content -LiteralPath "$r\cfg\config.toml" -Encoding utf8NoBOM
@'
[[rules]]
id = "fixture-notification"
name = "Synthetic notification"
on = ["new_article"]
condition = "title:通知フィクスチャ"
actions = [{type="notify"}]
'@ | Set-Content -LiteralPath "$r\cfg\rules.toml" -Encoding utf8NoBOM
function Invoke-PerchFixture { & $p --config-dir "$r\cfg" --data-dir "$r\data" @args }
Invoke-PerchFixture --non-interactive doctor
Invoke-PerchFixture --non-interactive config validate
Invoke-PerchFixture --non-interactive feed add "$base/feed.xml"
Invoke-PerchFixture --format json feed list
Invoke-RestMethod "$base/stats"
```

`doctor` で画像・keyring・通知の機能フラグを確認。既存の設定を移植しない。Pythonの起動が禁止されたゲストでは通知配信・クリック・ブラウザー到達を分離し、到達未確認と記録する。

## 操作と合否

| 確認項目 | 操作 | 期待結果と失敗判定 |
|---|---|---|
| Terminal実画面・Unicode幅 | 隔離したWindows Terminalで `Invoke-PerchFixture tui`。広い画面と狭い画面で `Ｃ＃ ﾊﾟ é 👩‍💻 漢字` の記事を表示。Ctrl+Fで `title:c# OR title:パ`、Readerの/で `café` を検索。 | 結合文字の分離・文字化け・列ずれがなく、検索強調は書記素単位。狭い画面でも閲覧と終了ができる。字体不足とアプリの列ずれは別記。 |
| Reader／Preview・配色・文字属性（ADR 007） | 3件の合成記事（公開日時あり2件・公開日時なし1件、長タイトル含む）をプレビューと Reader で開き、`dark`・`light`・`monochrome` の各テーマと狭幅・広幅で目視する。見出し・引用左罫線・入れ子リスト・`rust` 角丸コード枠・表・右端スクロールバー・表内リンクのクリック／ドラッグ区別を確認。あわせて Feeds／Articles 切替時のフッター変化、`g`／`f` コンボガイド、`?` ヘルプ、`Ctrl+P`／`:` コマンド検索を確認する。 | 見出しに `#` が付かず強調・罫線で区別され、コード枠・表・スクロールバーの列ずれや崩れがない。`monochrome` で日時（`preview_metadata`）が罫線より控えめに表示され、公開日時あり・なしとも狭幅で1行のまま段階短縮される。リンクのドラッグ選択で外部起動せず、クリックのみ `$base/stats` の `opened` が増える。 |
| 自動既読・実フォーカス | 専用の未読記事を単クリックし、3秒以内に別のゲストウィンドウへ切替。3秒以上待って復帰し、同じ行を選び直して無入力で待つ。`m` で戻し再度待つ。 | 通知が届けば離脱と復帰だけで既読にならず、再選択後に1件だけ既読、手動未読は維持。通知を受けられない環境と通知を受けても取り消せない障害を区別する。 |
| 実日本語IME | Ctrl+FとReaderの/で「南の図書館」をIME入力。候補、変換確定、未確定取消、BS、Escを試し、通常キーに戻る。 | 変換中に誤操作せず、確定文字が1度だけ入る。候補の残留、通常キーへの漏れ、入力の意図しない消去は失敗。 |
| 第2回レビュー・一覧 | 隔離フィードで B を左クリック、D を Ctrl クリック、F を Ctrl+Shift クリック。ホイール移動し Esc。境界にポインターを重ねて離す。 | B と D〜F が選択され、自動既読なし。移動後も選択を維持し Esc で解除。端末に消費された修飾入力は区別して記録。境界のみ強調され、離脱で復元。 |
| 第2回レビュー・本文 | 長文を開き、Preview と Reader でつまみを上下端へドラッグ、軌道をクリック。隔離したループバック記事で URL の省略記号、単独画像、別リンク付き画像をクリック。 | 位置が追従し軌道は1ページ。見出し罫線とバーの間は1列。ブラウザの遷移先は完全な記事 URL、画像、外側リンクの順。ドラッグは起動しない。 |
| 第2回レビュー・購読 | 既存記事を表示中に入れ子フォルダーへ購読を追加。ペイン幅を変更し、1件を非表示にする。 | 新規購読にフォーカスし一覧と本文が追従。件数の両列は右揃え、非表示は分母・分子から除外。狭幅で未読のみ、極狭幅で省略。 |
| マウス・サイズ | 記事クリックとダブルクリック、Ctrl/Shiftクリック、右クリック。境界をドラッグ・ダブルクリックし、各ペインをホイール。F2で捕捉停止／再開。 | 対応する選択・複数選択・Reader・メニュー・サイズが変わる。捕捉停止時や領域外で誤操作せず、qの後に通常テキスト選択が戻る。 |
| 画像・Sixel | Readerの `I` で画像を選ぶ。表示前に `$base/stats` の `images` が増えないことを確認。Viewerの `s` で `<試験ルート>\sample.png` を保存し、同名・`.jpg` を拒否するか確認。 `Invoke-WebRequest "$base/sample.png" -OutFile "$r\reference.png"` と保存画像のSHAを比較し、`y` のURLを確認。終了後に試験設定の `protocol="sixel"` で対応端末にて再試行。 | 明示時にだけ取得し緑／橙の画像を表示。PNGは元とバイト一致、再保存と誤った拡張子を拒否、URL一致。Sixelは物理画面に画像が出て初めて合格。半ブロック、Sixel、URLコピーを別々に記録。 |
| クリップボード | 同じゲスト内の別PowerShellで `Set-Clipboard 'perch-fixture-before'`。記事の `yt`、画像の `y`、Reader範囲コピー（リスト・コード枠・表を跨ぐ選択）、Reader全文コピー（`Y`）を個別に行い `Get-Clipboard -Raw`。 | 各々の合成タイトル、ループバック画像URL、装飾・枠線を除き書記素を欠かさない部分文字列、URL・コードフェンス・表を保持した全文Markdownへ正しく変化。OS間・ネットへの共有は禁止。 |
| 資格情報 | TUIを閉じ `Invoke-PerchFixture feed authenticate fixture --device`（非対話フラグなし）。DEMO-CODEは合成で自動承認。ゲストだけで `cmdkey /list` の一意な `$marker.Perch` を確認。別プロセスで `Invoke-PerchFixture --non-interactive feed add "$base/private.xml" --auth fixture`、`Invoke-RestMethod "$base/stats"` の `token_grants` と `private_ok` を確認。 `cmdkey "/delete:$marker.Perch"` 後に `update --all --force` で private が失敗することを確認。 | 作成・再読出・削除がOSストアを通る。削除後は同一資格情報で成功せず、平文へフォールバックしない。設定、ログ、OPML、バックアップにダミー値が含まれない。 |
| 通知・クリック | TUIを閉じて設定の `notifications.enabled=true` を有効化、既存のpublic購読の状態でTUIを起動。別ゲストシェルで `Invoke-RestMethod -Method Post "$base/bump" -Headers @{"X-Perch-Fixture"="local"}` と `Invoke-PerchFixture update --all --background`。通知をクリックし `$base/stats` の `opened`、TUI `gn`、記事状態を確認。別の新着を作り、閉じる・放置のみとも比較。 | 合成新着だけに発火。クリックした場合のみ正しいURLが受信器に到達し、履歴・既読結果を確認。閉じるだけで起動しない。配信・クリック・対象・既読を別判定し、Windowsの通知抑制条件も記録。 |
| 物理スリープ復帰 | **隔離物理試験機のみ。** 通知オフ、public購読のintervalを `1m`、取得と次回時刻を確認。TUIとfixtureを動かしたまま、期限を越えてスリープ。復帰後の `Invoke-PerchFixture feed show ID --history` とfixtureの取得回数・時刻、再入力、qを観測。 | 入力が継続し、期限が再計算され、休止期間分の一挙送信がなく、終了時に端末が復元される。VMのみの場合は物理電源の判定は保留。 |

ConPTYで再現できるのは入力イベント、画面モデル、ANSIの幅、マウスイベント、取消、端末復元まで。**端末に表示された実GUI、IME、システム格納庫、通知UI、物理電源**は人間が上記の条件で確認する。画像のビットマップコピーは要求範囲外。

## 後片付けと記録

- qで終了し、`cmdkey` の今回の一意なテスト対象だけを削除。生存しない場合や識別できない場合は他項目を消さずVMを破棄。ゲストのテスト通知・クリップボードを片付け、fixtureをCtrl+Cで終了。専用ディレクトリだけを片付けるかゲストを破棄する。
- 各行に `時刻・OS/Terminal/IME/フォント/機能構成・バイナリSHA・隔離方式・正常/失敗/未実施・観測・反復回数` を記録。通知到達とクリック、IMEと幅、画像の半ブロックとSixelを分離し、添付は合成データだけ。ユーザー名や通常のストア・ログは記録に含めない。
- 実行結果を[詳細監査](feature-audit.md)と[要求別検証](release-verification.md)に反映する。手順の存在を実機合格とは扱わない。
