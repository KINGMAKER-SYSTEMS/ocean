# Only Ollama's not-found 404 refuses a model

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
`qwen4-uncensored:35b-a3b-q4km` and `:long-context`. Those MLX models serve
and call tools. A daemon on the current release, pinned to
`mesh/qwen4-uncensored:35b-a3b-q4km@studio-fast`, ran a tool turn end to end
in 7 s. The model is unverified there, so it is not refused. It is the only
working path to those weights, because the Studio's main gateway answers 502
for them.

#1052 made any 404 after a successful lookup refuse the model. Once daemons
take main, that would refuse these working models.

`show_capabilities` now reads the 404's body:

- Ollama's own answer names this model as not found
  (`{"error":"model '…' not found"}`). The model is missing and is excluded,
  as in #1052. The message (`error`, or `error.message` when wrapped) must
  carry the model's id, so a proxy's generic `{"error":"Not Found"}` does not
  count.
- Any other 404 means there is no capability information for the model, for
  example a gateway whose backend has no `/api/show`, or a rewritten error.
  Once the endpoint is decided, the model is listed unverified: neither routed
  nor refused. The listing still verifies, so a non-mesh source with such a
  model keeps serving its proven models and their runtime state, and is not
  polled at the failure-retry rate. Only a 404 means this: other statuses,
  such as 401 or 403, still leave the refresh unverified, as before. A later
  answer that the model lacks tools takes it out of the unverified ones.
- A body cut off mid-read is a failed lookup.

With no successful lookup, these 404s still count toward the endpoint-wide
decision that there is no capability endpoint, as before. The test stub's 404
for a missing model now carries Ollama's real body.

## Validation

- `cargo test -p ocean-daemon --bin ocean-daemon local_model_discovery`: 41
  passed on two runs. This includes the new
  `only_ollamas_not_found_refuses_a_model`. A gateway shows one model and
  answers a plain 404 for a second, a proxy's `{"error":"Not Found"}` for a
  third, and Ollama's not-found, bare and wrapped, for two more. For mesh and
  OpenAI-compatible sources alike, the listing verifies: the first is routed,
  the second and third are unverified, and the last two are refused. A 403
  keeps the refresh unverified, and a later no-tools answer takes a model out
  of the unverified ones. #1052's
  `a_model_missing_from_api_show_is_excluded_and_checked_again` still passes.
- `cargo test -p ocean-daemon --bin ocean-daemon`: 1328 of 1333 passed. The
  other five write temp files and failed only on this host's full `/tmp`.
  Rerun with `TMPDIR` on disk, all five passed.
- `cargo clippy -p ocean-daemon --all-targets`: nothing on the changed lines.
- Live: the fast route answers `/api/show` with 200 and tools for
  `bench-inkling2-mini-nvfp4`, and a plain 404 for both `qwen4-uncensored`
  models. The pinned tool turn above passed.
