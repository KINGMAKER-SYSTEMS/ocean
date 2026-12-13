time: 2026-12-13 10:17 EST
date: 2026-12-13
agent: codex
worktree: factory/889-cache-capabilities-keyed-by-weig-986418
type: fix
area: Ocean daemon local model discovery

Key cached Ollama capabilities by the currently served weights digest and retain show-reported quantization and context metadata for every listed model.
Validation: `cargo test -p ocean-daemon --bin ocean-daemon local_model_discovery::tests` passed (24 tests); the requested `--lib` target does not exist for this binary-only package.
