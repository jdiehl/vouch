mod audit;
mod cli;
mod doctor;
// Most of the config API is used by later commands.
#[allow(dead_code)]
mod config;
#[allow(dead_code)]
mod events;
mod excerpt;
mod export;
mod file;
#[allow(dead_code)]
mod fingerprint;
mod gate;
mod hint;
mod hooks;
mod init;
#[allow(dead_code)]
mod process;
mod prune;
#[allow(dead_code)]
mod record;
mod refname;
mod repo;
mod run;
#[allow(dead_code)]
mod scheduler;
mod status;

use clap::error::ErrorKind;
use clap::{CommandFactory, Parser};
use cli::{Cli, Command, ConfigCommand, HooksCommand};
use std::ffi::OsString;
use std::process::ExitCode;

const EXIT_USAGE: u8 = 2;

/// The exit code of a query, or its error through `fail`.
fn done(r: Result<ExitCode, String>, fail: &dyn Fn(&str) -> ExitCode) -> ExitCode {
    r.unwrap_or_else(|msg| fail(&msg))
}

/// Print `vouch: <msg>` on stderr, the generic error object on stdout when
/// `json`, and exit 2.
fn usage_error(json: bool, command: &str, msg: &str) -> ExitCode {
    eprintln!("vouch: {msg}");
    if json {
        let obj = serde_json::json!({
            "version": 1,
            "command": command,
            "error": {"exit": EXIT_USAGE, "message": msg},
        });
        println!("{obj}");
    }
    ExitCode::from(EXIT_USAGE)
}

/// `--json` anywhere before a bare `--`.
fn wants_json(args: &[OsString]) -> bool {
    args.iter()
        .skip(1)
        .take_while(|a| *a != "--")
        .any(|a| a == "--json")
}

/// The first argument that names a subcommand, else `"vouch"`.
fn guess_command(args: &[OsString]) -> String {
    let cmd = Cli::command();
    for a in args.iter().skip(1).take_while(|a| *a != "--") {
        if let Some(s) = a.to_str() {
            if cmd.get_subcommands().any(|c| c.get_name() == s) {
                return s.to_string();
            }
        }
    }
    "vouch".to_string()
}

fn main() -> ExitCode {
    let args: Vec<OsString> = std::env::args_os().collect();
    let want_json = wants_json(&args);
    let guess = guess_command(&args);
    if let Err(msg) = repo::check_dir_last(&args) {
        return usage_error(want_json, &guess, &msg);
    }
    let cli = match Cli::try_parse_from(&args) {
        Ok(cli) => cli,
        Err(e) => {
            // Help/version go to stdout (exit 0), usage errors to stderr (exit 2).
            let code = e.exit_code();
            if code != 0 && want_json {
                let text = e.to_string();
                let first = text.lines().next().unwrap_or("");
                let msg = first.strip_prefix("error: ").unwrap_or(first);
                return usage_error(true, &guess, msg);
            }
            let _ = e.print();
            return ExitCode::from(code as u8);
        }
    };
    let command = match cli.command {
        Some(c) => {
            if !cli.run.is_empty() {
                if cli.json {
                    return usage_error(
                        true,
                        c.name(),
                        "--only, --all, --files and --against cannot be placed before a subcommand",
                    );
                }
                let _ = Cli::command()
                    .error(
                        ErrorKind::ArgumentConflict,
                        "--only, --all, --files and --against cannot be placed before a subcommand",
                    )
                    .print();
                return ExitCode::from(EXIT_USAGE);
            }
            c
        }
        None => Command::Run(cli.run),
    };
    if let Command::Hook { name, args } = &command {
        return gate::run_hook(name, args);
    }
    let name = command.name();
    let fail = |msg: &str| usage_error(cli.json, name, msg);
    if cli.config.is_some() && matches!(command, Command::Status { since: Some(_), .. }) {
        return fail("--config cannot be combined with --since: the audit reads the vouch.toml of each commit");
    }
    if cli.config.is_some() && command.staged() {
        return fail(
            "--config cannot be combined with --staged: the staged vouch.toml is the local config",
        );
    }
    // With `--against` the work tree needs no vouch.toml of its own: the
    // commit that is judged may be the one that removed it. With `--staged`
    // the local config is the staged one.
    let optional_config = (command.against().is_some() || command.staged()) && cli.config.is_none();
    let mut repo = match repo::resolve(
        cli.dir.as_deref(),
        cli.config.as_deref(),
        command.needs_config() && !optional_config,
    ) {
        Ok(r) => r,
        Err(msg) => return fail(&msg),
    };
    if optional_config {
        let file = repo.root.join("vouch.toml");
        repo.config = file.is_file().then_some(file);
    }
    match command {
        Command::Run(mut args) => {
            if !args.files.is_empty() {
                let rel = repo::relative_paths(&repo.root, cli.dir.as_deref(), &args.files)
                    .and_then(|r| repo::expand_dirs(&repo.root, r));
                match rel {
                    Ok(rel) => args.files = rel.into_iter().map(Into::into).collect(),
                    Err(msg) => return fail(&msg),
                }
            }
            let opts = run::Options {
                jobs: cli.jobs,
                fail_fast: if cli.fail_fast {
                    Some(true)
                } else if cli.no_fail_fast {
                    Some(false)
                } else {
                    None
                },
                quiet: cli.quiet,
                json: cli.json,
            };
            match run::run(&repo, &args, &opts) {
                Ok(code) => code,
                Err(msg) => fail(&msg),
            }
        }
        Command::Plan(args) => match run::plan(&repo, &args, cli.json) {
            Ok(code) => code,
            Err(msg) => fail(&msg),
        },
        Command::Config {
            action: ConfigCommand::Check,
        } => {
            let cfg = match config::load_for(&repo) {
                Ok(c) => c,
                Err(msg) => {
                    // Problems found in the config: exit 1, not a usage error.
                    eprintln!("vouch: {msg}");
                    if cli.json {
                        println!(
                            "{}",
                            serde_json::json!({
                                "version": 1,
                                "command": name,
                                "ok": false,
                                "message": msg,
                            })
                        );
                    }
                    return ExitCode::from(1);
                }
            };
            match config::list_files(&repo.root) {
                Ok(files) => {
                    for w in cfg.input_warnings(&files) {
                        eprintln!("{w}");
                    }
                }
                Err(msg) => return fail(&msg),
            }
            let message = format!("config ok ({} checks)", cfg.check.len());
            if cli.json {
                let obj = serde_json::json!({
                    "version": 1,
                    "command": name,
                    "ok": true,
                    "message": message,
                });
                println!("{obj}");
            } else {
                println!("vouch: {message}");
            }
            ExitCode::SUCCESS
        }
        Command::Events { since } => {
            let text = record::Record::open(&repo.root)
                .and_then(|rec| events::render(&rec, since.as_deref(), cli.json));
            match text {
                Ok(text) => {
                    print!("{text}");
                    ExitCode::SUCCESS
                }
                Err(msg) => fail(&msg),
            }
        }
        Command::Status {
            git_ref,
            since,
            against,
        } => {
            match status::status(
                &repo,
                git_ref.as_deref(),
                since.as_deref(),
                against.as_deref(),
                cli.json,
            ) {
                Ok(code) => code,
                Err(msg) => fail(&msg),
            }
        }
        Command::Which { paths } => {
            let rel = match repo::relative_paths(&repo.root, cli.dir.as_deref(), &paths)
                .and_then(|r| repo::expand_dirs(&repo.root, r))
            {
                Ok(r) => r,
                Err(msg) => return fail(&msg),
            };
            done(run::which(&repo, &rel, cli.json), &fail)
        }
        Command::List => done(run::list(&repo, cli.json), &fail),
        Command::Explain { check } => done(run::explain(&repo, &check, cli.json), &fail),
        Command::Log { check, run: id } => done(
            run::log(&repo, check.as_deref(), id.as_deref(), cli.json),
            &fail,
        ),
        Command::Last => done(run::last(&repo, cli.json), &fail),
        Command::File { paths } => {
            match file::file(&repo, cli.dir.as_deref(), &paths, cli.quiet, cli.json) {
                Ok(code) => code,
                Err(msg) => fail(&msg),
            }
        }
        Command::Init => match init::init(&repo, cli.json) {
            Ok(code) => code,
            Err(msg) => fail(&msg),
        },
        Command::Hooks {
            action: HooksCommand::Install,
        } => match hooks::install(&repo, cli.json) {
            Ok(code) => code,
            Err(msg) => fail(&msg),
        },
        Command::Hooks {
            action: HooksCommand::Status,
        } => done(hooks::status(&repo, cli.json), &fail),
        Command::Hooks {
            action: HooksCommand::Uninstall,
        } => done(hooks::uninstall(&repo, cli.json), &fail),
        Command::Doctor => done(doctor::doctor(&repo, cli.json), &fail),
        Command::Prune => done(prune::prune(&repo, cli.json), &fail),
        other => fail(&format!("{}: not implemented yet", other.name())),
    }
}
