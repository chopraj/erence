use clap::Parser;
use config::cli::{Cli, Commands};
use config::ViewerConfig;
use std::process;

mod command;
mod commit_reference;
mod config;
mod vcs;

fn main() {
    if let Err(e) = run() {
        command::diff::rex::failed();
        eprintln!("\x1b[91m\rerror:\x1b[0m {e}");
        process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let cli = Cli::parse();
    let config = ViewerConfig::load(cli.config.as_deref())?;
    let backend = vcs::get_backend(&std::env::current_dir()?, cli.vcs.map(Into::into))?;

    let Commands::Diff(mut options) = cli.command;
    options.theme = options.theme.or(config.theme);
    options.wrap |= config.wrap.unwrap_or(false);
    command::diff::run_diff_ui(options, backend.as_ref())?;
    Ok(())
}
