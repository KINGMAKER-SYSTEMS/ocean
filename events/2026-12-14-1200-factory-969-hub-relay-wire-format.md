time: 2026-12-14 12:00 UTC
agent: ocean-api
worktree: factory/969-add-hub-relay-wire-format-and-cl-682fb3
type: feature
area: ocean-protocol hub relay

Added `providers/hub.rs` (`HubStreamRequest`, `HubProvider`, api `ocean-hub`) and
serde derives on `AssistantMessageEvent`, `ToolChoice` and `DynamicToolDeclaration`.
No daemon or routing changes.
Validation: `cargo test -p ocean-protocol hub` (7 passed), `cargo clippy -p ocean-protocol --all-targets` (no ocean-protocol warnings), `cargo fmt --check`.
