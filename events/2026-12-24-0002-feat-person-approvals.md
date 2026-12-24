# Let only a person who saw the call allow it

- worktree: feat/person-approvals
- date: 2026-12-24
- time: 00:02 UTC
- agent: claude (Claude Opus 5.6)
- type: feature-request
- area: approvals in the daemon, terminal, web client, `ocean-rs`, editors and rooms
- validation: `cargo test --locked -p ocean-core -p ocean-cli -p ocean-acp`; the approval, permission, person and room wire tests of `ocean-daemon`, `ocean-tui` and `ocean-surface-ui`; `npm test`, `npm run lint` and `npm run package` in the VS Code extension; `cargo clippy --locked` for the touched crates, and for the web client on wasm; `trunk build --locked`; `cargo xtask docs-check`; approvals answered in the terminal, in `ocean-rs` and in headless Chrome against a separate daemon with a scripted model.

A tool that always asks (`explicit_permission_preview`: structural edits and the AgentsWorld room tools) now puts a question that only a person who saw the call may allow. It carries `person_required` and always has a new id. The daemon takes an Allow only with `by_person`, answers 409 `needs_person` to any other and keeps waiting, and denies the call after ten minutes with the ordinary `permission_decision` event, which closes the cards in the terminal, the web client and a room. `ocean_core::permission_details` turns the previewed arguments into the lines that the terminal, the web client, the room card, `ocean-rs` and an editor show. Skip-all, `--yolo`, the compact web card, the VS Code allow-all setting and a parent agent leave such a question alone. In the terminal `Ctrl-Y` answers only a card that is on screen, and this one only after all of it was; in the web client the buttons follow the last line and come a second later. The room policy used to refuse these calls without asking; now they reach the work card. This stops automatic and blind answers. A program that runs as the same user can still claim to be a person.
