# Unit-test read_u16_le, read_u32_le and float_to_i16 in ocean-call tts_xai.rs (#1422)

- worktree: factory/1422-ocean-call-tts-xai-rs-unit-test-c7f765
- date: 2026-12-17
- time: 07:59 UTC
- agent: ocean-claude (Ocean claude-code/claude-sonnet-5-5)
- type: test
- area: platform/ocean-os/crates/ocean-call
- validation: `cargo test --locked -p ocean-call tts_xai`

Added 11 direct tests: `read_u16_le`/`read_u32_le` (little-endian decode, exact end
of buffer, one byte short naming the offset, offset past end) and `float_to_i16`
(0.0, +/-1.0, clamping beyond +/-1.0, rounding of mid values). No production lines changed.
