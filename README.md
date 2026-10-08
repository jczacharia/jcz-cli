# jcz

Fast personal command-line utilities. Intended usage, behavior contracts, and
architecture live in [DESIGN.md](DESIGN.md).

```sh
cargo install --path . --locked
```

Git and ripgrep with PCRE2 support are the runtime dependencies.

```sh
jcz repos sort [ROOT]                         # source LOC, ROOT defaults to .
jcz repos sort [ROOT] --recent-file
jcz repos sort [ROOT] --recent-commit
jcz repos sort [ROOT] -b --size               # largest branch per repository
jcz repos sort [ROOT] -b 4 --size             # four largest branches per repository
jcz repos sort [ROOT] -j 8                    # cap repository workers
```

```sh
jcz repos search [ROOT] -P "<PATTERN>"
jcz repos search [ROOT] -P "<PATTERN>" -g "<GLOB>"
jcz repos search [ROOT] -P "<PATTERN>" -g "<GLOB>" -b
jcz repos search [ROOT] -P "<PATTERN>" -b "<BRANCH_PATTERN>"
jcz repos search [ROOT] -P "<PATTERN>" -b --no-cwd
jcz repos search [ROOT] -P "<PATTERN>" --all      # every commit, reflog, lost commits, messages
```

Search failures stay hidden and the command succeeds when any target was
searched successfully. Use `--strict` to fail on partial errors and `--debug`
to print their diagnostics.
