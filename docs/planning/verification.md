# 残る検証と判断基準

[最新の要求ID別結果](../testing/release-verification.md)、[詳細な機能監査](../testing/feature-audit.md)、[設定経路](../testing/configuration-audit.md)を基準とする。設計、実装、隔離試験、実機での観測は互いの代替にならない。

| 対象 | 確認済みと残る判定 |
|---|---|
| 検索・一覧 | [先行表示のADR](../adr/004-progressive-browse.md)に順序、未確定、取消、同時変更、タイムアウト・一時容量。ウォーム／コールド、同一最終バイナリ、30万件／100万件、ストレージ対実画面の比較は[実行時計測](../testing/runtime-probes.md)。すべての検索が一定時間で完了するとは限らない。 |
| DB・復旧 | v4 の旧DB移行、旧バックアップ復元、書込障害後の状態、容量／履歴を独立照合。SQLiteの内蔵索引を残す非圧縮形式を採用、圧縮と索引省略を比較して不採用。[バックアップと容量](../testing/feature-audit.md)を参照。 |
| フィード・設定 | 明示上書き／継承、予約時刻、旧レスポンスの保護、候補と有効世代、障害からの再試行。物理電源復帰や普段のプロキシ・CAを使用した確認は未計上。 |
| TUI・デスクトップ | Windows TerminalのIME、Unicode幅、マウス、物理Sixel、Windows Credential Manager、通知クリック、物理スリープは[隔離手順](../testing/windows-desktop.md)で別判定。実ConPTY／PTYとモデルの試験では表示実機の代わりにならない。Linuxは隔離したOpenSSH・Secret Service・D-Busの確認を実環境の網羅とはみなさない。 |
| 長時間 | 第2次と第3次の試験根・バイナリ・証跡を維持する。仮想時刻や短時間試験を7日間完走の代わりにせず、[完走と定常期の資源の判定](../testing/long-run.md)を分ける。 |
| 配布 | 同一入力からのZIPとtar.gzの再梱包、SHA-256、隔離した別プロファイルで実行・復元。WSL2での実行と、他のLinux環境での互換性は分ける。 |
| 名称 | 同名RSSリーダーとRustクレートからの独立はREADMEに記載。商標の利用可否は未調査。 |

プロジェクト外へのアップロードや公開はこの作業に含まれない。
