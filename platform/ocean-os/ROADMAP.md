# Ocean OS roadmap

Status: open work only. Implemented behavior belongs in
[`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md); completed work belongs in
the monorepo-root [`events/`](../../events/) folder or retained characterization reports.

This roadmap is intentionally short. An unchecked item is a direction, not an
approved design or permission to alter public contracts.

## Near-term integration gaps

- [x] Obtain explicit operator rulings on the [Rooms Phase 3 authority/wire contract](docs/specs/2026-12-04-ocean-rooms-phase3-remote-resource-manifest.md) — recorded 2026-12-15 (`Risingtides-dev`), accepting the four default rulings in §6; remote reads remain off until implementation and rollout gates pass.

- [ ] Keep cross-repository session, voice, component, and room contracts under
      executable drift checks rather than prose-only synchronization.
- [ ] Reach the production-grade finish line in
      [`docs/specs/2026-09-01-ocean-rooms-definition-of-done.md`](docs/specs/2026-09-01-ocean-rooms-definition-of-done.md):
      every line checked with its named executable check across ocean-os,
      ocean-surface and ocean-bedrock. The spec records what was open on
      2026-09-01 (operated daemon behind `main` with federation off, an empty
      `PHASE1_SAFE_CAPABILITIES`, unauthenticated room routes, no room or
      federation metrics, an incomplete room-route table, a red `cargo deny`);
      re-verify each line against this tree before claiming it.

- [ ] Review the proposed [Rooms Phase 3 security and rollout checklist](docs/specs/2026-12-04-ocean-rooms-phase3-security-and-rollout-checklist.md);
      acceptance still requires a separate authority/wire contract and enables no remote capability.

## Ocean Observatory

- [x] Gate 0 decisions accepted — see [`docs/specs/2026-07-17-observatory-gate0-decisions.md`](docs/specs/2026-07-17-observatory-gate0-decisions.md), including the operator's 90s-game visual-parity ruling on truthful events with a durable event store.
- [x] Gate 1 implementation manifest accepted on 2026-07-17 — schema, auth token format, persistence contract, admission/binding contract, strict task dependencies, and test requirements are fixed in [`docs/specs/2026-07-17-observatory-gate1-implementation-manifest.md`](docs/specs/2026-07-17-observatory-gate1-implementation-manifest.md).
- [x] Implement and independently review the daemon-owned metadata projection, durable ordered replay, authenticated snapshot/live API, and extension admission/binding contract before building the production animated Surface renderer. Implementation (tasks 2–8) is landed and the Task 9 independent review is retained at [`docs/specs/2026-07-20-observatory-gate1-task9-independent-review.md`](docs/specs/2026-07-20-observatory-gate1-task9-independent-review.md); its gating repairs G1–G5 landed and passed delta review on 2026-12-30 (all five PASS, no remaining gap) — see [`docs/specs/2026-12-30-observatory-gate1-g1-g5-delta-review.md`](docs/specs/2026-12-30-observatory-gate1-g1-g5-delta-review.md). The gate is open for the production Surface renderer; non-gating findings F1–F12 keep their own status.
- [x] Repair end-to-end event resume through the Surface proxy (`Last-Event-ID` or an approved explicit cursor equivalent): the proxy now forwards the resume header on `/v1/agent/events`, the daemon parses it and replays through its bounded event ring, and the Surface product feed stays session-scoped without `?all=1`.
- [x] Contract-test end-to-end event resume through the Surface proxy (cross-layer, no mocked counterparts); do not use `/v1/agent/events?all=1` as the product feed.

## Ocean Browser (OceanWebKit)

Program direction ratified 2026-07-19 in
[`docs/specs/2026-07-19-ocean-webkit-browser-program.md`](docs/specs/2026-07-19-ocean-webkit-browser-program.md):
a custom WebKit engine with earned Chrome DevTools protocol parity, built
outside the Cargo graph in a dedicated `ocean-webkit` repository.

- [x] Quarantine the Chromium backend behind the default-off `legacy-chromium`
      feature; default builds compile no chromiumoxide, the 19 `browser_*` tool
      schemas stay pinned, and the daemon browser routes serve a frozen
      `no-browser` contract without an engine.
- [x] Keep interim browsing on the supervised daemon: `ops/install-ocean-daemon.sh`
      builds with `--features legacy-chromium` until the OceanWebKit host ships.
- [ ] Pass the first hard checkpoint (manifest §7): pinned-fork MiniBrowser, one
      custom CDP command end-to-end, full-traffic capture with bodies, trusted
      Automation input, unmodified Chrome DevTools frontend connection, minimal
      Tauri embedding, signed helper packaging, and build/size/memory measurements.
- [ ] Earn per-domain CDP parity with generated conformance tests; ship the
      usable browser at the manifest's ship gate rather than protocol completeness.

## Harness evolution

The source-researched mechanism inventory and dated implementation matrix live in
[`docs/specs/2026-07-03-omp-port-map.md`](docs/specs/2026-07-03-omp-port-map.md).
Ocean ports mechanisms into current owners rather than reproducing OMP package boundaries.

- [x] Reconcile the effective harness-profile contract: hashline edits, artifact spill,
      code intelligence, and Minimizer M2c command-output minimization are surface-scoped
      and carried into `PromptControl`; memory remains globally registered, while unwired
      stream-rule and rich-context claims were removed. `factory` resolves explicitly to
      `HarnessProfile::Factory`. New external surface classification remains a separate
      policy decision above.
- [x] Bound and attribute the post-turn advisor before broadening it: authoritative source-turn
      identity, a dedicated two-permit fail-open limiter, a fixed 30-second timeout, and
      fixed-cardinality outcome/latency metrics are live in `ocean-daemon`.
- [x] Make the default-on Longhouse pre-turn consult inspectable and tune relevance while
      preserving its read-only, permission-neutral, fail-open boundary: the path-redacted
      `/v1/longhouse/inspect` projection and fixture-backed exact-token ranker are live.
- [x] Implement the standalone M1 command-output minimizer as a dependency-free,
      already-tokenized library with fixed conservative cargo/git/gh/npm/npx/pytest filters.
      It is intentionally outside `default-members` and has no live runtime wiring.
- [x] Design the command-capture/runtime integration for `ocean-minimizer` over the existing
      artifact and capability seams. The reviewed M2 design limits integration to explicitly
      tokenized model-invoked Bash argv, keeps live/checkpoint/session history raw, minimizes only
      active-run provider request clones, and pins exact recovery artifacts for that run; design
      acceptance did not enable a harness-profile capability.
- [x] Implement the reviewed minimizer M2 design (M2b runtime engine + M2c profile wiring):
      `HarnessProfile::Factory`, `Cli`, and `Tui` enable `command_output_minimization` through
      `PromptControl` → `SessionContext` (respecting operator kill-switch
      `OCEAN_COMMAND_MINIMIZATION=0`/`false`/`off`; off for `Web`/`Voice`/`Acp` unless explicitly
      opted in), keeping live events, checkpoints, and saved session history raw with turn-pinned
      `read artifact://<id>` recovery footers on minimized provider-only projections.
- [x] Port the shared walker mechanism as an independent M1 crate. It is intentionally outside
      `default-members`; only the typed-search crate consumes it.
- [x] Build the typed-search M1 over the accepted walker with bounded typed output, exact native
      path identity, strict candidate policy, fresh opened-handle validation, and deterministic
      ordered commit. It remains outside `default-members`.
- [x] Connect typed search to `grep` behind `OCEAN_SEARCH_ENGINE=native`, off by default. It must
      be no less strict than the grep it replaces; `ocean-runtime/tests/search_parity.rs` compares
      the two and lists every accepted difference. Only `native` offers a file filter, context
      lines, a search that ignores case, and output by file or count.
- [ ] Decide from evaluation runs whether `native` becomes the default, and whether `glob` moves
      to the same walker. The comparison, the replay of recorded searches and the speed test are
      done; a trial with agents, which counts their shell searches, is not.
- [ ] Authorize paths for all file tools at the point of use, with descriptor/handle-relative
      confinement for adversarial roots, intermediate renames, symlink/reparse swaps, and every
      supported OS. Walker `FollowLinks`/`same_file_system` and search leaf-open controls are not
      a sandbox.
- [ ] Finish messages and tasks between sessions: build what
      [`docs/SESSION_MESSAGES.md`](docs/SESSION_MESSAGES.md) marks `planned`, and move the routes and
      programs that it lists.
- [ ] Route isolation, typed yields, graphs, joins, budgets, and orchestration policy through the
      approved extension architecture, which starts its work through session messages; do not add
      them to core.

## Reliability and scale

- [ ] Design a bounded policy for the runtime-to-daemon per-turn event channel;
      replay retention is bounded, but the live per-turn MPSC design remains a
      separate decision.
- [ ] Establish artifact-backed large tool results before increasing retained
      event or transcript payload limits.
- [ ] Add end-to-end retained-size and slow-client measurements before changing
      history/event architecture.
- [ ] Continue process-tree portability work beyond the current Unix
      session guarantee if non-Unix execution becomes supported.

## Structure

The active behavior-neutral daemon extraction is tracked in [`docs/DAEMON_REFACTOR_MISSION.md`](docs/DAEMON_REFACTOR_MISSION.md), not duplicated as unchecked roadmap items. The executable 72-route parity seam, CORS leaf, and metrics leaf have landed; subsequent checkpoints remain bounded by that mission and their extraction manifests.

- [ ] Split the intact session module, `AppState`, or public daemon shape only under a separately approved architecture plan after the behavior-neutral mission reaches its target.

## Platform and operations

- [ ] Decide whether to support systemd and a Unix socket; macOS launchd and
      loopback HTTP are the current operated path.
- [ ] Define sandbox profiles before advertising stronger isolation than
      permission gates and cwd/process controls provide.
- [ ] Keep supported model, feature, release, and Rust 1.88 compatibility lanes
      truthful as the dependency graph changes.

## Explicitly not implied

This file does not approve legacy API removal, session schema changes,
Longhouse economic policy, a daemon library, or a performance rewrite. (Room
federation is no longer on this list: it shipped in `room_federation.rs`, is
operated per `docs/OPERATIONS.md`, and its remaining gaps are tracked by the
rooms definition of done above.) Those require current evidence, a bounded design, compatibility gates,
and independent review.
