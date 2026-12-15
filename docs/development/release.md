# 開発と配布

ローカルまたは非公開で開発し初回リリース時にGitHub公開予定。mainと短命なブランチ、英語Conventional Commits、SemVer 0.1.0開始、MIT予定。第三者ライセンスの一覧と必要な本文を同梱。ロゴ案は止まり木の小鳥とRSSの曲線、青緑 #2A9D8F と橙、透明SVGと単色版、複数解像度ICO。ロゴ生成は未実施。

GitHub ActionsでWindows/Linux x86_64、stable全試験、MSRVビルドと基本試験。fmtは1環境、Clippyとnextestは両方、Linuxでカバレッジ。OS・Rust・依存ごとにキャッシュ分離。cargo-deny、cargo-machete候補。Dependabot週次、自動マージなし。通常CIは小規模、主要変更と公開前に大規模試験。

タグから品質検査、両OSビルド、梱包、SHA256SUMS、Draft Releaseの順。公開は手動。opt-level 3、Thin LTO、codegen-units 1、strip debuginfoを比較。panic時の端末復元を維持。対応するPDB・Linuxシンボルは別保存。

- perch-v0.1.0-x86_64-pc-windows-msvc.zip
- perch-v0.1.0-x86_64-unknown-linux-gnu.tar.gz

配布物は実行ファイル、README両言語、LICENSE、THIRD-PARTY-LICENSES.txt。初回は上記2形式のみ。更新は明示確認時に公開ページを案内し実行中の置換はしない。診断はローカルのみ。
