# Native CLI delegated-turn deadlines (#838)

- worktree: factory/838-a-native-cli-turn-antigravity-gr-d76d01
- date: 2026-12-12
- time: 20:08 UTC
- agent: ocean-codex (Ocean openai-codex/gpt-6.1-sol)
- type: fix
- area: ocean-runtime, ocean-protocol, ocean-agent, ocean-daemon

Native CLI rounds default to a two-hour delegated-turn ceiling; HTTP retains
1,800 seconds. Provider/route and environment overrides retain their precedence.
Open native commands suspend idle detection, but the synthetic launch marker does
not. Stdout metadata/heartbeats carry progress and the latest reported usage;
failed turns retain that usage without persisting incomplete assistant rows.
Native ceiling errors name the delegation and its timeout settings.

Validation: focused runtime agent-loop and config tests (paused clock covers
40-minute delegation, five-minute silent command, heartbeat, silence and explicit
ceiling); native protocol fixtures; agent native usage/override tests; daemon
internal event relay classification; changed-source rustfmt and package Clippy.
No paid provider, live delegation, dependency or workflow changes.
