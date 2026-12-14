date: 2026-12-14
time: 05:32 UTC
agent: ocean-codex (Ocean openai-codex/gpt-6.2-sol)
worktree: factory/1019-refresh-endpoint-discovery-when-ef9f4f
type: fix
area: Ocean daemon model preload discovery and outcome logging

The preload task now uses the existing `LocalModelDiscovery::refresh_now` on
its source after either success or failure, before releasing the per-root slot.
Added stub-Ollama coverage for local and mesh sources with fresh discovery
caches: successful loads become loaded immediately, failed generates stay
unloaded and log failure, and both outcomes re-list without cache expiry.
Updated the endpoint reference, architecture, and owning devlog contracts.

Review follow-up: retained the preload result, refreshed source discovery, then
logged success or sanitized failure. The outcome message now marks completion
of the discovery refresh attempt. Strengthened the local/mesh regression for
both success and failure to check the listing count synchronously when the
outcome is logged, rather than only after the task releases its slot.

Validation (from `platform/ocean-os`):
- `cargo test --locked -p ocean-daemon --bin ocean-daemon model_load`: 17 passed.
- `cargo test --locked -p ocean-daemon --bin ocean-daemon local_model_discovery`:
  31 passed.
- `cargo fmt -p ocean-daemon -- --check`: passed.
- `cargo clippy --locked -p ocean-daemon --bin ocean-daemon --no-deps`:
  passed with existing warnings outside the changed code.
- Strict `cargo clippy --locked -p ocean-daemon --bin ocean-daemon -- -D warnings`
  is blocked by four existing needless-borrow diagnostics in
  `ocean-providers/src/lib.rs` (481, 3137, 3429, 3487).
Review follow-up validation (from `platform/ocean-os`):
- `cargo test --locked -p ocean-daemon --bin ocean-daemon model_load`:
  17 passed, 0 failed.
- `cargo fmt -p ocean-daemon -- --check`: passed.
- `cargo clippy --locked -p ocean-daemon --bin ocean-daemon --tests --no-deps`:
  passed with existing warnings outside this change.

Ledger review: consolidated the two branch-local entries into this entry;
merged history is untouched. Agent: ocean-codex. A Python ledger integrity
check passed (one added event for this branch, required metadata and both
validation records retained). No runtime or test code changed in this review.

Full-suite execution is deferred to PR CI as requested. No dependencies changed.

Shared-root follow-up (consolidated branch-local entry):
Addressed the duplicated review finding once: endpoint resolution captures all
configured discovery sources matching the target's normalized Ollama generate
URL. After success or failure, preload refreshes the target and those aliases
before logging the outcome and releasing the admission slot. Other roots are
excluded. Updated the owning daemon contract.

Expanded the existing regression to prime both local and mesh cache entries
for the same server, including dot-segment and trailing-slash URL aliases.
For loads initiated through either route, both entries immediately report the
successful load or remain unloaded on failure, with refreshes complete before
the outcome log and no additional discovery I/O on the following read.

Validation (from `platform/ocean-os`):
- `cargo test --locked -p ocean-daemon --bin ocean-daemon model_load`:
  17 passed, 0 failed.
- `cargo fmt -p ocean-daemon -- --check`: passed.
- `cargo clippy --locked -p ocean-daemon --bin ocean-daemon --tests --no-deps`:
  passed with existing warnings outside the changed code.
- `git diff --check`: passed.

No dependencies changed. Full-suite execution remains delegated to PR CI.

Concurrency review: deduplicated refreshes by discovery's exact provider/trimmed
URL key and bounded them to four concurrent attempts, all awaited before the
outcome log and slot release. Added a duplicate mesh-name regression and a
six-entry delayed-listing regression covering concurrency and its bound.
Validation for this review (from `platform/ocean-os`):
- `cargo test --locked -p ocean-daemon --bin ocean-daemon model_load`:
  18 passed, 0 failed.
- `cargo fmt -p ocean-daemon -- --check`: passed.
- `cargo clippy --locked -p ocean-daemon --bin ocean-daemon --tests --no-deps`:
  passed with existing warnings outside the changed code.
- `git diff --check`: passed.
Only the original branch-local event remains; no event on `origin/main` changed.
