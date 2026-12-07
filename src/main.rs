mod cli;
mod repo;

use clap::Parser;
use cli::{Cli, Command};
use std::process::ExitCode;

const EXIT_USAGE: u8 = 2;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    if let Err(msg) = repo::check_dir_last(&args) {
        eprintln!("vouch: {msg}");
        return ExitCode::from(EXIT_USAGE);
    }
    let cli = match Cli::try_parse_from(&args) {
        Ok(cli) => cli,
        Err(e) => {
            // Prints help/version to stdout (exit 0) and usage errors to stderr (exit 2).
            let code = e.exit_code();
            let _ = e.print();
            return ExitCode::from(code as u8);
        }
    };
    let start = cli.dir.clone().unwrap_or_else(|| ".".into());
    let root = match repo::resolve(&start, cli.config.as_deref()) {
        Ok(root) => root,
        Err(msg) => {
            eprintln!("vouch: {msg}");
            return ExitCode::from(EXIT_USAGE);
        }
    };
    match cli.command.unwrap_or(Command::Run(Default::default())) {
        Command::Run(_) => {
            if !cli.quiet {
                println!("vouch: no checks configured");
            }
            let _ = root;
            ExitCode::SUCCESS
        }
        other => {
            eprintln!("vouch: {}: not implemented yet", other.name());
            ExitCode::from(EXIT_USAGE)
        }
    }
}
