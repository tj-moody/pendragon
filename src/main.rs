mod agy;
mod codex;
mod core;
mod delegate;
mod harness;
mod manager;
mod pi;
mod project;
mod pty;
mod store;
mod ui;
mod worker;
use anyhow::{Context, Result, bail, ensure};
use std::{
    env,
    io::{self, IsTerminal},
    path::PathBuf,
};
fn main() -> Result<()> {
    let mut args = env::args_os().skip(1);
    let path = match args.next().as_deref().and_then(|v| v.to_str()) {
        None => env::current_dir()?,
        Some("--project") => PathBuf::from(args.next().context("--project requires a directory")?),
        Some("--codex-hook") => return codex::hook(),
        Some("--agy-hook") => return agy::hook(),
        Some("--delegate") => return delegate::run(),
        Some("--delete-subagent") => return delegate::delete(),
        Some("--help" | "-h") => {
            println!("agent [--project DIRECTORY]");
            return Ok(());
        }
        _ => bail!("usage: agent [--project DIRECTORY]"),
    };
    ensure!(args.next().is_none(), "unexpected extra argument");
    ensure!(
        io::stdin().is_terminal() && io::stdout().is_terminal(),
        "interactive tty required"
    );
    let root = project::resolve(&path)?;
    let (state, id) = store::register(&root)?;
    let store = store::Store::new(state, id.clone())?;
    pi::install_extension(&store.state)?;
    codex::install_skills()?;
    agy::install_customizations()?;
    let (requests, updates) = worker::start(store);
    ui::run(id, root, requests, updates)
}
