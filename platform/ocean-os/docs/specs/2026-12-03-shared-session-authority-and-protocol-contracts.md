# Shared-session authority and protocol contracts (OMP MP01)

**Date:** 2026-12-03 · **Status:** Accepted contracts; executable in `crates/ocean-agent-sdk/src/shared_session.rs`. No transport, relay or daemon route ships in this package. · **Program:** [#415](https://github.com/KINGMAKER-SYSTEMS/ocean/issues/415), work package MP01.

## Purpose

Ocean adapts Oh My Pi's live session sharing (`/collab`, `/join`, `collab view`) into Ocean-native owners, with multiplayer first. This document fixes the authority and wire contracts every later MP package builds on: who may see a session, who may act on it, what a guest can never do, and which transport trust model counts as acceptance.

It is a contract, not a shipped workflow. The types are in `ocean-agent-sdk`; the evaluator is pure; nothing here admits a guest into a running daemon. Remaining integration is listed at the end.

## Source and provenance

- Upstream: [oh-my-pi](https://github.com/can1357/oh-my-pi) `packages/wire/src/index.ts` (`@oh-my-pi/pi-wire`), audited revision `03c48d073bd4849726cc14750b5aecfa310bdf26` as recorded in [`NOTICE.md`](../../NOTICE.md). MIT; Copyright (c) 2025 Mario Zechner, Copyright (c) 2025-2026 Can Bölük.
- What is adapted: the hub topology (one authoritative host, guests never peer), view versus control links (a link without a write token joins read-only; the host marks the peer read-only and rejects its mutating frames), host-only session mutation, and a bounded guest command set.
- What is not ported: OMP's peer-scoped `agent-cmd` (chat/kill/revive over named subagents), `ui-request`/`ui-response` guest prompts, `fetch-transcript`, the `bus` mirror, and the AES-GCM envelope and relay framing. Tasks between sessions have their own design in Ocean ([`SESSION_MESSAGES.md`](../SESSION_MESSAGES.md)), and worker graphs belong to extensions; guests answering a host's `ask` is a separate decision; encryption is a transport concern named below, not a wire DTO.
- No source is copied. The Rust module is idiomatic Ocean code written from the audited behavior.

## Reconciliation with what exists

| Existing surface | Relationship |
|---|---|
| `multiplayer-phase1` (its `docs/MULTIPLAYER_OCEAN.md` exists only on that branch; holds #395–#403) | That program is cross-daemon room replication between two tailnet coworkers with an ordering node. A shared session is one daemon and its session, viewed or driven remotely. The two are not the same thing and neither replaces the other: a shared session never writes a room log, and a room replica never gains a session grant. Nothing from that branch is imported here. |
| Durable Rooms `/v1/rooms/persistent/*` | Rooms are the durable many-participant record with roster, transcript and agent bindings. A shared session has no roster row and no transcript of its own; the host's session is the record. Participants in a share are host-assigned labels, not Room members. |
| `POST /v1/agent/sessions/{id}/steer` | A guest `steer` is admitted by the share evaluator and then travels the operator steering path unchanged, fenced to the exact live turn. The evaluator never widens the steering route. |
| `POST /v1/agent/turns` | A guest `prompt` is admitted by the evaluator and then enters the turn path with the host's own client identity. Guests never hold the turn's `decision_token`. |
| `PATCH /v1/agent/sessions/{id}/config` and `POST /v1/permissions/{id}/decision` | Host-only. There is no guest wire value for either. |

## Contracts

### Grants

A grant is conferred by the host operator on one participant and is one of two ordered values.

| Grant | Sees | May send |
|---|---|---|
| `view` | Everything the disclosure policy shows | Nothing |
| `control` | Everything `view` sees | Only commands in the policy's `allowed_commands` |

There is no grant for approving tools, changing the model, compacting or deleting the session, inviting or revoking participants, or reaching another session. Those are not "a grant the operator withholds"; they have no wire value, so a guest cannot request them and a grant cannot be mistaken for them. The test `guests_cannot_approve_tools_change_models_or_leave_the_allowlist` pins this by attempting to decode each host-only action as a grant, a policy entry and a command.

### Disclosure policy

| Disclosure | Visible to every participant |
|---|---|
| `summary` | Assistant text, tool-call names, status, participants. No thinking, tool arguments, tool output or workspace paths. |
| `full` | What the host's own client sees: thinking, tool arguments and outputs, and the workspace path. |

Never shareable under any policy: provider credentials, the per-turn `decision_token`, environment blocks, and raw permission arguments. These are not fields on any share frame; `summary` additionally withholds tool arguments and outputs, which is where most secret-shaped content sits. The policy also carries `allowed_commands`, which applies to `control` participants only; a `view` participant sends nothing whatever the list holds. The default policy is `summary` with no allowed commands: a share starts read-only until the host opts in.

### Host-authoritative topology

`topology` has exactly one value, `host_authoritative`. The host daemon is the sole authority: it assigns `ShareId` and `ParticipantId`, holds the grant table, sets the policy, and knows which turn is live. Guests address the host only. A `GuestFrame` names a `share`, never a session; the host alone maps the share to the session it owns, so no frame can address a session the host did not attach. The host never relays a guest frame to another guest as a command.

### Guest command allowlist

`GuestCommandKind` is closed at three values.

| Command | Fields | Admitted when |
|---|---|---|
| `prompt` | `text` | No turn is live on the share |
| `steer` | `turn`, `text` | `turn` is the share's live turn and it accepts steering |
| `cancel` | `turn` | `turn` is the share's live turn and it accepts steering |

`turn` is an exact reference to the turn the host named in an earlier `accepted` acknowledgement. A stale turn id from an earlier turn of the same session is refused, so a replayed frame cannot land in a replacement turn's inbox. `text` is nonempty and at most 32 KiB, the daemon's own steering ceiling.

### Wire frames

`protocol` is `ocean.share.session` and `version` is `1`; both are strict markers that refuse to decode otherwise, so an old host and a new guest reject each other at the wire boundary rather than misreading a frame. Every object is `deny_unknown_fields`.

```json
{"protocol":"ocean.share.session","version":1,"share":"<uuid>","participant":"<uuid>","command":{"command":"steer","turn":"<uuid>","text":"focus on the parser"}}
```

```json
{"outcome":"accepted","turn":"<uuid>"}
{"outcome":"refused","reason":"not_permitted"}
```

The host answers every frame with one `HostAck`. `accepted` names the turn the command entered, so a guest can fence a later steer or cancel against exactly that turn; an accepted `prompt` returns the nil turn because the turn does not exist until the host starts it. `refused` carries one fixed `Refusal` and nothing else; no refusal echoes guest text, a host path, a model id or a parser message.

### Evaluation order

`Authority::evaluate` is the single gate between a guest frame and a session. The order is fixed and each step is total:

1. `protocol` or `version` mismatch → `unsupported_protocol`
2. `share` is not this share → `unknown_share`
3. `participant` holds no grant → `unknown_participant` (this is also what a revoked participant sees)
4. grant is not `control` → `not_permitted`
5. command kind is not in `allowed_commands` → `command_not_allowed`
6. the named turn is not the share's live, steerable turn (or a `prompt` arrives while one is) → `no_active_turn`
7. otherwise `accepted`

A frame that does not decode is `malformed` and is never evaluated. The derived serde error names the offending key (it is a developer-facing parser message), so a host must map every decode failure to the fixed `malformed` refusal before it answers a guest; the wire test exercises that mapping.

`Authority::new` refuses a grant table that names a participant twice. Revocation is the host dropping a grant; from the next frame the participant is `unknown_participant`.

## Transport acceptance: trusted TLS alpha versus blind-relay E2EE

The contracts above are independent of how frames travel. The transport is not, and the two transports Ocean may use carry different trust and different acceptance.

### Alpha: trusted TLS

The first integration runs over a connection the guest already trusts: the daemon's own HTTPS or the Surface proxy over a private network, with the host's certificate verified by the guest. The transport is confidential and authenticated to the guest, and the host daemon terminates it. The host therefore sees everything a guest sends and the guest sees the disclosed session as the daemon emits it; the grant evaluator above is the only thing standing between a guest and the session.

Acceptance for the alpha:

- A `view` participant's every frame is refused `not_permitted` and no session event beyond the policy reaches it.
- A `control` participant's prompt, steer and cancel reach only the shared session, fenced to the exact live turn.
- No guest frame in any spelling reaches `POST /v1/permissions/{id}/decision` or `PATCH /v1/agent/sessions/{id}/config`; the evaluator has no path to either.
- Revocation takes effect on the next frame with no restart.

What the alpha does not claim: anything about a relay. There is no relay in the alpha and the document offers none.

### Later: blind-relay E2EE

OMP's relay sees only opaque bytes: every frame is sealed with a room key that lives only in the link, and the relay routes on a plaintext peer-id prefix. That is a stronger property than trusted TLS, because the host's transport operator no longer sees session content. It is also a different proof, and it is not accepted by the contracts in this document.

Acceptance for a blind relay requires, beyond the alpha's checks:

- A frame the relay can read is a defect: the relay sees the envelope only, never a command, a text, a turn id or an ack.
- The write token that distinguishes a control link from a view link is bound to the sealed channel, not to a plaintext prefix, so a relay cannot promote a viewer.
- The host still evaluates every decrypted frame through the same `Authority::evaluate`; decryption never admits.
- A relay that drops, reorders or replays sealed frames cannot cause a stale turn to be reached (the exact-turn fence above is the replay defense) and cannot cause a revoked participant to be re-admitted.

Until those are demonstrated, E2EE is a design target, not a shipped property. A mock or standalone library is not a shipped workflow; neither is this document.

## Executable checks

From `platform/ocean-os`:

- `cargo test --locked -p ocean-agent-sdk --test shared_session_wire` — golden fixtures round-trip byte-exact; malformed, unknown, duplicate, out-of-bounds and wrong-version frames are refused; decode failures map to the fixed `malformed` refusal.
- `cargo test --locked -p ocean-agent-sdk --test shared_session_authority` — the full participant × command matrix, exact-turn fencing, cross-share and cross-session refusal, allowlist bounds on a controller, revocation, protocol enforcement and the closed allowlist.
- `cargo clippy --locked -p ocean-agent-sdk --all-targets -- -D warnings`.

## Remaining integration and rollout

- No daemon route opens a share, admits a participant or evaluates a frame yet. The evaluator is ready to be called from `ocean-daemon` once a transport exists; nothing in this package authorizes a route.
- No client renders a share or sends a `GuestFrame`. Surface and the TUI keep rendering the host's own session.
- The trusted-TLS alpha transport is unbuilt; the blind-relay E2EE transport is undesigned beyond the acceptance above. Neither is activated by this document.
- Durable revocation across a daemon restart is not specified: the grant table is host memory until a later package persists it.
- `multiplayer-phase1` keeps its do-not-merge holds (#395–#403); this package neither depends on nor lifts them.
