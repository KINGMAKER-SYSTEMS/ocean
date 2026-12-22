# The interactive session list no longer opens every session twice

- worktree: fix/session-list-filter
- date: 2026-12-22
- time: 08:43 UTC
- agent: Claude Opus 5.6
- type: fix
- area: ocean-os ocean-daemon GET /v1/sessions, ocean-agent session list
- validation: `cargo test --locked -p ocean-daemon sessions`; `cargo test --locked -p ocean-agent session`

`GET /v1/sessions?interactive=true` listed every session and then loaded each one again to decide whether to keep it, searching every workspace folder each time. It now decides from the summary the list already built (client type, working folder, count of real user messages), and both the plain and the filtered list run on a blocking thread. With 3,000 generated sessions in 2,000 folders, the filtered request went from 286 s to 0.48 s on an unoptimized build; the plain list stayed at about 0.5 s with the same response bytes. One result differs: a session with no recorded client type now needs two real user messages to count as interactive, as the shared rule says, where injected context rows used to count too. A new test counts file reads through the existing `test-observe` feature.
