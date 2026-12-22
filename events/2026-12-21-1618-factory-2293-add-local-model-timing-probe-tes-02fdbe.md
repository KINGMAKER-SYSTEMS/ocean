# Local model timing probe test

- worktree: factory/2293-add-local-model-timing-probe-tes-02fdbe
- date: 2026-12-21
- time: 16:18 EST
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: test
- area: platform/ocean-os/crates/ocean-protocol tests/local_timing_probe.rs (#2293, part of #2263)
- validation: `cargo test -p ocean-protocol --test local_timing_probe` (3 passed, 1 ignored); `rustfmt --check` on the file.

Ported the timing probe from `ec/local-contention-evidence`. `probe_real_local_model` is `#[ignore]`d and needs `OCEAN_TIMING_URL` and `OCEAN_TIMING_MODEL`, so CI never needs a model; it times 6 short requests and reports how many ran together. Stub-server tests check the probe itself. The ocean-protocol AGENTS.md note is left out: it would describe the `OCEAN_LOCAL_FIRST_TOKEN_SECS` first-token contract, which is not on main yet (the openai.rs lane), so it would conflict with that lane.
