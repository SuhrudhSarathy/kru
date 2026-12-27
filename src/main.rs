mod cli;
mod editor;
mod syncer;
mod theme;
mod tui;
mod web;

use anyhow::bail;
use kru::Store;
use kru::config::Config;

fn main() -> anyhow::Result<()> {
    // Answers the shell's completion requests (`COMPLETE=zsh kru …`) and exits.
    clap_complete::CompleteEnv::with_factory(cli::command).complete();

    let (cli, fields) = cli::parse();
    if cli.json && cli.command.is_none() {
        bail!("--json needs a command, e.g. `kru task list --json`");
    }
    let open = || -> anyhow::Result<Store> {
        let mut store = Store::open_default()?;
        if cli.unlock {
            if store.locked_count() == 0 {
                bail!("there are no locked private buckets");
            }
            store.unlock(&cli::password::ask()?)?;
        }
        Ok(store)
    };
    match cli.command {
        // Settings don't need the store, which may be what's misconfigured.
        Some(cli::Command::Config { command }) => cli::config::run(command, cli.json),
        Some(cli::Command::Serve(_)) if cli.json || cli.unlock => {
            bail!("`kru serve` takes neither --json nor --unlock; unlock from the browser")
        }
        Some(command) => {
            let mut store = open()?;
            let changes_data = command.changes_data();
            cli::run(command, &mut store, &fields, cli.json)?;
            if changes_data && Config::load()?.autosync() && kru::sync::is_set_up(store.dir()) {
                cli::sync::spawn_background(store.dir())?;
            }
            Ok(())
        }
        None => tui::run(open()?),
    }
}
