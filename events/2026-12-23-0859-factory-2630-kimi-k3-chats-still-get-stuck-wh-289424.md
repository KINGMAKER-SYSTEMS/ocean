time: [08:59] [26-12-23]
agent: [claude] [factory builder]
worktree: [factory/2630-kimi-k3-chats-still-get-stuck-wh-289424]
type: [bug fix]
area: [runtime] [testing]

Kimi K3 dynamic tool lists now swap a tool out when a full list needs room, the same
way other providers do. The rebuilt list replays each search result's `unloaded`
names in transcript order, and a reloaded tool is declared at its latest load. The
16-tool limit and other providers are unchanged. Kimi's docs allow a client to drop a
request-scoped dynamic declaration, so no API blocker applies.

Validation: `cargo test -p ocean-runtime --lib agent_loop::` (58 passed), including a
new test that fills the list, searches again, and checks the new tool is offered and
the rebuilt list equals the live one. rustfmt --check clean.
