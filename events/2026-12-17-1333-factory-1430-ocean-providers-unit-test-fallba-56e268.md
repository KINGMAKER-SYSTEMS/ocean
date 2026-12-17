# Unit-test fallback_order and is_local_provider in ocean-providers lib.rs (#1430)

- worktree: factory/1430-ocean-providers-unit-test-fallba-56e268
- date: 2026-12-17
- time: 13:33 UTC
- agent: glm-rt (claude sonnet)
- type: test
- area: platform/ocean-os/crates/ocean-providers
- validation: `cargo test --locked -p ocean-providers --lib fallback_order`

Added `fallback_order_treats_unset_empty_and_blank_as_default` (unset,
`""` and `" , ,"` return DEFAULT_FALLBACK_ORDER; `" a , ,b "` returns
`["a","b"]`) and `is_local_provider_covers_only_ollama_llamacpp_and_mesh`
(true for Ollama/LlamaCpp/Mesh, false for ClaudeCode and DeepSeek) to
lib.rs's test module. No production lines changed.