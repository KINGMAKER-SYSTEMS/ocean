time: 2026-12-21 04:00 UTC
date: 2026-12-20
agent: Claude Code (Opus 5.5)
worktree: ec/local-contention-evidence (local branch, not pushed)
type: fix + test
area: Ocean OS provider protocol (local model routes)

Two fixes from an independent review of the local first-token window:
1. A reply whose `finish_reason` chunk already arrived is kept when the closing
   `[DONE]` is later than the stall window; before, the stall check turned the
   complete reply into a "sent nothing after tokens began" error.
2. A local route whose request times out before any response (the whole
   first-token window) is no longer re-sent. Re-sending queued a second copy
   behind the first and waited the window again, three times by default, so a
   hung local server took about 3 x 600s (in practice the 30-minute round
   timeout) to fail. It now fails once with an availability error, which can
   still fail over to `OCEAN_LOCAL_FALLBACK`. Connect failures and cloud routes
   still retry as before.

Validation: `tests/local_first_token.rs` gains three stub shapes, run for
ollama and loopback openai-compatible: FinishThenSlowDone (red: error at ~1s;
green: reply, 1 request), NeverAnswers (red: 3 requests, 15.3s at a 5s window;
green: 1 request, 5.0s, error), ToolCallFirst (already green; coverage guard).
Cloud control unchanged (3 retries). `cargo test -p ocean-protocol` all pass;
clippy clean; docs-check PASS; `cargo check -p ocean-daemon` rc 0.
Synthetic stubs only; no real model.
