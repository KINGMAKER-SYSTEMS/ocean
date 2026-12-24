# Close the gaps in the copies that a review found

- worktree: feat/ocean-copies
- date: 2026-12-24
- time: 19:20 UTC
- agent: claude (Claude Opus 5.6)
- type: review
- area: ocean-os ocean-store, ocean-cli, ocean-agent, ocean-daemon, docs
- validation: on Linux after the merge with main, `cargo test --locked` for ocean-store, ocean-cli, ocean-agent, ocean-daemon, ocean-tui and ocean-providers, `cargo check --locked --workspace`, `cargo xtask docs-check`, and `cargo clippy --all-targets -D warnings` for ocean-store, ocean-cli and ocean-providers; the new tests for links, names, profiles and the doctor fail without their fixes.

A copy missed things that people make or choose. It now has the skills, the profiles in `assistants` that tell the model which client it speaks through, the approval mode and the last model; `docs/OPERATIONS.md` names what stays out. Ocean read those profiles from `~/.config/ocean-rs` even with another `OCEAN_CONFIG_DIR`; it now reads them from the config folder in use, so they are in the copies of that Ocean. The copies of a config folder are found through a link too, and after the folder is lost, so a daemon always sees an unfinished restore. When two files need the same name in a copy, the one already in the copies keeps it, and an unchanged Ocean makes no new copy. `ocean doctor` no longer advises a restore for a database that the next start of the daemon repairs. A daemon with a temporary config folder needs its own `XDG_STATE_HOME`, or its copies stay behind: the rehearsal in `docs/OPERATIONS.md` and two CI scripts now set it.
