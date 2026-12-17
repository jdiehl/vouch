use clap::{Args, Parser, Subcommand};
use std::path::PathBuf;

#[derive(Parser, Debug)]
#[command(name = "vouch", version, about = "Check runner and merge gate")]
pub struct Cli {
    /// Machine-readable output.
    #[arg(long, global = true)]
    pub json: bool,
    /// Number of checks to run in parallel.
    #[arg(long, global = true, value_name = "N")]
    pub jobs: Option<usize>,
    /// Stop at the first failing check.
    #[arg(long, global = true, overrides_with = "no_fail_fast")]
    pub fail_fast: bool,
    /// Keep running after a failing check.
    #[arg(long, global = true, overrides_with = "fail_fast")]
    pub no_fail_fast: bool,
    /// Use this config file instead of vouch.toml.
    #[arg(long, global = true, value_name = "FILE")]
    pub config: Option<PathBuf>,
    /// Print less.
    #[arg(long, global = true)]
    pub quiet: bool,
    /// Any directory of the repository; must be the last argument.
    #[arg(long, global = true, value_name = "PATH")]
    pub dir: Option<PathBuf>,
    /// Run options, usable without the `run` subcommand.
    #[command(flatten)]
    pub run: RunArgs,
    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Run the checks that have no pass for their current fingerprint.
    Run(RunArgs),
    /// Show what a run would run and why.
    Plan(PlanArgs),
    /// Show which checks a file selects.
    Which {
        #[arg(required = true)]
        paths: Vec<PathBuf>,
    },
    /// Run the per-file fast checks.
    File {
        #[arg(required = true)]
        paths: Vec<PathBuf>,
    },
    /// Whether a commit passed.
    Status {
        #[arg(name = "ref")]
        git_ref: Option<String>,
        /// Judge every commit of `<base>..<ref>` (the audit).
        #[arg(long, value_name = "BASE")]
        since: Option<String>,
        /// Take the protected checks from this commit's vouch.toml, not from
        /// the protected branch.
        #[arg(long, value_name = "REF", conflicts_with = "since")]
        against: Option<String>,
    },
    /// List the checks.
    List,
    /// Show a check's fingerprint inputs.
    Explain { check: String },
    /// Re-print the excerpt of a run.
    Log {
        check: Option<String>,
        #[arg(long)]
        run: Option<String>,
    },
    /// Show the last run's summary.
    Last,
    /// Configuration commands.
    Config {
        #[command(subcommand)]
        action: ConfigCommand,
    },
    /// Write a starter vouch.toml.
    Init,
    /// Manage the gate hooks.
    Hooks {
        #[command(subcommand)]
        action: HooksCommand,
    },
    /// Internal: what the installed git hooks run.
    #[command(hide = true)]
    Hook {
        name: String,
        #[arg(allow_hyphen_values = true, trailing_var_arg = true)]
        args: Vec<String>,
    },
    /// Check the setup.
    Doctor,
    /// Read the event log.
    Events {
        /// Only events since this RFC 3339 time or duration (2h, 3d, 30m).
        #[arg(long, value_name = "TIME")]
        since: Option<String>,
    },
    /// Drop old logs and records.
    Prune,
}

#[derive(Args, Debug, Default)]
pub struct RunArgs {
    /// Run exactly these checks.
    #[arg(long, value_delimiter = ',', value_name = "CHECK", conflicts_with_all = ["all", "files"])]
    pub only: Vec<String>,
    /// Run every check including manual ones.
    #[arg(long, conflicts_with = "files")]
    pub all: bool,
    /// Limit the run to checks whose inputs match these paths.
    #[arg(long, num_args = 1.., value_name = "PATH")]
    pub files: Vec<PathBuf>,
    /// Take the protected checks from this commit's vouch.toml, not from the
    /// protected branch.
    #[arg(long, value_name = "REF")]
    pub against: Option<String>,
    /// Run on a snapshot of the index in an export and record the pass for
    /// the index.
    #[arg(long)]
    pub staged: bool,
}

impl RunArgs {
    pub fn is_empty(&self) -> bool {
        self.only.is_empty()
            && !self.all
            && self.files.is_empty()
            && self.against.is_none()
            && !self.staged
    }
}

#[derive(Args, Debug)]
pub struct PlanArgs {
    /// Take the protected checks from this commit's vouch.toml, not from the
    /// protected branch.
    #[arg(long, value_name = "REF")]
    pub against: Option<String>,
    /// Plan what the branch's changes select.
    #[arg(long)]
    pub branch: bool,
    /// Base ref for --branch.
    #[arg(long, requires = "branch")]
    pub base: Option<String>,
}

#[derive(Subcommand, Debug)]
pub enum ConfigCommand {
    /// Validate vouch.toml without running.
    Check,
}

#[derive(Subcommand, Debug)]
pub enum HooksCommand {
    Install,
    Status,
    Uninstall,
}

impl Command {
    /// `init` and `doctor` work without a vouch.toml, and so does the audit,
    /// which reads the configs of the commits.
    pub fn needs_config(&self) -> bool {
        !matches!(
            self,
            Command::Init
                | Command::Doctor
                | Command::Hook { .. }
                | Command::Status { since: Some(_), .. }
                | Command::Hooks {
                    action: HooksCommand::Uninstall
                }
        )
    }

    /// The ref `--against` names, for the commands that take it.
    pub fn against(&self) -> Option<&str> {
        match self {
            Command::Run(a) => a.against.as_deref(),
            Command::Plan(a) => a.against.as_deref(),
            Command::Status { against, .. } => against.as_deref(),
            _ => None,
        }
    }

    /// Whether this is `run --staged`.
    pub fn staged(&self) -> bool {
        matches!(self, Command::Run(a) if a.staged)
    }

    pub fn name(&self) -> &'static str {
        match self {
            Command::Run(_) => "run",
            Command::Plan(_) => "plan",
            Command::Which { .. } => "which",
            Command::File { .. } => "file",
            Command::Status { .. } => "status",
            Command::List => "list",
            Command::Explain { .. } => "explain",
            Command::Log { .. } => "log",
            Command::Last => "last",
            Command::Config { .. } => "config",
            Command::Init => "init",
            Command::Hooks { .. } => "hooks",
            Command::Hook { .. } => "hook",
            Command::Doctor => "doctor",
            Command::Events { .. } => "events",
            Command::Prune => "prune",
        }
    }
}
