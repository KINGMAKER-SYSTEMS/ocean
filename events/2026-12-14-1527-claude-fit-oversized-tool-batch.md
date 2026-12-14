# A local route cuts an oversized tool batch to fit its window

- worktree: `claude/fit-oversized-tool-batch`
- date: 2026-12-14
- time: 15:27 UTC
- agent: claude
- type: fix
- area: platform/ocean-os/crates/ocean-runtime (request trim)

## What and why

After #1056, a local route's trim fits the server's own token count. Its
budget still had one way out. When the newest round's own tool results are
larger than the budget, the trim keeps that call and its results whole
rather than send a result without its call, and the request goes over the
window.

A local server does not refuse such a request. Measured against the
Studio's GGUF models with a system prompt, a user instruction, one
assistant call and tool results of 24 KB each, sent straight to the chat
endpoint:

- two results: both models answer (`qwen38-oblit:27b-q4km` counts 17,463
  prompt tokens, `glm-4.7-flash-heretic:q4-k-m` 16,143);
- five results, over the 32,768-token window: `qwen38-oblit` fails with
  HTTP 500 "no user query found in messages"; `glm-4.7-flash` answers at
  32,202 prompt tokens.

The server drops the oldest messages to fit, the instruction first. Qwen's
chat template then finds no user message, and GLM answers without its task.

Live, on this daemon after #1056, the eight-file turn on
`mesh/qwen38-oblit:27b-q4km@studio` failed this way in its tenth round. The
model had asked for four reads at once, whose results come to about 24,500
estimated tokens, and the turn ended with "no user query found in messages"
after three retries.

On a local route (`ollama`, `llama-cpp`, `mesh`), when the trimmed request is
still over its budget, the request's tool-result text is now cut to the
largest per-part byte cap that fits. So the longest results are cut first and
short ones stay whole. Each cut part keeps its head and ends with a note: how
many bytes were shown, and to run the tool again on a smaller range for the
rest. Nothing else in the request changes, so the instruction and every
call/result pair stay. The transcript keeps every result whole; only that
request is cut. Other providers send the batch as before.

## Validation

Run on this box with one crate built (`ocean-runtime`):

- Unit tests in `agent_loop.rs`:
  - `fitting_cuts_the_longest_results_first_and_keeps_everything_else`: a
    40,000-byte and a 400-byte result over a 5,000-token budget. The request
    fits, the long result keeps its head and notes the cut, the short one and
    the instruction are untouched, and the call keeps both ids.
  - `fitting_leaves_a_request_within_budget_alone_and_cuts_to_notes_at_worst`:
    a request within budget is unchanged. When even empty results cannot
    fit, each result is cut to its note (on a multi-byte character boundary)
    and nothing else changes.
- End-to-end in `tests/agent_loop_e2e.rs`: one round asks for three 12,000-byte
  reads at once on an 8,000-token window.
  - `a_local_route_cuts_an_oversized_batch_to_fit_its_window` (`mesh`): the
    request after the batch fits window less reply and margin. It keeps the
    instruction and all three results, each starting with its own text and
    noting "of 12000 bytes are shown". The transcript keeps all 12,000 bytes
    of each.
  - `a_cloud_route_sends_an_oversized_batch_as_before` (`glm`): every result
    is sent whole.
- Mutation: switching the fitting off fails the local test, while the cloud
  test still passes.
- `cargo test -p ocean-runtime --no-fail-fast`: everything passes except the
  five unrelated tests recorded in
  `events/2026-12-14-1348-claude-keep-instruction-every-provider.md`.
- `cargo fmt --all -- --check`: clean. `cargo clippy -p ocean-runtime
  --all-targets`: no findings in the changed files.
- Live: the eight-file turn on `mesh/qwen38-oblit:27b-q4km@studio` runs after
  rollout. This event records only the failing run from before.
