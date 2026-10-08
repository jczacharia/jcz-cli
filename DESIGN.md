# jcz — Design

Source of truth for what `jcz` is, how it should behave, and how to extend it.
If code and this document disagree, one of them is wrong — fix whichever it is.

## What this is

Personal command-line utilities for working across _many_ Git repositories at
once. The primary user is me; the design still follows general CLI conventions
so the tools compose with everything else on a Unix system.

## Principles

1. **Delegate to best-in-class tools.** `git` and `ripgrep` do the heavy
   lifting; `jcz` orchestrates them in parallel and merges the results. We do
   not reimplement searching, ref handling, or ignore rules.
2. **Fast by default.** Every command fans out across repositories with a
   rayon pool sized to available parallelism, capped by `-j/--jobs`.
3. **Two output modes, like bat.** Interactive terminals get decorated
   output: tables, grids, xterm-256 color, syntax highlighting. Piped output
   is always plain, line-oriented, grep-compatible text — `jcz` in a pipeline
   behaves as if decorations never existed. Diagnostics go to stderr prefixed
   `jcz:`. Never mix data and diagnostics.
4. **Forgiving by default, strict on request.** One broken repository must not
   sink the other fifty. Partial failures degrade gracefully; `--strict`
   promotes them to hard failures, `--debug` shows what was suppressed.
5. **Borrow familiar flag vocabulary.** Where a flag mirrors ripgrep, keep
   ripgrep's spelling: `-P` pattern, `-g` glob. Don't invent synonyms.

## Command grammar

```
jcz <noun> <verb> [ROOT] [flags]
```

- Commands are noun-first (`repos sort`, not `sort-repos`) so related verbs
  group together in `--help` and new domains slot in cleanly.
- `ROOT` is always an optional positional directory defaulting to `.`.
- Every command that walks repositories takes `-j/--jobs`.

Repository discovery is shared by all `repos` verbs: walk `ROOT` (including
hidden and ignored directories), treat every directory containing `.git` as a
repository, don't descend into nested repositories' `.git` dirs twice.

## Commands and intended use

### `jcz repos sort` — rank repositories

Answers "which of my repos is biggest / most recently active?"

```sh
jcz repos sort ~/src                    # by source LOC (tokei), default
jcz repos sort ~/src --recent-file      # by newest working-tree file mtime
jcz repos sort ~/src --recent-commit    # by latest commit on HEAD
jcz repos sort ~/src -b --size          # largest branch per repo
jcz repos sort ~/src -b 4 --size        # four largest branches per repo
```

Piped output contract (stable — scripts depend on it):

```
      SIZE  PATH [BRANCH]        # --size; SIZE right-aligned to 10 columns
YYYY-MM-DD HH:MM  PATH           # --recent-*; "-" when no timestamp exists
```

Interactive (tty) output is a rounded box-drawing table — metric column
right-aligned in cyan, branch in yellow, grey borders, bold headers:

```
╭──────────┬────────────────────┬─────────╮
│     SIZE │ REPOSITORY         │ BRANCH  │
├──────────┼────────────────────┼─────────┤
│    48210 │ /home/me/src/big   │ main    │
╰──────────┴────────────────────┴─────────╯
```

Headers are `SIZE` / `MODIFIED` / `COMMITTED` depending on the metric.

Rows sort descending by metric, ties broken by path (then branch) for
deterministic output. Metrics are mutually exclusive (clap `ArgGroup`);
`--branches` only combines with `--size`.

Failure semantics: broken repositories print `jcz: warning: …` to stderr,
successful rows still print, and the exit code is nonzero.

### `jcz repos search` — grep across every repository

Answers "I know I wrote this somewhere — which repo, and which branch?"

```sh
jcz repos search ~/src -P 'needle\d+'             # working trees only
jcz repos search ~/src -P needle -g '*.rs'        # filter by glob
jcz repos search ~/src -P needle -b               # + every unique branch
jcz repos search ~/src -P needle -b '^release/'   # branches matching pattern
jcz repos search ~/src -P needle -b --no-cwd      # branches only
jcz repos search ~/src -P needle --all            # everything local (see below)
```

`--all` is the "look anywhere you possibly can" mode for hunting lost code:
it greps every commit git can still name locally — all refs, every reflog
entry (deleted branches, dropped stashes, pre-rebase states), and
fsck-unreachable orphan commits — plus commit messages. It never contacts a
remote; everything comes from the local object store. Matches are
deduplicated by (path, line, text) so content shared by hundreds of commits
prints once, labeled with the newest commit that has it. `--all` conflicts
with `-b` (it is a superset) and combines with `--no-cwd`.

Piped output contract — grep-compatible so editors and pipelines can parse it:

```
/abs/path/file:LINE:text             # working-tree match (ripgrep)
/abs/path/file:BRANCH:LINE:text      # branch match (git grep)
/abs/path/file:COMMIT:LINE:text      # --all history match; COMMIT is short id
/abs/repo:message:COMMIT:subject     # --all commit-message match
```

Interactive (tty) output is a bat-style grid per file: a header rule naming
the file (branch in yellow when searching refs), then a line-number gutter
beside the match text, syntax-highlighted by file extension (syntect,
`base16-ocean.dark`, colors approximated to xterm-256):

```
──────┬──────────────────────────────────────────────
      │ /abs/path/file.rs  (feature)
──────┼──────────────────────────────────────────────
  12  │ fn needle() {}
──────┴──────────────────────────────────────────────
```

Highlighting is per-line without file context, so multi-line constructs
(block comments, raw strings) may render as ordinary code — accepted.

Branch semantics: local and remote refs are deduplicated by commit, local
names preferred, `origin/HEAD` symrefs skipped — so the same content is never
reported twice under two names.

Failure semantics: the command succeeds if _any_ target (worktree or branch)
was searched successfully; individual failures are silently dropped. This is
deliberate — a corrupt repo somewhere under `~/src` shouldn't break every
search. `--strict` fails on any partial error; `--debug` prints suppressed
diagnostics; when _nothing_ succeeded the command fails without extra noise
(the `SearchFailed` marker error suppresses the generic error line).

## Global behavior

- Exit codes: `0` success, `1` any failure. Nothing fancier.
- `--color` (from `clap-color-flag`, global) picks the output mode:
  `auto` (default) decorates only when stdout is a tty and `NO_COLOR` is
  unset; `always` forces decoration (e.g. for `fzf` previews, following bat);
  `never` forces the plain piped contract. Decoration and color are one
  switch — there is no colored-but-plain or table-but-colorless mode.
- Runtime dependencies: `git` and `rg` (with PCRE2) on `PATH`. Missing tools
  surface as ordinary errors; we don't preflight-check for them.

## Architecture

```
src/
  main.rs              Cli struct, parse, dispatch, exit handling — thin
  git.rs               shared plumbing: repo discovery, unique_branches, path_from_git
  commands/
    mod.rs             top-level Command enum + dispatch
    repos/
      mod.rs           Repos subcommand enum + dispatch, shared jobs() helper
      sort.rs          SortArgs + run() + sort-only helpers
      search.rs        SearchArgs + run() + search-only helpers, SearchFailed
tests/
  cli.rs               black-box integration tests against the built binary
```

One module per command; the module owns its `Args` struct and `run()`.
Parents own the `Subcommand` enum and the match. Code shared by two or more
commands moves up (`git.rs`, `repos::jobs`); code used by one command stays in
that command's file.

### Adding a verb to an existing noun

1. Create `src/commands/repos/<verb>.rs` with a `pub struct <Verb>Args`
   (`#[derive(Args)]`) and `pub fn run(args: <Verb>Args) -> Result<()>`.
2. Add a variant to `ReposCommand` in `src/commands/repos/mod.rs` with a
   doc-comment (it becomes the `--help` text) and a match arm.
3. Add black-box tests to `tests/cli.rs` covering the happy path, the output
   format, and the failure/exit-code behavior.

### Adding a new noun

Same recipe one level up: `src/commands/<noun>/` with its own `mod.rs`,
subcommand enum, and verb modules; one variant + arm in `src/commands/mod.rs`.

## Testing convention

Tests are integration-only: build the binary, run it against throwaway repos
in a `tempfile` dir, assert on stdout/stderr/exit code. This pins the _user
contract_ (output format, failure semantics) rather than internals, which is
exactly what must not break. Test names read as specs:
`search_strict_should_fail_on_a_partial_failure`.

## Non-goals

- Configuration files, env-var config, or persistent state.
- Windows-first polish (paths from git are lossy off Unix; acceptable).
- Decorations in piped output — scripts always get the plain contract.
- Theme/style configuration (bat's `--theme`/`--style`); one look is enough.
- Library use — this is a binary crate; nothing here is a public API.
