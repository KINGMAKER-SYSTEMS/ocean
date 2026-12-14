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
short ones stay whole.

- **The count is what the route sends.** Thinking is not replayed to these
  servers, so it is left out. No local route takes image input; the encoder
  sends a one-line note in place of each image. So an image counts as 24
  tokens, not its base64 length, which for one screenshot can exceed a whole
  window. The calibration from #1056 now counts its samples the same way.
  A sample that counted thinking the server never saw would dilute the
  server's ratio, and then the fitted request could still overflow.
- **A cut keeps head and tail.** Each cut part keeps three quarters of the
  cap from its head and a quarter from its tail, where a result's own
  continuation footer sits. A note in the middle says how many of its bytes
  were cut. The note gives no advice to re-run the tool, which would be wrong
  for `bash`.
- **A part is never cut into something longer.** It is left alone when the
  note would not make it shorter.
- **Cutting only when it helps.** When even the most cut results would not
  fit, the overage is not in the results, and the request is sent as it was.

Nothing else in the request changes, so the instruction and every
call/result pair stay. The transcript keeps every result whole; only that
request is cut. Other providers send the batch as before.

## Validation

Run on this box with one crate built (`ocean-runtime`):

- Unit tests in `agent_loop.rs`:
  - `fitting_cuts_the_longest_results_first_and_keeps_everything_else`: a
    40,000-byte result ending in a continuation footer and a 400-byte result,
    over a 5,000-token budget. The request fits. The long result keeps its
    head and its footer, with the cut noted in the middle. The short result
    and the instruction are untouched, and the call keeps both ids.
  - `fitting_leaves_alone_what_fits_and_what_cutting_cannot_fit`: a request
    within budget is unchanged. So is one whose overage is in the
    instruction, where cutting the result to nothing would still not fit.
  - `fitting_counts_what_a_local_route_sends`: a 16 KB screenshot, 4 KB of
    thinking and an 8,000-byte read, against a 6,000-token budget. By the
    plain estimate the request is over budget and cutting the read would make
    it fit. By what is sent it fits whole, and nothing is cut.
  - `local_trim_samples_count_what_is_sent`: a round with 24,000 bytes of
    thinking and a 48,000-byte read is counted as the read alone. A server
    count 4/3 of that scales the 32,768 window to about 24,576.
  - `a_cut_never_lengthens_a_result_and_keeps_whole_characters`:
    - a 17-byte result, and one over the cap by less than the note, are left
      alone;
    - two-byte characters are cut between, never inside;
    - a cap of zero leaves only the note.
- End-to-end in `tests/agent_loop_e2e.rs`: one round asks for three 12,000-byte
  reads at once on an 8,000-token window.
  - `a_local_route_cuts_an_oversized_batch_to_fit_its_window` (`mesh`): the
    request after the batch fits window less reply and margin. It keeps the
    instruction and all three results, each keeping its head and tail and
    noting the cut. The transcript keeps all 12,000 bytes of each.
  - `a_cloud_route_sends_an_oversized_batch_as_before` (`glm`): every result
    is sent whole.
- Mutations, each failing its test:
  - fitting switched off: the local end-to-end test fails, and the cloud
    test still passes;
  - counting the plain estimate instead of what is sent;
  - cutting even when nothing fits;
  - allowing a cut to lengthen a part;
  - keeping only the head;
  - calibration samples counting the plain estimate (fails
    `local_trim_samples_count_what_is_sent`).
- Review: an independent reviewer read head `1fae0c2c`. It found the budget
  matching the trim's own, and no fault with Kimi declarations, calibration,
  overrides or the projected path. It reported three defects, each fixed
  above:
  - the count included images and thinking that are never sent;
  - the fallback cut every result even when that could not fit;
  - the head-only cut dropped each result's footer and advised re-running
    `bash`.

  Its second read, of `b3808de8`, confirmed all three closed and found one
  new defect, fixed in the next commit: calibration samples still counted
  thinking and base64, so a reasoning model's ratio could come out diluted
  while the fit counted sent tokens. It also noted two smaller points:
  - The 1,024-token image cost always overcounted on local routes, which
    send a note instead. It is now 24.
  - "Never lengthens" holds in raw bytes, not in the JSON count, because
    escaped newlines can add a few characters. The code comment now says
    so; the search keeps only caps it has checked.
- `cargo test -p ocean-runtime --no-fail-fast` (before the last test resize,
  which touched only `fitting_counts_what_a_local_route_sends`, rerun on its
  own): everything passes except the
  five unrelated tests recorded in
  `events/2026-12-14-1348-claude-keep-instruction-every-provider.md`.
- `cargo fmt --all -- --check`: clean. `cargo clippy -p ocean-runtime
  --all-targets`: no findings in the changed files.
- Live: the eight-file turn on `mesh/qwen38-oblit:27b-q4km@studio` runs after
  rollout. This event records only the failing run from before.
