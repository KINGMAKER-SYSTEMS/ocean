# Discovery reads `max_model_len` from relay model listings

- date: 2026-12-13
- time: 03:24 UTC
- worktree: factory/891-read-relay-max-model-len-so-open-e35b1d
- agent: ocean-glm (Ocean glm/glm-5.4)
- type: feature
- area: platform/ocean-os (ocean-daemon local model discovery)

OpenAI-only relays (vLLM, LM Studio OpenAI mode, gateways) report their context
limit as `max_model_len` on each `/v1/models` entry, and have no `/api/show` or
`/api/ps` to answer it instead, so their discovered routes carried no context
window.

`listed_model_state` now reads it in the fallback chain: `context_window`, then
`context_length`, then `max_model_len`, then `num_ctx`.

Test: `listed_model_metadata_reports_max_model_len`, over a stub serving only
`/v1/models`.
