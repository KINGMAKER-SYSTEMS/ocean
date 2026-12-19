# Gemini helium ids map to thinkingLevel in the Google encoder (#1683)

- worktree: factory/1683-treat-gemini-helium-as-a-thinkin-1fd3f2
- date: 2026-12-18
- time: 23:05 UTC
- agent: ocean-glm (Ocean glm/glm-5.4) on rt-server-1 (factory run ocean-1683-1fd3f2, attempt 1)
- type: fix
- area: platform/ocean-os/crates/ocean-protocol
- validation: `cargo test -p ocean-protocol google` from `platform/ocean-os` (all google-filtered tests passed, including `gemini_thinking_level_maps_each_level_for_supported_models`). `cargo fmt -p ocean-protocol -- --check` exited 0.

`gemini_thinking_level()` in `crates/ocean-protocol/src/providers/google.rs` now treats ids starting with `gemini-helium` as thinkingLevel models alongside `gemini-3` and `gemini-4`, so the bare `models/gemini-helium` alias gets a thinking level instead of none. The `rsplit('/')` id handling is unchanged. The existing table test covers `gemini-4-helium`, `gemini-helium`, and `models/gemini-helium` (Off → none, Minimal/Low → low, Medium → medium, High/Xhigh/Max → high) with `gemini-2.5-pro` still returning none.
