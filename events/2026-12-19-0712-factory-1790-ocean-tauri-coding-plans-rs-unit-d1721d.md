# ocean-tauri coding_plans.rs unit tests for PlanRoute::parse (#1790)

- worktree: factory/1790-ocean-tauri-coding-plans-rs-unit-d1721d
- date: 2026-12-19
- time: 07:12 UTC
- agent: glm-rt (claude sonnet) on rt-server-2 (factory run ocean-1790-d1721d, attempt 1)
- type: test
- area: apps/ocean-surface/crates/ocean-tauri
- validation: `cargo test --locked -p ocean-tauri coding_plans::tests` (from
  `apps/ocean-surface/crates/ocean-tauri`, ignored `dist/index.html` stub
  present; this host lacks the GTK/webkit dev libs, so it ran in a disposable
  labelled `rust:1.97.0-slim-bookworm` docker container with the repo mounted)
  passed: 4 passed, 0 failed, 131 filtered out; `cargo fmt --check -p
  ocean-tauri` clean on the host; `cargo clippy --locked -p ocean-tauri
  --lib --tests` exited 0 with only the pre-existing ocean-providers rustls
  deprecation warning.

Test-only change to `crates/ocean-tauri/src/coding_plans.rs`: added
`parse_accepts_a_64_byte_alphabet_id_and_refuses_off_alphabet_ids` to the
existing `#[cfg(all(test, unix))] mod tests`, calling `PlanRoute::parse`
directly. It accepts a 64-byte id spanning the full `[A-Za-z0-9_-]` alphabet
on both the provider and attempt surfaces of `login_poll` (pinning the
variant, `Method::Get` and the `/v1/auth/providers/.../login/...` path), and
refuses empty, 65-byte, `/`, `.`, `..`, `%`-encoded, space and non-ASCII ids
on both the `login_start` provider and `login_poll` attempt surfaces. The
five kind shapes, unknown kinds, and mismatched extra ids were already pinned
by `only_the_five_contract_shapes_can_be_built`; no production lines changed.
The surface devlog's coding-plans verification bullet now names the direct
`PlanRoute::parse` alphabet-boundary tests.
