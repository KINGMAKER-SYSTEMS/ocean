# A route without Ollama endpoints gets its listed serving context

- worktree: `claude/mesh-served-context-window`
- date: 2026-12-14
- time: 12:48 UTC
- agent: claude
- type: fix
- area: platform/ocean-os/crates/ocean-protocol (local context probe)

## What and why

At the start of each turn, a local or mesh route with no
`OCEAN_LOCAL_CONTEXT_WINDOWS` entry gets its context window from
`backend_context_window`. That probe only knew Ollama's endpoints: the
configured context from `/api/show`, then the loaded runner from `/api/ps`.
An MLX or vLLM server behind a route answers both with 404, so the session
fell to the mesh default of 16,384 tokens.

The Studio's fast route is such a server. Its `/v1/models` lists
`qwen4-uncensored:35b-a3b-q4km` with `max_model_len: 1048576`. Discovery
already reads that field as the serving context and the picker labels the
route from it. Before this change, a session on that route got these
context windows, measured from `turn_finished.context_usage.context_window`:

- on four of the five daemons, which set no window for it: 16,384 tokens;
- on the one daemon that sets the window by hand: 1,048,576 tokens.

At 16,384 tokens a tool session compacts after a few file reads.

When neither Ollama endpoint gives a context, the probe now reads the
route's `/v1/models` and takes `max_model_len` for exactly the wire id:

- Ollama's own reports still come first. Ollama's listing has no
  `max_model_len`, so an Ollama route behaves as before.
- Only the exact id counts, and a missing or out-of-range length gives no
  context, as before.
- An explicit `OCEAN_LOCAL_CONTEXT_WINDOWS` entry still wins.
- The request is bounded like the other two: 750 ms, 1 MiB, no redirects.

A missing `/api/ps` no longer ends the probe early, which is what let the
listing be read at all.

## Validation

- `cargo test --locked -p ocean-protocol --lib local_context`, with two new
  tests against a local HTTP server that records the requests:
  - `a_route_without_ollama_endpoints_reads_its_listed_serving_context`:
    - A server that 404s both Ollama endpoints gives 1,048,576 for the
      listed id, on mesh and Ollama routes.
    - It gives nothing for an id differing in case, a prefix, an entry
      without a length, a length over `u32`, an unlisted id and a broken
      listing.
    - Each lookup asks `/api/show`, `/api/ps`, then `/v1/models`, and a
      hosted route asks nothing.
  - `ollamas_own_context_reports_come_before_the_listing`:
    - A loaded runner's context wins, and the listing is never requested.
    - A configured `serving_context_length` wins, and neither later
      endpoint is requested.
- `cargo clippy --locked -p ocean-protocol --all-targets -- -D warnings` and
  `cargo fmt --check`.
