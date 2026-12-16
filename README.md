# Perch

<img align="right" src="assets/perch.svg" alt="Perch" width="96">

Perch is a local, keyboard-first RSS reader for Windows 11 and Linux on x86-64. Skim new articles without marking them read, follow a saved search, or let a rule tag articles worth a closer look. No account or server is required.

[User guide](docs/user/README.md) · [Keys](docs/user/keys.md) · [CLI](docs/user/cli.md) · [Settings](docs/user/configuration.md) · [日本語](README.ja.md)

![Three-pane reader captured in the terminal integration test with synthetic subscriptions](docs/user/reader.svg)

## Try it

**0.1.0 is a local release candidate under final verification, not a published release.** Run in a UTF-8 terminal with a font that covers your feeds. If you have a local build archive, extract it first. In PowerShell use `.\perch.exe`; on Linux use `./perch`. Commands below assume the executable is on your PATH.

```sh
perch --profile demo feed add https://blog.rust-lang.org/feed.xml
perch --profile demo
```

Perch can show the first verified page while the list total is still being determined. Bulk actions wait for the complete list.

Press **j/k** to move, **Enter** to open, **Esc** to return, **m** to mark read or unread, **\*** to star, and **q** to quit. Use **?** for help. Adding a feed contacts its publisher. For an offline trial add `--offline` to the add command, then use `perch --profile demo feed list` rather than starting automatic refresh.

## Build from source

Use Rust stable, Cargo, and a native C build toolchain. On Windows install Visual Studio C++ Build Tools with the Windows SDK and the MSVC Rust toolchain. On Ubuntu install the usual build tools, pkg-config and OpenSSL development headers. See [building and packaging](docs/user/README.md#build-and-package).

```sh
cargo build --locked --workspace --release --all-features
cargo run --locked -p perch -- --version
```

The executable is in `target/release`. Start with an isolated profile; keep a backup before using a new build on an existing database. Neither the database nor its backups are encrypted by Perch. Keep secret values outside configuration files.

## Project

MIT. See [LICENSE](LICENSE) and [third-party notices](THIRD-PARTY-LICENSES.txt). In a source checkout, see `docs/README.md` for the Japanese engineering design and its verification targets. Perch is independent of [perch.ws](https://perch.ws/) and [the Rust social client named perch](https://docs.rs/perch/).
