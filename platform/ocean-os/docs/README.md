# Ocean OS documentation

This index separates implemented current state from reference material,
proposals, and history. If two documents conflict, source plus the current
contract listed here wins; do not reconcile by averaging old prose.

Documentation policy: [`OCEAN_DOCUMENTATION_CONTRACT.md`](OCEAN_DOCUMENTATION_CONTRACT.md).

## Start here

| Question | Current authority |
| --- | --- |
| What does Ocean OS own? | [`../README.md`](../README.md) and [`OCEAN_PROJECT_MAP.md`](OCEAN_PROJECT_MAP.md) |
| How is the runtime assembled? | [`ARCHITECTURE.md`](ARCHITECTURE.md) |
| How do I build, run, verify, deploy, or recover it? | [`OPERATIONS.md`](OPERATIONS.md) |
| Which package owns a change and what is its narrow test? | [`../crates/AGENTS.md`](../crates/AGENTS.md) |
| What is still open? | [`../ROADMAP.md`](../ROADMAP.md) |
| How does one session or program give work to another? | [`SESSION_MESSAGES.md`](SESSION_MESSAGES.md) |
| What changed over time? | [`events/`](../../../events/) at the monorepo root, one file per entry |

## Current contracts

- [`OCEAN_PROJECT_MAP.md`](OCEAN_PROJECT_MAP.md) — canonical four-repository
  ownership and connection map.
- [`ARCHITECTURE.md`](ARCHITECTURE.md) — implemented runtime layers, state
  ownership, request flow, and client boundary.
- [`SESSION_MESSAGES.md`](SESSION_MESSAGES.md) — messages and tasks between sessions: record,
  states, calls, promises, limits and failures, each marked `built` or `planned`, and what still
  has to move to them.
- [`OPERATIONS.md`](OPERATIONS.md) — concise local and supervised operating path.
- [`OCEAN_WORKSPACE_BINDING.md`](OCEAN_WORKSPACE_BINDING.md) — cwd/project/session binding invariants; verify source symbols rather than relying on line numbers.
- [`DAEMON_REFACTOR_MISSION.md`](DAEMON_REFACTOR_MISSION.md) — active behavior-neutral daemon extraction mission, progress, and target.
 - [`ocean-os-site/PUBLIC_EVIDENCE_POLICY.md`](ocean-os-site/PUBLIC_EVIDENCE_POLICY.md) — public-site evidence classes, sensitive-data exclusions, current capture decisions, and safe-recapture checklist.

## Package and subsystem references

- [`RELIABILITY_SOAK.md`](RELIABILITY_SOAK.md) — soak fault injection (daemon restart,
  simulated sleep/wake, model unload/reload, network loss), outcomes, short and
  long-mode commands; the 8-hour real-model run still needs a person.
- [`DEVICE_ACTIONS.md`](DEVICE_ACTIONS.md) — let Ocean run agreed actions on another
  machine over SSH: the key, the gate on the machine, `devices.toml`
  ([example](devices.toml.example)) and what each result means. Off by default.

- [`OCEAN_RUNTIME_OPERATOR_GUIDE.md`](OCEAN_RUNTIME_OPERATOR_GUIDE.md) — extended API/configuration/troubleshooting reference; the concise `OPERATIONS.md`, executable route parity, and source override stale examples.
- [`AGENT_RENDER_PROTOCOL.md`](AGENT_RENDER_PROTOCOL.md) — render-protocol design and implementation reference; verify interaction behavior against daemon handlers and SDK types.
- [`OCEAN_BROWSER_CONTROL_PLANE.md`](OCEAN_BROWSER_CONTROL_PLANE.md) and [`OCEAN_BROWSER_CONTROL_SURFACE.md`](OCEAN_BROWSER_CONTROL_SURFACE.md) — browser planning and presentation references; current tools and typed context live in source.
- [`../oceanbuddy.md`](../oceanbuddy.md) — Ocean Buddy free-device workstation: typed attachment mock plus installable iPhone/watchOS shells for bounded foreground Realtime voice, with explicit hardware/non-goals.
- [`OCEAN_CALL_SETUP.md`](OCEAN_CALL_SETUP.md) — optional call/voice setup reference; external account, phone, and end-to-end status require live revalidation.
- [`OCEAN_COMPUTER_USE_EVAL.md`](OCEAN_COMPUTER_USE_EVAL.md) — the `ocean_eval.py computer-use` subcommand: frozen 20-task set, stub CI run, real local-model run and failure-class table; no real-model results are claimed.
- [`LONGHOUSE.md`](LONGHOUSE.md) and [`LONGHOUSE_ORCHESTRATION.md`](LONGHOUSE_ORCHESTRATION.md) — current Longhouse subsystem overview, entry-path behavior, orchestration boundaries, and explicitly labeled target work.
- [`OCEAN_NATIVE_INTERNALS_MAP.md`](OCEAN_NATIVE_INTERNALS_MAP.md) — focused
  `ocean-agent` internal seams; verify planned sections before acting.
- [`../crates/ocean-search/README.md`](../crates/ocean-search/README.md) — contract of the
  bounded typed search behind `OCEAN_SEARCH_ENGINE=native`, and its trusted-root/non-confinement boundary.
- [`HOOKS.md`](HOOKS.md) — programs that Ocean runs when something happens in a chat: how to write one, test it and see its runs, and the desktop alert.
- [`PLUGINS.md`](PLUGINS.md) — subprocess plugin contract and local scaffolding, build, and validation.
- [Persistent execution kernel protocol](specs/2026-12-03-execution-kernel-protocol.md) — EX01 private Python/JavaScript wire and callback admission; runtime integration is tracked separately.
- [`OCEAN_ECOSYSTEM_CONTRACT.md`](OCEAN_ECOSYSTEM_CONTRACT.md) — detailed
  session/surface ecosystem invariants.
- [`examples/agents/README.md`](examples/agents/README.md) — folder-as-agent
  examples.
- [`examples/extensions/turn-counter/README.md`](examples/extensions/turn-counter/README.md) —
  a small extension package to install, read and copy.
- Factory/orchestration operating references moved to the private
  `risingtides-agents` repository (`docs/orchestrator/`) on 2026-07-19;
  workflow behavior remains subordinate to runtime permissions and source truth.

## Plans and retained evidence

`specs/` and `superpowers/` contain design proposals, completed implementation
plans, extraction manifests, benchmarks, and characterization reports. Their
presence does not mean an item is current or unimplemented. Read the status in
the document and verify source before using one as a work order.

Active plans:

- [Rooms Phase 3 remote-resource authority/wire proposal](specs/2026-12-04-ocean-rooms-phase3-remote-resource-manifest.md) — Proposed, awaiting operator acceptance; no remote capability activation. Assurance and implementation planning remain separate proposals, not merge prerequisites for this draft.
- [Phase 3 capacity fixture/report](fixtures/phase3-capacity.md) — deterministic cap arithmetic and conservative reservations; not storage-performance evidence or operator acceptance.
- [Rooms Phase 3 assurance proposal](specs/2026-12-04-ocean-rooms-phase3-security-and-rollout-checklist.md) — proposed audit, threat-test and staged rollout acceptance checklist; awaiting operator acceptance, not authority to implement or enable remote reads.

- [`specs/2026-09-01-ocean-rooms-definition-of-done.md`](specs/2026-09-01-ocean-rooms-definition-of-done.md) — the production-grade finish line for Ocean Rooms across ocean-os, ocean-surface and ocean-bedrock, written 2026-09-01 from three read-only assessments. It records member-visible outcomes, current evidence, owners, and the executable checks or remaining check gaps known for each criterion. It authorizes no implementation by itself.
- [`specs/2026-07-16-ocean-minimizer-command-capture-runtime-integration-design.md`](specs/2026-07-16-ocean-minimizer-command-capture-runtime-integration-design.md) — reviewed design for conservative minimization of explicitly tokenized Bash argv in active-run provider requests; live events and durable session history stay raw, while exact recovery artifacts remain pinned for the projection lifetime. Implementation is a separate characterization-first checkpoint.
- [`specs/2026-07-14-ocean-extensions-architecture-and-migration-manifest.md`](specs/2026-07-14-ocean-extensions-architecture-and-migration-manifest.md) — approved extension architecture, ownership boundaries, accepted Phases 0–1 evidence, and staged migration gates; Phase 1 includes strict installed/trusted/enabled state and static no-execution inspect/doctor reads, while Git installs remain pending. Amended 2026-12-23: messages and tasks between sessions are core.
- [`specs/2026-07-27-ocean-extension-stage-a-implementation-manifest.md`](specs/2026-07-27-ocean-extension-stage-a-implementation-manifest.md) — operator-ratified 2026-07-27 exact Crew Stage A / Extension Phases 2–3 contract for metadata-only lifecycle delivery, supervised services, and local/pinned-Git package management; only its ordered A1 → A2a → A2b → A3a → A3b → A4 → A5 sequence is authorized.
- [`specs/2026-10-03-ocean-extension-a3b-contract-amendment.md`](specs/2026-10-03-ocean-extension-a3b-contract-amendment.md) — accepted 2026-12-15: how a change reports facts it cannot prove, and what a confirmed trust may start or stop. The Stage A manifest carries both rulings.
- [`specs/2026-12-25-ocean-extension-stage-a-evidence.md`](specs/2026-12-25-ocean-extension-stage-a-evidence.md) — which test shows which rule of the Stage A acceptance matrix, the runs behind that, and what is still open; not an acceptance.
- [`specs/2026-07-25-ocean-imessage-bridge-implementation-manifest.md`](specs/2026-07-25-ocean-imessage-bridge-implementation-manifest.md) — first operator-managed iMessage adapter slice; its fixed-pair admission is superseded, while its privilege rulings stand: the metadata-only extension package exposes no service until a separately ratified FDA/Automation-capable privileged-service boundary exists.
- [`specs/2026-11-13-ocean-imessage-team-roster-implementation-manifest.md`](specs/2026-11-13-ocean-imessage-team-roster-implementation-manifest.md) — operator-ruled 2026-11-13 team roster slice: enrolled members text one agent identity, each on their own session under their role's named agent, with owner-bound replies. Landed in source and rehearsed against a live daemon with a fixture database; live Messages read/send and daemon-enforced per-member authority remain open gates.
- [`specs/2026-07-17-ocean-observatory-architecture.md`](specs/2026-07-17-ocean-observatory-architecture.md) — cross-repository architecture for authenticated, metadata-safe root/subagent topology, replay, and the Ocean Floor product mode. Gate 0 is accepted in [`specs/2026-07-17-observatory-gate0-decisions.md`](specs/2026-07-17-observatory-gate0-decisions.md); the operator accepted the [`Gate 1 implementation manifest`](specs/2026-07-17-observatory-gate1-implementation-manifest.md) on 2026-07-17, authorizing its strictly ordered code tasks. Tasks 2–8 are landed; the Task 9 independent review is retained at [`specs/2026-07-20-observatory-gate1-task9-independent-review.md`](specs/2026-07-20-observatory-gate1-task9-independent-review.md) with gating repairs G1–G5 that precede production Surface renderer work.
- [`specs/2026-07-19-ocean-webkit-browser-program.md`](specs/2026-07-19-ocean-webkit-browser-program.md) — ratified browser-engine program: custom WebKit with earned Chrome DevTools parity, fixed acceptance gates and security invariants, out-of-Cargo build model, and the interim `legacy-chromium` quarantine contract.
- [`specs/2026-07-16-ocean-daemon-phase2c-final-28-percent-handoff.md`](specs/2026-07-16-ocean-daemon-phase2c-final-28-percent-handoff.md) — cold-start execution order, invariants, characterization priorities, stop rules, and validation guidance for the complexity-weighted final 28% of daemon Phase 2C.
- [`specs/2026-07-16-ocean-daemon-longhouse-topic-projection-extraction-manifest.md`](specs/2026-07-16-ocean-daemon-longhouse-topic-projection-extraction-manifest.md) — published first governance checkpoint, narrowed to the scripted demo and topic list/detail adapters.
- [`specs/2026-07-19-ocean-daemon-longhouse-governance-control-extraction-manifest.md`](specs/2026-07-19-ocean-daemon-longhouse-governance-control-extraction-manifest.md) — published behavior-neutral extraction of the exact claim/revoke/recall/breach/board HTTP adapter boundary; real convene remains a later security-sensitive manifest.
- [`specs/2026-12-15-ocean-daemon-call-session-extraction-manifest.md`](specs/2026-12-15-ocean-daemon-call-session-extraction-manifest.md) — call-room ownership, lease cleanup, isolated voice turns, fallback handoff and live task wiring.
- [`specs/2026-10-22-ocean-daemon-longhouse-convene-extraction-manifest.md`](specs/2026-10-22-ocean-daemon-longhouse-convene-extraction-manifest.md) — published behavior-neutral extraction of the real convene/title grant-bind boundary, ported by hand from `Risingtides-dev/ocean-os#538`; deterministic successful-path characterization runs through the production GLM configuration seam against a loopback endpoint, with no new trait, substate, test seam, or public API.
- [Call HTTP extraction manifest](specs/2026-12-15-ocean-daemon-calls-extraction-manifest.md) — demo transcript, outbound SIP dialing and signed webhook handoff.
- [`specs/2026-07-18-ocean-crew-orchestration-and-durable-workflow-manifest.md`](specs/2026-07-18-ocean-crew-orchestration-and-durable-workflow-manifest.md) — operator-accepted 2026-07-21 design ratification for extension-owned durable orchestration: the Ocean Crew task-graph extension, six generic host seams, absorbed R5 durable-workflow engine, Undertow/Offshore lanes, member acceptance and budget/attention semantics, staging/grace safety, and the read-only Observatory relationship. Stage A's exact implementation manifest was operator-ratified on 2026-07-27; Stages B–E each require separate implementation manifests. Amended 2026-12-23: Crew starts, waits for and cancels its members through [session messages](SESSION_MESSAGES.md), and has no Longhouse delegation tools. The Crew engine is not implemented.

Proposals awaiting independent review:

- [`specs/2026-10-04-generic-plugin-quiescence-manifest.md`](specs/2026-10-04-generic-plugin-quiescence-manifest.md) — PROPOSED generic subprocess owner, launch fence, observed-exit receipt, restart recovery and legacy retirement contract; does not authorize source or shared subagent lifecycle-state adoption.

Proposals awaiting operator ruling:

- [`specs/2026-07-19-cross-device-approval-and-attention.md`](specs/2026-07-19-cross-device-approval-and-attention.md) — phased design for permission-block notifications, a daemon-wide "Needs you" attention surface, and Web Push background reach, building on the 2026-07-19 `/web` `/desk` `/beam` session-handoff fabric. Phase 1 (notify on block) is accepted and implemented in `ocean-surface-ui`; Phases 2–3 remain proposed.

Active implementation reference:

- [`specs/2026-08-14-session-model-pin-provenance.md`](specs/2026-08-14-session-model-pin-provenance.md) — operator-approved session-authority contract using the monotonic config revision to replace model/global equality inference, including revision-zero legacy fallback and live Stitchpad rollout gates.
- [`specs/2026-12-03-shared-session-authority-and-protocol-contracts.md`](specs/2026-12-03-shared-session-authority-and-protocol-contracts.md) — executable shared-session contracts (OMP MP01): view/control grants, disclosure policy, host-authoritative topology, a closed guest command allowlist, and the fixed evaluation order, plus the acceptance split between the trusted-TLS alpha and a later blind-relay E2EE transport. The wire types and pure evaluator live in `ocean-agent-sdk`; no daemon route or transport ships with it.
- [`specs/2026-07-03-omp-port-map.md`](specs/2026-07-03-omp-port-map.md) — source-researched OMP-to-Ocean mechanism map plus the dated implementation audit, including the walker and typed-search M1 crates, which `grep` uses only behind `OCEAN_SEARCH_ENGINE`. It is a prioritized reference, not current architecture; whether that engine becomes the default is open in [`../ROADMAP.md`](../ROADMAP.md), and its original core-orchestration placement is superseded: tasks and messages between sessions follow [`SESSION_MESSAGES.md`](SESSION_MESSAGES.md), the rest belongs to extensions.

Completed extraction manifests are retained evidence, not independent work orders. The broader behavior-neutral daemon refactor remains active under `DAEMON_REFACTOR_MISSION.md`; consult its progress section and the current code-health plan before selecting the next checkpoint.

## Historical archive

`docs/.agentarchive/` is opt-in forensic history. Active documentation must not
depend on it. Do not load archived handoffs or plans into default agent context
unless the operator asks for historical analysis.

## Verification

```bash
cargo xtask docs-check
```

The check validates active repository-local Markdown targets, package/index
parity, non-default-member rationale, archive boundaries, and that
[`ignored-tests.txt`](ignored-tests.txt) names every ignored test and why, and that no
file of [`file-size-limits.txt`](file-size-limits.txt) grew. It does
not prove heading fragments or behavioral claims; inspect referenced source and run
the owning crate's checks when those change.
