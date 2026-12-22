# List extensions and show their runtime status

- Date/time: 2026-12-22 16:19
- Agent: claude (claude-opus)
- Branch/ref (worktree): feat/extension-list-status
- Type: feature
- Area: ocean-daemon, ocean-cli, docs
- The daemon could only describe an extension whose id was already known, and nothing showed whether its services run. `GET /v1/extensions` now lists every extension with its source, digest, trust and enablement plus the state revision, all from one read. `GET /v1/extensions/{id}/status` returns the status the supervisor already holds in memory; it starts and probes nothing. List, inspect and doctor also carry that status as `runtime`, for their own package only.
- While a writer holds the registry, the list route answers 503 with `retryable: true`. Inspect and doctor answer as before.
- `ocean-rs extension list` and `ocean-rs extension status ID` print the daemon's JSON; a busy list is asked for up to five times. The help for `init` and `validate` says that they are for tool plugins and that an installable package needs an `ocean-extension.toml`.
- The router now has 164 routes, and the operator guide and architecture text say so.
- Moved onto a newer main, which now finishes or undoes interrupted extension changes at startup. The one conflict was in the ocean-daemon devlog; both texts are kept. A comment next to the supervisor start said that no status route exists; it is corrected.
- Validation: the new tests failed before the change (4 of 4 in ocean-daemon, 3 of 3 in ocean-cli) and pass now. After the move: `cargo test --locked -p ocean-daemon` with an empty home folder and four test threads (1,622 unit and 59 integration tests passed, 1 ignored); `cargo test --locked -p ocean-cli` (41 tests); clippy without findings in the changed files; format check for both crates; `cargo xtask docs-check`; the `registry-portability-check` build; the list and status commands against a throwaway daemon, including a held registry lock.
