# Let ocean-search search large folders and deliver every match

- worktree: feat/search-every-match
- date: 2026-12-22
- time: 19:34 UTC
- agent: Claude Opus 5.6
- type: feature-request
- area: ocean-os ocean-search
- validation: on macOS: `cargo test --locked -p ocean-search -p ocean-walker` (225 passed, 3 ignored); `cargo test --locked -p ocean-runtime --test search_parity` (4 passed, 1 ignored); clippy with warnings denied and the format check for both crates; `cargo xtask docs-check`. Against a simple stand-in that turned the result of `search_path` into events, 9 of the 11 new tests failed. A throwaway test found the same results, errors and heartbeats for `search_path` before and after the change in 24,000 random searches. Throwaway visits of two 4 MiB files delivered every match: 2,097,152 matches in a file where every line matches, so without context lines, and 51,150 matches with 20 lines of context on each side. The whole test process, a debug build, had a peak memory footprint of 9 to 11 MB and 12 to 14 MB in three runs each.

`ocean-search` refused a folder with more than `max_global_items` files, and it kept a limited number of matches per file, so later matches of a file could not be reached. `SearchLimits.max_candidates` now sets the limit on files by itself, up to 1,000,000. Unset, `max_global_items` still does. A search over the new limit ends with an error that says to search a narrower folder.

The new function `visit_path_matches` passes every match to a callback in path order and ends each file with its number of matches. It ignores the offset and the limits on results. When a file has more matches or text than one window may keep for it, its rows are dropped and the file is opened again through the same checks when its turn comes; its matches are then passed on one at a time. An interruption is an error during both reads. `search_path` and `visit_path_matches` share one window loop. No product code uses the engine.
