# Using Perch

[Automatic read marking](#automatic-read-marking) · [Default keys](keys.md) · [CLI commands](cli.md) · [All configuration fields and schemas](configuration.md) · [Troubleshooting](#troubleshooting)

## Installation

Use the Windows MSVC ZIP on Windows 11 x86-64 or the Linux GNU tarball on a compatible x86-64 distribution. Verify the SHA-256 digest before extracting:

```powershell
Get-FileHash .\perch-v0.1.0-x86_64-pc-windows-msvc.zip -Algorithm SHA256
```

```sh
sha256sum --check --ignore-missing SHA256SUMS
tar -xzf perch-v0.1.0-x86_64-unknown-linux-gnu.tar.gz
```

Extract into an empty directory. Use `.\perch.exe` or `./perch` in place of `perch` below unless it is on your PATH. The development Linux binary built on Ubuntu 26.04.1 requires OpenSSL 3 and imports glibc symbols through GLIBC_2.39. Check the specific build before installing on an older system. For native builds, see [Build and package](#build-and-package).

Open a UTF-8 terminal. A font with Japanese coverage is recommended. At 160 × 45 columns and rows, the default layout has a subscription tree, article list, and preview. The preview collapses first when space is limited.

![Captured 160-column terminal using the end-to-end test's synthetic feed](reader.svg)

**Upgrading from an earlier 0.1.0 build:** Keep a separate [backup](#backups-and-privacy) and a copy of your settings before opening the profile in this build. A writable open migrates an existing v4 database to v5 after a safety copy and a full integrity check of that copy. On the first launch this happens before the reader appears, and it can take a while for large databases or when the disk is busy. Keep the profile files in place while the process runs. Read-only mode does not migrate. To return to the older build, use a separate profile with pre-migration data, not the v5 database.

## Quick start

All files are local. Try a separate profile, then omit `--profile demo` to use the default. The example below contacts the Rust Blog; to queue a subscription instead, use `feed add URL --offline`. An offline add only defers that request. For persistent offline reading, set `general.offline = true`.

```sh
perch --profile demo feed add https://blog.rust-lang.org/feed.xml --folder Development/Rust
perch --profile demo feed list
perch --profile demo
```

RSS, Atom and JSON Feed links are accepted. If you submit a website with feed discovery links, inspect the candidates and repeat the add command with `--candidate 1` for the first result. Perch does not scrape the full text of arbitrary websites. A subscription may only provide summaries.

For an existing OPML collection, preview first. Only import files and follow feeds from sources you trust. An export is for subscriptions, not a backup of your articles or credentials. In the TUI, confirmation applies the exact previewed OPML contents. If the profile changes before confirmation, preview it again.

```sh
perch --profile demo import feeds.opml --dry-run
perch --profile demo import feeds.opml
perch --profile demo export subscriptions.opml
```

## Daily reading

**Move and open.** Use `j` and `k` to move. Pause on a headline for **3 seconds** to mark it read, or [change this default](#automatic-read-marking). `Enter` opens the reader and marks the article read immediately. `o` marks it read only if the browser launch request succeeds. Press `Esc` to return. In the reader, use `Space` to page down, `/` to find text, `n` / `N` to repeat, `l` for links and `I` to request an image. Press `s` in the viewer to save to a new path with the correct extension. Press `y` in the image viewer to copy the image URL, not the bitmap. `auto` uses portable half-blocks rather than probing the terminal. Select `reader.images.protocol = "sixel"` only in a terminal known to support it. Remote images may disclose your IP address to their hosts.

**Triage and select.** Use `m` to toggle read, `*` to star, `b` to save for later and `x` to hide. These are independent states. `Space` in the list toggles an article, `v` starts a range, `Ctrl+A` selects the list and `ar` marks the list read. List actions use the membership and order from when the list was built. New arrivals and later sort changes do not expand that set until you rebuild it with `R`. `af` and `aA` are broader feed and global operations. Use `u` / `Ctrl+R` to undo or redo reversible state changes. External effects such as a launched browser cannot be undone. `R` rebuilds the list.

**Commands.** Use Ctrl+P to run the best match or type `:` for an exact command. In command mode, use Down to select a suggestion before pressing Enter. Separate terms with spaces to require all of them, or use `|` for alternatives. These matching rules apply only to commands.

**Subscriptions.** Use `fa` to enter a URL. Press Enter to discover feeds, or Tab to choose an authentication profile first. If authentication is required, Perch keeps the URL and asks for a profile. Choose a feed if prompted, then enter a folder path. When resubscribing, the selected feed’s previous folder is filled in for you. Enter saves the placement, including an empty path for the root. Use Tab to complete a path or Down to select a suggestion. Folders appear automatically when you place a subscription. In Feeds, `fd` asks before unsubscribing or removing a folder. Removing a folder moves its contents to the parent.

**Settings.** Press Enter to validate and save an edit, or Esc to discard it.

**Read before the total is ready.** A new view can show its first verified rows while Perch scans the rest. You can open those articles immediately. When the total is pending, navigation past the available rows waits; range or bulk actions, Select All and jumping to the final row cannot act on unfinished results. A view keeps its established order; new arrivals wait for a rebuild. Esc or Ctrl+C cancels the build. An incomplete result has no final total, even when a prefix remains visible. Use `R` to retry, or narrow the search. For a time-limit error, narrow the search; for a temporary-space error, free temporary space or narrow the search. The build limit protects the live database from a long-held read snapshot and caps the private scratch database. No truncated list is reported as complete.

**Navigate.** `1`, `2`, `3` select panes. Type `gu` for unread, `gs` for starred, `gl` for later, `gh` for hidden, `ge` for updated and `ga` for all. Chords are sequential and case-sensitive. Click to select, double-click to open, and drag a pane border to adjust widths. `F2` toggles mouse capture. `?` opens help; `Ctrl+P` opens the palette. In the main view press `q`, then `y` to quit. Enter or Esc cancels. Set `confirm_quit = false` under `[ui]` for immediate exit.

**Shortcuts.** The guide appears after 300 ms and the next key is due within 10 seconds. Esc or Ctrl+C cancels a pending chord. An invalid continuation cancels the chord and consumes the key. Starting a chord cancels automatic read marking until you select an article again. Under `[ui.keybindings]`, set `guide_delay = "0s"` to show hints immediately or `timeout = "0s"` to wait indefinitely. A nonzero timeout must exceed the guide delay.

**Subscriptions and updates.** `fa` adds, `fp` pauses or resumes and `f*` pins. `rd` refreshes due feeds, `rr` the current feed and `ra` all feeds. `re` explicitly retries subscriptions with a recorded failure, excluding unsubscribed feeds. It still respects server retry deadlines. It can retry a paused or retired feed without resuming its scheduled refresh; use `feed resume ID` to resume scheduling. Force update bypasses conditional request validators, not a server's retry limits. Cancel a running update with `rc` or `Ctrl+C`. Unsubscribing normally archives the feed. Permanent removal is separate. If several feeds deliver the same story, use `article show ID --sources` to inspect delivery IDs and `article source ENTRY_ID --separate` to split a mistaken merge.

```sh
perch feed show 1 --history
perch feed edit 1 --setting 'interval="30m"'
perch feed edit 1 --setting 'mark_unread_on_update=false'
perch feed edit 1 --setting 'stale_after="14d"' --setting 'surge_threshold=50'
perch feed edit 1 --setting 'mark_unread_on_update=inherit'
perch update --feed 1
perch article list --feed 1 --limit 20
perch article read 10 11
perch article tag reference 10
perch article later 11
perch article undo
```

Replace sample IDs with IDs from your profile. For scripting, `perch --format json feed show 1` exposes `effective_settings`, `next_fetch_reason`, and any `pending_move`. Overrides use JSON values; bare `inherit` removes an override rather than storing `false` or `null`. `stale_after="off"` and `surge_threshold=0` disable those feed diagnostics. Set `retention_days=null` or `max_articles=null` for an unlimited feed policy, rather than the inherited profile limit.

A change from `manual` to a regular interval computes a new due time from the latest fetch facts, including server backoff and freshness. For a verified permanent redirect of an unauthenticated feed, inspect the proposed URL before running `perch feed apply-move ID`. Same-origin automatic moves are opt-in with `auto_move=true`; temporary redirects and authenticated feeds do not change the subscription address automatically.

`article batch read 10 11 --dry-run` previews target changes. If a batch exceeds the Undo budget, Perch will not apply it without explicit consent. For an intentional non-reversible CLI run, add `--without-undo --yes` to `article batch`; do not combine it with `--dry-run`. Delete suppresses reimport; `--forget` removes that protection. These operations require `--yes`. Do not use them as substitutes for hiding a story.

## Mouse and reader controls

The wheel moves one item per event in Feeds and Articles (`ui.mouse.list_scroll_lines`) and three lines in Preview and Reader (`ui.mouse.scroll_lines`). Existing `scroll_lines` overrides now affect only the body. In Articles, Ctrl-click toggles items, Shift-click selects a range, and Ctrl+Shift-click adds a range when the terminal forwards the modifiers. Press Esc to clear the selection.

Feeds shows unread and total counts for visible articles. Narrow panes show only unread counts or omit counts. Adding a subscription in the TUI selects it and loads its articles.

Click the URL below the dates to open the article. Click an image label to open its enclosing link or the image itself. Drag the scrollbar thumb or click the track to page through long articles. Detailed dates omit the UTC offset by default. Add ` %:z` to `ui.datetime.article_detail` to restore it. Custom formats now keep date labels when space permits.

## Automatic read marking

**Enabled by default, even on existing profiles.** In the article list, move to an unread story with the keyboard or scroll wheel, or click its row. Keep the same story selected for 3 seconds and Perch marks just that story read. You do not have to press another key. Moving from A to B and back to A starts a fresh wait for A. Moving the pointer without selecting a row does nothing.

- **The row stays put.** The unread indicator and counts change, but the next story is not selected. Press `R` to rebuild the list. A story marked read this way can still have an unconfirmed update. Stars, tags and Read Later are unchanged. Normal [retention rules](#backups-and-privacy) apply.
- **To put it back, press `m`.** Automatic marking does not add an Undo entry. `u` and `Ctrl+R` still address reversible actions, not time spent on a headline. If you mark the story unread or Undo makes it unread, it stays unread while you remain on it. Once the unread indicator has updated, move to another story and back to start a new wait. Automatic marking does not erase an earlier manual override, so explicitly reapplying rules can restore that unread state.
- **Only a deliberate selection counts.** Starting Perch, restoring your position, switching feeds or showing a new result list does not start a timer. To time the initial row, click it or move away and back. You can hide the preview. Switching focus to the preview or feed tree, selecting multiple rows, typing a search or command, or opening help, settings or a dialog cancels the wait. Select a row again when you return. There is no automatic marking in read-only, recovery or protected mode.
- **Terminal focus matters.** Perch cancels the wait when the terminal reports losing focus. Some terminals and remote sessions do not forward these events. After a reported focus loss or a detected interruption such as a long stall, select the story again. If you need to leave articles selected while switching windows, turn the feature off in sessions that do not report focus.

To wait 5 seconds instead, edit `config.toml` for the current profile. If `[ui.articles]` already exists, change its fields rather than adding another table:

```toml
[ui.articles]
auto_mark_read = true
auto_mark_read_delay = "5s"
```

Use a whole number with a unit, from `"100ms"` through `"10m"` inclusive. For example, use `"500ms"`, `"1s"`, `"3s"` (the default), `"10s"` or `"1m"`. To restore the old list behavior, use this instead:

```toml
[ui.articles]
auto_mark_read = false
```

A delay of `"0ms"` is invalid, even with automatic marking off. Disabling it does not disable `Enter`, browser actions or rules. You can also press `,` for Settings, then `e`, enter `ui.articles.auto_mark_read_delay="5s"` or `ui.articles.auto_mark_read=false`, and press `Enter` to save.

After a valid [configuration reload](#configuration), turning the feature off cancels a pending wait. Enabling it or changing the delay starts a full new wait for an eligible selection, never an instant mark based on old time. A rejected edit keeps the last valid settings. Reloading unrelated preferences does not restart the timer.

## Searching

Use `/` to filter the current list, `Ctrl+F` to search across feeds, or pass one quoted argument to the CLI. Parentheses bind most tightly, then NOT (or a minus prefix), then AND (or whitespace), then OR. Use uppercase operators and double quotes for phrases. Comparisons accept `>=`, `>`, `<=`, `<` and inclusive ranges. A relative age is a query predicate, not a display format.

```sh
perch search '(title:Rust OR tag:rust) is:unread score:>=50'
perch search 'fetched:>=-7d NOT is:hidden'
perch search 'title:"C#" OR body:".NET"'
perch search 'title:/^release/i'
perch search 'published:today'
perch search '京都' --count
```

- Content: `title`, `summary`, `body`, `author`, `url`, `domain`; unqualified words search title, summary and body. An incremental one-character preview can limit itself to titles; submit the query for full results.
- Source: `feed`, `folder`, `feedtag`. Multiple conditions must match within one delivery, not across different copies of a story.
- State: `is`, `tag`, `score`, `has`. Explicitly request hidden or archived articles when needed.
- Dates: `published`, `fetched`, `updated`, and `read`. Absolute times use the configured time zone.
- Regular expressions use Rust regex syntax, not backreferences or lookaround. Normalized substring searches preserve punctuation, accents, and the distinction between hiragana and katakana.

To create a virtual feed, put this in `searches.toml`. Saved search definitions and rules cannot recursively call other saved searches. In a regular search, use `search:rust-unread`.

```toml
schema_version = 1
[[searches]]
id = "rust-unread"
name = "Unread Rust"
query = "title:Rust is:unread"
group = "Development"
# Missing publication dates use first fetch time. Set "fetched" for the previous order.
sort = "published"
order = "desc"
```

## Configuration

To set the maximum width of feed names, add `feed_max_width` under `[ui.articles]` in `config.toml`. The default is 16 terminal columns. Set it to 0 to hide feed names. Single-feed views always omit this column.

```toml
[ui.articles]
feed_max_width = 16
```

All configuration files are optional. `perch config init` creates a small starting point. Add `--full` on a new profile for a complete example. Initialization refuses to overwrite existing files. `perch config edit rules` opens a draft in a blocking editor. Configure an editor that waits for the document to close. External edits to the original are detected before saving. A file symlink is preserved and the target file is replaced; a broken symlink is rejected.

```sh
perch config show --defaults
perch config show --effective
perch config show --diff
perch config validate
perch config schema
```

Config files live under `--config-dir`, then `PERCH_CONFIG_DIR`, then `$XDG_CONFIG_HOME/perch`, then `~/.config/perch`, on both platforms. Named profiles use `profiles/NAME` under each base. `--profile` overrides `PERCH_PROFILE`. `--portable` instead uses `perch-portable` beside the executable and conflicts with explicit per-directory overrides.

Windows normally stores writable data in `%LOCALAPPDATA%/perch/{data,state,cache,logs,backups}`. Linux uses XDG data, state and cache standards. The primary database is `perch.db`. `--data-dir` or `PERCH_DATA_DIR` also isolates ancillary files beneath that root unless explicitly overridden with `PERCH_STATE_DIR` or `PERCH_CACHE_DIR`. `PERCH_LOG` overrides the configured log level.

A valid edit may remain pending while the running reader applies it. Use `perch config show --effective` for the settings actually in use and `perch --format json doctor` for the effective generation, pending status and any error. `perch config validate` checks the files, not whether the running reader could apply them. After a transient error Perch retries without another edit. If the pending policy restricts access to protected content, Perch can suspend networking or withhold the profile view until it commits the restriction; fix the reported cause instead of re-enabling storage or overwriting a database.

With `general.remember_ui = true`, Perch can save presentation preferences to its profile state directory without rewriting TOML. Set it to `false` to ignore persistent UI state. `search.debounce` accepts 150–250 ms; set `search.history_limit = 0` to turn off search history. `cache.max_size` caps generated cache files; `0B` disables caching. It does not control article retention.

Use `extends = "base.toml"` at the top of `config.toml` for explicit inheritance. Paths are relative to the including file. Tables merge recursively and arrays replace; a profile overrides its base. The loader rejects cycles or chains longer than 16 files. Keep the base file available when moving profiles. Use the [full settings reference](configuration.md) for every field and the [default settings](examples/config.toml) as a template. Duration units are ms, s, m, h, d, w. Binary size units are B, KiB, MiB, GiB.

```toml
schema_version = 1
[ui.datetime]
timezone = "Asia/Tokyo"
[refresh]
interval = "15m"
[storage]
retention = "90d"
[backup]
daily = true
generations = 7
```

For `keymap.toml`, each context maps literal keystrokes to commands. To disable a binding or run several actions:
```toml
[articles]
x = "unbind"
"Alt+s" = [{command="star"}, {command="move_next"}]
```

For a custom theme, create `themes/lagoon.toml` below the config directory, then set `theme = "lagoon"` under `[ui]` in `config.toml`. Built-in base names: terminal, dark, light, monochrome, high-contrast.

```toml
inherits = "dark"
[palette]
accent = "#2A9D8F"
[styles.focus]
fg = "accent"
bold = true
```

The reader validates the full configuration after 300 ms without edits. Each file is limited to 4 MiB and all related TOML files to 16 MiB. A bad change retains the prior valid settings. Bad settings at startup enter recovery mode: correct the indicated file and validate again. Do not expect a schema upgrade or automatic rewrite of personal configuration.

## Rules

Edit `rules.toml` and test before applying. Omit `on` to use the default triggers. Rules run in file order; `stop_processing` stops evaluation. Matching a second delivery does not multiply an article's score. Manual choices override automation. A changed rule does not silently rewrite existing articles. In the TUI, inspect the before-and-after state and reasons before confirming. Confirmation applies that preview once. A profile or rule change requires a new preview.

```toml
schema_version = 1
[[rules]]
id = "rust-release"
name = "Rust announcements"
condition = "title:Rust title:Announcing"
actions = [
  { type = "add_tag", tag = "release" },
  { type = "add_score", value = 100 },
  { type = "notify" }
]
```

```sh
perch rule list
perch rule test --article 10
perch rule apply --article 10 --yes
```

Actions include mark_read, mark_unread, star, unstar, read_later, remove_read_later, hide, unhide, add_tag, remove_tag, add_score, notify, suppress_notification, stop_processing. See [the rule schema](schema/rules.schema.json) for argument types.

Desktop notifications are opt-in. Set `enabled = true` under `[notifications]` and add a matching notification rule. Initial import, hidden items and manual re-evaluation are suppressed. Quiet times can cross midnight. `quiet_days` uses 1 = Monday through 7 = Sunday. On a headless machine there may be no desktop notification service. Check the in-app history rather than assuming a desktop alert was shown.

## Authentication

Define an allowlisted profile in `config.toml`, then use `perch feed add https://example.org/feed --auth work`. This example uses a placeholder domain and expects a pre-existing environment reference, not a token typed on the command line.

```toml
[auth.work]
kind = "bearer"
origins = ["https://example.org"]
secret = "env:WORK_FEED_TOKEN"
store_content = false
```

Supported references: `keyring:ID` (service Perch), `env:NAME`, or `file:PATH` for a file maintained by a secret manager. Do not put a password, access token, private URL, cookie, or API key in TOML, shell history or OPML. For a protected URL, set `url_ref` to a separate secret reference and register a non-secret subscription URL. Credentials are scoped by scheme, host and port and checked again on redirects. There is no automatic fallback to plaintext.

Use `kind = "basic"` with a `username`, `"header"` with a `header` name, or `"cookie"` for an explicit Cookie header. Perch does not read browser cookie databases. For interactive OAuth, register the exact loopback callback with your provider. This is an example shape, not a live provider:

```toml
[auth.account]
kind = "oauth2"
origins = ["https://example.org"]
secret = "keyring:account"
client_id = "public-client-id"
authorization_url = "https://example.org/authorize"
token_url = "https://example.org/token"
device_url = "https://example.org/device"
redirect_uri = "http://127.0.0.1:41184/callback"
scopes = ["read"]
```

For Authorization Code, configure an explicit TCP port on `http://127.0.0.1`; do not put credentials or query parameters in the callback URL. Use HTTPS for provider endpoints except for a local mock provider on the loopback interface. Run `perch feed authenticate account` for Authorization Code with PKCE or append `--device` for device authorization. Interactive authorization requires an unlocked OS secret store; use the full-featured build. Tokens are not restored from backups. On Linux a running desktop Secret Service is needed for that backend.

## Backups and privacy

Perch stores subscriptions, downloaded content, reading state and settings locally. It does not encrypt the database or backup files. Protect your profile with OS permissions and disk encryption. Authenticated feeds default to not retaining bodies and summaries; metadata can still be sensitive. Setting `store_content = true` allows downloaded bodies and summaries into plaintext storage, indexes and backups. Data previously persisted does not become secret by changing this option.

By default, read stories age out after 90 days. Unread, starred, read-later, unconfirmed updates and manually tagged articles receive protection. A feed may override retention or set it to `unlimited` independently of the profile. Run `perch feed show ID` to inspect a feed before editing its policy. Backups are SQLite snapshots, not OPML. Treat backups as sensitive and restore only trusted snapshots. Test a restore with a new profile before replacing any data:

```sh
perch backup create my-snapshot.db
perch backup list
perch --profile restore-test backup restore my-snapshot.db --yes
perch --profile restore-test database check
perch --profile restore-test feed list
perch --profile restore-test unread
```

Choose a new file for each backup. History and saved UI state are excluded by default. The `--include-history` and `--include-ui-state` options opt into those data for a manual backup. For automatic backups, use `backup.include_history` and `backup.include_ui_state`. `--restore-ui-state` opts into restoring saved UI preferences and requires UI persistence to be enabled. `backup list` covers the managed backup directory, not arbitrary export paths. Close the target reader before restoring. A restore replaces the target profile. Reference names do not carry credentials; re-establish access separately. Keep a separate backup of custom files outside the managed profile. Perch does not automatically send analytics or crash reports. Subscriptions, requested images, browser opens and desktop notifications can expose information to their destinations.

## Scripting and troubleshooting

`--format` supports table, plain, json, jsonl and csv for structured results. `--read-only` prevents mutations; `--non-interactive` prevents prompts. `config edit` and `feed authenticate` also refuse to start without an interactive terminal, even when that flag is omitted. A running reader owns the profile and accepts supported CLI operations over local IPC. Run `perch update --all --background` against that running profile to queue an update. Inspect the returned ID with `perch job status ID`, list jobs with `perch job list`, request cancellation with `perch job cancel ID`, or retrieve completed output with `perch job result ID`. `perch job start` supports `import FILE`, `backup PATH`, `rule-apply --yes`, `search 'EXPRESSION' --count`, and `integrity`. For example, `perch job start search 'is:starred' --limit 25` lists results rather than counting. Background searches must use a limit of 1–256 unless counting. Cancelling an update keeps feed transactions already committed. Cancelling an import or rule reapplication before commit rolls that job back; a backup cancelled before publication leaves no partial archive. Job status and results stay in the running reader, which retains the 32 most recent jobs and caps each result at 1 MiB. Use absolute paths in scripts involving files. Use ordinary read-only commands rather than background jobs to inspect a read-only profile. Restore, migration and complete database maintenance still require exclusive ownership.

A synchronous `search` or `article list` forwarded to the running reader refuses results over 10,000 rows or 4 MiB of projected metadata; it never returns a truncated list as a success. Choose a narrower query or a smaller `--limit`, or use `--count` when you only need an exact search count. The metadata threshold is not a process memory or IPC packet limit. A standalone CLI invocation after closing the reader does not use this guard and may use memory proportional to the result.

| Exit | Meaning | Next step |
|---:|---|---|
| 0 | Success, including empty results | Inspect the output |
| 1 | General failure | Check the diagnostic on stderr |
| 2 | Arguments or required confirmation | Run the command with `--help` |
| 3 | Configuration | Run `config validate` and correct the file |
| 4 | Database | Preserve the data directory and run `database check` |
| 5 | Network | Inspect `feed show ID --history` and proxy or CA settings |
| 6 | Credentials | Check the keyring, allowed origin and reference |
| 7 | Partial success | Inspect individual feed outcomes before retrying |
| 8 | Profile busy or unavailable | Use a compatible reader, close it for maintenance, or retry later |

## Troubleshooting

Start with `perch doctor`. If nothing is fetched, check offline mode, paused feeds, the refresh schedule and server retry times. To avoid writing anything while inspecting a database, use `perch --read-only database check`. Never delete the database, WAL, or lock file as a troubleshooting shortcut. If the lock persists, check for another reader using that profile. If Perch reports low disk space, stop large writes and free space outside the profile. A database write error can leave Perch in a protective read-only state until you verify the profile and explicitly run `perch database resume`. Read-only startup and `database check` remain available for inspection.

A small terminal may not display every pane. Try `zl`, `zz`, or a wider window. On SSH or a text-only console, desktop notifications, images, the clipboard and opening a browser may not be available. If a process is forcibly killed, the OS may not restore your terminal; on Linux type `reset` or open a new terminal. Ensure your font includes the scripts and symbols you use and try `ui.icons = "ascii"` when needed.

## Build and package

From the repository root, install Rust stable and cargo-nextest. Minimum declared Rust: 1.90. Windows requires Visual Studio C++ Build Tools and the Windows SDK; Linux requires a C/C++ build toolchain, pkg-config and OpenSSL development headers.

```sh
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets --all-features -- -D warnings
cargo nextest run --locked --workspace --all-features
cargo test --locked --workspace --all-features --doc
cargo build --locked --workspace --release --all-features
```

For distribution, use all four features: desktop-notifications, system-keyring, inline-images, syntax-highlighting. Generate documentation and notices from the workspace, then package each native executable with Python 3.11 or newer. These scripts do not publish anything.

```sh
cargo run --locked -p perch-app --example config_reference
python3 scripts/reference.py --binary target/release/perch
python3 scripts/licenses.py
python3 scripts/package.py --target x86_64-unknown-linux-gnu --binary target/release/perch
```

On Windows, use `python scripts/package.py --target x86_64-pc-windows-msvc --binary target/release/perch.exe`. Test the generated native package with `python -B scripts/smoke.py`. This uses a temporary profile and a loopback feed and does not contact a publisher. Each packaging invocation verifies archive contents and rewrites `local-release/SHA256SUMS` for both matching archives present. To regenerate the screenshot, set `PERCH_CAPTURE_TEST_SCREENS=1` on the PTY test and then run `python3 scripts/reference.py --screen`. The screenshot uses synthetic subscriptions and the real terminal layout; the SVG maps the captured ANSI attributes onto a dark palette.
