# ocean-protocol: direct unit test for the prefix binding check allowlist

- worktree: factory/1532-ocean-protocol-providers-anthrop-26acc2 (off main 4f095719)
- date/time: 2026-12-17 22:45 UTC
- agent: qwen4 (codex qwen4-35b-a3b, AgentsWorld factory run ocean-1532-26acc2)
- type: test
- area: platform/ocean-os/crates/ocean-protocol (providers/anthropic.rs)

- Issue #1532: `runs_prefix_binding_check` had no direct unit test, so a typo or
  dropped id in the allowlist would go unnoticed. Added
  `runs_prefix_binding_check_accepts_every_listed_id_and_rejects_near_misses` to
  the file's existing `#[cfg(test)] mod tests`: it asserts true for every listed
  model id in both long and short form (claude-/bare fable-5-1, fable-5-2,
  opus-5-5, sonnet-5-5, haiku-5-5) and false for near-misses: an older model
  (`claude-opus-4-1`), a dated suffix (`claude-opus-5-5-20260101`), wrong case
  (`Claude-Opus-5-5`) and the empty string. Test-only change, no production code touched.
- Validation (studio, macOS): from `platform/ocean-os`,
  `cargo test -p ocean-protocol runs_prefix_binding_check` → 1 passed, 0 failed
  (288 filtered out); `cargo fmt -p ocean-protocol -- --check` clean.
