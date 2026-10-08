pub mod search;
pub mod sort;

use std::num::NonZeroUsize;

use anyhow::Result;
use clap::{Args, Subcommand};

#[derive(Args)]
pub struct Repos {
    #[command(subcommand)]
    command: ReposCommand,
}

#[derive(Subcommand)]
enum ReposCommand {
    /// Sort repositories by size or recency.
    Sort(sort::SortArgs),
    /// Search every repository with ripgrep.
    Search(search::SearchArgs),
}

impl Repos {
    pub fn run(self) -> Result<()> {
        match self.command {
            ReposCommand::Sort(args) => sort::run(args),
            ReposCommand::Search(args) => search::run(args),
        }
    }
}

/// Worker count: explicit `--jobs` or available parallelism.
pub fn jobs(requested: Option<NonZeroUsize>) -> usize {
    requested.map_or_else(
        || std::thread::available_parallelism().map_or(1, NonZeroUsize::get),
        NonZeroUsize::get,
    )
}

/// Whether stdout gets decorated (table/grid, 256-color) output. Follows the
/// global `--color` choice written by clap-color-flag; `auto` means a tty
/// without NO_COLOR set. Piped output always keeps the plain contract.
pub fn decorated() -> bool {
    use std::io::IsTerminal;
    match colorchoice::ColorChoice::global() {
        colorchoice::ColorChoice::Always | colorchoice::ColorChoice::AlwaysAnsi => true,
        colorchoice::ColorChoice::Never => false,
        colorchoice::ColorChoice::Auto => {
            std::env::var_os("NO_COLOR").is_none_or(|value| value.is_empty())
                && std::io::stdout().is_terminal()
        }
    }
}
