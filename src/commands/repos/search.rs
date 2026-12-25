use std::{
    collections::{HashMap, HashSet},
    ffi::OsStr,
    io::Write,
    num::NonZeroUsize,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::OnceLock,
};

use anyhow::{Context, Result, bail};
use clap::{ArgGroup, Args};
use ignore::overrides::OverrideBuilder;
use rayon::{ThreadPoolBuilder, prelude::*};
use syntect::{
    easy::HighlightLines,
    highlighting::{Theme, ThemeSet},
    parsing::SyntaxSet,
};

use crate::git::{discover_repos_with_errors, path_from_git, unique_branches};

/// Marker error: the failure has already been reported (or deliberately
/// suppressed), so `main` should exit nonzero without printing.
#[derive(Debug)]
pub struct SearchFailed;

impl std::fmt::Display for SearchFailed {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("repository search failed")
    }
}

impl std::error::Error for SearchFailed {}

#[derive(Args)]
#[command(group(ArgGroup::new("history").args(["branches", "all"])))]
pub struct SearchArgs {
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

    /// Search everything local: every commit on every ref and in the reflog,
    /// unreachable commits, and commit messages. Never contacts a remote.
    #[arg(long)]
    all: bool,

    /// Do not search the current working tree.
    #[arg(long, requires = "history")]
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

pub fn run(args: SearchArgs) -> Result<()> {
    let jobs = super::jobs(args.jobs);
    let decorated = super::decorated();
    let (repos, discovery_errors) = discover_repos_with_errors(&args.root, jobs)?;
    let pool = ThreadPoolBuilder::new().num_threads(jobs).build()?;
    let (sender, receiver) = std::sync::mpsc::sync_channel::<SearchOutcome>(jobs);
    let summary = std::thread::scope(|scope| -> Result<SearchSummary> {
        let consumer = scope.spawn(move || -> Result<SearchSummary> {
            let mut summary = SearchSummary::default();
            let mut stdout = std::io::stdout().lock();
            for outcome in receiver {
                if decorated {
                    render_grid(&outcome.matches, &mut stdout)?;
                } else {
                    stdout.write_all(&outcome.output)?;
                }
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

/// One match, structured for decorated rendering. The plain byte stream in
/// `SearchOutcome.output` stays the source of truth for piped output.
struct Grep {
    path: PathBuf,
    branch: Option<String>,
    /// `(date, subject)` of the commit being searched, for the decorated header.
    info: Option<(String, String)>,
    line: String,
    text: String,
}

#[derive(Default)]
struct SearchOutcome {
    output: Vec<u8>,
    matches: Vec<Grep>,
    succeeded: usize,
    errors: Vec<anyhow::Error>,
}

impl SearchOutcome {
    fn push(&mut self, result: Result<(Vec<u8>, Vec<Grep>)>) {
        match result {
            Ok((output, matches)) => {
                self.output.extend(output);
                self.matches.extend(matches);
                self.succeeded += 1;
            }
            Err(error) => self.errors.push(error),
        }
    }

    fn merge(&mut self, other: SearchOutcome) {
        self.output.extend(other.output);
        self.matches.extend(other.matches);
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
    if args.all {
        outcome.merge(search_history(repo, &args.pattern, &args.globs));
    }
    outcome
}

/// `--all`: grep every local commit git can still name — all refs, the
/// reflog, fsck-unreachable commits — plus commit messages. Local only.
fn search_history(repo: &Path, pattern: &str, globs: &[String]) -> SearchOutcome {
    let mut outcome = SearchOutcome::default();
    let setup = (|| -> Result<_> {
        let repo = repo.canonicalize()?;
        let commits = all_commits(&repo)?;
        let overrides = build_overrides(&repo, globs)?;
        Ok((repo, commits, overrides))
    })();
    let (repo, commits, overrides) = match setup {
        Ok(setup) => setup,
        Err(error) => {
            outcome.errors.push(error);
            return outcome;
        }
    };
    let mut seen = HashSet::new();
    // ponytail: 512 commits per git-grep call to stay under argv limits
    for batch in commits.chunks(512) {
        outcome.push(grep_commits(&repo, pattern, &overrides, batch, &mut seen));
    }
    outcome.push(grep_messages(&repo, pattern));
    outcome
}

/// Every local commit: all refs and reflog entries (newest first), then any
/// unreachable commits fsck can still dig up.
fn all_commits(repo: &Path) -> Result<Vec<String>> {
    let reachable = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["rev-list", "--all", "--reflog"])
        .output()?;
    if !reachable.status.success() {
        bail!(
            "git rev-list failed in {}: {}",
            repo.display(),
            String::from_utf8_lossy(&reachable.stderr).trim()
        );
    }
    let mut commits = String::from_utf8(reachable.stdout)?
        .lines()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let mut seen = commits.iter().cloned().collect::<HashSet<_>>();

    // ponytail: fsck failing (odd repo state) just skips the pray step;
    // unreachable blobs/trees have no path so only commits are searched
    let dangling = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["fsck", "--unreachable", "--no-progress"])
        .output()?;
    if dangling.status.success() {
        for line in String::from_utf8_lossy(&dangling.stdout).lines() {
            if let Some(commit) = line.strip_prefix("unreachable commit ")
                && seen.insert(commit.to_owned())
            {
                commits.push(commit.to_owned());
            }
        }
    }
    Ok(commits)
}

/// git grep across a batch of commits; matches are labeled with the short
/// commit id and deduplicated by (path, line, text) so identical content
/// shared by hundreds of commits prints once, from the newest commit.
fn grep_commits(
    repo: &Path,
    pattern: &str,
    overrides: &ignore::overrides::Override,
    commits: &[String],
    seen: &mut HashSet<(PathBuf, String, String)>,
) -> Result<(Vec<u8>, Vec<Grep>)> {
    let mut plain = Vec::new();
    let mut greps = Vec::new();
    if commits.is_empty() {
        return Ok((plain, greps));
    }
    let output = Command::new("git")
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
        ])
        .args(commits)
        .arg("--")
        .output()?;
    if !matches!(output.status.code(), Some(0 | 1)) {
        bail!(
            "Git grep failed across history in {}: {}",
            repo.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    for line in output.stdout.split_inclusive(|byte| *byte == b'\n') {
        let Some(separator) = line.iter().position(|byte| *byte == 0) else {
            continue;
        };
        let label = &line[..separator];
        let Some(colon) = label.iter().position(|byte| *byte == b':') else {
            continue;
        };
        let commit = &label[..colon];
        let path = repo.join(path_from_git(&label[colon + 1..]));
        if overrides.matched(&path, false).is_ignore() {
            continue;
        }
        let remainder = &line[separator + 1..];
        let Some(line_separator) = remainder.iter().position(|byte| *byte == 0) else {
            continue;
        };
        let number = String::from_utf8_lossy(&remainder[..line_separator]).into_owned();
        let text = String::from_utf8_lossy(&remainder[line_separator + 1..])
            .trim_end_matches('\n')
            .to_owned();
        if !seen.insert((path.clone(), number.clone(), text.clone())) {
            continue;
        }
        let short = String::from_utf8_lossy(&commit[..commit.len().min(8)]).into_owned();
        write!(plain, "{}:{short}:", path.display())?;
        plain.extend_from_slice(&remainder[..line_separator]);
        plain.push(b':');
        plain.extend_from_slice(&remainder[line_separator + 1..]);
        greps.push(Grep {
            path,
            branch: Some(short),
            info: None,
            line: number,
            text,
        });
    }
    let matched = greps
        .iter()
        .filter_map(|grep| grep.branch.clone())
        .collect::<HashSet<_>>();
    let info = commit_info(repo, matched.iter().map(String::as_str))?;
    for grep in &mut greps {
        grep.info = grep
            .branch
            .as_deref()
            .and_then(|short| info.get(short).cloned());
    }
    Ok((plain, greps))
}

/// Commit date in local time, like `8 Oct 10:50`.
const DATE_FORMAT: &str = "--date=format-local:%-d %b %H:%M";

/// `8-char hash -> (date, subject)` for the given commits, in one git call.
/// Keyed on our own 8-char prefix rather than `%h`, whose length varies.
fn commit_info<'a>(
    repo: &Path,
    commits: impl Iterator<Item = &'a str>,
) -> Result<HashMap<String, (String, String)>> {
    let commits = commits.collect::<Vec<_>>();
    let mut info = HashMap::new();
    if commits.is_empty() {
        return Ok(info);
    }
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args([
            "log",
            "--no-walk=unsorted",
            DATE_FORMAT,
            "--format=%H%x00%cd%x00%s",
        ])
        .args(&commits)
        .arg("--")
        .output()?;
    if !output.status.success() {
        bail!(
            "git log failed in {}: {}",
            repo.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let mut fields = line.splitn(3, '\0');
        if let (Some(hash), Some(date), Some(subject)) =
            (fields.next(), fields.next(), fields.next())
        {
            let short = hash[..hash.len().min(8)].to_owned();
            info.insert(short, (date.to_owned(), subject.to_owned()));
        }
    }
    Ok(info)
}

/// Commit messages across all refs and the reflog, as
/// `REPO:message:HASH:subject` rows.
fn grep_messages(repo: &Path, pattern: &str) -> Result<(Vec<u8>, Vec<Grep>)> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args([
            "log",
            "--all",
            "--reflog",
            "--perl-regexp",
            DATE_FORMAT,
            "--format=%h%x00%cd%x00%s",
        ])
        .arg(format!("--grep={pattern}"))
        .output()?;
    if !output.status.success() {
        bail!(
            "git log failed in {}: {}",
            repo.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let mut plain = Vec::new();
    let mut greps = Vec::new();
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let mut fields = line.splitn(3, '\0');
        let (Some(hash), Some(date), Some(subject)) = (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        writeln!(plain, "{}:message:{hash}:{subject}", repo.display())?;
        greps.push(Grep {
            path: repo.to_path_buf(),
            branch: Some("message".to_owned()),
            info: Some((date.to_owned(), subject.to_owned())),
            line: hash.to_owned(),
            text: subject.to_owned(),
        });
    }
    Ok((plain, greps))
}

fn build_overrides(repo: &Path, globs: &[String]) -> Result<ignore::overrides::Override> {
    let mut builder = OverrideBuilder::new(repo);
    for glob in globs {
        builder.add(glob)?;
    }
    Ok(builder.build()?)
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
    let mut child = Command::new("rg")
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
        let overrides = build_overrides(&repo, globs)?;
        Ok((repo, branches, overrides))
    })();
    let (repo, branches, overrides) = match setup {
        Ok(setup) => setup,
        Err(error) => {
            outcome.errors.push(error);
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
) -> Result<(Vec<u8>, Vec<Grep>)> {
    let mut matches = Vec::new();
    let mut greps = Vec::new();
    let info = commit_info(repo, std::iter::once(commit))?
        .into_values()
        .next();
    let output = Command::new("git")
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
        let path = repo.join(path);
        write!(matches, "{}:{branch}:", path.display())?;
        let remainder = &line[separator + 1..];
        let line_separator = remainder
            .iter()
            .position(|byte| *byte == 0)
            .context("missing Git grep line separator")?;
        matches.extend_from_slice(&remainder[..line_separator]);
        matches.push(b':');
        matches.extend_from_slice(&remainder[line_separator + 1..]);
        greps.push(Grep {
            path,
            branch: Some(branch.to_owned()),
            info: info.clone(),
            line: String::from_utf8_lossy(&remainder[..line_separator]).into_owned(),
            text: String::from_utf8_lossy(&remainder[line_separator + 1..])
                .trim_end_matches('\n')
                .to_owned(),
        });
    }
    Ok((matches, greps))
}

fn search_worktree(
    repo: &Path,
    repos: &[PathBuf],
    pattern: &str,
    globs: &[String],
) -> Result<(Vec<u8>, Vec<Grep>)> {
    let repo = repo.canonicalize()?;
    let mut command = Command::new("rg");
    command.args([
        "-P",
        "--threads=1",
        "--no-heading",
        "--line-number",
        "--with-filename",
        "--color=never",
        "--null",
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
    if !matches!(output.status.code(), Some(0 | 1)) {
        bail!(
            "ripgrep failed in {}: {}",
            repo.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }

    // rg --null terminates the path with NUL instead of ':', so paths with
    // colons parse unambiguously; the plain byte stream restores the ':'.
    let mut plain = Vec::with_capacity(output.stdout.len());
    let mut greps = Vec::new();
    for line in output.stdout.split_inclusive(|byte| *byte == b'\n') {
        let Some(separator) = line.iter().position(|byte| *byte == 0) else {
            continue;
        };
        let (path, rest) = (&line[..separator], &line[separator + 1..]);
        plain.extend_from_slice(path);
        plain.push(b':');
        plain.extend_from_slice(rest);
        let rest = String::from_utf8_lossy(rest);
        let rest = rest.trim_end_matches('\n');
        let (number, text) = rest.split_once(':').unwrap_or((rest, ""));
        greps.push(Grep {
            path: path_from_git(path),
            branch: None,
            info: None,
            line: number.to_owned(),
            text: text.to_owned(),
        });
    }
    Ok((plain, greps))
}

/// bat-style grid: a header rule with the file (and branch), then a
/// line-number gutter beside syntax-highlighted match text.
fn render_grid(matches: &[Grep], out: &mut impl Write) -> std::io::Result<()> {
    const BOLD: &str = "\x1b[1m";
    const RESET: &str = "\x1b[0m";

    let (light_grey, green, grey, yellow) =
        (fg("#B1AAA0"), fg("#1CDC9A"), fg("#585858"), fg("#D7AF5F"));

    let mut index = 0;
    while index < matches.len() {
        let head = &matches[index];
        // re-read per group so a resize mid-search applies to later output
        let width =
            terminal_size::terminal_size().map_or(100, |(columns, _)| usize::from(columns.0));
        let group_end = matches[index..]
            .iter()
            .position(|entry| entry.path != head.path || entry.branch != head.branch)
            .map_or(matches.len(), |offset| index + offset);
        let group = &matches[index..group_end];
        let gutter = group
            .iter()
            .map(|entry| entry.line.len())
            .max()
            .unwrap_or(1)
            .max(4);
        let body = width.saturating_sub(gutter + 3).max(10);
        let rule = |joint: &str| {
            format!(
                "{grey}{}{joint}{}{RESET}",
                "─".repeat(gutter + 2),
                "─".repeat(body)
            )
        };

        writeln!(out, "{}", rule("┬"))?;
        let branch = head
            .branch
            .as_deref()
            .map(|branch| match &head.info {
                Some((date, subject)) => {
                    format!("  {light_grey}{branch}{RESET}  {yellow}{date}{RESET}  {green}{subject}{RESET}")
                }
                None => format!("  {branch}"),
            })
            .unwrap_or_default();
        writeln!(
            out,
            "{:gutter$}  {grey}│{RESET} {BOLD}{}{RESET}{branch}",
            "",
            head.path.display(),
        )?;
        writeln!(out, "{}", rule("┼"))?;
        for entry in group {
            let mut number = entry.line.as_str();
            // rule is gutter+3 wide before its dashes; rows add one more space
            for row in highlight(&entry.path, &entry.text, body - 1) {
                writeln!(out, "{grey}{number:>gutter$}{RESET}  {grey}│{RESET} {row}")?;
                number = "";
            }
        }
        writeln!(out, "{}", rule("┴"))?;
        index = group_end;
    }
    Ok(())
}

/// Syntax-highlight one line by file extension, emitting xterm-256 colors,
/// wrapped into rows of at most `width` visible characters (bat-style).
fn highlight(path: &Path, text: &str, width: usize) -> Vec<String> {
    static ASSETS: OnceLock<(SyntaxSet, Theme)> = OnceLock::new();
    let (syntaxes, theme) = ASSETS.get_or_init(|| {
        let syntaxes = SyntaxSet::load_defaults_newlines();
        let theme = ThemeSet::load_defaults()
            .themes
            .remove("base16-ocean.dark")
            .expect("syntect bundles base16-ocean.dark");
        (syntaxes, theme)
    });
    let syntax = path
        .extension()
        .and_then(OsStr::to_str)
        .and_then(|extension| syntaxes.find_syntax_by_extension(extension))
        .unwrap_or_else(|| syntaxes.find_syntax_plain_text());
    // ponytail: each line highlights without file context, so multi-line
    // constructs (block comments, raw strings) may render as ordinary code
    let mut lines = HighlightLines::new(syntax, theme);
    // ponytail: tabs become 4 spaces so column counting stays honest; wide
    // (CJK/emoji) chars still count as one column, a unicode-width crate if it matters
    let text = text.replace('\t', "    ");
    match lines.highlight_line(&text, syntaxes) {
        Ok(ranges) => {
            let mut rows = Vec::new();
            let mut row = String::with_capacity(text.len() * 2);
            let mut column = 0;
            for (style, piece) in ranges {
                let color = style.foreground;
                let escape = format!("\x1b[38;5;{}m", ansi256(color.r, color.g, color.b));
                row.push_str(&escape);
                for character in piece.chars() {
                    if column == width {
                        row.push_str("\x1b[0m");
                        rows.push(std::mem::replace(&mut row, escape.clone()));
                        column = 0;
                    }
                    row.push(character);
                    column += 1;
                }
            }
            row.push_str("\x1b[0m");
            rows.push(row);
            rows
        }
        Err(_) => text
            .chars()
            .collect::<Vec<_>>()
            .chunks(width)
            .map(|chunk| chunk.iter().collect())
            .collect(),
    }
}

/// `"#rrggbb"` → foreground escape for the nearest xterm-256 color.
fn fg(hex: &str) -> String {
    let rgb = u32::from_str_radix(hex.trim_start_matches('#'), 16).expect("hex color literal");
    let [_, r, g, b] = rgb.to_be_bytes();
    format!("\x1b[38;5;{}m", ansi256(r, g, b))
}

/// Nearest xterm-256 index: 6x6x6 color cube plus the grayscale ramp.
fn ansi256(r: u8, g: u8, b: u8) -> u8 {
    if r == g && g == b {
        return match r {
            0..=7 => 16,
            249..=255 => 231,
            _ => 232 + (u16::from(r) - 8).div_euclid(10) as u8,
        };
    }
    // xterm cube levels are not evenly spaced; snap each channel to the nearest
    let level = |channel: u8| {
        [0u8, 95, 135, 175, 215, 255]
            .iter()
            .enumerate()
            .min_by_key(|(_, level)| level.abs_diff(channel))
            .map_or(0, |(index, _)| index as u8)
    };
    16 + 36 * level(r) + 6 * level(g) + level(b)
}
