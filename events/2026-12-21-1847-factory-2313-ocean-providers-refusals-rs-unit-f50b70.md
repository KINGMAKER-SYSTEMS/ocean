# Unit tests for RefusalProjection::for_config

- worktree: factory/2313-ocean-providers-refusals-rs-unit-f50b70
- date: 2026-12-21
- time: 18:47 EST
- agent: qwen4 (codex qwen4-35b-a3b)
- type: test
- area: platform/ocean-os/crates/ocean-providers/src/refusals.rs (#2313)
- validation: `cargo test -p ocean-providers for_config`; `cargo fmt -p ocean-providers --check`.

`RefusalProjection::for_config` was only reached through ProviderConfig readiness and had no direct unit coverage. New tests in refusals.rs build a ProviderConfig from the existing store fixtures and pin that an empty store yields None, a recorded refusal surfaces with its reason and ready_again_at for the matching credential account and model, and configs with another credential secret or model stay unaffected.
