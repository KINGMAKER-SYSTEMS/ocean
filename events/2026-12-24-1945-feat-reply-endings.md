# A server's own model id stays on that server

- worktree: feat/reply-endings
- date: 2026-12-24
- time: 19:45 UTC
- agent: claude (Claude Opus 5.6)
- type: review
- area: ocean-os ocean-daemon session model selection
- validation: `cd platform/ocean-os && cargo clippy --locked -p ocean-providers --all-targets -- -D warnings`; `cargo clippy --locked -p ocean-daemon --all-targets` (three Linux-only warnings in two files that this branch does not change); `cargo test --locked -p ocean-providers`; `cargo test --locked -p ocean-daemon`; `cargo xtask docs-check`. No paid request was made.

A model server can list an id such as `openai/gpt-oss-20b` that begins with the name of a hosted provider. Since the catalog also takes qualified ids that this build does not know, a session pin on that id moved the chat to the hosted provider. Session create and the session config now ask the configured endpoints first when a qualified id has no row in the model table. An id that an endpoint lists is refused with the endpoint's qualified id, as before this branch. A newer hosted model that no endpoint lists is still accepted.
