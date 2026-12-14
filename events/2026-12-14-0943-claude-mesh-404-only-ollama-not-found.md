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
  be Ollama's own wording, `model '<id>' not found`, with either quote and
  `:latest` implied. A proxy's generic
  `{"error":"Not Found"}` does not count, and neither does a route-level
  not-found that happens to contain a short id.
- Any other 404 means there is no capability information for the model, for
  example a gateway whose backend has no `/api/show`, or a rewritten error.
  Once the endpoint is decided, the model is listed unverified: neither routed
  nor refused. It lends and borrows no tools verdict through its weights, on
  verified and unverified refreshes alike, and no Ollama tag of it (`foo` or
  `foo:latest`) is promoted beside a routed model. An unverified refresh with
  that answer moves a model the older listing routed or refused to unverified
  too, and drops its old `:latest` tags while `/api/tags` is silent.
  `ocean-providers` treats an unverified `foo` and `foo:latest` as one model,
  so selecting either is unverified, the picker hides neither, and a bare
  `foo:latest` finds the qualified route. The listing still verifies, so a non-mesh source with such a
  model keeps serving its proven models and their runtime state, and is not
  polled at the failure-retry rate. Only a 404 means this: other statuses,
  such as 401 or 403, still leave the refresh unverified, as before. A later
  answer that the model lacks tools takes it out of the unverified ones.
- A body cut off mid-read is a failed lookup. At most about 4 KiB of the
  body is read; Ollama's answer is one short line.

With no successful lookup, these 404s still count toward the endpoint-wide
decision that there is no capability endpoint, as before. The test stub's 404
for a missing model now carries Ollama's real body.

## Declined review finding

A proxy that rewrites 404 bodies leaves a model it deleted listed unverified
rather than refused. The model is listed only because that endpoint's own
`/v1/models` lists it, and Ollama does not list a deleted model. Using
`/api/tags` membership as the evidence would refuse the Studio fast route's
MLX models again, which `/api/tags` does not carry.

A further review suggested matching a renamed model, such as a mesh route
id the backend knows by another name. Discovery asks `/api/show` about the
id the endpoint's own `/v1/models` listed, so the backend's not-found names
that id. Another review raised rewritten 404 bodies again (an HTML page
from a proxy in front of Ollama); the reasoning above stands.

## Validation

- `cargo test -p ocean-daemon --bin ocean-daemon local_model_discovery`: 41
  passed on two runs. This includes the new
  `only_ollamas_not_found_refuses_a_model`. A gateway shows one model and
  answers a plain 404 for a second, a proxy's `{"error":"Not Found"}` for a
  third, a route-level not-found for a model named `show`, and Ollama's
  not-found, bare and wrapped, for two more. In `/api/tags`, the second and a
  `:latest` tag of the third share the first's weights. For mesh and OpenAI-compatible sources alike, the
  listing verifies: the first is routed, the second, third and `show` are
  unverified, and the last two are refused. A 403
  keeps the refresh unverified, and a later no-tools answer takes a model out
  of the unverified ones. On an unverified refresh, a no-information model
  borrows no verdict from a sibling without tools on its weights, and a model
  the older listing routed or refused moves to unverified, without its old
  `:latest` tag while `/api/tags` is silent. Ollama's not-found is
  recognised in either quote and with `:latest`, and a route's own
  not-found is not. Each new assertion failed with its fix undone. #1052's
  `a_model_missing_from_api_show_is_excluded_and_checked_again` still passes.
- `cargo test -p ocean-daemon --bin ocean-daemon`: every test passed in one
  of two runs, and none of the failures are in discovery. This host's `/tmp`
  is a nearly full tmpfs. On the final head, run there, 1299 passed and 34
  that write temp files failed on space; rerun with `TMPDIR` on disk, those
  34 passed. A full run with `TMPDIR` on disk on the previous head passed
  1329. Its other four are home-boundary tests that need a temp dir outside
  home, and they passed in the `/tmp` run.
- `cargo test -p ocean-providers`: 145 and 6 passed. The extended
  `a_mesh_model_whose_lookup_has_not_completed_is_not_refused` checks that an
  unverified `mlx-model` selected as `mlx-model:latest` is unverified and
  keeps its route, that a bare `mlx-model:latest` finds its qualified route,
  and that `mlx-model:7b` is not served.
- `cargo clippy -p ocean-daemon -p ocean-providers --all-targets`: nothing on
  the changed lines.
- Live: the fast route answers `/api/show` with 200 and tools for
  `bench-inkling2-mini-nvfp4`, and a plain 404 for both `qwen4-uncensored`
  models. The pinned tool turn above passed.
