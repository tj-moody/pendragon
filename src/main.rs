mod core;
mod manager;
mod pi;
mod project;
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
    let manager = manager::Manager::new(root.clone(), store::Store::new(state, id)?);
    let (requests, updates) = worker::start(manager);
    ui::run(&root, requests, updates)
}
