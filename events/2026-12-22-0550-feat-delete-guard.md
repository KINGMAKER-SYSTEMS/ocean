```
time:      [05:50] [12-22-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/delete-guard
type:      [feature-request]
area:      [backend]

Ocean's bash tool now refuses to delete protected home folders in every permission mode, because one mistaken rm, mv, find or rsync could erase a user's logins and settings and skip_all never asks. The daemon creates a private folder with guard programs named after rm, unlink, mv, find and rsync, which are its own executable, and puts it first on the search path of every bash call; each one checks its targets after the shell has expanded them, then refuses or runs the real program. Refusals come back as a tool error, are recorded without command text in delete-guard.jsonl, and are counted in the new delete_guard part of /health. When the guard does not work, bash refuses every command. [delete_guard] in ocean.toml adds protected folders, OCEAN_DELETE_GUARD=off at daemon start turns the guard off, and both updaters treat a new version whose guard is broken as a failed update. The rules, settings and limits are in platform/ocean-os/docs/OPERATIONS.md, "Delete guard". Validation on macOS with /bin/bash and Homebrew bash: cargo test --locked -p ocean-daemon --test delete_guard (26 passed), cargo test --locked -p ocean-runtime --lib tools:: (296 passed), tools_smoke bash (6 passed), m2a_characterization (12 passed), m2b_command_minimization (1 passed), ocean-agent config tests (26 passed), ops/test_update_ocean_daemon.py (38 passed), ops/test_ocean_update.py (22 passed), cargo fmt --check, clippy for the three crates, and cargo xtask docs-check. The guard was type-checked for Linux but not run there.
_________________________________________________________________________________
```
