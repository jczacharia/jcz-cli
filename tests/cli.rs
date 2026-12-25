use std::{fs, process::Command, thread, time::Duration};

use tempfile::tempdir;

fn git(repo: &std::path::Path, args: &[&str]) {
    let status = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .status()
        .expect("git should run");
    assert!(status.success());
}

fn init_repo(repo: &std::path::Path) {
    fs::create_dir(repo).expect("repository directory should be created");
    git(repo, &["init", "-q", "-b", "main"]);
}

fn commit(repo: &std::path::Path, message: &str) {
    git(repo, &["add", "."]);
    git(
        repo,
        &[
            "-c",
            "user.name=jcz",
            "-c",
            "user.email=jcz@example.invalid",
            "commit",
            "-qm",
            message,
        ],
    );
}

#[test]
fn repos_sort_help_should_expose_the_supported_metrics() {
    let output = Command::new(env!("CARGO_BIN_EXE_jcz"))
        .args(["repos", "sort", "--help"])
        .output()
        .expect("jcz should run");

    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).expect("help should be UTF-8");
    assert!(stdout.contains("--size"));
    assert!(stdout.contains("--recent-file"));
    assert!(stdout.contains("--recent-commit"));
    assert!(stdout.contains("--branches"));
}

#[test]
fn size_should_count_untracked_code_and_ignore_gitignored_files() {
    let root = tempdir().expect("temporary directory should be created");
    let repo = root.path().join("repo");
    init_repo(&repo);

    fs::write(
        repo.join("main.rs"),
        "fn main() {\n    println!(\"hi\");\n}\n\n// comment\n",
    )
    .expect("source file should be written");
    fs::write(repo.join(".gitignore"), "ignored.rs\n").expect("gitignore should be written");
    fs::write(repo.join("ignored.rs"), "fn ignored() {}\n".repeat(100))
        .expect("ignored source should be written");

    let output = Command::new(env!("CARGO_BIN_EXE_jcz"))
        .args([
            "repos",
            "sort",
            root.path().to_str().expect("test path should be UTF-8"),
            "--size",
        ])
        .output()
        .expect("jcz should run");

    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).expect("output should be UTF-8");
    assert_eq!(stdout.split_whitespace().next(), Some("3"));
}

#[test]
fn recent_commit_should_sort_newest_repository_first() {
    let root = tempdir().expect("temporary directory should be created");
    let older = root.path().join("older");
    let newer = root.path().join("newer");
    for (repo, date) in [
        (&older, "2001-01-01T00:00:00Z"),
        (&newer, "2025-01-01T00:00:00Z"),
    ] {
        init_repo(repo);
        fs::write(repo.join("file"), date).expect("file should be written");
        git(repo, &["add", "file"]);
        let status = Command::new("git")
            .arg("-C")
            .arg(repo)
            .args([
                "-c",
                "user.name=jcz",
                "-c",
                "user.email=jcz@example.invalid",
                "commit",
                "-qm",
                "test",
            ])
            .env("GIT_AUTHOR_DATE", date)
            .env("GIT_COMMITTER_DATE", date)
            .status()
            .expect("git should commit");
        assert!(status.success());
    }

    let output = Command::new(env!("CARGO_BIN_EXE_jcz"))
        .args([
            "repos",
            "sort",
            root.path().to_str().expect("test path should be UTF-8"),
            "--recent-commit",
        ])
        .output()
        .expect("jcz should run");

    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).expect("output should be UTF-8");
    let lines = stdout.lines().collect::<Vec<_>>();
    assert_eq!(lines.len(), 2);
    assert!(lines[0].ends_with(newer.to_str().expect("test path should be UTF-8")));
}

#[test]
fn recent_file_should_include_hidden_and_ignored_working_tree_files() {
    let root = tempdir().expect("temporary directory should be created");
    let older = root.path().join("older");
    let newer = root.path().join("newer");
    init_repo(&older);
    init_repo(&newer);
    fs::write(older.join("file"), "old").expect("older file should be written");
    thread::sleep(Duration::from_millis(30));
    fs::write(newer.join(".gitignore"), ".hidden\n").expect("gitignore should be written");
    fs::write(newer.join(".hidden"), "new").expect("hidden file should be written");

    let output = Command::new(env!("CARGO_BIN_EXE_jcz"))
        .args([
            "repos",
            "sort",
            root.path().to_str().expect("test path should be UTF-8"),
            "--recent-file",
        ])
        .output()
        .expect("jcz should run");

    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).expect("output should be UTF-8");
    let first = stdout
        .lines()
        .next()
        .expect("a repository should be printed");
    assert!(first.ends_with(newer.to_str().expect("test path should be UTF-8")));
}

#[test]
fn branches_should_return_top_n_unique_commits_and_prefer_local_names() {
    let root = tempdir().expect("temporary directory should be created");
    let repo = root.path().join("repo");
    init_repo(&repo);
    fs::write(
        repo.join("main.rs"),
        "fn main() {\n    println!(\"hi\");\n}\n",
    )
    .expect("source should be written");
    commit(&repo, "main");

    git(&repo, &["switch", "-qc", "large"]);
    fs::write(repo.join("large.rs"), "fn large() {}\n".repeat(20))
        .expect("large source should be written");
    commit(&repo, "large");
    git(
        &repo,
        &[
            "update-ref",
            "refs/remotes/origin/large",
            "refs/heads/large",
        ],
    );
    git(
        &repo,
        &[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/large",
        ],
    );

    git(&repo, &["switch", "-q", "main"]);
    git(&repo, &["switch", "-qc", "small"]);
    fs::write(repo.join("small.rs"), "fn small() {}\n").expect("small source should be written");
    commit(&repo, "small");

    let output = Command::new(env!("CARGO_BIN_EXE_jcz"))
        .args([
            "repos",
            "sort",
            root.path().to_str().expect("test path should be UTF-8"),
            "-b",
            "2",
            "--size",
        ])
        .output()
        .expect("jcz should run");

    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).expect("output should be UTF-8");
    let lines = stdout.lines().collect::<Vec<_>>();
    assert_eq!(lines.len(), 2);
    assert!(lines[0].ends_with("  large"));
    assert!(!stdout.contains("origin/large"));
}

#[test]
fn repository_failure_should_preserve_successful_output_and_exit_nonzero() {
    let root = tempdir().expect("temporary directory should be created");
    let good = root.path().join("good");
    init_repo(&good);
    fs::write(good.join("main.rs"), "fn main() {}\n").expect("source should be written");
    let bad = root.path().join("bad");
    fs::create_dir_all(bad.join(".git")).expect("fake repository should be created");

    let output = Command::new(env!("CARGO_BIN_EXE_jcz"))
        .args([
            "repos",
            "sort",
            root.path().to_str().expect("test path should be UTF-8"),
        ])
        .output()
        .expect("jcz should run");

    assert!(!output.status.success());
    let stdout = String::from_utf8(output.stdout).expect("output should be UTF-8");
    assert!(stdout.contains(good.to_str().expect("test path should be UTF-8")));
}

#[test]
fn recent_commit_should_only_treat_an_unborn_head_as_empty() {
    let root = tempdir().expect("temporary directory should be created");
    let good = root.path().join("good");
    init_repo(&good);
    let bad = root.path().join("bad");
    fs::create_dir_all(bad.join(".git")).expect("fake repository should be created");

    let output = Command::new(env!("CARGO_BIN_EXE_jcz"))
        .args([
            "repos",
            "sort",
            root.path().to_str().expect("test path should be UTF-8"),
            "--recent-commit",
        ])
        .output()
        .expect("jcz should run");

    assert!(!output.status.success());
    let stdout = String::from_utf8(output.stdout).expect("output should be UTF-8");
    assert!(stdout.contains(good.to_str().expect("test path should be UTF-8")));
}

#[test]
fn search_should_use_pcre_and_glob_and_print_absolute_paths() {
    let root = tempdir().expect("temporary directory should be created");
    let repo = root.path().join("repo");
    init_repo(&repo);
    let source = repo.join("match.rs");
    fs::write(&source, "needle42\n").expect("Rust source should be written");
    fs::write(repo.join("skip.txt"), "needle43\n").expect("text file should be written");

    let output = Command::new(env!("CARGO_BIN_EXE_jcz"))
        .args([
            "repos",
            "search",
            root.path().to_str().expect("test path should be UTF-8"),
            "-P",
            r"needle\d+",
            "-g",
            "*.rs",
        ])
        .output()
        .expect("jcz should run");

    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).expect("output should be UTF-8");
    assert_eq!(stdout, format!("{}:1:needle42\n", source.display()));
}

#[test]
fn search_branches_should_include_cwd_and_filter_branch_names_and_globs() {
    let root = tempdir().expect("temporary directory should be created");
    let repo = root.path().join("repo");
    init_repo(&repo);
    fs::write(repo.join("main.rs"), "needle main\n").expect("main source should be written");
    commit(&repo, "main");

    git(&repo, &["switch", "-qc", "feature"]);
    fs::write(repo.join("feature.cs"), "needle feature cs\n").expect("C# source should be written");
    fs::write(repo.join("feature.ts"), "needle feature ts\n")
        .expect("TypeScript source should be written");
    commit(&repo, "feature");
    git(
        &repo,
        &[
            "update-ref",
            "refs/remotes/origin/feature",
            "refs/heads/feature",
        ],
    );
    git(&repo, &["switch", "-q", "main"]);
    fs::write(repo.join("cwd.cs"), "needle cwd\n").expect("cwd source should be written");

    let output = Command::new(env!("CARGO_BIN_EXE_jcz"))
        .args([
            "repos",
            "search",
            root.path().to_str().expect("test path should be UTF-8"),
            "-P",
            "needle",
            "-g",
            "*.{cs,ts}",
            "-b",
            "^feature$",
        ])
        .output()
        .expect("jcz should run");

    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).expect("output should be UTF-8");
    assert_eq!(
        stdout,
        format!(
            "{}:1:needle cwd\n{}:feature:1:needle feature cs\n{}:feature:1:needle feature ts\n",
            repo.join("cwd.cs").display(),
            repo.join("feature.cs").display(),
            repo.join("feature.ts").display(),
        )
    );
}

#[test]
fn search_should_hide_partial_failures_when_any_target_succeeds() {
    let root = tempdir().expect("temporary directory should be created");
    let good = root.path().join("good");
    init_repo(&good);
    let source = good.join("match.rs");
    fs::write(&source, "needle\n").expect("source should be written");
    let bad = root.path().join("bad");
    fs::create_dir_all(bad.join(".git")).expect("fake repository should be created");

    let output = Command::new(env!("CARGO_BIN_EXE_jcz"))
        .args([
            "repos",
            "search",
            root.path().to_str().expect("test path should be UTF-8"),
            "-P",
            "needle",
            "-b",
        ])
        .output()
        .expect("jcz should run");

    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    let stdout = String::from_utf8(output.stdout).expect("output should be UTF-8");
    assert_eq!(stdout, format!("{}:1:needle\n", source.display()));
}

#[test]
fn search_strict_should_fail_on_a_partial_failure() {
    let root = tempdir().expect("temporary directory should be created");
    let good = root.path().join("good");
    init_repo(&good);
    fs::write(good.join("match.rs"), "needle\n").expect("source should be written");
    fs::create_dir_all(root.path().join("bad/.git")).expect("fake repository should be created");

    let output = Command::new(env!("CARGO_BIN_EXE_jcz"))
        .args([
            "repos",
            "search",
            root.path().to_str().expect("test path should be UTF-8"),
            "-P",
            "needle",
            "-b",
            "--strict",
        ])
        .output()
        .expect("jcz should run");

    assert!(!output.status.success());
}

#[test]
fn search_debug_should_show_suppressed_failure_context() {
    let root = tempdir().expect("temporary directory should be created");
    let good = root.path().join("good");
    init_repo(&good);
    fs::write(good.join("match.rs"), "needle\n").expect("source should be written");
    let bad = root.path().join("bad");
    fs::create_dir_all(bad.join(".git")).expect("fake repository should be created");

    let output = Command::new(env!("CARGO_BIN_EXE_jcz"))
        .args([
            "repos",
            "search",
            root.path().to_str().expect("test path should be UTF-8"),
            "-P",
            "needle",
            "-b",
            "--debug",
        ])
        .output()
        .expect("jcz should run");

    assert!(output.status.success());
    let stderr = String::from_utf8(output.stderr).expect("diagnostics should be UTF-8");
    assert!(stderr.contains(bad.to_str().expect("test path should be UTF-8")));
}

#[test]
fn search_no_cwd_should_only_print_branch_matches() {
    let root = tempdir().expect("temporary directory should be created");
    let repo = root.path().join("repo");
    init_repo(&repo);
    let branch_file = repo.join("branch.rs");
    fs::write(&branch_file, "needle branch\n").expect("branch source should be written");
    commit(&repo, "main");
    fs::write(repo.join("cwd.rs"), "needle cwd\n").expect("cwd source should be written");

    let output = Command::new(env!("CARGO_BIN_EXE_jcz"))
        .args([
            "repos",
            "search",
            root.path().to_str().expect("test path should be UTF-8"),
            "-P",
            "needle",
            "-b",
            "^main$",
            "--no-cwd",
        ])
        .output()
        .expect("jcz should run");

    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).expect("output should be UTF-8");
    assert_eq!(
        stdout,
        format!("{}:main:1:needle branch\n", branch_file.display())
    );
}

#[test]
fn search_debug_should_include_ripgrep_error_details() {
    let root = tempdir().expect("temporary directory should be created");
    let repo = root.path().join("repo");
    init_repo(&repo);

    let output = Command::new(env!("CARGO_BIN_EXE_jcz"))
        .args([
            "repos",
            "search",
            root.path().to_str().expect("test path should be UTF-8"),
            "-P",
            "(",
            "--debug",
        ])
        .output()
        .expect("jcz should run");

    let stderr = String::from_utf8(output.stderr).expect("diagnostics should be UTF-8");
    assert!(stderr.contains("missing closing parenthesis"));
}

#[test]
fn search_should_not_duplicate_matches_from_nested_repositories() {
    let root = tempdir().expect("temporary directory should be created");
    let outer = root.path().join("outer");
    init_repo(&outer);
    fs::write(outer.join("outer.rs"), "needle outer\n").expect("outer source should be written");
    let nested = outer.join("nested");
    init_repo(&nested);
    fs::write(nested.join("nested.rs"), "needle nested\n")
        .expect("nested source should be written");

    let output = Command::new(env!("CARGO_BIN_EXE_jcz"))
        .args([
            "repos",
            "search",
            root.path().to_str().expect("test path should be UTF-8"),
            "-P",
            "needle",
        ])
        .output()
        .expect("jcz should run");

    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).expect("output should be UTF-8");
    assert_eq!(stdout.lines().count(), 2, "unexpected output:\n{stdout}");
}

#[test]
fn search_should_preserve_matches_from_branches_before_a_branch_failure() {
    let root = tempdir().expect("temporary directory should be created");
    let repo = root.path().join("repo");
    init_repo(&repo);
    let good = repo.join("good.rs");
    fs::write(&good, "needle good\n").expect("good source should be written");
    commit(&repo, "good");

    git(&repo, &["switch", "-qc", "z-bad"]);
    fs::write(repo.join("bad.rs"), "needle bad\n").expect("bad source should be written");
    commit(&repo, "bad");
    let oid = Command::new("git")
        .arg("-C")
        .arg(&repo)
        .args(["rev-parse", "HEAD"])
        .output()
        .expect("git should run");
    let oid = String::from_utf8(oid.stdout).expect("object id should be UTF-8");
    let oid = oid.trim();
    git(&repo, &["switch", "-q", "main"]);
    fs::remove_file(repo.join(".git/objects").join(&oid[..2]).join(&oid[2..]))
        .expect("bad branch commit should be corrupted");

    let output = Command::new(env!("CARGO_BIN_EXE_jcz"))
        .args([
            "repos",
            "search",
            root.path().to_str().expect("test path should be UTF-8"),
            "-P",
            "needle",
            "-b",
            "--no-cwd",
        ])
        .output()
        .expect("jcz should run");

    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).expect("output should be UTF-8");
    assert_eq!(stdout, format!("{}:main:1:needle good\n", good.display()));
}

#[cfg(unix)]
#[test]
fn search_strict_should_fail_when_repository_discovery_is_incomplete() {
    use std::os::unix::fs::PermissionsExt;

    let root = tempdir().expect("temporary directory should be created");
    let repo = root.path().join("repo");
    init_repo(&repo);
    fs::write(repo.join("match.rs"), "needle\n").expect("source should be written");
    let blocked = root.path().join("blocked");
    fs::create_dir(&blocked).expect("blocked directory should be created");
    fs::set_permissions(&blocked, fs::Permissions::from_mode(0o0))
        .expect("blocked directory should become unreadable");

    let output = Command::new(env!("CARGO_BIN_EXE_jcz"))
        .args([
            "repos",
            "search",
            root.path().to_str().expect("test path should be UTF-8"),
            "-P",
            "needle",
            "--strict",
        ])
        .output()
        .expect("jcz should run");
    fs::set_permissions(&blocked, fs::Permissions::from_mode(0o700))
        .expect("blocked directory should be restored");

    assert!(!output.status.success());
}

#[test]
fn sort_color_always_should_render_a_table() {
    let root = tempdir().expect("temporary directory should be created");
    let repo = root.path().join("repo");
    init_repo(&repo);
    fs::write(repo.join("main.rs"), "fn main() {}\n").expect("source should be written");

    let output = Command::new(env!("CARGO_BIN_EXE_jcz"))
        .args([
            "repos",
            "sort",
            root.path().to_str().expect("test path should be UTF-8"),
            "--color=always",
        ])
        .output()
        .expect("jcz should run");

    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).expect("output should be UTF-8");
    assert!(stdout.contains("SIZE"), "missing header:\n{stdout}");
    assert!(stdout.contains('│'), "missing table borders:\n{stdout}");
    assert!(
        stdout.contains("\u{1b}[38;5;"),
        "missing 256-color escapes:\n{stdout}"
    );
    assert!(stdout.contains(repo.to_str().expect("test path should be UTF-8")));
}

#[test]
fn search_color_always_should_render_grid_with_highlighting() {
    let root = tempdir().expect("temporary directory should be created");
    let repo = root.path().join("repo");
    init_repo(&repo);
    let source = repo.join("match.rs");
    fs::write(&source, "fn needle() {}\n").expect("source should be written");

    let output = Command::new(env!("CARGO_BIN_EXE_jcz"))
        .args([
            "repos",
            "search",
            root.path().to_str().expect("test path should be UTF-8"),
            "-P",
            "needle",
            "--color=always",
        ])
        .output()
        .expect("jcz should run");

    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).expect("output should be UTF-8");
    assert!(stdout.contains('┬'), "missing grid rules:\n{stdout}");
    assert!(stdout.contains(source.to_str().expect("test path should be UTF-8")));
    assert!(
        stdout.contains("\u{1b}[38;5;"),
        "missing 256-color escapes:\n{stdout}"
    );
}

#[test]
fn search_all_should_find_content_only_reachable_from_the_reflog() {
    let root = tempdir().expect("temporary directory should be created");
    let repo = root.path().join("repo");
    init_repo(&repo);
    fs::write(repo.join("base.rs"), "fn base() {}\n").expect("base source should be written");
    commit(&repo, "base");

    git(&repo, &["switch", "-qc", "doomed"]);
    fs::write(repo.join("secret.rs"), "needle_lost\n").expect("secret source should be written");
    commit(&repo, "doomed");
    git(&repo, &["switch", "-q", "main"]);
    git(&repo, &["branch", "-qD", "doomed"]);

    let plain = Command::new(env!("CARGO_BIN_EXE_jcz"))
        .args([
            "repos",
            "search",
            root.path().to_str().expect("test path should be UTF-8"),
            "-P",
            "needle_lost",
        ])
        .output()
        .expect("jcz should run");
    assert!(plain.status.success());
    assert!(
        plain.stdout.is_empty(),
        "worktree search should find nothing"
    );

    let all = Command::new(env!("CARGO_BIN_EXE_jcz"))
        .args([
            "repos",
            "search",
            root.path().to_str().expect("test path should be UTF-8"),
            "-P",
            "needle_lost",
            "--all",
        ])
        .output()
        .expect("jcz should run");
    assert!(all.status.success());
    let stdout = String::from_utf8(all.stdout).expect("output should be UTF-8");
    assert!(stdout.contains("secret.rs"), "missing match:\n{stdout}");
    assert!(stdout.contains("needle_lost"), "missing match:\n{stdout}");
}

#[test]
fn search_all_should_find_commit_messages() {
    let root = tempdir().expect("temporary directory should be created");
    let repo = root.path().join("repo");
    init_repo(&repo);
    fs::write(repo.join("base.rs"), "fn base() {}\n").expect("source should be written");
    commit(&repo, "fix: needle_msg regression");

    let output = Command::new(env!("CARGO_BIN_EXE_jcz"))
        .args([
            "repos",
            "search",
            root.path().to_str().expect("test path should be UTF-8"),
            "-P",
            "needle_msg",
            "--all",
        ])
        .output()
        .expect("jcz should run");

    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).expect("output should be UTF-8");
    assert!(
        stdout.contains(":message:"),
        "missing message label:\n{stdout}"
    );
    assert!(
        stdout.contains("fix: needle_msg regression"),
        "missing subject:\n{stdout}"
    );
}
