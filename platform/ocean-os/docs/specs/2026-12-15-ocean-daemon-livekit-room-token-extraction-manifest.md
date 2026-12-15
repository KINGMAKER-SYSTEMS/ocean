# LiveKit room token extraction (#1125)

Move only the five definitions below, including their comments, from
`crates/ocean-daemon/src/main.rs` into private sibling `src/calls.rs`.

| Symbol | Visibility and consumer |
|---|---|
| `room_livekit_token` | `pub(super)` for the parent router and handler tests |
| `PUBLISH_TOKEN_ENV`, `resolve_publish_grant`, `call_room_token_allowed` | `pub(super)` for parent tests |
| `CALL_ROOM_PREFIX` | Private to the module |

Use the parent's `AppState` and `persistent_rooms::with_rooms`, Axum extractors,
headers and response types, `serde_json`, `tracing`, `ocean_core` room keys and
constant-time comparison, `ocean_store::SqliteRoomStore`, and the existing
`ocean_call` request, grant, configuration and signing API.

Trim first. Reject blank IDs (400) before checking open `call:` rooms (404
on missing, closed or failed lookup). Other rooms pass without lookup.
Default the optional body and ignore wire publish intent. Prefer a nonblank
publish header over Bearer. Missing, blank or mismatched credentials deny
publish without disclosing the secret. Preserve configuration failure (503),
mint failure (500), success (200), encoding fallback and all JSON fields.

Keep router registration, middleware order, state fields, call lifecycle,
retries, store ownership, signing, parent characterization and shared
environment guard unchanged. No provider traffic or dependency changes.

Run locked daemon filters `token_handler_`, `call_room` and `router_contract_`
separately, check both audio features, formatting and `cargo xtask docs-check`.
CI gates are `cargo test -p ocean-daemon` and `cargo check --workspace --tests`.
Independent reviewer pending assignment through AgentsWorld PR review.
For rollback revert the extraction commit, restoring the five definitions
and parent imports to baseline `e73a715663ea5599978238e36f8509c1fdabe89d`.
