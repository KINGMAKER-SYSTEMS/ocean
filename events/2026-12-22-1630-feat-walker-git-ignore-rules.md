# Let the walker follow Git's ignore rules

- Date/time: 2026-12-22 16:30
- Agent: claude (claude-opus)
- Branch/ref (worktree): feat/walker-git-ignore-rules
- Type: feature
- Area: ocean-walker
- The walker's ignore rules differ from those of the `ignore` library, which the agent's `grep` uses. `WalkOptions` and `WalkRequest` now have `ignore_rules`. `IgnoreRules::Donor` is the default and changes nothing. `IgnoreRules::Git` returns what `ignore::WalkBuilder` returns with its defaults, leaving out `.git`.
- With the Git rules, `.gitignore` and `info/exclude` count only inside the nearest repository, `.ignore` files count in every parent folder, a linked worktree uses the exclude file of its main repository, a rule can bring back a hidden entry, and a parent rule that covers the start folder stays. Callers must pass a resolved path.
- Nothing uses the new rules yet; `ocean-search` keeps the default.
- Validation: the nine new tests failed with the option in place but without its behavior, and pass now; they compare the serial and the parallel walk with `ignore::WalkBuilder`. `cargo test --locked -p ocean-walker -p ocean-search` (198 passed, 3 ignored); `cargo test --locked -p ocean-runtime --test search_parity`; clippy with warnings denied and the format check for both crates; `cargo xtask docs-check`. A throwaway test compared 2,200 random folder trees with the library from every folder in them, without a difference.
