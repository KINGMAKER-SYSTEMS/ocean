# Let ocean-search follow the grep tool's line and path rules

- worktree: feat/search-grep-rules
- date: 2026-12-22
- time: 18:28 UTC
- agent: Claude Opus 5.6
- type: feature-request
- area: ocean-os ocean-search
- validation: on macOS: `cargo test --locked -p ocean-search -p ocean-walker` (214 passed, 3 ignored); `cargo test --locked -p ocean-runtime --test search_parity`; clippy with warnings denied for the three crates; the format check; `cargo xtask docs-check`. With the options in place but without their behavior, 11 of the first 13 new tests failed; the other two hold what already worked. The tests for the three corrections after review failed before their fixes. The comparison test from before this change also passes unchanged, which shows that the defaults kept their results.

`ocean-search` found other lines and files than the agent's `grep`. Four new options select the rules of `grep`; their defaults keep the results as they were. `LineRule::RustLines` tests the lines of `str::lines()`, so a Windows line ending is no part of a line and a pattern with a line break is tested against one line at a time. `resolve_root` resolves the search path once, so a linked path is searched and the ignore rules come from its real folder. `ignore_rules` passes the walker's Git rules through, and `skip_node_modules: false` leaves `node_modules` to the ignore rules.

Every search now also counts folders that it could not read, and links to files, which the engine does not search. A folder that is gone or closed to the reader was skipped without a trace before; any other error on a folder ended the search. Both are now counted, and the search goes on. For the search root nothing changes except the count: any other error on it still ends the search.

A review led to three corrections: the error on the root just described, a search path that leads through a file is an error on macOS too, and `RustLines` finds lines ending in more than one carriage return when a pattern sets the regex flags `m` and `R`.

`tests/search_parity.rs` compares with these options set, and 16 of its listed differences are now recorded as the same. No product code uses the engine.
