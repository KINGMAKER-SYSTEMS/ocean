# docs/ — Ocean documentation contract

## Purpose

This child contract governs current architecture, operations, cross-repository routing, subsystem references, plans, and retained evidence under `docs/`.

## Ownership

- **Scope:** `docs/`
- **Parent contract:** `../AGENTS.md` — read it first
- **Documentation index:** `README.md`
- **Cross-repository policy:** `OCEAN_DOCUMENTATION_CONTRACT.md`
- **Active daemon-refactor mission:** `DAEMON_REFACTOR_MISSION.md`
- **Accepted A3b amendment:** `specs/2026-10-03-ocean-extension-a3b-contract-amendment.md` records the operator's rulings of 2026-12-15 on facts that a change cannot prove and on what a confirmed trust may run.

## Local Contracts

- Local Ollama preloading (`POST /v1/models/load`) is documented beside model
  selection in `OCEAN_RUNTIME_OPERATOR_GUIDE.md` and `ARCHITECTURE.md`; it is a
  human-menu operation requiring daemon bearer auth plus `X-Ocean-Operator`
  from the runtime config directory's `operator.key`; it does not mutate the selected model.
  Configured `mesh/<id>@<peer>` routes are documented there too, including the
  `/api/tags` Ollama probe (400), per-root concurrent-load conflict (409),
  immediate post-preload discovery refresh on success or failure, and the
  shared-peer unloading caveat.

- Local whisper.cpp STT setup lives beside voice guidance in
  `OCEAN_RUNTIME_OPERATOR_GUIDE.md`, with installation, logs, and removal delegated
  to `../ops/README.md`. Keep the installer's `voice.stt.local_url` hint distinct
  from implemented daemon provider selection; explicitly state that the current
  `/v1/voice/stt` handler ignores this setting, sends audio to xAI, and returns
  HTTP 503 without an xAI credential. Local server setup does not make daemon
  transcription local-only or enable a local STT fallback chain.

- Start from source, manifests, tests, workflows, and deployment scripts. Do not promote an old plan or handoff into current truth.
- `README.md` classifies current contracts, references, plans, and history.
- [`ocean.toml.example`](ocean.toml.example) documents opt-in `web_search`
  recipients, the ordered Brave MCP configuration, and commented
  `[provider_round_timeout_secs]` overrides (see
  [`OCEAN_RUNTIME_OPERATOR_GUIDE.md`](OCEAN_RUNTIME_OPERATOR_GUIDE.md) for the
  provider retry and round-timeout defaults).
- `OCEAN_PROJECT_MAP.md` is the canonical full four-repository map. Sibling repositories keep local boundary summaries rather than copied implementation inventories.
- `ARCHITECTURE.md` describes implemented composition and state authority; package inventory belongs only in `../crates/AGENTS.md`.
- `OPERATIONS.md` documents project instruction and skill compatibility grants and is the concise runbook, including the Login hub section (hub setup, local-login exceptions, unreachable-hub behavior) and the Delete guard section (rule table, settings, record, off switch, limits), which must match `../crates/ocean-runtime/src/tools/delete_guard/rules.rs`. Its Copies section (what is copied, retention, restore, restore by hand, second disk, codes) must match `../crates/ocean-store/src/places.rs`, `../crates/ocean-store/src/snapshot.rs` and `../crates/ocean-daemon/src/copies.rs`; `../crates/ocean-daemon/tests/copies.rs` follows both ways to restore. Its Undo record section (what is recorded, left out, kept and taken back) must match the limits in `../crates/ocean-runtime/src/undo/`. Its Disk space section must match `../crates/ocean-store/src/storage.rs` and `../crates/ocean-daemon/src/storage.rs`, and its table of codes `../crates/ocean-daemon/src/status.rs`. Its table of `ocean doctor` checks must match `../crates/ocean-cli/src/commands/doctor.rs`. The extended runtime operator guide is reference material and remains subordinate to source and current scripts.
- `DAEMON_REFACTOR_MISSION.md` is the living authority for the active behavior-neutral daemon extraction program. Its completed extraction manifests are retained evidence; do not mistake an individual completed checkpoint for completion of the mission.
- `SESSION_MESSAGES.md` is the contract for messages and tasks between sessions. It marks every part `built` or `planned`. The change that builds a part changes its mark, and moving a route or a program takes its row out of the lists of what still has to move. The daemon test `the_document_says_what_is_built` compares the marks with the code.
- `specs/2026-07-14-ocean-extensions-architecture-and-migration-manifest.md` governs the approved extension architecture and staged migration. Phases 0–1 are accepted; Phase 1 owns strict installed/trusted/enabled state plus static no-execution inspect/doctor reads. `specs/2026-07-27-ocean-extension-stage-a-implementation-manifest.md` is the operator-ratified exact Stage A contract and authorizes only A1 → A2a → A2b → A3a → A3b → A4 → A5 under its review gates. A1, A2a, and A2b are accepted. A2b supplies the nine authoritative metadata-only lifecycle producers, synchronous project snapshots with immutable activation epochs, bounded replay/live delivery and ACK state, checked project reconciliation, health/restart/circuit policy, and retained generation-safe cleanup without registry mutation, routes, CLI, durable replay, or A3+ behavior. The A3a registry writer, including the durable first-Stage-A-publication marker, is present in this monorepo, and its slice acceptance remains a separate gate. Of A3b, startup recovery, live reconciliation, and the routes and commands of all six local changes are present, under the operator's two rulings of 2026-12-15 in [specs/2026-10-03-ocean-extension-a3b-contract-amendment.md](specs/2026-10-03-ocean-extension-a3b-contract-amendment.md), which the manifest carries. A3b stays unaccepted. `specs/2026-12-25-ocean-extension-stage-a-evidence.md` says which test shows which rule of the acceptance matrix; it accepts nothing.
- `specs/2026-07-17-ocean-observatory-architecture.md` governs the Ocean Observatory direction; `specs/2026-07-17-observatory-gate0-decisions.md` records operator-accepted Gate 0 decisions and the 90s-game visual-parity ruling. The operator accepted `specs/2026-07-17-observatory-gate1-implementation-manifest.md` on 2026-07-17, authorizing tasks 2–9 under its strict dependency order and stop conditions; tasks 2–8 are landed and the Task 9 independent review is retained at `specs/2026-07-20-observatory-gate1-task9-independent-review.md`. Its gating repairs G1–G5 (snapshot point-in-time projection, §7.3 replay wire shape, scheduled retention + restart-safe cursor seeding, §7.4-compliant 401s) must land and pass delta review before the production Surface renderer consumes the contract.
- `specs/2026-07-19-ocean-webkit-browser-program.md` governs the browser-engine program: the Chromium backend is quarantined behind the default-off `legacy-chromium` feature (supervised daemon interim-enabled via `ops/install-ocean-daemon.sh`), and its replacement is a custom WebKit build with earned Chrome DevTools parity produced outside the Cargo graph. Acceptance gates and security invariants are fixed there; partial-fidelity network capture must not be represented as parity.
- `specs/2026-08-14-session-model-pin-provenance.md` is the operator-approved
  session-authority contract: a positive config revision proves an explicit
  model pin, revision-zero records retain the legacy model-difference fallback,
  and one shared resolver governs config projection plus turn selection.
- `ocean-os-site/PUBLIC_EVIDENCE_POLICY.md` governs public screenshots and runtime captures: label controlled demonstrations, date point-in-time observations, reject sensitive local metadata, and never present demo or failed frames as live operational evidence.
- `ocean-daemon` owns HTTP/SSE composition, the effective hashline/artifact per-turn profile gates, and local execution authority; `ocean-agent` owns product sessions/history, and `ocean-runtime` owns tool execution and permission gates. LSP/memory remain globally registered; unwired stream rules and rich context are not profile capabilities. `grep` can search with `ocean-search`, over `ocean-walker`, behind `OCEAN_SEARCH_ENGINE`; that is an operator setting, not a profile capability. The search crate is a trusted-root path engine, not runtime path authorization.
- Council entry paths require explicit nonempty model selection, with no provider defaults; embedded HTTP additionally checks the ready-model catalog. `LONGHOUSE.md` and `LONGHOUSE_ORCHESTRATION.md` document the entry-path boundary.
- `ocean-skills` owns the list of skills, the deterministic exact-token choice and its explained-ranking projection; `ocean-longhouse` owns quorum/council behavior without bypassing daemon authority. Inspection remains read-only and path-redacted at the daemon boundary. Local typed memory belongs to `ocean-memory`; shared knowledge belongs to Ocean Bedrock.
- Session messages and tasks are core; see the Work Guidance in `platform/ocean-os/AGENTS.md`. Roles, joins, retries, budgets and graphs are not. `../plugins/ocean-subagents/` is the shipped local subprocess-plugin surface: permission-gated tools start, inspect, wait for, continue, cancel, and list ordinary daemon-owned child sessions through existing APIs, with a fixed non-recursive worker profile. It is one of the exceptions that `SESSION_MESSAGES.md` lists, and goes once the helpers of Ocean, which only read so far, can take its place. `/v1/subagents/spec` and the subagent metadata of folder agents start nothing. `specs/2026-07-18-ocean-crew-orchestration-and-durable-workflow-manifest.md` is the operator-accepted (2026-07-21) Phase 6 design ratification for the later production Crew graph engine, amended on 2026-12-23 to start its work through session messages — Stage A is authorized; Stages B–E each require their own implementation manifest; the graph engine is not implemented.
- Active docs must not require `docs/.agentarchive/`. Archive material is loaded only when the operator explicitly asks for historical or forensic context.
- Active client documentation treats the shared Leptos Surface UI and its
  Tauri host as the desktop implementation; removed desktop implementations
  are not design, migration, or prompt inputs.
- A document under `specs/` or `superpowers/` is not current architecture merely because it exists. Preserve its status and verify implementation before using it as a work order.
- `TEAM_ONBOARDING.md` owns public package/host-identity preparation only. Keep repository routing canonical, package commands source-backed, and PR41 identity and supervised/federation installation prerequisites explicit. Never include private host/network/access inventories or claim configuration writes establish runtime activation.
  Package access targets `@kingmaker-systems/ocean`; personal npm installations
  require the package guide's explicit migration even when Bun is available.
- Rooms means durable `/v1/rooms/persistent/*` collaboration plus the independent LiveKit token route; Track-0 projection-room material is historical. The daemon's `router_contract` tests pin the total route count in `ARCHITECTURE.md` to the router's registrations. When the room routes change, also update the room-route count and the table in `OCEAN_ECOSYSTEM_CONTRACT.md`; derive each row's auth rule from the handler. The Auth column is itself executable: `router_contract_operator_gates_match_the_room_route_table` holds every row's `X-Ocean-Operator` claim against the router and pins the per-reader room-state rows (read cursor, prefs: loopback trust by design, no operator gate) and the list of operator-ungated mutations, so a row's auth wording changes only with the handler.
- `specs/2026-09-01-ocean-rooms-definition-of-done.md` is the active
  cross-repository Rooms finish-line contract. It records member-visible,
  executable acceptance criteria and remaining ownership across Ocean OS,
  Surface, and Bedrock; it authorizes no implementation by itself.

## Accepted A3b amendment boundary

- `specs/2026-10-03-ocean-extension-a3b-contract-amendment.md` keeps the conflicts, the options and the operator's rulings; the Stage A manifest states the resulting contract. Change either ruling only with a new recorded operator decision.
- The rulings accept neither A3b nor Stage A. They authorize no Git acquisition, activation, installation, Crew/integration work or migration-hold release.

## Rooms Phase 3 proposal boundary

- [Remote-resource authority/wire manifest](specs/2026-12-04-ocean-rooms-phase3-remote-resource-manifest.md) is Proposed — awaiting operator acceptance. Its merge does not ratify policy, widen existing local grants, or enable remote calls; later implementation PRs and explicit activation authority remain required.
- Manifest §4.1 proposes UNRULED numeric audit/replay/snapshot caps and recovery watermarks; the [checked sizing fixture](fixtures/phase3-capacity.md) supplies arithmetic evidence, while explicit operator choices remain acceptance gates, not runtime authority. Run `python3 xtask/phase3_capacity.py` and its focused `test_phase3_capacity.py` unittest from the component root; real storage/crash benchmarks remain implementation gates.
- Assurance and implementation planning are separate proposals, not prerequisites for merging this inert authority draft; do not claim overall Phase 3 completion.

## Work Guidance

- `specs/2026-12-04-ocean-rooms-phase3-security-and-rollout-checklist.md` is a
  standalone proposed assurance checklist. Its acceptance/merge enables nothing;
  implementation needs a separately accepted Phase 3 authority/wire contract and
  security checklist, with independent review and separate default-off rollout gates.

- `DEVICE_ACTIONS.md` tells a person how to let Ocean use another machine. It and
  `devices.toml.example` name only invented machines; a daemon registry test loads
  the example through the production loader. A new result code or registry rule
  belongs in its tables.

- Prefer concise present-tense contracts over dated overlays and append-only handoffs.
- Name source anchors and executable validation for behavioral claims.
- `examples/extensions/turn-counter/` is a real extension package. The daemon test
  `extension_startup` installs it and depends on its texts, so run that after a
  change.
- Put open product work in `../ROADMAP.md`; daemon-refactor progress stays in `DAEMON_REFACTOR_MISSION.md`; chronology belongs in the monorepo-root `events/` folder, one new file per entry.
- Avoid copied route, model, crate, or package inventories when a typed source or executable manifest exists.
- Do not port Pi TypeScript line-by-line; document idiomatic Rust concepts and boundaries.
- Mark a known mismatch honestly instead of documenting intended behavior as shipped.

## Verification

```bash
cargo xtask docs-check
git diff --check
```

`docs-check` validates active repository-local Markdown targets, archive boundaries, workspace/index parity, non-default-member rationale, and `ignored-tests.txt` against the `ignore` attributes in the code. It does not validate heading fragments or prove behavior. Run the owning crate's checks when documentation changes with implementation. Route and CORS claims and the marks in `SESSION_MESSAGES.md` additionally require the focused daemon tests named by `crates/ocean-daemon/AGENTS.md`.

## Child devlog Index

No nested `AGENTS.md` boundaries currently exist below `docs/`.

## Historical archive

`docs/.agentarchive/` stores opt-in forensic history: stale handoffs, completed or superseded plans, and context that could redirect a cold agent away from current intent. Do not link active contracts to archive material as required reading.
