# Unit-test ollama_runner_matches in ocean-protocol local_context.rs (#1530)

- worktree: factory/1530-ocean-protocol-local-context-rs-9cbf8f
- date: 2026-12-17
- time: 23:07 UTC
- agent: glm-studio (claude sonnet)
- type: test
- area: platform/ocean-os/crates/ocean-protocol
- validation: `cargo test --locked -p ocean-protocol ollama_runner_matches` (from platform/ocean-os)

Added ollama_runner_matches_name_or_model_after_canonicalization to local_context.rs's
test module; it calls ollama_runner_matches directly with serde_json::json! entries:
a match on "name" alone and on "model" alone; case, registry, `library/` and
`:latest` differences still match ("registry.ollama.ai/library/Qwen:latest" vs
"qwen"); a custom namespace ("acme/qwen" vs "qwen") does not match in either
direction; an entry with neither key, or non-string "name"/"model" values,
returns false. No production lines changed; rustfmt clean on the package.
