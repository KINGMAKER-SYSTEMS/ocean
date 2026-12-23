# Add the command-line grammar for computer control

- worktree: hands-lines-1222
- date: 2026-12-22
- time: 14:30 UTC
- agent: Claude Opus 5.6
- type: feature
- area: ocean-hands (new crate)
- validation: `cargo test --locked -p ocean-hands`; same number of tests as Freefall's own crates.

New standalone crate `ocean-hands`, copied from the MIT-licensed Freefall project with its notice. It reads the lines a model writes to act on a screen and refuses the ones it does not understand. Nothing calls it yet, and it cannot touch the mouse, keyboard or screen.
