# A test compares the grep tool with ocean-search

- worktree: test/search-parity
- date: 2026-12-22
- time: 13:26 UTC
- agent: Claude Opus 5.6
- type: feature-request
- area: ocean-os ocean-runtime tests, ocean-search and ocean-walker contracts
- validation: on macOS with an empty `HOME` and no Ocean settings: `cargo test --locked -p ocean-runtime`, including `search_parity`; `cargo clippy --locked -p ocean-runtime --all-targets --no-deps -- -D warnings`; `cargo xtask docs-check`. The ignored `real_folder` test was not run.

`tests/search_parity.rs` runs the live `grep` tool and the standalone `ocean-search` engine on the same small folders and compares the rows, the order of the files and of the lines in each file, the total and any reported failure. Each case is recorded as the same or as a listed difference with its reason and both results. A new difference fails the test, and so does a listed one that is gone. The test stops with a clear message when the temporary folder is inside a git repository, because some cases need one outside. The ignored `real_folder` test replays a private list of searches on a folder of your choice and prints only counts, times and causes.

Tests only. `ocean-runtime` gets `ocean-search` as a dev-dependency, and the crate contracts now allow exactly that. The runtime still must not depend on it.
