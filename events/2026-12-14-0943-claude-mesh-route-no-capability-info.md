# Offer a model whose gateway has no capability information for it

- worktree: `claude/mesh-route-no-capability-info`
- date: 2026-12-14
- time: 09:43 UTC
- agent: claude
- type: fix
- area: platform/ocean-os/crates/ocean-daemon (local model discovery)

## What and why

The Studio's fast route is a proxy in front of two backends. It answers
`/api/show` for its Ollama-style model, and a plain 404
(`{"detail":"Not Found"}`) for its MLX models,
`qwen4-uncensored:35b-a3b-q4km` and `:long-context`. Those MLX models are
served, and they call tools: a direct tool request returned a `read` call in
0.55 s. They are the only working path to those weights, because the Studio's
main gateway answers 502 for them.

#1052 made any 404 after a successful lookup exclude the model. That turned
these served, tool-capable models from unverified into refused.

`show_capabilities` now reads the 404's body. Ollama's 404 names the model
(`{"error":"model '…' not found"}`): the model is still excluded, as in #1052.
Any other 404 says only that there is no capability information for that
model. Once some lookup on the endpoint has succeeded, such a model is
offered, the way a backend without a capability endpoint offers everything it
lists, and the listing verifies. With no successful lookup, the 404s still
count toward the endpoint-wide no-capability-endpoint decision, as before.

The test stub's 404 for a missing model now carries Ollama's real body.

## Validation

- `cargo test -p ocean-daemon --bin ocean-daemon local_model_discovery`: 41
  passed, including the new `a_model_without_capability_information_is_offered`
  (a gateway showing one model, a plain 404 for another and Ollama's not-found
  for a third: the first two are offered and the third is excluded, for mesh
  and Ollama sources) and #1052's
  `a_model_missing_from_api_show_is_excluded_and_checked_again`.
- `cargo test -p ocean-daemon --bin ocean-daemon`: 1329 of 1333 passed. The
  other four write temp files and failed only with "Disk quota exceeded" on
  this host's full `/tmp`; rerun with `TMPDIR` on disk, all four passed.
- `cargo clippy -p ocean-daemon --all-targets`: nothing on the changed lines.
- Live: the Studio's fast route answers `/api/show` 200 with tools for
  `bench-inkling2-mini-nvfp4` and a plain 404 for both `qwen4-uncensored`
  models, which return tool calls.
