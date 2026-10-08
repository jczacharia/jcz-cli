//! Shared Git plumbing: repository discovery and ref inspection.

use std::{
    collections::HashMap,
    ffi::OsStr,
    path::{Path, PathBuf},
    process::Command,
    sync::Mutex,
};

use anyhow::{Result, bail};
use ignore::{WalkBuilder, WalkState};

pub fn discover_repos(root: &Path, jobs: usize) -> Result<Vec<PathBuf>> {
    Ok(discover_repos_with_errors(root, jobs)?.0)
}

pub fn discover_repos_with_errors(
    root: &Path,
    jobs: usize,
) -> Result<(Vec<PathBuf>, Vec<anyhow::Error>)> {
    if !root.is_dir() {
        bail!("{} is not a readable directory", root.display());
    }

    let repos = Mutex::new(Vec::new());
    let errors = Mutex::new(Vec::new());
    let mut builder = WalkBuilder::new(root);
    builder
        .threads(jobs)
        .hidden(false)
        .ignore(false)
        .git_ignore(false)
        .git_global(false)
        .git_exclude(false)
        .parents(false);
    builder.build_parallel().run(|| {
        Box::new(|entry| {
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    if let Ok(mut errors) = errors.lock() {
                        errors.push(anyhow::anyhow!(error));
                    }
                    return WalkState::Continue;
                }
            };
            if entry.file_name() == OsStr::new(".git") {
                if let Some(repo) = entry.path().parent()
                    && let Ok(mut repos) = repos.lock()
                {
                    repos.push(repo.to_path_buf());
                }
                return WalkState::Skip;
            }
            WalkState::Continue
        })
    });

    let mut repos = repos
        .into_inner()
        .map_err(|_| anyhow::anyhow!("repository discovery failed"))?;
    repos.sort_unstable();
    repos.dedup();
    let errors = errors
        .into_inner()
        .map_err(|_| anyhow::anyhow!("repository discovery diagnostics failed"))?;
    Ok((repos, errors))
}

/// Deduplicated (commit, branch) pairs across local and remote refs,
/// preferring local names.
pub fn unique_branches(repo: &Path) -> Result<Vec<(String, String)>> {
    let refs = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args([
            "for-each-ref",
            "--format=%(objectname)%09%(refname)",
            "refs/heads",
            "refs/remotes",
        ])
        .output()?;
    if !refs.status.success() {
        bail!(
            "Git rejected {}: {}",
            repo.display(),
            String::from_utf8_lossy(&refs.stderr).trim()
        );
    }

    let mut commits = HashMap::<String, (bool, String)>::new();
    for line in String::from_utf8(refs.stdout)?.lines() {
        let Some((commit, reference)) = line.split_once('\t') else {
            continue;
        };
        if reference.starts_with("refs/remotes/") && reference.ends_with("/HEAD") {
            continue;
        }
        let (local, name) = reference.strip_prefix("refs/heads/").map_or_else(
            || {
                (
                    false,
                    reference.trim_start_matches("refs/remotes/").to_owned(),
                )
            },
            |name| (true, name.to_owned()),
        );
        commits
            .entry(commit.to_owned())
            .and_modify(|current| {
                if (local && !current.0) || (local == current.0 && name < current.1) {
                    *current = (local, name.clone());
                }
            })
            .or_insert((local, name));
    }
    let mut branches = commits
        .into_iter()
        .map(|(commit, (_, name))| (commit, name))
        .collect::<Vec<_>>();
    branches.sort_unstable_by(|left, right| left.1.cmp(&right.1));
    Ok(branches)
}

#[cfg(unix)]
pub fn path_from_git(path: &[u8]) -> PathBuf {
    use std::os::unix::ffi::OsStringExt;
    std::ffi::OsString::from_vec(path.to_vec()).into()
}

#[cfg(not(unix))]
pub fn path_from_git(path: &[u8]) -> PathBuf {
    String::from_utf8_lossy(path).into_owned().into()
}
