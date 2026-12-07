mod cli;
mod repo;

use clap::error::ErrorKind;
use clap::{CommandFactory, Parser};
use cli::{Cli, Command};
use std::ffi::OsString;
use std::process::ExitCode;

const EXIT_USAGE: u8 = 2;

fn main() -> ExitCode {
    let args: Vec<OsString> = std::env::args_os().collect();
    if let Err(msg) = repo::check_dir_last(&args) {
        eprintln!("vouch: {msg}");
        return ExitCode::from(EXIT_USAGE);
    }
    let cli = match Cli::try_parse_from(&args) {
        Ok(cli) => cli,
        Err(e) => {
            // Help/version go to stdout (exit 0), usage errors to stderr (exit 2).
            let code = e.exit_code();
            let _ = e.print();
            return ExitCode::from(code as u8);
        }
    };
    let command = match cli.command {
        Some(c) => {
            if !cli.run.is_empty() {
                let _ = Cli::command()
                    .error(
                        ErrorKind::ArgumentConflict,
                        "--only, --all and --files cannot be combined with a subcommand",
                    )
                    .print();
                return ExitCode::from(EXIT_USAGE);
            }
            c
        }
        None => Command::Run(cli.run),
    };
    let repo = match repo::resolve(
        cli.dir.as_deref(),
        cli.config.as_deref(),
        command.needs_config(),
    ) {
        Ok(r) => r,
        Err(msg) => {
            eprintln!("vouch: {msg}");
            return ExitCode::from(EXIT_USAGE);
        }
    };
    match command {
        Command::Run(_) => {
            if !cli.quiet {
                println!("vouch: no checks configured");
            }
            let _ = repo.root;
            ExitCode::SUCCESS
        }
        other => {
            eprintln!("vouch: {}: not implemented yet", other.name());
            ExitCode::from(EXIT_USAGE)
        }
    }
}
