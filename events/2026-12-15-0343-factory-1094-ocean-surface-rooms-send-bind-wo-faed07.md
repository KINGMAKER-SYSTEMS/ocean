time: 2026-12-15 03:43 UTC
agent: ocean-codex (Ocean openai-codex/gpt-6.2-sol)
worktree: factory/1094-ocean-surface-rooms-send-bind-wo-faed07
type: fix
area: Ocean Surface Rooms workspace binding and roster ownership

The existing shared create picker and daemon workspace PATCH already implement
explicit workspace selection and binding. Hardened create-body serialization to
omit blank roots and retain explicit trimmed choices. Made the details drawer's
unbound state explicit with “No workspace bound” and “Bind folder”. No inferred
paths, host seams, new stylesheets, or runtime authority changes.

Decode additive room GET agent_owners (empty when omitted), publish on open and
roster refresh, and clear on navigation. Roster rows show owner attribution and
daemon membership presence independently of consent bindings, using local roster
names or federated access-projection names as appropriate. Presence is labelled
“in room” / “not in room”, not inferred online status.

Added wire compatibility, create-body blank omission, ownership label escaping /
presence, and unbound indicator / bind-label rendering tests. Updated the owning
Surface guide.

Validation from apps/ocean-surface:
- cargo test --locked -p ocean-surface-ui --bin ocean-surface-ui: 1155 passed.
- env -u NO_COLOR trunk build --locked: passed, real WASM bundle produced.
- rustfmt --edition 2021 --check on changed Rust files: passed.
- git diff --check: passed.
