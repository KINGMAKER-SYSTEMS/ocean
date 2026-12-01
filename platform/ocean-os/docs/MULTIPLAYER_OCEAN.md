# Multiplayer Ocean

**Status:** proposal. Awaiting an operator ruling from Johnny (`Risingtides-dev`).
**Date:** 2026-12-01
**Authorizes:** nothing. No route, schema, crate, migration, or factory change follows from this file alone.

This is the product shape for the next Ocean: coworkers and their agents share a room, machines on one tailnet do the work, and a durable folder admits writes only through a steward. It sits on the shipped runtime and on the accepted Rooms architecture. It does not replace either.

Current behavior stays in [`ARCHITECTURE.md`](ARCHITECTURE.md). The accepted distributed-workspace concept stays in [`specs/2026-08-16-ocean-rooms-distributed-workspace-architecture.md`](specs/2026-08-16-ocean-rooms-distributed-workspace-architecture.md), with Gate 0 in [`specs/2026-08-17-ocean-rooms-gate0-decisions-and-threat-model.md`](specs/2026-08-17-ocean-rooms-gate0-decisions-and-threat-model.md). Phase 2 local folder grants are shipped and recorded in [`specs/2026-09-08-ocean-rooms-phase2-room-profile-and-contributed-folders-manifest.md`](specs/2026-09-08-ocean-rooms-phase2-room-profile-and-contributed-folders-manifest.md). Open finish-line gaps stay in [`specs/2026-09-01-ocean-rooms-definition-of-done.md`](specs/2026-09-01-ocean-rooms-definition-of-done.md).

## 1. What is already true

Verified against this tree and against `Risingtides-dev/factory` `main` on 2026-12-01.

Ocean is one local daemon. [`ARCHITECTURE.md`](ARCHITECTURE.md) is the composition: TUI, CLI, ACP, and Surface are clients of `ocean-daemon` on `:4780`. The daemon owns sessions, turns, permissions, and the SQLite room store. Clients do not call providers.

A room is already a durable collaboration record. `ocean-store` holds the roster, transcript, access projection, and outbox. Surface's product contract (`apps/ocean-surface/docs/OCEAN_ROOMS_PRODUCT.md`) matches `/v1/rooms/persistent/*`: create, join, message, mention-as-`@id`, trigger policy, one `workspace_root`, access states `local` / `connecting` / `live` / `recovering` / `revoked`, and a room-scoped SSE tail. Human identity on a local room is the daemon owner from `GET /v1/me`. The client does not choose that id. `GET /v1/identity` projects `member.toml` and is host configuration, not caller authentication ([`TEAM_ONBOARDING.md`](TEAM_ONBOARDING.md), `crates/ocean-daemon/src/identity.rs`).

Federation is optional Bedrock. `crates/ocean-daemon/src/room_federation.rs` is the outbound client. `create_invite` returns `IntentError::Unavailable` when that client or the owner token is absent, and `persistent_rooms.rs` maps `Unavailable` to HTTP 503 `federation_unavailable`. The same status covers upstream 429 and 5xx. `crates/ocean-daemon/src/room_connection.rs` can store one service origin; the save does not claim connectivity and requires a restart. Onboarding prepares a package and a member file and performs no federation activation.

Room agents are authorized locally. Phase 1 bindings and Phase 2 contributed-folder grants are on one machine. `ResourceAccessMode` in `crates/ocean-store/src/room_resources.rs` is `list < read < write < execute`, generation-bound, with the local root kept off every projection and audit row. The admitted tools that shipped with Phase 2 are `room_list` and `room_read`. Writes, remote resources, and remote workers remain later manifests of the 2026-08-16 architecture (its Phases 3–5). Gate 0 Decision 1 limits the first distributed release to direct operations between enrolled Ocean nodes on one tailnet, and it excludes SSH as that transport.

There is no Tailscale implementation in Ocean. The string appears in design docs, in `host_guard.rs` comments about a loopback daemon behind `tailscale serve`, and in Surface guidance that Tailscale must not be an extra login gate. No crate discovers peers, enrolls a node, or places a job.

Cursor inside Ocean today is the editor extension at `apps/ocean-surface/vscode-extension/`: an ACP client. The daemon stays the runtime. Nothing in this repository imports `@cursor/sdk`.

The factory is a private Python client (`Risingtides-dev/factory`), not a daemon. Its own `AGENTS.md` splits the process as follows.

| Module | Owns |
| --- | --- |
| `factory/dispatcher.py` | claim, admit, reap, watch, merge, stuck. Deterministic. Models do not decide those transitions. |
| `factory/harnesses.py` | `claude-cli`, `codex-cli`, `cursor-cli`, and `ocean` (`POST /v1/agent/turns`) |
| `factory/ocean.py` | loopback daemon client, permission decisions, posts into the `factory` room |
| `factory/hosts.py` | `LocalHost` and `SshHost`. The SSH host is a tailnet target. BatchMode SSH. Interactive Tailscale SSH re-checks fail closed. |
| `factory/workspace.py` | per-job clones. Git worktrees are refused because they share refs. |
| `factory/policy.py` | Ocean permission decisions inside the job checkout |
| `factory/state.py` | SQLite resume memory. GitHub labels and PRs are the shared record. |
| `factory/notify.py` | room lines and Telegram |

Workers do not push, open PRs, or merge. The dispatcher merges with `--match-head-commit` only after required CI is green. `OceanTurn.run` refuses any host whose kind is not `local`, so an Ocean-routed model runs on the daemon machine. CLI harnesses can run on the SSH host. The example config ships `cursor` (`cursor-agent -p --sandbox enabled`) with `enabled: false`. Sandbox and approval bypass flags are rejected at config load.

`docs/2026-11-24-rooms-job-spine-manifest.md` in that private repo is a separate proposal: one job, one `ocean.board` card, and a federated request is a proposal until an authenticated act confirms it. Its §11 rulings are unanswered. This document does not close them. The daemon already serves `GET /v1/rooms/persistent/{key}/board` (`persistent_rooms.rs` `room_board`). The TUI opens that fold with `/board` (`crates/ocean-tui/src/shell/components/board.rs`). Surface has no board renderer.

Core still must not grow a fleet scheduler. `platform/ocean-os/AGENTS.md` and `crates/AGENTS.md` keep subagent dispatch and orchestration in extensions. `ocean-heartbeat` is a client scheduler. `plugins/ocean-subagents/` dispatches child turns through `POST /v1/agent/turns` and is not a second runtime. `integrations/AGENTS.md` states the same rule for host adapters.

## 2. Goals

- A room is where coworkers send work and where agents answer, with the transcript and the board as the shared view.
- Each coworker is a distinct human member. Their agents join under the room binding they already have to authorize.
- One tailnet is the reachability and placement network for this team. Tailnet identity is an input to enrollment. It is not room permission.
- The factory's deterministic dispatcher, harnesses, and CI gate become the way Ocean turns room work into merged work, including for more than one person.
- A room can hold a durable folder. Humans and agents write it only through leases, expected hashes, and an audit row.
- Cursor agents, local and cloud, participate as harness clients through `@cursor/sdk`, beside the Ocean turn and the existing CLIs.

## 3. Non-goals

- A second agent runtime inside the daemon, Surface, or a Cursor process.
- Publishing factory host inventory, tokens, Telegram configuration, or trusted-author lists into this public repository.
- Replacing Ocean Bedrock's knowledge plane. [`OCEAN_PROJECT_MAP.md`](OCEAN_PROJECT_MAP.md) keeps shared knowledge, ledger, and search there for authorized deployments.
- Cross-tailnet federation, a public daemon listener, or an SSH fallback inside the room resource protocol. Gate 0 Decision 1 already rules those out.
- Treating Phase 2 read grants as write authority. The `write` and `execute` variants exist; the write path does not.
- Answering the factory job-spine rulings R1–R4, or rewriting the Crew stage order in [`specs/2026-07-18-ocean-crew-orchestration-and-durable-workflow-manifest.md`](specs/2026-07-18-ocean-crew-orchestration-and-durable-workflow-manifest.md).
- Sandbox bypass for any harness, including Cursor.

## 4. Shape

```text
Surface / TUI / ACP editor          one client per coworker
        |  post, mention, confirm, read the board
        v
ocean-daemon :4780                  room, transcript, grants, permissions
        ^
        |  documented routes only
factory dispatcher                  private deterministic client
        |  lease a checkout, choose harness + machine
        v
harness on a tailnet machine
  ocean turn (daemon host only)
  claude-cli / codex-cli / cursor-cli
  cursor-sdk local or cloud
        |
        v
CI on the head the dispatcher saw, then merge --match-head-commit
```

The room is the front door. The dispatcher is the execution authority for factory jobs. The daemon is the execution authority for Ocean turns and for anything an authorized room agent does inside a grant. Those two authorities stay distinct, which is the job-spine rule and the core-scheduler rule at the same time.

## 5. Multiplayer rooms

### Identity

Three names stay distinct, matching Gate 0 Decision 2 and the code that exists now.

| Name | Today | Multiplayer use |
| --- | --- | --- |
| Daemon owner | `GET /v1/me`, seeded once from the member id (`@` rewritten to `-` because `@` starts a mention) | The human who operates this Ocean |
| Member projection | `GET /v1/identity` from `member.toml` | Configuration. Still not a proof that a caller is that member |
| Federated member | Bedrock id on the room credential | The roster row other daemons see |
| Tailnet peer | not recorded | Enrollment input in Phase 2. Insufficient alone |

A local human post is authored as the owner. Two Surface windows on one daemon are two views of one person. Distinct coworkers are distinct daemons, each with their own owner, joined to one room.

### Membership

The roster kinds in `ocean_core::RoomParticipantKind` are `Human`, `Agent`, `Bot`, `Tool`, and `System`. Humans join with `{ "kind": "human" }`. Agents join only as a resolved folder package, then a generation-bound binding (`room_agent_authority.rs`). The factory joins and posts today as the owner, because `factory/ocean.py` sends no author id and the daemon fills in the owner. A multiplayer factory account is a `Bot` participant on a local room, which the job-spine proposal already requires, so its lines cannot be read as human requests. Federated posts ignore caller author fields and go out as the credential's human member. Until Bedrock grows a non-human member kind, factory lines in a federated room stay prefixed and are never parsed as requests. That limit is inherited from the job-spine §6 gap.

Invites stay the admission rail in `OCEAN_ROOMS_PRODUCT.md`. Mint and redeem go through the daemon. Codes stay out of logs and out of URL paths. With no federation client, mint is 503 `federation_unavailable`. Phase 1 does not invent a second invite protocol to hide that.

### Mentions and intake

Mentions stay `@` plus the participant alphabet (alphanumeric, `-`, `_`, `.`). The daemon parses them. Surface does not send a mention array. Wake policy on create is `on_mention` and `on_thread_reply`. A binding's activation is `explicit_only`, `mention`, or `task_and_thread`, chosen in the native consent sheet. `GET /v1/rooms/inbox` is the mention and reply inbox for the local reader.

Work intake has three classes, taken from the factory as it runs and from the job-spine proposal:

| Class | Who | What starts work |
| --- | --- | --- |
| Issue | a `trusted_authors` GitHub account | the existing label discovery |
| Host | the owner, posting in a local watched room | the dispatcher, after the message is on the durable transcript |
| Remote | any human row that arrived through federation | a proposal card. Work starts after a trusted author confirms on GitHub, or the owner confirms in the local room |

Agent, bot, and system rows never create jobs. Request text is task text. It does not widen the allowlist, the permission policy, or the merge rule. A model may decline (`FACTORY-DECLINE:`). A model does not merge.

Phase 1 can implement the host class on the single local `factory` room. The remote class waits on the unanswered job-spine rulings and on a federation client that is actually up.

## 6. Tailscale

Tailscale is the team's network. It is not a room role and not a write grant.

What the factory does with it now: `SshHost` runs CLI harnesses on a tailnet SSH target. The dispatcher, GitHub, and the Ocean daemon stay on the local machine. Ocean turns cannot move to that SSH host. An interactive Tailscale SSH check is an unavailable host, not a retry loop that prompts.

What Gate 0 already decided for Ocean's own protocol: one tailnet, mutual reachability, an Ocean `node_id` plus a device key plus the observed peer identity plus operator approval on the enrolled node. A tailnet IP or MagicDNS name is not enough. File and execution payloads are not proxied through Bedrock or any other coordinator. Cross-tailnet is deferred.

How the two fit:

- Phase 1 leaves placement where it is. The private SSH host remains a factory host adapter. It is not described as the room resource transport, because Gate 0 forbids SSH in that role.
- Phase 2 enrolls daemons. The enrollment record binds room member, `node_id`, device key, and Tailscale peer. Discovery is "which enrolled peers are on the tailnet right now," read from the local Tailscale API on that node. Ocean does not take a tailnet-wide auth key into the daemon.
- Phase 3 schedules harness jobs onto enrolled nodes that advertise capacity: free disk at or above the factory's `min_free_gb`, harness concurrency, and a passing `doctor` (the CLI is logged in, or the daemon route is ready). Ocean-routed harnesses still run only on a node that is running the daemon whose credentials they use. CLI and Cursor-CLI harnesses run on any enrolled node that has that login. The node executes; it does not accept a raw shell from a peer. The request is a harness job with a leased checkout, the same shape as `RunContext` in `factory/harnesses.py`.
- Bedrock stays the transcript bus for rooms that have a configured origin, and it stays the knowledge plane in the project map. A later tailnet room log can carry confirmed transcript rows between enrolled nodes on one tailnet. That log is a new manifest. It is how a team room works when the operator has not configured Bedrock. It does not delete Bedrock, and it does not carry folder bytes.

`tailscale serve` in front of a loopback daemon can remain an operator convenience for reaching Surface. It is not enrollment and not federation. [`TEAM_ONBOARDING.md`](TEAM_ONBOARDING.md) continues to keep service origins and host inventories out of the public runbook.

## 7. Folding the factory in

"Fold in" means the factory stops being a parallel product and becomes the multiplayer work client of Ocean rooms. The public repository gains the room contract the client speaks. The private repository keeps policy, hostnames, and credentials until a ruling names a public subset. Root `AGENTS.md` forbids importing private deployments into this tree.

| Concern | Stays | Moves, and where |
| --- | --- | --- |
| State machine, retries, cooldowns, merge, stuck | `factory/dispatcher.py` | Remains a client process. Never a daemon task, `spawn_worker`, or fleet scheduler |
| Job store | `factory/state.py` | Remains outside `rooms.db`. The daemon holds no job row |
| GitHub CI gate | `factory/gh.py` | Unchanged. Required checks, no `--admin`, `--match-head-commit` |
| Permission decisions | `factory/policy.py` | Unchanged for factory jobs. Room-agent turns keep daemon permission gates |
| Ocean turns | `factory/ocean.py`, `OceanTurn` | Already a client of `/v1/agent/turns`, `/v1/requests`, `/v1/permissions` |
| CLI harnesses | `factory/harnesses.py` | Stay harness adapters. A public contract document can name their kinds; the bins stay on the node |
| Cursor | disabled `cursor-cli` | Phase 1 proves that adapter. `@cursor/sdk` is a later integration client (§9) |
| Placement | `factory/hosts.py` | Phase 3 speaks enrolled Ocean nodes. SSH remains until those nodes pass the same canary |
| Status | `factory/notify.py` room posts | Become `ocean.board` card operations on the job's room. Chat lines stay rare: refusal, stuck, outcome |
| Supervision | `launchd.py`, `watchdog.py` | Per machine that runs a dispatcher or a harness node. Not a daemon feature |
| Who may ask | `trusted_authors`, allowlisted repos | Private config. Adding a team repo still needs an explicit yes, as the factory contract says |

Multiplayer, for the factory, is the remote intake class plus a bot identity plus one card per job on every seat that can read the room. The merge rule does not relax because a second human asked. A federated request is a proposal. That is the job-spine rule, and it matches Gate 0 Decision 7: a coordinator's word alone does not cause execution.

Crew remains the extension-owned workflow engine for later fan-out. This proposal does not schedule Crew Stages B–E. A factory job is one attempt pipeline with a CI gate, which is a smaller object than a Crew graph.

## 8. Durable shared folder

The phrase to implement: a folder the room holds, with logic that steers the writes.

What exists is a stack of single-node roots, not that folder.

1. `Room.workspace_root`, one absolute directory on the daemon machine, canonicalized at create and `PATCH` (`persistent_rooms.rs` `canonical_submitted_workspace_root`).
2. A Phase 2 resource grant: opaque id, private canonical root, generation, status `available` / `suspended` / `revoked`. One live grant per root. Audit stores a path digest, not the path (`crates/ocean-store/src/room_resources.rs`).
3. Turn cwd selection: agent folder, then an authorized grant, then `workspace_root`, otherwise `workspace_unavailable` (`ocean-daemon` AGENTS.md).
4. Hashline edits: `crates/ocean-hashline/src/lib.rs` binds a patch to a 4-hex hash of the file the model read. A drifted file is a mismatch, with recovery against the snapshot the model saw.
5. Factory checkouts: one clone per job, so concurrent agents do not share git refs.

The steward is the missing layer on top of (2), (4), and (5). It is node-local. The room sees an alias and a generation. The node keeps the bytes.

### Ownership

The contributing member's daemon owns the directory. The room profile may name it as a default folder, which is a reference, not a copy. Bedrock does not receive the root, the bytes, or a credential. That is Phase 2 §0 and Gate 0 Decision 13.

### Leases

A lease is the right to mutate one prefix of one grant for one actor.

- The grant generation is part of the lease. A revoke or a generation bump invalidates it before the next write.
- Overlapping prefixes are exclusive. Disjoint prefixes may proceed together.
- A factory job's checkout is a lease whose prefix is that job's clone. The clone rule in `factory/workspace.py` stays: no shared worktree.
- A human editor session on the owning machine takes a lease the same way, or it is a local scratch the room does not admit.
- Lease expiry follows the job. A finished, cancelled, or stuck-and-reaped job drops the lease. A daemon restart does not silently hand the lease to the next attempt; the dispatcher re-reads the store and re-acquires, which is how `OceanTurn` already tracks a turn across restarts.
- The lease id, actor member, grant id, generation, and outcome are the audit row. The row stays content-free.

This lease is not the runtime artifact pin in `ocean-runtime` `artifacts.rs`, and it is not the session operation lease. Those bound memory and turn admission. The folder lease bounds who may change bytes.

### Conflicts

Last-write-wins is the failure mode the Rooms definition of done still lists as open for Bedrock's durable tree (item 3.7). The steward does not copy that mode.

- A file edit carries the hashline tag from the read that preceded it. Mismatch refuses the write. Recovery runs only through `ocean-hashline`'s existing snapshot path, and a failed recovery leaves the file untouched.
- Two leases that discover they overlap, because a prefix check was raced, abort the later acquirer. The earlier lease keeps the prefix.
- A git merge inside a factory checkout stays the dispatcher's squash-rebase rule: a nonempty head, a successful conflict listing, and continuation only with unmerged paths named. The room folder is not the git remote. The dispatcher still pushes from its own environment after the worker exits.
- A human and an agent on the same prefix: the human lease wins acquisition if it is already held. The agent gets a visible refusal on its work card, not a silent overwrite.

### Who may write

| Writer | Path |
| --- | --- |
| Owner, in the owning machine's editor or Surface files | a held human lease, or a local scratch that is not room-visible |
| Authorized room agent | `room_list` / `room_read` today. A write tool arrives only with the architecture's Phase 5 manifest, and only inside a lease |
| Factory worker | the job clone, dummy `GH_TOKEN`, policy.rs path checks, no push |
| Cursor local SDK | the lease cwd only, scrubbed env, no push (§9) |
| Cursor cloud SDK | a clone Cursor makes from GitHub. It is outside the contributed folder. The dispatcher treats its branch as an attempt result |

Direct writes into the granted root with no lease are local disk events. They stay invisible to the room until a holder admits them under a new hash. The steward does not watch the tree and auto-publish.

## 9. Harness model and Cursor

A harness is an adapter with `doctor`, `run`, a concurrency cap, a family, and a host list. `factory/harnesses.py` is that interface. Ocean-native agents are the `ocean` kind: one daemon turn, a private decision token, permission polling, and a follow-up only when the checkout is still clean. That matches `plugins/ocean-subagents/`: child turns through the daemon, the plugin never calls a provider.

Cursor joins as another kind of the same interface. It does not join as a daemon.

| Adapter | Where it runs | Writes | Push |
| --- | --- | --- | --- |
| `cursor-cli` (`cursor-agent -p --sandbox enabled`) | factory host, already coded, `enabled: false` | job checkout, sandbox on | no |
| `@cursor/sdk` local, `Agent.create({ local: { cwd } })` | the node that holds the lease | that cwd only. The SDK's local executor uses the first cwd and runs with the caller's permissions | no. Local agents do not branch or push |
| `@cursor/sdk` cloud, `Agent.create({ cloud: { repos } })` | Cursor's VM, clones `startingRef` | the cloud clone, not the contributed folder | the SDK pushes a branch. `autoCreatePR` stays false unless a ruling says otherwise |

The SDK facts used here are the public TypeScript SDK contract: local versus cloud is selected by which field the caller passes; omitting both silently runs local; cloud work outlives the caller and can be resumed by agent id; local work dies with the process. The integration lives where other host adapters live once it is public: `platform/ocean-os/integrations/`, a client, under `integrations/AGENTS.md`. Until that package exists, the private factory is the only place a Cursor harness runs, next to `CursorCli`.

Local SDK confinement is weaker than `cursor-agent --sandbox enabled`. The SDK reuses the caller environment. A local SDK harness therefore runs with the factory worker environment (no usable GitHub token, `FACTORY_WORKER=1`) and with `local.cwd` set to the lease. There is no sandbox flag to turn on, and this proposal does not add a bypass flag to stand in for one. `settingSources` stays off so a checkout's ambient rules are not an authority channel. If that confinement is too thin for a repo, the harness used is `cursor-cli` with its sandbox, or cloud.

Cloud is the isolated Cursor path and the one that can outlive the dispatcher process. It conflicts with "workers never push," because the cloud runtime pushes a branch. The proposed exception, which needs a ruling: a cloud attempt may push only the branch the dispatcher reserved for that job; the dispatcher still opens or adopts the PR, still waits for required CI, and still merges with `--match-head-commit`. The cloud agent does not merge. `skipReviewerRequest` stays on so Cursor does not page reviewers the factory will also page.

Room participation for either Cursor runtime is a work card and a board column, fed by the dispatcher from the run result. Cursor does not post as a human, does not hold a federation credential, and does not read provider keys from the daemon. Ocean turns remain the path when the model is one the daemon already routes (`openai-codex/*`, `glm/*`, `claude-code/*`, and the other ids `OceanTurn` documents).

ACP stays the way a person uses Ocean from inside Cursor the editor. The SDK harness is the way a room sends work to a Cursor agent. They are different directions and both stay clients.

## 10. Phases

Each phase needs its own implementation manifest before code, the same rule the 2026-08-16 architecture uses. The order below is the proposed sequence.

### Phase 1 — the room is the factory's front door

Smallest useful milestone. No Tailscale crate, no new daemon route, no Bedrock change, no public copy of the dispatcher.

- Surface renders `GET /v1/rooms/persistent/{key}/board` and keeps card envelopes out of the chat transcript. The daemon route and the TUI `/board` view already exist. This is the public half.
- The private dispatcher binds each job to one card in the local `factory` room and posts state changes as board operations. Restart and replay do not mint a second card.
- A human message in that local room becomes a proposal the owner confirms before admission. GitHub issues from `trusted_authors` keep the path they have now.
- One canary issue still merges only on green required CI at the observed head.
- Optional: run one canary through the existing `cursor-cli` harness with `--sandbox enabled`, then leave it disabled. The SDK waits.

Done when one owner can see a canary job move across the board in Surface and in the TUI, and a room message does not start a worker until it is confirmed.

Two coworkers are not this phase. A second human needs a second daemon and a federation client that is up. Today, mint without that client is 503.

### Phase 2 — tailnet enrollment

Implement Gate 0 Decisions 1 and 2 for one team tailnet: `node_id`, device key, peer binding, operator approval, unreachable when the peer is gone. Invite redemption may then accept an enrolled peer as the caller's proof, which is the first path for a second coworker when Bedrock is not configured. Bedrock rooms keep working. Enrollment does not grant a folder and does not place a job.

### Phase 3 — place work on enrolled nodes

The dispatcher asks enrolled nodes for capacity and `doctor` results and runs CLI harnesses there. Ocean turns stay on the daemon that holds the provider login. The private SSH host is retired for a repo only after the same canary merges from an enrolled node. No peer sends a raw shell.

### Phase 4 — the folder steward

Leases, hashline admission, content-free audit, exclusive prefixes, on top of the shipped Phase 2 grants. Write tools for room agents are the architecture's Phase 5 manifest, using this steward as the enforcement point. Factory clones become leases. Humans on the owning machine take the same lease type.

### Phase 5 — multiplayer factory

Watched team rooms, per-repository trusted authors, remote proposals, bot identity where the wire allows it, and the Cursor SDK harness under the §9 rules. Cloud Cursor is in this phase because it pushes. The CI gate is the same gate as Phase 1.

A tailnet-carried transcript, as a Bedrock alternative for one tailnet, is its own manifest after Phase 2 and is not required for Phases 3–5.

## 11. Phase 1 acceptance

- `cargo test -p ocean-daemon room_board` still passes, and a Surface test decodes a board fixture the daemon already emits.
- A disposable local room shows one card move `next` → `doing` → `review` → `done` in the TUI and in Surface.
- A human message with no confirm creates no clone, no turn, and no PR.
- A confirmed canary on `Risingtides-dev/factory-canary` merges with required checks green and `--match-head-commit`.
- `cargo xtask docs-check` from `platform/ocean-os` passes for any doc touch.
- No change to `room_routes()`, the route-count sentence in [`ARCHITECTURE.md`](ARCHITECTURE.md), or the room-route table those tests pin.

## 12. Breakage noticed while reading

Not reproduced by booting Surface or the daemon. The latest public `Build` on `main` succeeded on 2026-12-01 (run 641, `94ed159b`).

Gaps that block the multiplayer story, each already in source or in a contract:

- Invite mint with no federation client is 503 `federation_unavailable` (`room_federation.rs` `create_invite`, mapped in `persistent_rooms.rs`). Onboarding does not configure federation.
- Room routes still do not authenticate the caller. Definition of done item 3.1 is open. Local posts are trustworthy only as far as loopback and the Surface proxy login.
- Surface does not render the board the daemon and the TUI already have, so a factory card is a raw envelope in the room transcript on the product UI.
- [`OCEAN_PROJECT_MAP.md`](OCEAN_PROJECT_MAP.md) still links the pre-monorepo `Risingtides-dev/ocean-os` and `ocean-surface` repositories. The canonical tree is `KINGMAKER-SYSTEMS/ocean`.
- No Tailscale control plane exists in this repository. The only working placement is the private factory SSH host.
- The factory example config leaves the `cursor` harness disabled. Ocean has no `@cursor/sdk` client.
- Definition of done item 3.7 still has last-write-wins open on Bedrock's durable tree. That is why §8 refuses it for the folder.
- Recent factory-authored commits on `main` record attempts that stopped at a tool-call limit before a final reply (the `#241` message on 2026-12-01). That is harness behavior inside an otherwise green build, not a compile break found here.

The private job-spine note from 2026-11-24 said the operated daemon then returned 404 on the board route and that the running dispatcher checkout was behind `main`. Those observations were not rechecked against a live daemon for this document.

## 13. Open questions

1. For the first second coworker, is Bedrock turned on for one room, or does Phase 2 tailnet enrollment come before any two-human proof?
2. Job-spine R1: which maintainers are trusted authors on which repositories, which rooms are watched, and which triples are relaxed? Proposed default here matches that proposal: one named team repository, one watched room, nothing relaxed.
3. Job-spine R2: do factory lines in a federated room go out as the owner, with a handle prefix, until a non-human federated member exists?
4. May a Cursor cloud attempt push the dispatcher's reserved branch, under the §9 exception, or is Cursor limited to `cursor-cli` until the SDK can run without pushing?
5. Is the local SDK's scrubbed-env plus lease cwd enough confinement, or does every Cursor job stay on `cursor-agent --sandbox enabled`?
6. Who may contribute the first shared folder, and is it a Phase 2 grant that already exists on one machine or a new directory?
7. Does the folder steward live in `ocean-daemon` beside `room_resources.rs`, or in the factory client until room-agent writes are authorized? Proposed: enforcement in the daemon when a room agent writes; the factory enforces its own leases for job clones, and both write the same content-free audit shape.
8. When a tailnet transcript bus exists, do configured Bedrock rooms dual-write, or does an operator pick one bus per room?
9. Crew Stage A is ratified and unfinished as an engine. Does any multiplayer phase wait on it? Proposed: no. Factory jobs stay a client pipeline.

## 14. What a ruling would unlock

An explicit yes on Phase 1 unlocks a Surface board manifest and a private factory change that projects cards and requires confirmation. It does not unlock tailnet enrollment, folder writes, a public dispatcher port, or a Cursor cloud push. Those stay behind the later phases and their own manifests.
