use std::{
    collections::{HashMap, HashSet},
    ffi::OsStr,
    io::{BufRead, BufReader, Read, Write},
    num::NonZeroUsize,
    path::{Path, PathBuf},
    process::{self, Command as ProcessCommand, Stdio},
    sync::Mutex,
    time::UNIX_EPOCH,
};

use anyhow::{Context, Result, bail};
use chrono::{Local, TimeZone};
use clap::{ArgGroup, Args, Parser, Subcommand};
use ignore::{WalkBuilder, WalkState, overrides::OverrideBuilder};
use rayon::{ThreadPoolBuilder, prelude::*};
use tokei::{Config, LanguageType, Languages};

#[derive(Debug)]
struct SearchFailed;

impl std::fmt::Display for SearchFailed {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("repository search failed")
    }
}

impl std::error::Error for SearchFailed {}

#[derive(Parser)]
#[command(version, about = "Fast personal command-line utilities")]
struct Cli {
    #[command(subcommand)]
    command: Command,

    #[command(flatten)]
    color: clap_color_flag::Color,
}

#[derive(Subcommand)]
enum Command {
    /// Find and inspect Git repositories.
    Repos(Repos),
}

#[derive(Args)]
struct Repos {
    #[command(subcommand)]
    command: ReposCommand,
}

#[derive(Subcommand)]
enum ReposCommand {
    /// Sort repositories by size or recency.
    Sort(SortArgs),
    /// Search every repository with ripgrep.
    Search(SearchArgs),
}

#[derive(Args)]
#[command(group(ArgGroup::new("metric").args(["size", "recent_file", "recent_commit"]).multiple(false)))]
struct SortArgs {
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

#[derive(Args)]
struct SearchArgs {
    /// Directory to search.
    #[arg(default_value = ".")]
    root: PathBuf,

    /// PCRE2 pattern passed to ripgrep.
    #[arg(short = 'P', long = "pattern")]
    pattern: String,

    /// Include or exclude files using ripgrep glob syntax.
    #[arg(short = 'g', long = "glob")]
    globs: Vec<String>,

    /// Search all branches, optionally filtered by a PCRE2 branch-name pattern.
    #[arg(short = 'b', long, num_args = 0..=1, default_missing_value = "")]
    branches: Option<String>,

    /// Do not search the current working tree.
    #[arg(long, requires = "branches")]
    no_cwd: bool,

    /// Fail when any repository search fails.
    #[arg(long)]
    strict: bool,

    /// Print verbose failure diagnostics.
    #[arg(long)]
    debug: bool,

    /// Maximum repositories processed concurrently.
    #[arg(short = 'j', long)]
    jobs: Option<NonZeroUsize>,
}

fn main() {
    if let Err(error) = run(Cli::parse()) {
        if error.downcast_ref::<SearchFailed>().is_none() {
            eprintln!("jcz: {error:#}");
        }
        process::exit(1);
    }
}

fn run(cli: Cli) -> Result<()> {
    cli.color.write_global();
    let Command::Repos(Repos { command }) = cli.command;
    match command {
        ReposCommand::Sort(args) => run_sort(args),
        ReposCommand::Search(args) => run_search(args),
    }
}

fn run_sort(args: SortArgs) -> Result<()> {
    let jobs = args.jobs.map_or_else(
        || std::thread::available_parallelism().map_or(1, NonZeroUsize::get),
        NonZeroUsize::get,
    );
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
        for (size, repo, branch) in rows {
            println!("{size:10}  {}  {branch}", repo.display());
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
        for (timestamp, repo) in rows {
            println!("{}  {}", format_time(timestamp), repo.display());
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
        for (size, repo) in rows {
            println!("{size:10}  {}", repo.display());
        }
        if failed {
            bail!("one or more repositories failed");
        }
    }
    Ok(())
}

fn run_search(args: SearchArgs) -> Result<()> {
    let jobs = args.jobs.map_or_else(
        || std::thread::available_parallelism().map_or(1, NonZeroUsize::get),
        NonZeroUsize::get,
    );
    let (repos, discovery_errors) = discover_repos_with_errors(&args.root, jobs)?;
    let pool = ThreadPoolBuilder::new().num_threads(jobs).build()?;
    let (sender, receiver) = std::sync::mpsc::sync_channel::<SearchOutcome>(jobs);
    let summary = std::thread::scope(|scope| -> Result<SearchSummary> {
        let consumer = scope.spawn(move || -> Result<SearchSummary> {
            let mut summary = SearchSummary::default();
            let mut stdout = std::io::stdout().lock();
            for outcome in receiver {
                stdout.write_all(&outcome.output)?;
                summary.succeeded += outcome.succeeded;
                summary.errors.extend(outcome.errors);
            }
            Ok(summary)
        });
        pool.install(|| {
            repos.par_iter().for_each_with(sender, |sender, repo| {
                let _ = sender.send(search_repository(repo, &repos, &args));
            });
        });
        consumer
            .join()
            .map_err(|_| anyhow::anyhow!("search output writer panicked"))?
    });
    let summary = summary?;
    let failed = !discovery_errors.is_empty() || !summary.errors.is_empty();
    if args.debug {
        for error in &discovery_errors {
            eprintln!("jcz: debug: {error:#}");
        }
        for error in &summary.errors {
            eprintln!("jcz: debug: {error:#}");
        }
    }
    if summary.succeeded == 0 || (args.strict && failed) {
        return Err(SearchFailed.into());
    }
    Ok(())
}

#[derive(Default)]
struct SearchSummary {
    succeeded: usize,
    errors: Vec<anyhow::Error>,
}

#[derive(Default)]
struct SearchOutcome {
    output: Vec<u8>,
    succeeded: usize,
    errors: Vec<anyhow::Error>,
}

impl SearchOutcome {
    fn push(&mut self, result: Result<Vec<u8>>) {
        match result {
            Ok(output) => {
                self.output.extend(output);
                self.succeeded += 1;
            }
            Err(error) => self.errors.push(error),
        }
    }

    fn merge(&mut self, other: SearchOutcome) {
        self.output.extend(other.output);
        self.succeeded += other.succeeded;
        self.errors.extend(other.errors);
    }
}

fn search_repository(repo: &Path, repos: &[PathBuf], args: &SearchArgs) -> SearchOutcome {
    let mut outcome = SearchOutcome::default();
    if !args.no_cwd {
        outcome.push(search_worktree(repo, repos, &args.pattern, &args.globs));
    }
    if let Some(branch_pattern) = &args.branches {
        outcome.merge(search_branches(
            repo,
            &args.pattern,
            &args.globs,
            branch_pattern,
        ));
    }
    outcome
}

fn unique_branches(repo: &Path) -> Result<Vec<(String, String)>> {
    let refs = ProcessCommand::new("git")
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

fn filter_branches(
    branches: Vec<(String, String)>,
    pattern: &str,
) -> Result<Vec<(String, String)>> {
    if pattern.is_empty() {
        return Ok(branches);
    }
    let by_name = branches
        .into_iter()
        .map(|(commit, name)| (name, commit))
        .collect::<HashMap<_, _>>();
    let mut child = ProcessCommand::new("rg")
        .args(["-P", "--no-filename", "--color=never", "--", pattern])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut input = child.stdin.take().context("failed to open ripgrep input")?;
    let names = by_name.keys().cloned().collect::<Vec<_>>();
    let writer = std::thread::spawn(move || -> std::io::Result<()> {
        for name in names {
            writeln!(input, "{name}")?;
        }
        Ok(())
    });
    let output = child.wait_with_output()?;
    let write_result = writer
        .join()
        .map_err(|_| anyhow::anyhow!("ripgrep input writer panicked"))?;
    if !matches!(output.status.code(), Some(0 | 1)) {
        bail!(
            "invalid branch pattern: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    write_result?;
    let output = String::from_utf8(output.stdout)?;
    let mut selected = output
        .lines()
        .filter_map(|name| {
            by_name
                .get(name)
                .map(|commit| (commit.clone(), name.to_owned()))
        })
        .collect::<Vec<_>>();
    selected.sort_unstable_by(|left, right| left.1.cmp(&right.1));
    Ok(selected)
}

fn search_branches(
    repo: &Path,
    pattern: &str,
    globs: &[String],
    branch_pattern: &str,
) -> SearchOutcome {
    let mut outcome = SearchOutcome::default();
    let setup = (|| -> Result<_> {
        let repo = repo.canonicalize()?;
        let branches = filter_branches(unique_branches(&repo)?, branch_pattern)?;
        Ok((repo, branches))
    })();
    let (repo, branches) = match setup {
        Ok(setup) => setup,
        Err(error) => {
            outcome.errors.push(error);
            return outcome;
        }
    };
    let mut builder = OverrideBuilder::new(&repo);
    for glob in globs {
        if let Err(error) = builder.add(glob) {
            outcome.errors.push(error.into());
            return outcome;
        }
    }
    let overrides = match builder.build() {
        Ok(overrides) => overrides,
        Err(error) => {
            outcome.errors.push(error.into());
            return outcome;
        }
    };
    for (commit, branch) in branches {
        outcome.push(search_branch(&repo, pattern, &overrides, &commit, &branch));
    }
    outcome
}

fn search_branch(
    repo: &Path,
    pattern: &str,
    overrides: &ignore::overrides::Override,
    commit: &str,
    branch: &str,
) -> Result<Vec<u8>> {
    let mut matches = Vec::new();
    let output = ProcessCommand::new("git")
        .arg("-C")
        .arg(repo)
        .args([
            "grep",
            "--threads=1",
            "-P",
            "-n",
            "-z",
            "--full-name",
            "--no-color",
            "-e",
            pattern,
            commit,
            "--",
        ])
        .output()?;
    if !matches!(output.status.code(), Some(0 | 1)) {
        bail!(
            "Git grep failed on {branch} in {}: {}",
            repo.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    for line in output.stdout.split_inclusive(|byte| *byte == b'\n') {
        let Some(separator) = line.iter().position(|byte| *byte == 0) else {
            continue;
        };
        let label = &line[..separator];
        let path = label
            .strip_prefix(commit.as_bytes())
            .and_then(|path| path.strip_prefix(b":"));
        let Some(path) = path else {
            continue;
        };
        let path = path_from_git(path);
        if overrides.matched(repo.join(&path), false).is_ignore() {
            continue;
        }
        write!(matches, "{}:{branch}:", repo.join(path).display())?;
        let remainder = &line[separator + 1..];
        let line_separator = remainder
            .iter()
            .position(|byte| *byte == 0)
            .context("missing Git grep line separator")?;
        matches.extend_from_slice(&remainder[..line_separator]);
        matches.push(b':');
        matches.extend_from_slice(&remainder[line_separator + 1..]);
    }
    Ok(matches)
}

fn search_worktree(
    repo: &Path,
    repos: &[PathBuf],
    pattern: &str,
    globs: &[String],
) -> Result<Vec<u8>> {
    let repo = repo.canonicalize()?;
    let mut command = ProcessCommand::new("rg");
    command.args([
        "-P",
        "--threads=1",
        "--no-heading",
        "--line-number",
        "--with-filename",
        "--color=never",
    ]);
    for glob in globs {
        command.args(["-g", glob]);
    }
    for nested in repos {
        if let Ok(relative) = nested.strip_prefix(&repo)
            && !relative.as_os_str().is_empty()
        {
            command.args(["-g", &format!("!**/{}/**", relative.to_string_lossy())]);
        }
    }
    let output = command.arg("--").arg(pattern).arg(&repo).output()?;
    match output.status.code() {
        Some(0 | 1) => Ok(output.stdout),
        _ => bail!(
            "ripgrep failed in {}: {}",
            repo.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        ),
    }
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

fn discover_repos(root: &Path, jobs: usize) -> Result<Vec<PathBuf>> {
    Ok(discover_repos_with_errors(root, jobs)?.0)
}

fn discover_repos_with_errors(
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

fn repo_size(repo: &Path) -> Result<usize> {
    let output = ProcessCommand::new("git")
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
        let tree = ProcessCommand::new("git")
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

    let mut child = ProcessCommand::new("git")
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
    let head = ProcessCommand::new("git")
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

    let output = ProcessCommand::new("git")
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

#[cfg(unix)]
fn path_from_git(path: &[u8]) -> PathBuf {
    use std::os::unix::ffi::OsStringExt;
    std::ffi::OsString::from_vec(path.to_vec()).into()
}

#[cfg(not(unix))]
fn path_from_git(path: &[u8]) -> PathBuf {
    String::from_utf8_lossy(path).into_owned().into()
}
