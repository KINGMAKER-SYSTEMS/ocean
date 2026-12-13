# Parse Ollama served quantization and fixed context

- date: 2026-12-13
- time: 03:33 UTC
- worktree: factory/888-parse-served-quant-and-fixed-oll-611883
- agent: codex-rt (codex)
- type: fix
- area: platform/ocean-os (ocean-protocol)

Normalize the reported quantization from Ollama model metadata or details.
Require a valid explicit context setting and preserve serving-context priority
and the native limit for legacy overrides. Repair the unsigned tool-call test
fixture so the package test target compiles.

Validation: `cargo test -p ocean-protocol` passed (242 tests).
`cargo fmt -p ocean-protocol --check` and
`cargo clippy -p ocean-protocol --all-targets --locked` passed.
