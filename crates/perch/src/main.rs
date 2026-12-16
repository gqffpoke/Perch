//! Perch command-line entry point and concrete service wiring.

mod cli;
mod engine;
mod jobs;
mod logging;
mod output;
mod resources;
mod ui;

use std::{
    io::{IsTerminal, Write},
    process::ExitCode,
    sync::Arc,
    time::{Duration, Instant, SystemTime},
};

use clap::{CommandFactory, Parser};
use cli::{Cli, Command, ConfigCmd, JobCmd};
use engine::Engine;
use perch_app::{
    config::{Options, Paths},
    probe,
    wire::{MAX_REQUEST_BYTES, Output, Reply, Request},
};

fn print(output: Output) -> ExitCode {
    if !output.stdout.is_empty() {
        let result = std::io::stdout().lock().write_all(output.stdout.as_bytes());
        if let Err(error) = result {
            if error.kind() == std::io::ErrorKind::BrokenPipe {
                return ExitCode::SUCCESS;
            }
            let _ = writeln!(std::io::stderr(), "Could not write results: {error}");
            return ExitCode::FAILURE;
        }
    }
    if !output.stderr.is_empty() {
        let _ = writeln!(std::io::stderr(), "{}", output.stderr.trim_end());
    }
    ExitCode::from(output.code)
}

fn main() -> ExitCode {
    let _trace = probe::startup("PERCH_STARTUP_TIMINGS", Instant::now(), SystemTime::now());
    let parse = probe::span("cli_args");
    let args = match Cli::try_parse() {
        Ok(args) => args,
        Err(error) => error.exit(),
    };
    drop(parse);
    match start(args) {
        Ok(out) => print(out),
        Err(error) => print(engine::error_output(error)),
    }
}

fn start(mut args: Cli) -> anyhow::Result<Output> {
    let cmd = args.command.take().unwrap_or(Command::Tui);
    if let Command::Completions { shell } = cmd {
        let mut bytes = Vec::new();
        clap_complete::generate(shell, &mut Cli::command(), "perch", &mut bytes);
        return Ok(output::raw(String::from_utf8(bytes)?));
    }
    if args.read_only && cmd.changes_profile() {
        return Ok(Output::failure(
            2,
            "That operation is not available in read-only mode.",
        ));
    }
    let paths_trace = probe::span("profile_paths");
    let paths = Paths::resolve(&Options {
        profile: args.profile,
        config_dir: args.config_dir,
        data_dir: args.data_dir,
        portable: args.portable,
    })
    .map_err(engine::ConfigIssue::from_error)?;
    drop(paths_trace);
    let tui = matches!(cmd, Command::Tui);
    let non_interactive =
        args.non_interactive || !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal();
    if tui && non_interactive {
        return Ok(Output::failure(
            2,
            "The terminal reader requires an interactive terminal.",
        ));
    }
    let uses_database = !cmd.independent_of_database() && (!args.read_only || tui);
    let lock_trace = probe::span("profile_lock");
    let lock = if uses_database && (paths.data.exists() || !args.read_only) {
        if !args.read_only {
            std::fs::create_dir_all(&paths.data)?;
        }
        perch_platform::ProfileLock::try_acquire(&paths.data)?
    } else {
        None
    };
    let observes_owner = matches!(
        &cmd,
        Command::Doctor
            | Command::Config(
                ConfigCmd::Show {
                    effective: true,
                    ..
                } | ConfigCmd::Show { diff: true, .. }
            )
    ) || args.read_only && !tui && !cmd.independent_of_database();
    let existing_owner =
        observes_owner && !uses_database && perch_platform::ProfileLock::is_owned(&paths.data)?;
    drop(lock_trace);
    if existing_owner || uses_database && lock.is_none() && paths.data.exists() {
        if tui {
            return Ok(Output::failure(
                8,
                "A reader or another operation already owns this profile.",
            ));
        }
        if cmd.requires_exclusive() {
            return Ok(Output::failure(
                8,
                "Close the terminal reader before this exclusive operation.",
            ));
        }
        let params = read_args_for_server();
        let request = Request::command(engine::now() as u64, params);
        let response = perch_platform::ipc::request(&paths.data, &serde_json::to_string(&request)?);
        let Ok(response) = response else {
            return Ok(Output::failure(
                8,
                "The profile is in use and its reader could not accept the request. No direct database write was made.",
            ));
        };
        let Ok(reply) = serde_json::from_str::<Reply>(&response) else {
            return Ok(Output::failure(
                8,
                "The reader returned an invalid or incompatible protocol reply.",
            ));
        };
        if !reply.matches(&request) {
            return Ok(Output::failure(
                8,
                "The reader is using an incompatible protocol.",
            ));
        }
        return Ok(reply.result);
    }

    let engine = Arc::new(Engine::new(paths, args.read_only)?);
    if !tui {
        return engine.execute(cmd, args.format, non_interactive, args.read_only);
    }

    let startup_services = probe::span("startup_services");
    let _log_guard = if args.read_only {
        None
    } else {
        engine.init_file_logging()
    };
    if !engine.in_recovery()
        && !args.read_only
        && let Err(error) = engine.ensure_database()
    {
        engine.enter_database_recovery(&error);
    }
    let ipc_engine = engine.clone();
    let server = if engine.paths.data.exists() {
        Some(perch_platform::ipc::serve(
            &engine.paths.data,
            move |msg| ipc_reply(&ipc_engine, msg),
        )?)
    } else {
        None
    };
    let update_engine = engine.clone();
    let scheduler = (!args.read_only)
        .then(|| {
            std::thread::Builder::new()
                .name("perch-scheduler".into())
                .spawn(move || {
                    while !update_engine.stopping() {
                        if let Err(error) = update_engine.scheduled_tick() {
                            tracing::warn!(
                                kind = engine::error_code(&error),
                                "Scheduled work failed"
                            );
                        }
                        for _ in 0..30 {
                            if update_engine.stopping() {
                                return;
                            }
                            std::thread::sleep(Duration::from_millis(250));
                        }
                    }
                })
        })
        .transpose()?;

    drop(startup_services);
    probe::mark("tui_handoff");
    let result = ui::run(engine.clone());
    if let Some(listener) = &server {
        listener.stop_accepting();
    }
    engine.stop();
    engine.jobs.cancel_all();
    if let Some(handle) = scheduler {
        let _ = handle.join();
    }
    drop(server);
    engine.jobs.drain();
    drop(lock);
    result?;
    Ok(Output::default())
}

fn read_args_for_server() -> Vec<String> {
    let flags = ["--config-dir", "--data-dir", "--profile"];
    let mut passed = Vec::new();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--" {
            passed.push(arg);
            passed.extend(args);
            break;
        }
        if flags.contains(&arg.as_str()) {
            let _ = args.next();
            continue;
        }
        if arg == "--portable"
            || flags.iter().any(|flag| {
                arg.strip_prefix(flag)
                    .is_some_and(|tail| tail.starts_with('='))
            })
        {
            continue;
        }
        passed.push(arg);
    }
    passed
}

fn ipc_reply(engine: &Arc<Engine>, message: String) -> String {
    let request = if message.len() <= MAX_REQUEST_BYTES {
        serde_json::from_str::<Request>(&message).ok()
    } else {
        None
    };
    let mut private_epoch = None;
    let (id, result) = if let Some(request) = request.filter(Request::supported) {
        let result =
            match Cli::try_parse_from(std::iter::once("perch".into()).chain(request.params)) {
                Ok(cli) => match cli.command {
                    Some(Command::Update(args))
                        if args.background
                            && !cli.read_only
                            && cli.profile.is_none()
                            && cli.data_dir.is_none()
                            && cli.config_dir.is_none()
                            && !cli.portable =>
                    {
                        engine
                            .jobs
                            .submit_refresh(engine.clone(), args, cli.format)
                            .unwrap_or_else(engine::error_output)
                    }
                    Some(Command::Job(JobCmd::Start { mut command }))
                        if !cli.read_only
                            && cli.profile.is_none()
                            && cli.data_dir.is_none()
                            && cli.config_dir.is_none()
                            && !cli.portable =>
                    {
                        command.resolve_external_paths(&request.cwd);
                        engine
                            .jobs
                            .submit_long(engine.clone(), command, cli.format)
                            .unwrap_or_else(engine::error_output)
                    }
                    Some(mut command)
                        if !matches!(command, Command::Tui)
                            && !command.requires_exclusive()
                            && cli.profile.is_none()
                            && cli.data_dir.is_none()
                            && cli.config_dir.is_none()
                            && !cli.portable =>
                    {
                        command.resolve_external_paths(&request.cwd);
                        if reply_can_include_profile_data(&command) {
                            private_epoch = Some(engine.privacy_epoch());
                        }
                        engine
                            .execute_ipc(command, cli.format, cli.read_only)
                            .unwrap_or_else(engine::error_output)
                    }
                    _ => Output::failure(
                        8,
                        "This command cannot be executed inside a running reader.",
                    ),
                },
                Err(error) => Output::failure(2, error),
            };
        (request.id, result)
    } else {
        (
            0,
            Output::failure(8, "Invalid or incompatible IPC request."),
        )
    };
    encode_ipc_reply(engine, id, result, private_epoch)
}

fn reply_can_include_profile_data(command: &Command) -> bool {
    use cli::{ArticleCmd, FeedCmd, FolderCmd, RuleCmd};
    matches!(
        command,
        Command::Search(_)
            | Command::Unread
            | Command::Feed(
                FeedCmd::List { .. }
                    | FeedCmd::Show { .. }
                    | FeedCmd::Folder {
                        command: FolderCmd::List
                    }
            )
            | Command::Article(ArticleCmd::Show { .. } | ArticleCmd::List(_))
            | Command::Export { path: None }
            | Command::Rule(RuleCmd::Test { .. })
            | Command::Job(JobCmd::Result { .. })
    )
}

fn encode_ipc_reply(
    engine: &Engine,
    id: u64,
    result: Output,
    private_epoch: Option<u64>,
) -> String {
    let sensitive = !result.stdout.is_empty();
    let encode =
        |output| serde_json::to_string(&Reply::new(id, output)).unwrap_or_else(|_| "{}".into());
    let encoded = encode(result);
    if let Some(epoch) = private_epoch.filter(|_| sensitive) {
        // Format/serialize outside the policy lock. The encoded bytes are not
        // released to the IPC server until this last policy boundary.
        match engine.with_privacy_permission(epoch, |_| Ok(encoded)) {
            Ok(reply) => reply,
            Err(error) => encode(engine::error_output(error)),
        }
    } else {
        encoded
    }
}

#[cfg(test)]
mod privacy_reply_tests {
    use super::*;

    #[test]
    fn ipc_never_releases_an_encoded_result_from_a_different_privacy_epoch() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths::resolve(&Options {
            config_dir: Some(temp.path().join("config")),
            data_dir: Some(temp.path().join("data")),
            ..Options::default()
        })
        .unwrap();
        let engine = Engine::new(paths, false).unwrap();
        let sentinel = "DUMMY_BODY_FROM_PRIOR_EPOCH";
        let expired = encode_ipc_reply(
            &engine,
            212,
            output::raw(sentinel.into()),
            Some(engine.privacy_epoch() + 1),
        );
        assert!(!expired.contains(sentinel));
        let expired: Reply = serde_json::from_str(&expired).unwrap();
        assert_eq!(expired.id, 212);
        assert_eq!(expired.result.code, 3);
        let current = encode_ipc_reply(
            &engine,
            213,
            output::raw(sentinel.into()),
            Some(engine.privacy_epoch()),
        );
        assert!(current.contains(sentinel));
    }
}
