use std::{
    collections::{HashMap, HashSet},
    ffi::OsStr,
    io::{BufRead, BufReader, Read, Write},
    num::NonZeroUsize,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::UNIX_EPOCH,
};

use anyhow::{Context, Result, bail};
use chrono::{Local, TimeZone};
use clap::{ArgGroup, Args};
use rayon::{ThreadPoolBuilder, prelude::*};
use tokei::{Config, LanguageType, Languages};

use crate::git::{discover_repos, path_from_git, unique_branches};

#[derive(Args)]
#[command(group(ArgGroup::new("metric").args(["size", "recent_file", "recent_commit"]).multiple(false)))]
pub struct SortArgs {
    /// Directory to search.
    #[arg(default_value = ".")]
    root: PathBuf,

    /// Sort by source lines of code (default).
    #[arg(long)]
    size: bool,

    /// Sort by newest working-tree file.
    #[arg(long)]
    recent_file: bool,

    /// Sort by latest commit on HEAD.
    #[arg(long)]
    recent_commit: bool,

    /// Return the largest N branches per repository (default: 1).
    #[arg(short = 'b', long, num_args = 0..=1, default_missing_value = "1")]
    branches: Option<NonZeroUsize>,

    /// Maximum repositories processed concurrently.
    #[arg(short = 'j', long)]
    jobs: Option<NonZeroUsize>,
}

pub fn run(args: SortArgs) -> Result<()> {
    let jobs = super::jobs(args.jobs);
    let repos = discover_repos(&args.root, jobs)?;
    let pool = ThreadPoolBuilder::new().num_threads(jobs).build()?;

    if let Some(branches) = args.branches {
        if args.recent_file || args.recent_commit {
            bail!("--branches can only be used with --size");
        }
        let results = pool.install(|| {
            repos
                .par_iter()
                .map(|repo| {
                    branch_sizes(repo, branches.get()).map(|branches| {
                        branches
                            .into_iter()
                            .map(|(size, branch)| (size, repo, branch))
                            .collect::<Vec<_>>()
                    })
                })
                .collect::<Vec<_>>()
        });
        let (rows, failed) = successful(results);
        let mut rows = rows.into_iter().flatten().collect::<Vec<_>>();
        rows.sort_unstable_by(|left, right| {
            right
                .0
                .cmp(&left.0)
                .then_with(|| left.1.cmp(right.1))
                .then_with(|| left.2.cmp(&right.2))
        });
        if super::decorated() {
            let table = rows
                .iter()
                .map(|(size, repo, branch)| {
                    vec![size.to_string(), repo.display().to_string(), branch.clone()]
                })
                .collect::<Vec<_>>();
            print_table(&["SIZE", "REPOSITORY", "BRANCH"], &table);
        } else {
            for (size, repo, branch) in rows {
                println!("{size:10}  {}  {branch}", repo.display());
            }
        }
        if failed {
            bail!("one or more repositories failed");
        }
        return Ok(());
    }

    if args.recent_file || args.recent_commit {
        let results = pool.install(|| {
            repos
                .par_iter()
                .map(|repo| {
                    let timestamp = if args.recent_file {
                        recent_file(repo)
                    } else {
                        recent_commit(repo)
                    }?;
                    Ok((timestamp, repo))
                })
                .collect::<Vec<_>>()
        });
        let (mut rows, failed) = successful(results);
        rows.sort_unstable_by(|(left_time, left_path), (right_time, right_path)| {
            right_time
                .cmp(left_time)
                .then_with(|| left_path.cmp(right_path))
        });
        if super::decorated() {
            let metric = if args.recent_file {
                "MODIFIED"
            } else {
                "COMMITTED"
            };
            let table = rows
                .iter()
                .map(|(timestamp, repo)| vec![format_time(*timestamp), repo.display().to_string()])
                .collect::<Vec<_>>();
            print_table(&[metric, "REPOSITORY"], &table);
        } else {
            for (timestamp, repo) in rows {
                println!("{}  {}", format_time(timestamp), repo.display());
            }
        }
        if failed {
            bail!("one or more repositories failed");
        }
    } else {
        let results = pool.install(|| {
            repos
                .par_iter()
                .map(|repo| repo_size(repo).map(|size| (size, repo)))
                .collect::<Vec<_>>()
        });
        let (mut rows, failed) = successful(results);
        rows.sort_unstable_by(|(left_size, left_path), (right_size, right_path)| {
            right_size
                .cmp(left_size)
                .then_with(|| left_path.cmp(right_path))
        });
        if super::decorated() {
            let table = rows
                .iter()
                .map(|(size, repo)| vec![size.to_string(), repo.display().to_string()])
                .collect::<Vec<_>>();
            print_table(&["SIZE", "REPOSITORY"], &table);
        } else {
            for (size, repo) in rows {
                println!("{size:10}  {}", repo.display());
            }
        }
        if failed {
            bail!("one or more repositories failed");
        }
    }
    Ok(())
}

/// Rounded box-drawing table for interactive output: metric column
/// right-aligned in cyan, branch column in yellow, grey borders (xterm-256).
fn print_table(headers: &[&str], rows: &[Vec<String>]) {
    const GREY: &str = "\x1b[38;5;240m";
    const BOLD: &str = "\x1b[1m";
    const CYAN: &str = "\x1b[38;5;81m";
    const YELLOW: &str = "\x1b[38;5;179m";
    const RESET: &str = "\x1b[0m";

    let mut widths = headers
        .iter()
        .map(|header| header.len())
        .collect::<Vec<_>>();
    for row in rows {
        for (width, cell) in widths.iter_mut().zip(row) {
            // ponytail: char count, not display width; paths and sizes are ASCII
            *width = (*width).max(cell.chars().count());
        }
    }
    let rule = |left: &str, middle: &str, right: &str| {
        let segments = widths
            .iter()
            .map(|width| "─".repeat(width + 2))
            .collect::<Vec<_>>()
            .join(middle);
        println!("{GREY}{left}{segments}{right}{RESET}");
    };
    let bar = format!("{GREY}│{RESET}");

    rule("╭", "┬", "╮");
    let header = headers
        .iter()
        .zip(&widths)
        .map(|(header, width)| format!(" {BOLD}{header:<width$}{RESET} "))
        .collect::<Vec<_>>()
        .join(&bar);
    println!("{bar}{header}{bar}");
    rule("├", "┼", "┤");
    for row in rows {
        let cells = row
            .iter()
            .enumerate()
            .zip(&widths)
            .map(|((column, cell), width)| match column {
                0 => format!(" {CYAN}{cell:>width$}{RESET} "),
                2 => format!(" {YELLOW}{cell:<width$}{RESET} "),
                _ => format!(" {cell:<width$} "),
            })
            .collect::<Vec<_>>()
            .join(&bar);
        println!("{bar}{cells}{bar}");
    }
    rule("╰", "┴", "╯");
}

fn successful<T>(results: Vec<Result<T>>) -> (Vec<T>, bool) {
    let mut values = Vec::with_capacity(results.len());
    let mut failed = false;
    for result in results {
        match result {
            Ok(value) => values.push(value),
            Err(error) => {
                eprintln!("jcz: warning: {error:#}");
                failed = true;
            }
        }
    }
    (values, failed)
}

fn repo_size(repo: &Path) -> Result<usize> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["ls-files", "-co", "--exclude-standard", "-z"])
        .output()
        .with_context(|| format!("failed to run Git in {}", repo.display()))?;
    if !output.status.success() {
        bail!("Git rejected {}", repo.display());
    }

    let files = output
        .stdout
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty() && !path.ends_with(b"/"))
        .map(|path| repo.join(path_from_git(path)))
        .collect::<Vec<_>>();
    let mut languages = Languages::new();
    languages.get_statistics(&files, &[], &Config::default());
    Ok(languages.total().code)
}

fn branch_sizes(repo: &Path, limit: usize) -> Result<Vec<(usize, String)>> {
    let config = Config::default();
    let branches = unique_branches(repo)?;
    let mut branch_files = Vec::with_capacity(branches.len());
    let mut blob_languages = HashMap::<String, HashSet<LanguageType>>::new();
    for (commit, branch) in branches {
        let tree = Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(["ls-tree", "-r", "-z", &commit])
            .output()?;
        if !tree.status.success() {
            bail!("failed to read {branch} in {}", repo.display());
        }
        let mut files = Vec::new();
        for entry in tree
            .stdout
            .split(|byte| *byte == 0)
            .filter(|entry| !entry.is_empty())
        {
            let Some(separator) = entry.iter().position(|byte| *byte == b'\t') else {
                continue;
            };
            let (metadata, path) = entry.split_at(separator);
            let path = &path[1..];
            let mut fields = metadata.split(|byte| *byte == b' ');
            let _mode = fields.next();
            let kind = fields.next();
            let object = fields.next();
            let (Some(b"blob"), Some(object)) = (kind, object) else {
                continue;
            };
            let path = path_from_git(path);
            let Some(language) = LanguageType::from_path(&path, &config) else {
                continue;
            };
            let object = String::from_utf8(object.to_vec())?;
            blob_languages
                .entry(object.clone())
                .or_default()
                .insert(language);
            files.push((object, language));
        }
        branch_files.push((branch, files));
    }

    let mut child = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["cat-file", "--batch"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut input = child
        .stdin
        .take()
        .context("failed to open git cat-file input")?;
    let objects = blob_languages.keys().cloned().collect::<Vec<_>>();
    let writer = std::thread::spawn(move || -> std::io::Result<()> {
        for object in objects {
            writeln!(input, "{object}")?;
        }
        Ok(())
    });

    let mut reader = BufReader::new(
        child
            .stdout
            .take()
            .context("failed to open git cat-file output")?,
    );
    let mut code = HashMap::<(String, LanguageType), usize>::new();
    let mut header = String::new();
    while reader.read_line(&mut header)? != 0 {
        let mut fields = header.split_whitespace();
        let object = fields
            .next()
            .context("missing object id from git cat-file")?
            .to_owned();
        let kind = fields.next();
        let size = fields.next().and_then(|size| size.parse::<usize>().ok());
        let (Some("blob"), Some(size)) = (kind, size) else {
            bail!("unexpected git cat-file response for {object}");
        };
        let mut bytes = vec![0; size];
        reader.read_exact(&mut bytes)?;
        let mut terminator = [0];
        reader.read_exact(&mut terminator)?;
        if let Some(languages) = blob_languages.get(&object) {
            for &language in languages {
                code.insert(
                    (object.clone(), language),
                    language.parse_from_slice(&bytes, &config).summarise().code,
                );
            }
        }
        header.clear();
    }
    writer
        .join()
        .map_err(|_| anyhow::anyhow!("git cat-file input writer panicked"))??;
    if !child.wait()?.success() {
        bail!("git cat-file failed in {}", repo.display());
    }

    let mut sizes = branch_files
        .into_iter()
        .map(|(branch, files)| {
            let size: usize = files
                .into_iter()
                .filter_map(|key| code.get(&key).copied())
                .sum();
            (size, branch)
        })
        .collect::<Vec<_>>();
    sizes.sort_unstable_by(|left, right| right.0.cmp(&left.0).then_with(|| left.1.cmp(&right.1)));
    sizes.truncate(limit);
    Ok(sizes)
}

fn recent_commit(repo: &Path) -> Result<Option<i64>> {
    let head = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["rev-parse", "--verify", "-q", "HEAD"])
        .output()
        .with_context(|| format!("failed to run Git in {}", repo.display()))?;
    if head.status.code() == Some(1) {
        return Ok(None);
    }
    if !head.status.success() {
        bail!("Git rejected {}", repo.display());
    }

    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["log", "-1", "--format=%ct", "HEAD"])
        .output()
        .with_context(|| format!("failed to run Git in {}", repo.display()))?;
    if !output.status.success() {
        bail!("failed to read HEAD in {}", repo.display());
    }
    Ok(Some(std::str::from_utf8(&output.stdout)?.trim().parse()?))
}

fn recent_file(repo: &Path) -> Result<Option<i64>> {
    let mut newest = None;
    let mut pending = vec![repo.to_path_buf()];
    while let Some(directory) = pending.pop() {
        for entry in std::fs::read_dir(&directory)
            .with_context(|| format!("failed to read {}", directory.display()))?
        {
            let entry = entry?;
            if entry.file_name() == OsStr::new(".git") {
                continue;
            }
            let file_type = entry.file_type()?;
            if file_type.is_dir() {
                if !entry.path().join(".git").exists() {
                    pending.push(entry.path());
                }
            } else if file_type.is_file() {
                let timestamp = entry
                    .metadata()?
                    .modified()?
                    .duration_since(UNIX_EPOCH)
                    .ok()
                    .and_then(|duration| i64::try_from(duration.as_secs()).ok());
                newest = newest.max(timestamp);
            }
        }
    }
    Ok(newest)
}

fn format_time(timestamp: Option<i64>) -> String {
    timestamp
        .and_then(|timestamp| Local.timestamp_opt(timestamp, 0).single())
        .map_or_else(
            || "-".to_owned(),
            |date| date.format("%F %H:%M").to_string(),
        )
}
