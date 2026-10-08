pub mod repos;

use anyhow::Result;
use clap::Subcommand;

#[derive(Subcommand)]
pub enum Command {
    /// Find and inspect Git repositories.
    Repos(repos::Repos),
}

impl Command {
    pub fn run(self) -> Result<()> {
        match self {
            Self::Repos(repos) => repos.run(),
        }
    }
}
