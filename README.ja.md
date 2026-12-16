# Perch

Windows 11 と Linux の x86-64 向けに開発中の、キーボード中心の RSS リーダーです。複数の配信元を横断して、日本語での検索やタグ付けができます。

[利用ガイド（英語）](docs/user/README.md) · [キー一覧](docs/user/keys.md) · [CLI](docs/user/cli.md) · [設定](docs/user/configuration.md) · [English](README.md)

**既存のプロファイルでも既定の動作が変わります。** 一覧で未読記事を選んで **3秒** 留まると、その記事だけが既読になります。素早く通過した記事は未読のままです。`m` で未読に戻すと、別の記事に移るまで再び自動で既読にはなりません。

`config.toml` の `[ui.articles]` で待ち時間を変えられます。以前のように一覧に留まっても既読にしない場合は、`auto_mark_read = false` にしてください。[操作と設定例（英語）](docs/user/README.md#automatic-read-marking)

```toml
[ui.articles]
auto_mark_read = true
auto_mark_read_delay = "3s"
```

**以前の候補版から更新する場合**は、先にプロファイルをバックアップしてください。DBはv5に移行し、移行後は旧版で開けません。初回は画面が開く前に退避コピーと整合性確認を行うため、記事数が多い場合やディスク使用率が高い場合は時間がかかります。

![テスト用の購読を入れた端末の実画面](docs/user/reader.svg)

## 使い始める

0.1.0 はローカルのリリース候補で、最終検証中です。公開リリースはまだありません。手元のアーカイブを使う場合は、展開してから Windows では PowerShell、Linux では端末を開きます。次の例では通常のデータと混ざらないよう、`demo` という別のプロファイルを使います。

```powershell
.\perch.exe --profile demo feed add https://blog.rust-lang.org/feed.xml
.\perch.exe --profile demo
```

Linux では `.\perch.exe` を `./perch` に置き換えてください。フィードを追加すると配信サイトに接続します。ネットワークを使わず試すには、追加時に `--offline` を付け、通常起動の代わりに `--profile demo feed list` で確認してください。

一覧の確定前でも、先に表示された記事を開けます。一覧全体に対する操作は、総件数が確定してから実行できます。

- **j / k** で記事を選び、**Enter** で本文を開きます。**Esc** で戻ります。
- **m** で既読と未読を切り替え、**\*** でスターを付けます。
- **/** は現在の範囲の絞り込み、**Ctrl+F** は全体検索です。
- **?** でヘルプ、**q** で終了します。

## ソースからビルドする

Rust stable と C コンパイラが必要です。Windows は MSVC 版の Rust、Visual Studio の C++ ビルドツールと Windows SDK を使います。Ubuntu では build-essential、pkg-config、libssl-dev が必要です。

```sh
cargo build --locked --workspace --release --all-features
```

実行ファイルは `target/release` にできます。設定は任意です。`XDG_CONFIG_HOME` 未指定時、設定ファイルの既定は両OSとも `~/.config/perch`。DBの既定はWindowsで `%LOCALAPPDATA%/perch/data`、Linuxで `~/.local/share/perch`（`XDG_DATA_HOME` が優先）です。DB とバックアップは暗号化されないため、認証情報を平文で書かないでください。使い始める前に、通常のプロファイルとは別の場所で復元を確認することをおすすめします。

ソースツリーの設計資料（docs/README.md）には検証前の目標も含まれます。ライセンスは [MIT](LICENSE) です。[第三者ライセンス一覧](THIRD-PARTY-LICENSES.txt)も参照してください。同名の [perch.ws](https://perch.ws/) および [Rust 製 SNS クライアント](https://docs.rs/perch/) とは別のプロジェクトです。
