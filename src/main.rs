use clap::Parser;
use command::diff::rex_resume;
use config::cli::{Cli, Commands};
use config::ViewerConfig;
use std::process;

mod command;
mod commit_reference;
mod config;
mod vcs;

fn main() {
    rex_resume::init();
    if let Err(e) = run() {
        command::diff::rex::failed();
        eprintln!("\x1b[91m\rerror:\x1b[0m {e}");
        process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let cli = Cli::parse();
    let (options, vcs) = match cli.command {
        Commands::Diff(mut options) => {
            let config = ViewerConfig::load(cli.config.as_deref())?;
            options.theme = options.theme.or(config.theme);
            options.wrap |= config.wrap.unwrap_or(false);
            (options, cli.vcs.map(Into::into))
        }
        Commands::Resume { id } => {
            let (options, vcs) = rex_resume::load(&id)?;
            (options, Some(vcs))
        }
    };
    let backend = vcs::get_backend(&std::env::current_dir()?, vcs)?;
    command::diff::run_diff_ui(options, backend.as_ref())?;
    Ok(())
}
