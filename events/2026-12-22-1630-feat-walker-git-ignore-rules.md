# Let the walker follow Git's ignore rules

- Date/time: 2026-12-22 16:30
- Agent: claude (claude-opus)
- Branch/ref (worktree): feat/walker-git-ignore-rules
- Type: feature
- Area: ocean-walker
- The walker's ignore rules differ from those of the `ignore` library, which the agent's `grep` uses. `WalkOptions` and `WalkRequest` now have `ignore_rules`. `IgnoreRules::Donor` is the default and changes nothing. `IgnoreRules::Git` returns what `ignore::WalkBuilder` returns with its defaults, leaving out `.git`.
- With the Git rules, `.gitignore` and `info/exclude` count only inside the nearest repository, `.ignore` files count in every parent folder, a linked worktree uses the exclude file of its main repository, a rule can bring back a hidden entry, and a parent rule that covers the start folder stays. Callers must pass a resolved path.
- Nothing uses the new rules yet; `ocean-search` keeps the default.
- Where the disk ignores case, as on most Macs, the library also reads a `.GITIGNORE` or `.IGNORE` file and sees `.GIT` and `.JJ` as repositories. The walker missed these names below the start folder; with the Git rules it now finds them. The default rules still compare the exact names.
- Validation: nine of the ten new tests failed with the option in place but without its behavior, and the tenth, on names in another case, failed before that correction. All pass now, on a disk that ignores case and on one that respects it. They compare the serial and the parallel walk with `ignore::WalkBuilder`. `cargo test --locked -p ocean-walker -p ocean-search` (199 passed, 3 ignored); `cargo test --locked -p ocean-runtime --test search_parity`; clippy with warnings denied and the format check for both crates; `cargo xtask docs-check`. Throwaway tests compared 3,100 random folder trees with the library from every folder in them, 900 of them with names in mixed case, without a difference.
