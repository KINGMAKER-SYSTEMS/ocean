# A local route trims to the server's own token count

- worktree: `claude/calibrate-local-trim`
- date: 2026-12-14
- time: 14:28 UTC
- agent: claude
- type: fix
- area: platform/ocean-os/crates/ocean-runtime (request trim)

## What and why

Before each provider round the agent loop trims the history to the model's
window. It estimates every message as JSON length / 4 and does not count the
tool schemas. It keeps a 5% margin for that slop.

On a local route that margin is not enough. Measured against the Studio's
`glm-4.7-flash-heretic:q4-k-m` (a GGUF build serving 32,768 tokens), sending
text straight to its chat endpoint:

- one of the test's data files (numbers and word lists, 36,015 bytes):
  Ocean estimates 9,137 tokens; the server counts 12,127 (1.33x);
- ordinary prose (5,760 bytes): estimated 1,440; counted 1,200 (0.83x).

So when a tool loop reads data, a trim that fits the estimate can fill the
whole window. Ocean sends no reply cap on agent turns, so the reply gets only
what the prompt leaves. After #1055 rolled out, the eight-file
`mesh/glm-4.7-flash-heretic:q4-k-m@studio` turn (read eight 36 KB files, then
give the codeword from the last) still failed twice on this daemon:

- once with an answer that had lost the task, the final round at 32,229 of
  32,768 tokens;
- once as a failed turn: llama-server returned a `bash` tool call whose
  arguments ended mid-JSON, after a round at 32,048 of 32,768 tokens.

The two runs before #1055 failed the same way (final rounds at 32,768 of
32,768).

On a local route (`ollama`, `llama-cpp`, `mesh`), each round now records how
many prompt tokens the server counted per estimated token: `total_tokens`
less `output`, which is the whole prompt on every provider, over the loop's
estimate of the same request (system prompt, tool schemas, messages). The
next trim scales the window and the reply reserve by that ratio, and it
reserves the tool schemas. The ratio starts at 1 and within a run only
rises, capped at 3, so a local route never trims later than before. A lighter
later sample does not loosen it: that sample may be lighter only because the
dense output was trimmed out, and a looser trim would let it back in past the
window. The cost is that one dense round keeps the trim tighter for the rest
of that run; the next run starts over. A sample is skipped when the server
reports no total, when the total is no larger than the reply (a partial
report), or when the request is under 1,024 estimated tokens. A local round
that offers Ocean's tools clears that last bound on its system prompt and
tool schemas alone; a smaller request, say with tools off, is simply not
sampled.
Other providers keep the plain estimate: their windows are large, and some
usage reports (the native CLIs) sum several model calls.

## Validation

Run on this box with one crate built (`ocean-runtime`):

- Unit tests in `agent_loop.rs`:
  - `local_trim_leaves_cloud_routes_on_the_plain_estimate`: a `glm` route
    keeps (window, reply) and counts no tool schemas, even after a sample.
  - `local_trim_scales_the_budget_by_the_servers_count`: a 32,768 / 2,048
    mesh route with 3,000 tokens of tool schemas trims against (32,768,
    5,048) before a sample and (25,206, 4,575) after a 1.3x sample.
  - `local_trim_never_loosens_and_ignores_samples_it_cannot_trust`: a
    lighter sample, a sample under 1,024, an unreported total, and a partial
    report (output 900, total 400) leave the ratio where it was; a 9x sample
    is capped at 3.
- End-to-end in `tests/agent_loop_e2e.rs`, driving the real loop against a
  scripted server whose count is 1.5x the estimate (reply 1,000, three tool
  rounds of about 3,000 estimated tokens); every request carries the turn's
  instruction exactly once:
  - `a_local_route_trims_to_the_servers_own_count` (`mesh`, window 8,000):
    every request after the first sample fits window less reply as the
    server counts it.
  - `a_calibrated_local_route_still_keeps_what_fits` (`mesh`, window
    16,500): all three rounds fit as counted, and the last request keeps
    them all.
  - `a_cloud_route_ignores_the_servers_count` (`glm`, window 8,000): the
    trim keeps two rounds of three, as on main.
- Mutations, each failing what it should:
  - calibration off: `a_local_route_trims_to_the_servers_own_count`;
  - calibration on every provider: `a_cloud_route_ignores_the_servers_count`;
  - the ratio stuck at 3: `a_calibrated_local_route_still_keeps_what_fits`;
  - no partial-report guard:
    `local_trim_never_loosens_and_ignores_samples_it_cannot_trust`.
  - following the latest sample instead of the highest:
    `local_trim_never_loosens_and_ignores_samples_it_cannot_trust`.
- The tight-window tests from #1055 still pass with the tool-schema reserve.
- `cargo test -p ocean-runtime --no-fail-fast`: everything passes except the
  five unrelated tests recorded in
  `events/2026-12-14-1348-claude-keep-instruction-every-provider.md`: three
  that fail the same way on main on this box, and two that list the locally
  installed `ast-grep`.
- `cargo fmt --all -- --check`: clean. `cargo clippy -p ocean-runtime
  --all-targets`: no findings in the changed files.
- Live: the eight-file glm@studio turn runs after rollout; this event records
  only the failing runs from before.

## Review

- First head (b84b4230), independent review: no correctness defects.
  Non-local requests are unchanged byte for byte. The sample is matched to
  the request it measures, and retries reuse the same request. Usage decoding
  gives the full prompt on the OpenAI-compatible path. It raised:
  - the ratio, which then only rose, kept one dense round's tightness for the
    rest of the turn, an over-trim;
  - the 1,024 gate is checked against the whole request, so a real local
    round always clears it;
  - no test of a partial usage report (output over total), of a lower bound,
    or of a cloud route behind a dense server. All three were added;
  - Ollama may truncate an over-window prompt and report the truncated count,
    so calibration would converge over several rounds instead of one. Not
    changed: the Studio's servers refuse such a prompt rather than truncate
    it.
- Second head (3c2523c4) made the ratio follow the latest sample. The review
  showed that this reopens an overflow. A round that has trimmed a dense
  output out samples only the lighter rest and resets the ratio to 1. The
  next plain trim then re-admits the dense output past the window. In its
  example the 20,000-token window gets a request of about 20,352 tokens.
  This head returns to the only-rising ratio and keeps the per-run over-trim
  as the safer cost. It also states what the 1,024 gate does.
- Third head (f239144e): no defects. Both mutations fail the unit test as
  claimed, and the docs match the code. Its one soft point: "a real local
  round always clears" the 1,024 gate holds only when Ocean's tools are
  offered. The wording now says so.
