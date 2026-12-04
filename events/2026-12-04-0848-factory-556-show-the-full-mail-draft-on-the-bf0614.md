# Restore Surface run decoding and show the full draft preview (#556)

date: 2026-12-04
time: 08:48 EST (America/New_York)
agent: codex (factory run ocean-556-bf0614, attempt 2)
worktree: factory/556-show-the-full-mail-draft-on-the-bf0614
type: ci-fix
area: Surface Room run projections and work cards

Removed the duplicate Serde default that broke `RoomAgentRun` deserialization
in Build Surface, and supplied the additive field in the Room attention fixture.
The work card now renders a typed draft's recipient, subject and full multiline
body as text.

The daemon has a typed draft model and versioned store. Its run projection
does not emit a mail card, and its owner permission route only accepts tool
decisions. Approve, Reject and delivery/refusal reporting are pending that wire
contract. The unused decision payload from attempt 1 had no accepting route.

## Validation

`cargo fmt -p ocean-surface-ui -- --check` and `git diff --check` passed.
`env -u NO_COLOR trunk build --locked`, focused Surface unit tests, and
`cargo clippy --locked -p ocean-surface-ui --target wasm32-unknown-unknown -- -D warnings`
could not resolve dependencies. Crates.io DNS failed and the local Cargo
cache does not contain `console_log`.

An offline harness using cached Leptos 0.8.20 compiled the preview view and ran
the run-frame and tool-decision fixtures. Five checks passed, covering
multiline text and escaping, room scoping, draft replacement and removal, and
the existing tool request body. The same harness passed
`cargo check --tests --target wasm32-unknown-unknown` offline. The full locked
Surface crate and bundle still need verification with the locked dependencies
available.
