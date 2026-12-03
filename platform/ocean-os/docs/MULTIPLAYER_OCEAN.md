# Multiplayer Ocean

**Status:** operator direction from Johnny (`Risingtides-dev`), revised 2026-12-01.
**Authorizes:** this shape, including the phase 1 slice below. The operator authorized Phase 1 implementation on `multiplayer-phase1`. This revision replaces the earlier draft that kept the factory as a private client and postponed Tailscale.

**Implementation status:** Phase 1 is incomplete. The direct mTLS ordering listener admits a narrow allowlist: bounded open and projected transcript pages, message SSE, exact receipts, message submission/cancellation and work intake. It requires a current enrolled certificate and room roster binding plus exclusive supported-writer ownership; WhoIs alone cannot bind an established connection. The CLI reaches the ordering node directly. Native Surface reads its owner-configured ordering room through a typed mTLS bridge; direct Surface message submission remains disabled until trigger consumption is production-ready. Neither path authorizes replica client access. Replica client reads, writes, SSE and recovery remain closed pending a safe live authority and delivery fence. The serial dispatcher, worker journal, isolation fixtures and no-PR canary gate are unhosted or fail closed; they do not execute production work. The GitHub runner refuses pushes while check and credential authority are unverified. No two-machine shared-room acceptance or protected hosted canary has passed. See `PHASE1_REPORT.md` and [the acceptance procedure](MULTIPLAYER_OCEAN_ACCEPTANCE.md).

Coworkers send work into Ocean rooms. Their agents work in the same room. The factory is Ocean. The tailnet is the network.

Shipped behavior stays in [`ARCHITECTURE.md`](ARCHITECTURE.md) until a phase changes it. The 2026-08-16 distributed-workspace concept and Gate 0 remain the threat model this design tightens, not a second plan: [`specs/2026-08-16-ocean-rooms-distributed-workspace-architecture.md`](specs/2026-08-16-ocean-rooms-distributed-workspace-architecture.md), [`specs/2026-08-17-ocean-rooms-gate0-decisions-and-threat-model.md`](specs/2026-08-17-ocean-rooms-gate0-decisions-and-threat-model.md).

## 1. Baseline before this branch

This section records the 2026-12-01 baseline before the multiplayer branch. Present-tense statements in this section describe that baseline, not the current branch. The implementation-status note above and owning devlogs describe current behavior.

One local `ocean-daemon` on `:4780` is the authority. TUI, CLI, ACP, and Surface are clients ([`ARCHITECTURE.md`](ARCHITECTURE.md)). Rooms already exist: `ocean-store` holds the roster, transcript, access row, and outbox; Surface speaks `/v1/rooms/persistent/*` (`apps/ocean-surface/docs/OCEAN_ROOMS_PRODUCT.md`). A local human post is authored as the single daemon owner from `GET /v1/me`. `GET /v1/identity` reads `member.toml` and is not caller authentication (`crates/ocean-daemon/src/identity.rs`, [`TEAM_ONBOARDING.md`](TEAM_ONBOARDING.md)). Room routes do not authenticate the caller. Definition of done item 3.1 records that gap. Several mutations are operator-ungated by the router contract in `crates/ocean-daemon/src/main.rs` (`OPERATOR_UNGATED_ROOM_MUTATIONS`). Per-reader cursor and prefs routes are loopback-trust on purpose (`ocean-daemon` AGENTS.md).

Room transport to another person is Bedrock. `crates/ocean-daemon/src/room_federation.rs` is the outbound client. `create_invite` returns `IntentError::Unavailable` when that client or the owner token is missing, and `persistent_rooms.rs` maps that to HTTP 503 `federation_unavailable`. `crates/ocean-daemon/src/room_connection.rs` stores one service origin and does not prove the link is up. Onboarding does not activate federation.

There is no Tailscale implementation. `host_guard.rs` only comments that a loopback daemon may sit behind `tailscale serve`. No crate reads a peer identity, discovers nodes, or places a job.

The factory is a separate Python process. It is a client of the daemon, which is the relationship this design ends.

| Python module | What it does now |
| --- | --- |
| `factory/dispatcher.py` | Deterministic claim, admit, reap, watch, merge, stuck. Models do not make those decisions. |
| `factory/harnesses.py` | `claude-cli`, `codex-cli`, disabled `cursor-cli` (`cursor-agent --sandbox enabled`), and `ocean` via `POST /v1/agent/turns` |
| `factory/ocean.py` | Loopback client. Posts into the `factory` room as the daemon owner. |
| `factory/hosts.py` | `LocalHost` and `SshHost`. The SSH target is a tailnet address. Interactive Tailscale SSH checks fail closed. `OceanTurn` refuses a non-local host. |
| `factory/workspace.py` | One git clone per job. Shared worktrees are refused. |
| `factory/policy.py` | Permission decisions for tools inside the checkout |
| `factory/state.py` | SQLite job memory. GitHub is the shared record. |
| `factory/gh.py` | CI watch and `merge --match-head-commit`. Workers do not push or merge. |
| `factory/notify.py` | Room lines and Telegram |
| `factory/launchd.py`, `factory/watchdog.py` | Separate LaunchAgents from `dev.risingtides.ocean-daemon` |

Cursor in this repository is only the ACP editor extension at `apps/ocean-surface/vscode-extension/`. Nothing imports `@cursor/sdk`.

Contributed folders are local and read-only in the tools that shipped. `ResourceAccessMode` in `crates/ocean-store/src/room_resources.rs` is `list < read < write < execute`. Admitted tools are `room_list` and `room_read`. The local root never leaves the node. Hashline (`crates/ocean-hashline/src/lib.rs`) already refuses a file edit whose 4-hex hash drifted.

`platform/ocean-os/AGENTS.md` and `crates/AGENTS.md` forbid a core fleet scheduler and a `spawn_worker` runtime. This direction amends that sentence for one crate, `ocean-factory`, when phase 1 is implemented. It does not put scheduling inside `ocean-runtime` or revive named subagents in the agent loop. `plugins/ocean-subagents/` stays a tool plugin over ordinary turns. It is not the factory.

## 2. Goals

The remaining sections describe the authorized target unless explicitly marked as current implementation.

- Any coworker on the tailnet can send work into a room, and agents in that room work beside them.
- The caller on a room route is a tailnet identity, checked before the handler runs.
- Coworker daemons sync the room over the tailnet. Bedrock is not the room bus.
- The factory dispatcher, harnesses, queue, CI gate, and merge run inside Ocean and place jobs on tailnet nodes that have capacity.
- A durable room folder admits writes only through leases and hashline.
- Cursor participates through `@cursor/sdk` as one harness.

## 3. Non-goals

- A second agent runtime in Surface, in the editor, or in a Python process.
- Publishing tailnet inventories, tokens, or Telegram configuration into this public tree.
- Carrying folder bytes or shell sessions through a coordinator.
- Cross-tailnet rooms. Gate 0 Decision 1 stays: one tailnet, direct operations, no SSH fallback and no public relay.
- Sandbox or approval bypass flags. The factory config loader rejects them today; the Rust harness loader keeps that rejection.
- Last-write-wins on the shared folder. Definition of done item 3.7 still has that mode open on Bedrock's tree; the folder steward does not copy it.
- Deleting Bedrock's knowledge, search, and ledger role in [`OCEAN_PROJECT_MAP.md`](OCEAN_PROJECT_MAP.md). Those stay optional and off the room path.

## 4. Shape

```text
coworker A daemon                         coworker B daemon
tailnet identity A                        tailnet identity B
        |                                         |
        +---- tailnet room log (roster, transcript, jobs)
        |
        +---- ocean-factory, in process
                 |  pick a node with capacity
                 v
              node runs the harness
                 ocean turn (ocean-agent / ocean-runtime)
                 claude-cli | codex-cli | cursor-sdk
                 |
                 v
              CI on the observed head, merge --match-head-commit
              result appended to the room log
```

The target has every coworker run Ocean without a separate factory process. The separate factory has not yet been retired.

## 5. Rooms where coworkers send work

A room is still the durable record in `ocean-store`: roster, append-only transcript, mentions, trigger policy, board projection. `GET /v1/rooms/persistent/{key}/board` and the TUI `/board` view stay the job's public face. Surface grows that renderer in phase 1 because coworkers live in Surface, and it has no board today.

Membership kinds stay `ocean_core::RoomParticipantKind`: `Human`, `Agent`, `Bot`, `Tool`, `System`. Humans are tailnet users. Agents are the folder packages already authorized by `room_agent_authority.rs`, plus factory harness runs projected as work cards (`room_agent_runs.rs`). The factory account is a `Bot` row owned by Ocean, not a human post forged as the daemon owner. `factory/ocean.py` posts as the owner today because the daemon fills a missing author with `GET /v1/me`. That stops.

Any enrolled human may submit work: a room message, a mention, or a board card assigned to the factory bot. The durable transcript row is the request. Agent, bot, and system rows do not create jobs. Request text does not widen permissions or the merge rule. A model may still decline. A model does not merge.

GitHub issues from an allowlisted repo remain an intake, served by the same queue. They are not the only door. The room is the door.

Two Surface windows on one daemon are still one person. Two coworkers are two daemons whose tailnet identities are on the roster.

## 6. Tailscale from day one

Tailscale is how Ocean authenticates, finds nodes, syncs rooms, and places jobs. Phase 1 builds this. It is not a later transport under a Bedrock room.

### 6.1 Identity is the auth

Phase 1 changes room-route auth. Definition of done item 3.1 is the bug.

LocalAPI WhoIs identifies the current address mapping, not the node key that authenticated an already established TCP connection. Phase 1 therefore uses mutual TLS on the direct tailnet listener: an operator enrolls a certificate fingerprint together with its Tailscale node key, user and room member. The peer proves possession of the certificate key on that connection; the fingerprint-to-node binding is explicit enrollment, not an assertion derived from WhoIs. This adds a certificate credential to the original design. A tailnet address or a pre-connect WhoIs lookup alone cannot authorize access. No proxy, Tailscale Serve or Funnel sits in front of the room listener. Only the explicitly allowed ordering-room methods are admitted; each requires current durable enrollment and holds its authority guard until the accepted TLS transport shuts down. Kernel or network bytes queued before shutdown cannot be recalled. A revoked DER certificate fingerprint cannot be enrolled again; a replacement certificate may reuse private-key material, and revocations predating the tombstone migration cannot be reconstructed. The exclusive lock prevents other current supported Ocean store openers, but cannot constrain old binaries or raw SQLite writers. Do not run those against the authority database.

Ordering read pages preflight at most 32 rows and 512 KiB of text per transaction, omit host-local workspace and session details, and project structured System audit rows. A replica containing older raw audit records fails closed on a conflicting replay; no automatic rewrite is provided. Legacy ordering rooms with conflicting federation state or history remain durably quarantined until an explicit recovery mechanism exists. Replica client ingress and remote `/v1/me` remain closed.

The target requires each admitted room handler to satisfy both conditions:

1. the connection proves an enrolled certificate bound to the node and user;
2. that node is bound to a human member of this room, or it is the local node acting for its own enrolled user.

`GET /v1/me` for that request is that member, not a single owner shared by every caller. `member.toml` remains the local display name. It stops being something a caller can lean on. `GET /v1/identity` stays a config projection and is not the gate.

Loopback without a tailnet identity no longer authorizes a room mutation. The local Surface and TUI present the machine's own node identity. The operator key in `room_operator.rs` stays for machine-local provider login. It is not how a coworker joins a room. The router contract (`router_contract_operator_gates_match_the_room_route_table`, `OPERATOR_UNGATED_ROOM_MUTATIONS`, `PER_READER_ROOM_STATE_ROUTES`) is updated in the same change as the handlers, the room-route table in `OCEAN_ECOSYSTEM_CONTRACT.md`, and the route-count sentence in [`ARCHITECTURE.md`](ARCHITECTURE.md).

Tailnet membership is not room membership. A peer who is on the tailnet and not on the roster can see nothing in the room. Roster changes are an explicit admit by a member who is already on the room.

### 6.2 Discovery

Each daemon advertises, on the tailnet, its node key, Ocean build, free disk, and harness slots. Peers are the Tailscale status list filtered to nodes that answer that advertisement. `factory/hosts.py` `SshHost` is not this list. SSH is not the room protocol and not the job protocol. Gate 0 Decision 1 already excludes it.

### 6.3 Room sync replaces Bedrock for room transport

Bedrock is demoted off the room path.

Today the other person's transcript arrives only through `room_federation.rs`: bearer auth, SSE, an outbox, and a Bedrock `global_sequence`. Without that client, invite mint is 503 and the room stays `local`. That is why coworkers cannot send work together.

The replacement is tailnet replication of the log `ocean-store` already owns (`messages` and their `seq`, roster rows, job rows). One daemon, the room's ordering node (the creator, until the roster moves it), assigns the room order. Every other enrolled daemon submits a write over the tailnet with its node identity and then pulls the ordered log. Both coworkers write. Neither write is proxied through Bedrock. Access states `connecting`, `live`, `recovering`, and `revoked` describe the tailnet link to the ordering node, not a Bedrock SSE lease.

`room_connection.rs` stops being the way a team is chosen. A new multiplayer room does not register with Bedrock and does not mint a Bedrock invite. Existing Bedrock rooms keep their current client until an operator migrates them. After migration, `room_federation.rs` is not on the delivery path. Bedrock, if a deployment still runs it, is the optional knowledge plane in [`OCEAN_PROJECT_MAP.md`](OCEAN_PROJECT_MAP.md): shared documents, search, ledger. It does not authenticate members, order the transcript, or dispatch jobs.

### 6.4 Placement

`ocean-factory` reads the advertisements and assigns a job to a node with free disk at or above the current factory `min_free_gb` policy, a free harness slot, and a passing doctor (the CLI is logged in, or the local daemon can run an Ocean turn). Ocean-routed work runs inside the target daemon's `ocean-agent` and `ocean-runtime`. It no longer refuses every host that is not the dispatcher machine. CLI and Cursor harnesses run on the node that was assigned, in a per-job clone, and return the result to the ordering node over the tailnet. The assignee does not accept a raw shell. The request is a harness job.

## 7. The factory becomes Ocean

The target moves the Python behavior into a daemon-hosted crate, not an HTTP client of the same daemon. The Python runner has not been deleted; the current daemon only has policy-bound work intake and does not host the dispatcher.

### 7.1 Where the code goes

This is a migration map, not an inventory of implemented modules. The daemon host, worker transport, several listed adapters and reclaim logic remain unimplemented.

| Factory today | Ocean owner | Notes |
| --- | --- | --- |
| `dispatcher.py` state machine | `crates/ocean-factory/src/dispatch.rs` | Same transitions: claim, admit, reap, watch, merge, stuck. Deterministic. The daemon host in `crates/ocean-daemon/src/factory.rs` is still required; the existing serial loop is unhosted. |
| Job queue and resume memory | `crates/ocean-store/` tables `factory_jobs`, `factory_attempts` | New store module `factory_jobs.rs`. The daemon holds job state because the factory is Ocean. This reverses the private job-spine note that the daemon holds no job row. |
| `harnesses.py` `claude-cli` | `crates/ocean-factory/src/harness/claude_cli.rs` | Same argv shape, sandbox flags still rejected at load. |
| `harnesses.py` `codex-cli` | `crates/ocean-factory/src/harness/codex_cli.rs` | Sandbox stays `read-only` or `workspace-write`. |
| `harnesses.py` `cursor-cli` and the new SDK | `crates/ocean-factory/src/harness/cursor.rs` | `@cursor/sdk`. See §9. The disabled CLI adapter is retired with the Python. |
| `harnesses.py` `OceanTurn`, `ocean.py` | `crates/ocean-factory/src/harness/ocean_turn.rs` | Calls `ocean-agent` / `ocean-runtime` on the target node in process. No loopback `POST /v1/agent/turns` from a second program. |
| `hosts.py` | `crates/ocean-factory/src/placement.rs` plus `tailnet.rs` | Tailnet advertisements. SSH host kind is deleted. |
| `workspace.py` | `crates/ocean-factory/src/checkout.rs` | One clone per job. Shared git worktrees stay forbidden. |
| `policy.py` | existing `ocean-runtime` permission gates | Path confinement for a job is the checkout lease. The Python decider is deleted, not reimplemented. |
| `gh.py` CI and merge | `crates/ocean-factory/src/github_merge.rs` | Required checks, no `--admin`, `--match-head-commit` on the head this daemon saw. Distinct from the read-only projections in `crates/ocean-daemon/src/github.rs`. |
| `notify.py` room posts | room transcript and `ocean-board` cards | Written through `ocean-store` and `room_board`. The bot row is the author. |
| `notify.py` Telegram | not ported | Operator paging is outside this crate. |
| `launchd.py`, `watchdog.py` | deleted | The supervised daemon (`ops/install-ocean-daemon.sh`, LaunchAgent `dev.risingtides.ocean-daemon`) is the process. Heartbeat failure restarts that agent, not a second one. |
| `reclaim.py` | `crates/ocean-factory/src/reclaim.rs` | Same rule: only superseded build units, fail closed on unreadable process use. |

`crates/AGENTS.md` indexes the existing `ocean-factory` crate and it inherits `publish = false`. The eventual daemon host should start the loop and expose job status without reimplementing transitions; the current `factory.rs` only admits work.

Workers still do not push, open PRs, or merge. The dispatch loop does, after CI. A harness that cannot start spends no attempt, on the adapter's own word or a failed doctor, which is the rule already in `HarnessResult.unavailable`.

### 7.2 What is deleted from `Risingtides-dev/factory`

After phase 1's canary runs on Ocean, delete the runner:

- `factory/dispatcher.py`, `harnesses.py`, `ocean.py`, `hosts.py`, `workspace.py`, `policy.py`, `state.py`, `gh.py`, `notify.py`, `launchd.py`, `watchdog.py`, `reclaim.py`, `prompts.py`, `config.py`
- `config.example.json`, the LaunchAgent labels `com.risingtides.factory` and `com.risingtides.factory-watchdog`, and the tests that drive that process
- the package entry `python3 -m factory`

The private repo is then archived. It does not keep a second dispatcher "for emergencies." Room policy that was only in that config (which repos a coworker may queue, which checks are required) moves into the room profile references `ocean-store` already has for repos (`room_profile.rs`) plus operator config on the ordering node. It is not copied into public docs as a host list.

`plugins/ocean-subagents/` is untouched. It spawns child Ocean turns inside one session. Factory jobs are queue rows with CI and a merge.

## 8. Durable shared folder

The room holds a folder. A steward on the owning node admits writes. This is the shipped Phase 2 grant (`crates/ocean-store/src/room_resources.rs`) plus the write path the 2026-08-16 architecture left for its Phase 5.

The contributing daemon owns the bytes. The room profile stores a reference. The root, the bytes, and any credential stay off the tailnet log and off Bedrock. Audit rows store the lease id, actor member, grant id, generation, and outcome. They store a path digest, not the path, which is the rule already in `room_resources.rs`.

A lease is exclusive for one prefix of one grant generation. Overlapping prefixes collide; the later acquirer is refused. A factory checkout is a lease whose prefix is that job's clone. A human on the owning machine takes the same lease type. Disjoint prefixes proceed together. Revoke or generation bump invalidates the lease before the next write. A restart re-reads `factory_jobs` and re-acquires. It does not silently hand the directory to the next attempt.

Edits carry the hashline tag from `crates/ocean-hashline/src/lib.rs`. A mismatch leaves the file untouched. Recovery uses only hashline's snapshot path. A git merge inside a checkout follows the current squash-rebase rule: nonempty head, successful conflict listing, continue only with the unmerged paths named. Two writers do not last-write-wins.

Room-agent write tools arrive with this steward, not before. Until then, agents in a granted folder keep `room_list` and `room_read`. Factory harnesses write only inside the lease. A write into the grant with no lease stays local and is not replicated.

## 9. Cursor harness

The target Cursor adapter is a harness inside Ocean, alongside `claude-cli` and an in-process Ocean turn. The ACP extension remains the editor interface. The current `cursor-sidecar/` is a pinned local SDK adapter; no daemon-hosted Cursor execution path exists.

Phase 1 uses the local SDK on the assigned node: `Agent.create({ local: { cwd } })` with `cwd` set to the job clone. Local agents do not branch or push, which matches "workers do not push." The pinned SDK supports `sandboxOptions: { enabled: true }`; the sidecar enables it and leaves `settingSources` empty. The offline macOS sandbox fixture tests some filesystem, descriptor and network denials but is not a production launcher. Host credential-read confinement, checkout identity, and explicit provider credential custody remain unproven, so daemon execution remains disabled.

Cloud SDK runs (`cloud: { repos }`) are a later switch on the same harness. They push a branch, so they are off in phase 1. When enabled, they may push only the branch the dispatcher reserved, with `autoCreatePR` false. The intended GitHub gate must still verify required checks at the observed head and preserve expected-base CAS and server protection. Omitting `cloud` silently runs local; the harness passes `local` explicitly.

Ocean turns remain the path for models the daemon already routes. Cursor is the path for a Cursor account. Neither calls the other's credentials.

## 10. Phases

### Phase 1 — two coworkers, one tailnet, one Ocean factory

This is the first slice that is already the product, not a preview of it.

- Tailnet identity on every `/v1/rooms` route, as §6.1. A caller who is not an enrolled node for a roster member is refused. Update the router contract, the ecosystem route table, and the architecture route counts together.
- Two daemons on one tailnet share one room. Either human submits work. The ordering node sequences the log. The other node submits and replicates over the tailnet. No Bedrock client on that room. Invite mint is not the join path.
- `ocean-factory` runs inside the ordering daemon. A human message becomes one job row in `ocean-store`. The dispatcher places it on a tailnet node with capacity, including the other coworker's daemon.
- The assignee runs an in-process Ocean turn or the local Cursor SDK harness in a per-job clone and appends the result to the room. Surface and the TUI both show the board card move.
- For a git job on one canary repo, the dispatcher merges only when required CI is green on the head it saw.

Done when coworker A and coworker B, on two machines, both post into the room, one of those posts runs on the other machine, the room shows the result on both, and a non-tailnet caller cannot mutate the room.

Claude and Codex harness modules are in the same crate in this phase so the Python runner can be deleted at the end of it. The acceptance run uses the Ocean turn and one Cursor SDK job. The canary must not depend on `python3 -m factory`.

### Phase 2 — folder steward

Leases, hashline admission, and content-free audit on a contributed grant, as §8. Room-agent writes go through that steward. Factory clones are leases. The Python checkout module is already gone.

### Phase 3 — cloud Cursor and migrated Bedrock rooms

Enable the cloud switch on `harness/cursor.rs` under the push rules in §9. Migrate an existing Bedrock room onto the tailnet log, then stop calling `room_federation.rs` for delivery. Bedrock knowledge routes stay as they are.

## 11. Phase 1 scope

In:

- `crates/ocean-daemon/src/tailnet.rs` and the room-route auth change
- tailnet room log between two daemons
- `crates/ocean-factory/` with dispatch, store-backed queue, placement, checkout, `ocean_turn`, `cursor`, `claude_cli`, `codex_cli`, and `github_merge`
- `crates/ocean-daemon/src/factory.rs` hosting that crate
- `crates/ocean-store` job tables
- board rendering in Surface for those cards
- deletion of the Python runner listed in §7.2 once the canary is green

Out:

- folder write tools and leases (phase 2)
- Cursor cloud push (phase 3)
- cross-tailnet rooms, SSH job hosts, Telegram
- moving Bedrock knowledge, search, or ledger
- scheduling inside `ocean-runtime` or `plugins/ocean-subagents/`

## 12. Contract this direction changes

When phase 1 is implemented, the root and `crates/AGENTS.md` sentences that forbid a core fleet scheduler gain one exception: `ocean-factory`, hosted by the daemon, owns this queue. `ocean-runtime` still does not spawn workers. Gate 0's tailnet boundary stays; the enrolled mTLS certificate provides the additional connection-bound credential described in §6.1. The private job-spine proposal in the factory repo is superseded: the daemon does hold the job, and a federated Bedrock row is not how work is confirmed.

## 13. Breakage this is aimed at

Not reproduced by booting the app. Public `Build` on `main` succeeded on 2026-12-01 (run 641, `94ed159b`).

At the baseline, the multiplayer failure was structural. Invite mint without a federation client returned 503 `federation_unavailable`; Room routes lacked connection-bound caller authentication and Surface did not render the board. The current branch has partial direct ordering authentication and a board projection, with the remaining limitations listed above. [`OCEAN_PROJECT_MAP.md`](OCEAN_PROJECT_MAP.md) still links `Risingtides-dev/ocean-os` instead of this monorepo. The factory that actually merges work is a Python client outside Ocean, its Cursor harness ships disabled, and Ocean turns cannot leave the dispatcher machine. Phase 1 is the repair for the auth gap, the missing second coworker, and the split factory.
