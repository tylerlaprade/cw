mod archive;
mod cli;
mod config;
mod discard;
mod edits;
mod git;
mod index;
mod land;
mod procs;
mod removal;
mod saved;
mod slug;
mod status;
mod sync_rebase;
mod warm;
mod workspace;

use clap::Parser;
use std::process::ExitCode;

fn main() -> ExitCode {
    match cli::run(cli::Cli::parse()) {
        Ok(outcome) => outcome.exit_code(),
        Err(error) => {
            eprintln!("cw: {error:#}");
            ExitCode::from(2)
        }
    }
}
