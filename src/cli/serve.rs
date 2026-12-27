//! `kru serve`: kru in a browser (see [`crate::web`]).

use std::net::IpAddr;

use anyhow::{Context, Result};
use clap::Args;
use kru::Store;

use crate::web::{self, Password};

#[derive(Args)]
pub struct ServeArgs {
    /// Port to listen on
    #[arg(short, long, default_value_t = 5780)]
    port: u16,

    /// Address to listen on, instead of this computer and its Tailscale
    /// addresses (can be repeated)
    #[arg(long, value_name = "IP")]
    host: Vec<IpAddr>,

    /// Choose a new sign-in password before starting
    #[arg(long)]
    set_password: bool,
}

/// Serves the store until interrupted, asking for a sign-in password first
/// if there is none yet.
pub fn run(args: ServeArgs, store: &Store) -> Result<()> {
    let password = match Password::load()? {
        Some(password) if !args.set_password => password,
        _ => {
            println!("Choose the password for signing in from a browser.");
            let password = super::password::new()
                .context("run `kru serve` once on a terminal to choose a password")?;
            Password::save(&password)?
        }
    };
    web::run(store.dir(), password, args.port, &args.host)
}
