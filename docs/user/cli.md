# CLI reference

Generated from the executable. Global options apply to all commands.

## `perch`

```text
A keyboard-first RSS reader

Usage: perch [OPTIONS] [COMMAND]

Commands:
  tui          Start the terminal reader (default)
  feed         Manage feeds and folders
  article      View and change article state
  search       Search using the Perch expression language
  unread       Count unread articles
  update       Fetch eligible subscriptions
  job          Inspect or cancel background jobs in a running profile
  import       Import or preview an OPML subscription file
  export       Export subscriptions to OPML (standard output if no path)
  rule         Inspect or apply configured rules
  config       Manage profile configuration
  backup       Snapshot and restore a profile
  database     Check or maintain the database
  doctor       Diagnose the current profile and build
  completions  Generate shell completions on standard output
  help         Print this message or the help of the given subcommand(s)

Options:
      --profile <PROFILE>
      --config-dir <CONFIG_DIR>
      --data-dir <DATA_DIR>
      --portable
      --read-only
      --non-interactive
      --format <FORMAT>          [default: table] [possible values: table, plain, json, jsonl, csv]
  -h, --help                     Print help
  -V, --version                  Print version
```

## `perch tui`

```text
Start the terminal reader (default)

Usage: perch tui [OPTIONS]
```

## `perch feed`

```text
Manage feeds and folders

Usage: perch feed [OPTIONS] <COMMAND>

Commands:
  add
  list
  show
  edit
  remove
  apply-move    Apply the latest verified permanent redirect for an unauthenticated feed
  authenticate  Authorize an OAuth profile and save tokens to the OS keyring
  pause
  resume
  folder
  help          Print this message or the help of the given subcommand(s)
```

## `perch feed add`

```text
Usage: perch feed add [OPTIONS] <URL>

Arguments:
  <URL>

Options:
      --title <TITLE>
      --folder <FOLDER>
      --auth <AUTH>
      --offline                  Add without contacting the network
      --candidate <CANDIDATE>    Select a discovered HTML feed instead of the submitted URL
```

## `perch feed list`

```text
Usage: perch feed list [OPTIONS]

Options:
      --archived
```

## `perch feed show`

```text
Usage: perch feed show [OPTIONS] <ID>

Arguments:
  <ID>

Options:
      --history
```

## `perch feed edit`

```text
Usage: perch feed edit [OPTIONS] <ID>

Arguments:
  <ID>

Options:
      --url <URL>
      --title <TITLE>
      --folder <FOLDER>
      --pinned <PINNED>          [possible values: true, false]
      --auth <AUTH>
      --setting <SETTINGS>       Set overrides (KEY=JSON) or restore inheritance (KEY=inherit)
```

## `perch feed remove`

```text
Usage: perch feed remove [OPTIONS] <ID>

Arguments:
  <ID>

Options:
      --permanent
      --yes
```

## `perch feed apply-move`

```text
Apply the latest verified permanent redirect for an unauthenticated feed

Usage: perch feed apply-move [OPTIONS] <ID>

Arguments:
  <ID>
```

## `perch feed authenticate`

```text
Authorize an OAuth profile and save tokens to the OS keyring

Usage: perch feed authenticate [OPTIONS] <ID>

Arguments:
  <ID>

Options:
      --device
```

## `perch feed pause`

```text
Usage: perch feed pause [OPTIONS] <ID>

Arguments:
  <ID>
```

## `perch feed resume`

```text
Usage: perch feed resume [OPTIONS] <ID>

Arguments:
  <ID>
```

## `perch feed folder`

```text
Usage: perch feed folder [OPTIONS] <COMMAND>

Commands:
  list
  add
  rename
  remove
  help    Print this message or the help of the given subcommand(s)
```

## `perch feed folder list`

```text
Usage: perch feed folder list [OPTIONS]
```

## `perch feed folder add`

```text
Usage: perch feed folder add [OPTIONS] <PATH>

Arguments:
  <PATH>
```

## `perch feed folder rename`

```text
Usage: perch feed folder rename [OPTIONS] <PATH> <NEW_PATH>

Arguments:
  <PATH>
  <NEW_PATH>
```

## `perch feed folder remove`

```text
Usage: perch feed folder remove [OPTIONS] <PATH>

Arguments:
  <PATH>

Options:
      --unfile
```

## `perch article`

```text
View and change article state

Usage: perch article [OPTIONS] <COMMAND>

Commands:
  list
  batch        Apply or preview a batch atomically; opt out of Undo only with explicit consent
  show
  read
  unread
  star
  hide
  later
  acknowledge
  tag
  delete
  undo
  redo
  source
  help         Print this message or the help of the given subcommand(s)
```

## `perch article list`

```text
Usage: perch article list [OPTIONS] [EXPRESSION]

Arguments:
  [EXPRESSION]  [default: ""]

Options:
      --feed <FEED>
      --folder <FOLDER>
      --limit <LIMIT>
      --unread
      --count
```

## `perch article batch`

```text
Apply or preview a batch atomically; opt out of Undo only with explicit consent

Usage: perch article batch [OPTIONS] <KIND> <IDS>...

Arguments:
  <KIND>    [possible values: read, unread, star, unstar, later, unlater, hide, unhide, hide-read]
  <IDS>...

Options:
      --dry-run
      --without-undo
      --yes
```

## `perch article show`

```text
Usage: perch article show [OPTIONS] <ID>

Arguments:
  <ID>

Options:
      --mark-read
      --sources
```

## `perch article read`

```text
Usage: perch article read [OPTIONS] <IDS>...

Arguments:
  <IDS>...
```

## `perch article unread`

```text
Usage: perch article unread [OPTIONS] <IDS>...

Arguments:
  <IDS>...
```

## `perch article star`

```text
Usage: perch article star [OPTIONS] <IDS>...

Arguments:
  <IDS>...

Options:
      --off
```

## `perch article hide`

```text
Usage: perch article hide [OPTIONS] <IDS>...

Arguments:
  <IDS>...

Options:
      --off
```

## `perch article later`

```text
Usage: perch article later [OPTIONS] <IDS>...

Arguments:
  <IDS>...

Options:
      --off
```

## `perch article acknowledge`

```text
Usage: perch article acknowledge [OPTIONS] <IDS>...

Arguments:
  <IDS>...
```

## `perch article tag`

```text
Usage: perch article tag [OPTIONS] <TAG> <IDS>...

Arguments:
  <TAG>
  <IDS>...

Options:
      --remove
```

## `perch article delete`

```text
Usage: perch article delete [OPTIONS] <IDS>...

Arguments:
  <IDS>...

Options:
      --forget
      --yes
```

## `perch article undo`

```text
Usage: perch article undo [OPTIONS]
```

## `perch article redo`

```text
Usage: perch article redo [OPTIONS]
```

## `perch article source`

```text
Usage: perch article source [OPTIONS] <ENTRY_ID>

Arguments:
  <ENTRY_ID>

Options:
      --separate
```

## `perch search`

```text
Search using the Perch expression language

Usage: perch search [OPTIONS] [EXPRESSION]

Arguments:
  [EXPRESSION]  [default: ""]

Options:
      --feed <FEED>
      --folder <FOLDER>
      --limit <LIMIT>
      --unread
      --count
```

## `perch unread`

```text
Count unread articles

Usage: perch unread [OPTIONS]
```

## `perch update`

```text
Fetch eligible subscriptions

Usage: perch update [OPTIONS]

Options:
      --background               Queue a cancellable job in the running reader and return its ID
      --all
      --feed <FEED>
      --force
```

## `perch job`

```text
Inspect or cancel background jobs in a running profile

Usage: perch job [OPTIONS] <COMMAND>

Commands:
  list    List active and recently completed jobs
  status  Show the job phase and completed work units
  result  Return the finished job's original output and exit code
  cancel  Request cooperative cancellation
  start   Submit a supported operation to the running reader
  help    Print this message or the help of the given subcommand(s)
```

## `perch job list`

```text
List active and recently completed jobs

Usage: perch job list [OPTIONS]
```

## `perch job status`

```text
Show the job phase and completed work units

Usage: perch job status [OPTIONS] <ID>

Arguments:
  <ID>
```

## `perch job result`

```text
Return the finished job's original output and exit code

Usage: perch job result [OPTIONS] <ID>

Arguments:
  <ID>
```

## `perch job cancel`

```text
Request cooperative cancellation

Usage: perch job cancel [OPTIONS] <ID>

Arguments:
  <ID>
```

## `perch job start`

```text
Submit a supported operation to the running reader

Usage: perch job start [OPTIONS] <COMMAND>

Commands:
  import      Import a local OPML file; feeds are added individually and never fetched here
  backup      Write an online backup without overwriting an existing file
  rule-apply  Reapply configured rules in a cancellable atomic transaction
  search      Search or count matches; a result listing requires a limit of 1–256 rows
  integrity   Check database integrity without editing the database
  help        Print this message or the help of the given subcommand(s)
```

## `perch job start import`

```text
Import a local OPML file; feeds are added individually and never fetched here

Usage: perch job start import [OPTIONS] <PATH>

Arguments:
  <PATH>

Options:
      --dry-run
```

## `perch job start backup`

```text
Write an online backup without overwriting an existing file

Usage: perch job start backup [OPTIONS] [PATH]

Arguments:
  [PATH]

Options:
      --include-history
      --include-ui-state
```

## `perch job start rule-apply`

```text
Reapply configured rules in a cancellable atomic transaction

Usage: perch job start rule-apply [OPTIONS]

Options:
      --article <ARTICLES>
      --yes
```

## `perch job start search`

```text
Search or count matches; a result listing requires a limit of 1–256 rows

Usage: perch job start search [OPTIONS] [EXPRESSION]

Arguments:
  [EXPRESSION]  [default: ""]

Options:
      --feed <FEED>
      --folder <FOLDER>
      --limit <LIMIT>
      --unread
      --count
```

## `perch job start integrity`

```text
Check database integrity without editing the database

Usage: perch job start integrity [OPTIONS]
```

## `perch import`

```text
Import or preview an OPML subscription file

Usage: perch import [OPTIONS] <PATH>

Arguments:
  <PATH>

Options:
      --dry-run
```

## `perch export`

```text
Export subscriptions to OPML (standard output if no path)

Usage: perch export [OPTIONS] [PATH]

Arguments:
  [PATH]
```

## `perch rule`

```text
Inspect or apply configured rules

Usage: perch rule [OPTIONS] <COMMAND>

Commands:
  list
  test
  apply
  help   Print this message or the help of the given subcommand(s)
```

## `perch rule list`

```text
Usage: perch rule list [OPTIONS]
```

## `perch rule test`

```text
Usage: perch rule test [OPTIONS]

Options:
      --article <ARTICLES>
```

## `perch rule apply`

```text
Usage: perch rule apply [OPTIONS]

Options:
      --article <ARTICLES>
      --yes
```

## `perch config`

```text
Manage profile configuration

Usage: perch config [OPTIONS] <COMMAND>

Commands:
  init
  show
  edit
  validate
  schema
  help      Print this message or the help of the given subcommand(s)
```

## `perch config init`

```text
Usage: perch config init [OPTIONS]

Options:
      --full
```

## `perch config show`

```text
Usage: perch config show [OPTIONS]

Options:
      --effective
      --defaults
      --diff
```

## `perch config edit`

```text
Usage: perch config edit [OPTIONS] [FILE]

Arguments:
  [FILE]  [default: config] [possible values: config, keymap, rules, searches]
```

## `perch config validate`

```text
Usage: perch config validate [OPTIONS]
```

## `perch config schema`

```text
Usage: perch config schema [OPTIONS]
```

## `perch backup`

```text
Snapshot and restore a profile

Usage: perch backup [OPTIONS] <COMMAND>

Commands:
  create
  list
  restore
  help     Print this message or the help of the given subcommand(s)
```

## `perch backup create`

```text
Usage: perch backup create [OPTIONS] [PATH]

Arguments:
  [PATH]

Options:
      --include-history          Include download and notification history, excluding private content
      --include-ui-state         Include the profile's remembered, sanitized view state
```

## `perch backup list`

```text
Usage: perch backup list [OPTIONS]
```

## `perch backup restore`

```text
Usage: perch backup restore [OPTIONS] <PATH>

Arguments:
  <PATH>

Options:
      --yes
      --restore-ui-state         Also restore the optional remembered view state
```

## `perch database`

```text
Check or maintain the database

Usage: perch database [OPTIONS] <COMMAND>

Commands:
  check
  optimize
  rebuild-search
  resume          Recheck a read-only profile and resume after freeing space
  stats
  help            Print this message or the help of the given subcommand(s)
```

## `perch database check`

```text
Usage: perch database check [OPTIONS]
```

## `perch database optimize`

```text
Usage: perch database optimize [OPTIONS]
```

## `perch database rebuild-search`

```text
Usage: perch database rebuild-search [OPTIONS]
```

## `perch database resume`

```text
Recheck a read-only profile and resume after freeing space

Usage: perch database resume [OPTIONS]
```

## `perch database stats`

```text
Usage: perch database stats [OPTIONS]
```

## `perch doctor`

```text
Diagnose the current profile and build

Usage: perch doctor [OPTIONS]
```

## `perch completions`

```text
Generate shell completions on standard output

Usage: perch completions [OPTIONS] [SHELL]

Arguments:
  [SHELL]  [default: powershell] [possible values: bash, elvish, fish, powershell, zsh]
```
