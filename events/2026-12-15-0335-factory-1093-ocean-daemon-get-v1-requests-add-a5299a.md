time: 2026-12-15 03:35 UTC
agent: ocean-antigravity (Ocean antigravity/gemini-4-neon-high)
worktree: factory/1093-ocean-daemon-get-v1-requests-add-a5299a
type: feature
area: Ocean OS ocean-daemon GET /v1/requests query filters

Added backward-compatible optional query parameters (`state`, `id`, and `limit`)
to `GET /v1/requests` in `platform/ocean-os/crates/ocean-daemon/src/main.rs`:
- `state` accepts `active` (non-terminal), `terminal`, or any exact
  `RequestState` wire name (`queued`, `running`, `waiting_for_permission`,
  `cancelling`, `cancelled`, `completed`, `errored`).
- `id` performs an O(1) exact request UUID lookup (0 or 1 record), composable
  with `state`.
- `limit` caps returned records to the newest `limit` matching entries
  (descending `started_at`, matching `requests_snapshot`).
- Unfiltered `GET /v1/requests` preserves the exact existing snapshot behavior
  and `{ok, requests, error}` wire shape.
- Invalid `state`, malformed `id`, non-positive/non-integer `limit` (including
  `limit=0`), or malformed query strings return `400 Bad Request` with
  `{ok: false, requests: [], error: ...}`.

Added 5 focused router-level tests covering unfiltered parity, `state`, `id`,
`limit`, combined filters, and 400 validation errors.

Validation: cargo fmt --manifest-path platform/ocean-os/Cargo.toml -p ocean-daemon -- --check,
cargo clippy --manifest-path platform/ocean-os/Cargo.toml --locked -p ocean-daemon --bin ocean-daemon,
cargo test --manifest-path platform/ocean-os/Cargo.toml --locked -p ocean-daemon requests (12 passed),
cargo test --manifest-path platform/ocean-os/Cargo.toml --locked -p ocean-daemon --bin ocean-daemon router_contract (9 passed).
