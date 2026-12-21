# Unit-test SpeechActivityTracker::reset and is_speaking mid-spurt in ocean-call stt_deepgram.rs (#1875)

- worktree: factory/1875-ocean-call-stt-deepgram-rs-unit-6a0bc5
- date: 2026-12-19
- time: 14:40 UTC
- agent: glm-rt (Ocean claude-code/glm-rt)
- type: test
- area: platform/ocean-os/crates/ocean-call
- validation: `cargo test --locked -p ocean-call speech_activity` — 5 passed, 0 failed; `cargo test --locked -p ocean-call stt_deepgram` — 24 passed, 0 failed; `cargo fmt --check -p ocean-call` clean

Added five tests to `stt_deepgram.rs`'s existing `#[cfg(test)]` module under a
`speech_activity_` name prefix, the first to call
`SpeechActivityTracker::reset` directly. `reset()` is the reconnect/call-end
seam; if it stopped clearing the speaking state, the next talk-spurt after a
reconnect would never raise `Onset` (barge-in would not cut TTS) and no test
would catch it.
`speech_activity_interim_raises_onset_and_sets_speaking` pins the rising edge:
an interim raises `Onset` and `is_speaking()` goes true.
`speech_activity_reset_clears_open_spurt` pins the reset: after an open spurt,
`reset()` leaves `is_speaking()` false.
`speech_activity_final_right_after_reset_yields_no_edge` pins the stale final:
the pre-reset spurt's final arriving after reset yields no edge and leaves the
tracker not speaking.
`speech_activity_interim_after_reset_raises_onset_again` pins the recovery: the
next interim after reset raises `Onset` again so barge-in still fires on the
new leading edge.
`speech_activity_reset_on_fresh_tracker_is_noop` pins the fresh-tracker case:
`reset()` before any spurt is a no-op and the first interim still raises
`Onset` exactly once. Test-only; no production code touched.
