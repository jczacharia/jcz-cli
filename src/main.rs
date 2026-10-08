mod commands;
mod git;

use std::process;

use clap::Parser;

use crate::commands::{Command, repos::search::SearchFailed};

#[derive(Parser)]
#[command(version, about = "Fast personal command-line utilities")]
struct Cli {
    #[command(subcommand)]
    command: Command,

    #[command(flatten)]
    color: clap_color_flag::Color,
}

fn main() {
    let cli = Cli::parse();
    cli.color.write_global();
    if let Err(error) = cli.command.run() {
        if error.downcast_ref::<SearchFailed>().is_none() {
            eprintln!("jcz: {error:#}");
        }
        process::exit(1);
    }
}
