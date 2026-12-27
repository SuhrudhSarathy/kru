//! Command-line interface. Parses arguments with clap and calls into
//! [`kru::Store`]; no task or bucket logic lives here.

mod bucket;
mod complete;
pub mod config;
mod fields;
mod json;
mod output;
pub mod password;
mod quick;
mod serve;
pub mod sync;
mod task;
mod undo;

use anyhow::Result;
use clap::{ArgMatches, CommandFactory, FromArgMatches, Parser, Subcommand};
use jiff::SignedDuration;
use kru::Store;

pub use fields::FieldInput;

#[derive(Parser)]
#[command(name = "kru", version, about = "Tasks, organised in buckets")]
#[command(after_help = "Run `kru` without a command to open the TUI.")]
pub struct Cli {
    /// Print JSON instead of text (for scripts)
    #[arg(long, global = true)]
    pub json: bool,

    /// Ask for the password of private buckets and show them for this command
    #[arg(long, global = true)]
    pub unlock: bool,

    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Subcommand)]
pub enum Command {
    /// Add a task from one line: `kru add "Pay rent fri high #home"`
    Add(quick::QuickArgs),

    /// Undo the last change to tasks or buckets; run it again to go further back
    Undo,

    /// Add, list, edit and remove tasks
    #[command(subcommand)]
    Task(task::TaskCommand),

    /// Add, list, rename and remove buckets
    #[command(subcommand)]
    Bucket(bucket::BucketCommand),

    /// Delete done tasks completed more than DAYS ago (runs automatically with 7 days)
    Prune {
        #[arg(long, default_value_t = 7)]
        days: u32,
    },

    /// Print where kru stores its data
    Path,

    /// Sync tasks with your other devices through a git remote
    Sync {
        #[command(subcommand)]
        command: Option<sync::SyncCommand>,
    },

    /// Show or change settings: the store directory, the editor, autosync
    Config {
        #[command(subcommand)]
        command: Option<config::ConfigCommand>,
    },

    /// Serve kru to a browser: use it from your phone or tablet, over Tailscale
    Serve(serve::ServeArgs),
}

impl Command {
    /// Whether the command can change tasks or buckets, so an autosync
    /// should follow it.
    pub fn changes_data(&self) -> bool {
        match self {
            Command::Task(command) => command.changes_data(),
            Command::Bucket(command) => command.changes_data(),
            Command::Add(_) | Command::Undo | Command::Prune { .. } => true,
            Command::Path | Command::Config { .. } | Command::Sync { .. } | Command::Serve(_) => {
                false
            }
        }
    }
}

/// The full command, including the task field flags that `Cli` doesn't
/// declare itself. Shell completion uses this too.
pub fn command() -> clap::Command {
    Cli::command().mut_subcommand("task", |task| {
        task.mut_subcommand("add", fields::add_flags)
            .mut_subcommand("mark", fields::add_flags)
    })
}

/// Parses the command line: the command, plus any task field flags
/// (`--priority high`, …) given to `task add` or `task mark`.
pub fn parse() -> (Cli, Vec<FieldInput>) {
    let matches = command().get_matches();
    let cli = Cli::from_arg_matches(&matches).unwrap_or_else(|err| err.exit());
    let inputs = matches
        .subcommand_matches("task")
        .and_then(ArgMatches::subcommand)
        .map(|(_, matches)| fields::given(matches))
        .unwrap_or_default();
    (cli, inputs)
}

/// Runs a parsed command against the store. `fields` are the task field
/// flags from [`parse`]; `as_json` prints JSON instead of text.
pub fn run(
    command: Command,
    store: &mut Store,
    fields: &[FieldInput],
    as_json: bool,
) -> Result<()> {
    match command {
        Command::Add(args) => quick::run(args, store, as_json),
        Command::Undo => undo::run(store, as_json),
        Command::Task(command) => task::run(command, store, fields, as_json),
        Command::Bucket(command) => bucket::run(command, store, as_json),
        Command::Config { command } => config::run(command, as_json),
        Command::Sync { command } => sync::run(command, store, as_json),
        Command::Serve(args) => serve::run(args, store),
        Command::Prune { days } => {
            let pruned = store.prune(SignedDuration::from_hours(i64::from(days) * 24));
            store.save()?;
            if as_json {
                json::print(serde_json::json!({ "pruned": pruned }));
            } else {
                println!("Pruned {pruned} done task(s) older than {days} day(s).");
            }
            Ok(())
        }
        Command::Path => {
            if as_json {
                json::print(serde_json::json!({ "path": store.dir() }));
            } else {
                println!("{}", store.dir().display());
            }
            Ok(())
        }
    }
}
