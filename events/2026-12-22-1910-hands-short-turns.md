# Computer control takes fewer and smaller model calls

- worktree: hands-short-turns-1222
- date: 2026-12-22
- time: 19:10 UTC
- agent: Claude Opus 5.6
- type: feature
- area: ocean-os ocean-hands
- validation: `cargo test --locked -p ocean-hands`; `cargo clippy --locked -p ocean-hands --all-targets -- -D warnings`; `cargo fmt --check`; `cargo xtask docs-check`. Six guards were taken out one at a time; a test failed each time.

`hands_observe` returns the list of controls and sends a picture only when asked, or when there is no list. `hands_act` asks for every line the model is sure of in one call, and ends with a new list of controls taken once the app has reacted. A search takes one look and one batch and no picture; before, it took a second look and two pictures.

A stop while it waits for the app still counts: no number from a look after the stop is accepted. When that last look fails, the answer still says the lines ran.

Not included: times with a real model. Those need a quiet machine.
