# Resume picker type-to-filter and /resume modal (#1654)

- worktree: factory/1654-ocean-tui-add-type-to-filter-and-40dd9f
- date: 2026-12-18
- time: 22:15 UTC
- agent: ocean-grok (Ocean grok/grok-4.7-build-fast) on local (factory run ocean-1654-40dd9f, attempt 1)
- type: feat
- area: platform/ocean-os/crates/ocean-tui
- validation: `cargo test --locked -p ocean-tui --bin ocean-tui resume_ -- --test-threads=8` from `platform/ocean-os` (20 passed, 0 failed). `cargo clippy --locked -p ocean-tui --bin ocean-tui --tests -- -W clippy::all` exited 0; remaining warnings are pre-existing in `client.rs`, `workflow_graph.rs`, and `daemon_boot.rs`.

`/resume` opens the resume picker (`Action::OpenResume`). `/sessions` still focuses the session rail. Typing filters rows by title, cwd, or id prefix. Backspace widens the list, Esc clears a non-empty query before closing, and Ctrl+a still toggles show-all. Ctrl+r refreshes. A click or Enter on a filtered row resumes that session.
