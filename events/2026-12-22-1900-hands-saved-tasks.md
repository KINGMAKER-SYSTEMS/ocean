# Do a finished computer-control task again without a model

- worktree: hands-routines-1222
- date: 2026-12-22
- time: 19:00 UTC
- agent: Claude Opus 5.6
- type: feature
- area: ocean-os ocean-hands
- validation: `cargo test --locked -p ocean-hands`; `cargo clippy --locked -p ocean-hands --all-targets -- -D warnings`; `cargo bench --locked -p ocean-hands --bench steps`; `cargo fmt --check`; `cargo xtask docs-check`. Fourteen guards were taken out one at a time; a test failed each time.

Added `src/routines.rs`. A recording keeps the user's request, each control by role and name, and which word of the request was typed. It never keeps a point on the screen or text a model wrote. A replay looks before each step and acts only when exactly one control matches; otherwise it says how far it got, and a model goes on from there. Each step still goes through the safety rules and the question to the person.

A task that names something private, or types anything but a plain word of the request into a search field, is not saved. Requests in scripts other than Latin are not saved either.

Not included: a place on disk. Nothing in Ocean opens a computer-control session yet, so nothing would read it. `Routine` reads and writes JSON, and refuses a file that a recording could not have made.
