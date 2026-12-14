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

- **Ollama's own not-found** (`{"error":"model '…' not found"}`): the model
  is missing and is excluded, as in #1052. The message (`error`, or
  `error.message` when wrapped) must be Ollama's wording with the exact id
  asked about, in either quote. A proxy's generic `{"error":"Not Found"}`
  does not count, and neither does a route-level not-found that happens to
  contain a short id.
- **Any other 404**: there is no capability information for the model, for
  example a gateway whose backend has no `/api/show`, or a rewritten error.
  - Once the endpoint is decided, the model is listed unverified: neither
    routed nor refused.
  - It lends and borrows no tools verdict through its weights, on verified
    and unverified refreshes alike, and its own tag is not promoted beside a
    routed model.
  - An unverified refresh with that answer moves a model the older listing
    routed or refused to unverified too.
  - The listing still verifies. A non-mesh source with such a model
    therefore keeps serving its proven models and their runtime state, and is
    not polled at the failure-retry rate.
  - Only a 404 means this. Other statuses, such as 401 or 403, still leave
    the refresh unverified, as before.
  - A later answer that the model lacks tools takes it out of the unverified
    ones.
- **A body longer than about 4 KiB** is not Ollama's one-line answer (an HTML
  error page, say), so no more of it is read and it means no capability
  information. An endpoint whose every lookup is such a page still has no
  capability endpoint and lists everything it serves.
- **A body cut off mid-read**: the lookup counts as failed.

With no successful lookup, these 404s still count toward the endpoint-wide
decision that there is no capability endpoint, as before. The test stub's 404
for a missing model now carries Ollama's real body.

Ids are matched exactly. An interim revision treated `foo` and `foo:latest`
as one model. Review showed that is wrong here: an unverified model is often
not an Ollama one (an MLX model, for example), so `foo:latest` is a
different, unserved id. Folding the two also stripped a separately verified
`foo:latest` of its route. Ollama's not-found names the id it was asked
about, so exact matching loses nothing there.

## Declined review findings

- **Rewritten 404 bodies.** A proxy that rewrites 404 bodies leaves a model
  it deleted listed unverified rather than refused. The model is listed only
  because that endpoint's own `/v1/models` lists it, and Ollama does not list
  a deleted model. Using `/api/tags` membership as the evidence would refuse
  the Studio fast route's MLX models again, which `/api/tags` does not carry.
  This was raised twice; the reasoning stands both times.
- **Renamed models.** A review suggested matching a renamed model, such as a
  mesh route id the backend knows by another name. Discovery asks
  `/api/show` about the id the endpoint's own `/v1/models` listed, so the
  backend's not-found names that id.
- **Differently named tags on the same weights.** A tag that differs from a
  no-information model's id (such as `foo:latest` beside `foo`) and shares a
  routed model's weights follows the existing rule: a route is a set of
  weights, and those weights proved tools.

## Validation

- `cargo test -p ocean-daemon --bin ocean-daemon local_model_discovery`: 41
  passed on two runs. This includes the new
  `only_ollamas_not_found_refuses_a_model`:
  - A gateway shows one model and answers a plain 404 for a second, a proxy's
    `{"error":"Not Found"}` for a third, a route-level not-found for a model
    named `show`, and Ollama's not-found, bare and wrapped, for two more. The
    second shares the first's weights in `/api/tags`.
  - For mesh and OpenAI-compatible sources alike, the listing verifies: the
    first is routed, the second, third and `show` are unverified, and the
    last two are refused.
  - A 403 keeps the refresh unverified. A 404 body over the cap means no
    information, and an endpoint whose every lookup is a long HTML 404 lists
    everything it serves.
  - A later no-tools answer takes a model out of the unverified ones.
  - On an unverified refresh, a no-information model borrows no verdict from
    a sibling without tools on its weights. A model the older listing routed
    or refused moves to unverified, without its old tag on routed weights.
  - Ollama's not-found is recognised in either quote for the exact id, and a
    route's own not-found is not.
  - Each new assertion failed with its fix undone.
  - #1052's `a_model_missing_from_api_show_is_excluded_and_checked_again`
    still passes.
- `cargo test -p ocean-daemon --bin ocean-daemon` with `TMPDIR` on disk:
  1329 of 1333 passed. The other four are home-boundary tests that need a
  temp dir outside home; run with `/tmp`, they passed. This host's `/tmp` is
  a nearly full tmpfs, which is why the suite ran with `TMPDIR` on disk.
- `cargo clippy -p ocean-daemon --all-targets`: nothing on the changed lines.
- Live: the fast route answers `/api/show` with 200 and tools for
  `bench-inkling2-mini-nvfp4`, and a plain 404 for both `qwen4-uncensored`
  models. The pinned tool turn above passed.
