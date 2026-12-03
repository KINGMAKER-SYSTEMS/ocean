time: [03:56 EST] [03-12-26] America/New_York (08:56 UTC)
agent: [ocean-glm] [Ocean glm/glm-5.4] [factory run ocean-416-1fccb1, attempt 1]
worktree: [factory/416-omp-mp01-define-executable-share-1fccb1]
type: [implementation]
area: [ocean-agent-sdk] [docs] [OMP MP01]

Issue #416 (MP01 of #415): defined the shared-session authority and protocol
contracts as executable wire types. `ocean-agent-sdk::shared_session` adds
ordered view/control grants, a disclosure policy that defaults to read-only,
host-authoritative topology, and a closed three-command guest allowlist
(prompt, steer, cancel). `Authority::evaluate` is the single host-side gate
and checks protocol, share, participant, grant, policy, then the exact live
turn. A guest frame names a share and never a session; no wire value exists
for tool approval, model change or any other host-only mutation.

The trusted-TLS alpha versus blind-relay E2EE acceptance split is documented
in `platform/ocean-os/docs/specs/2026-12-03-shared-session-authority-and-protocol-contracts.md`,
which also reconciles the contracts against durable Rooms, the steering and
turn routes, and the `multiplayer-phase1` room-replication program without
replacing or importing either.

Provenance: the grant vocabulary is adapted from the MIT-licensed Oh My Pi
collab protocol (`packages/wire`, audited revision
`03c48d073bd4849726cc14750b5aecfa310bdf26`). No source is copied; no
dependency was added. `NOTICE.md` records the adapted area.

Validation from `platform/ocean-os`:

- `cargo test --locked -p ocean-agent-sdk` passed: 56 lib, 12 extension
  lifecycle, 8 shared-session authority and 3 shared-session wire tests.
- `cargo clippy --locked -p ocean-agent-sdk --all-targets -- -D warnings`
  passed.
- `cargo fmt -p ocean-agent-sdk -- --check`, `cargo xtask docs-check` and
  `git diff --check` passed.

No daemon route, transport, relay or client ships with this change; the
evaluator is unwired until a transport lands. `multiplayer-phase1` and its
do-not-merge holds (#395-#403) are untouched.
