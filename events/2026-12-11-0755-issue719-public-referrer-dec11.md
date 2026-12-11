time: [07:55 UTC] [12-11-26]
agent: Codex
worktree: codex/issue719-public-referrer-dec11
type: [bug report]
area: [backend]

Issue #719 repairs the PublicDocument redirect privacy regression introduced by
PR #717 (canonical base 6c897d199e29dfbf510ddc285c57fa7c2bee6cc6). Its shared
client builder disables automatic Referer generation for PublicDocument only.
Legacy behavior, URL validation, checked DNS resolution, proxy exclusion,
redirect limits, deadlines and bounded body capture retain their contracts.

A deterministic two-origin HTTP fixture captures request headers using synthetic
.invalid names pinned only in the test client to ephemeral loopback listeners.
Both policies use the same builder as production. Legacy is a positive control;
PublicDocument must omit Referer on the redirected request. No real credentials,
external requests, production destination exceptions, services or installs are used.

Before the one-line policy repair, the new test failed with PublicDocument
forwarding the synthetic source path and access_token query (red exit 101).
The final event-bearing head will run the focused web_fetch suite, scoped rustfmt,
diff checks and docs-check; receipts stay in the factory recovery checkpoint
directory. Independent review, required builds and current-head maintainer
approval remain separate gates. Nothing here claims merge, deployment or runtime
acceptance.

Devlog pass: updated ocean-runtime's owning contract; parent routing and child
indexes are unchanged because this introduces no ownership or structural boundary.
All existing event files and legacy history are preserved.
