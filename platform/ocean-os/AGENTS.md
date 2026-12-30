# Ocean OS — Devlog Root

## Purpose

This is the root devlog contract for the `ocean-os` repository. Every agent entering this repo — Claude, Codex, Pi, ocean-native, or any other harness — reads this file first.

## Ownership

- **Repo:** `KINGMAKER-SYSTEMS/ocean`, component `platform/ocean-os/`
- **Runtime:** Rust workspace, daemon on `:4780`, TUI binary `ocean`
- **Connected Ocean repos:** route cross-repo work through `docs/OCEAN_PROJECT_MAP.md`; do not infer ownership from proximity.

## Local Contracts

- Read this file before editing anything in this repo.
- Walk from repo root to each target path and read every `AGENTS.md` along the route.
- Use the nearest `AGENTS.md` as the local contract; parent docs set repo-wide rules.
- No child doc may weaken this root contract.
- Cross-repo routing map: `docs/OCEAN_PROJECT_MAP.md`.
- Canonical workspace package/entry/test index: `crates/AGENTS.md`. Do not maintain a second crate inventory here.
- After any meaningful change, do a devlog pass: update the nearest owning `AGENTS.md`, refresh affected child indexes, remove stale text, and add one new file in the monorepo-root `events/` folder under the root ledger contract.
- Project code is `MIT OR Apache-2.0`, copyright © 2026 Rising Tides. Preserve `NOTICE.md` and local donor notices; Ocean names, logos, and distinctive brand assets remain outside the open-source grants under `TRADEMARKS.md`.
  The [Oh My Pi notices](NOTICE.md#oh-my-pi) record the pinned design references for CT01 memory editing and CT04 checkpoint and rewind.
- Rust workspace packages are private distribution inputs, not crates.io releases: `[workspace.package] publish = false`, and every member must inherit it or set `publish = false` explicitly. `cargo xtask docs-check` enforces this for new members.

## Workspace Routing

Core execution flow:

```text
clients (TUI / CLI / ACP / surface)
  -> ocean-daemon (HTTP/SSE authority)
  -> ocean-agent (sessions, prompts, capability assembly)
  -> ocean-runtime (agent loop, permissions, tools)
  -> ocean-protocol + ocean-providers (wire encoding + model/auth routing)
```

Use `crates/AGENTS.md` for all current workspace packages, ownership exclusions, entry points, local contracts, and narrow validation commands.

## Work Guidance

- Current architecture and operations live in `docs/ARCHITECTURE.md` and `docs/OPERATIONS.md`; open work lives in `ROADMAP.md`.
- The active extension architecture and staged migration program is governed by `docs/specs/2026-07-14-ocean-extensions-architecture-and-migration-manifest.md`; Phases 0–1 are accepted. The operator-accepted Phase 6 orchestration-transport ratification is `docs/specs/2026-07-18-ocean-crew-orchestration-and-durable-workflow-manifest.md`; the exact Stage A implementation contract at `docs/specs/2026-07-27-ocean-extension-stage-a-implementation-manifest.md` authorizes only its ordered A1 → A2a → A2b → A3a → A3b → A4 → A5 sequence. A1, A2a, and A2b are accepted. A2b supplies authoritative metadata-only lifecycle publication, synchronous project snapshots and activation epochs, bounded replay/live delivery with fixed ACK state, checked project reconciliation, health/restart/circuit policy, and retained generation-safe cleanup without registry mutation, routes, CLI, or A3+ behavior. Its canonical monorepo status in §18 says which parts of A3a to A5 are present; none of them is accepted yet. In short, the routes and commands of all six local changes are there. Crew Stages B–E each require their own implementation manifest. Crew stays an extension: it keeps the task graph and starts each member's work through session messages.
- The Ocean Observatory program is governed by `docs/specs/2026-07-17-ocean-observatory-architecture.md` with Gate 0 accepted in `docs/specs/2026-07-17-observatory-gate0-decisions.md` (operator ruling: 90s pixel-game visual parity on truthful real events with a durable event store; security invariants unchanged). The operator accepted the Gate 1 implementation manifest at `docs/specs/2026-07-17-observatory-gate1-implementation-manifest.md` on 2026-07-17; tasks 2–9 are authorized under its strict dependency order and stop conditions. Tasks 2–8 are landed; the Task 9 independent review is retained at `docs/specs/2026-07-20-observatory-gate1-task9-independent-review.md` with gating repairs G1–G5, which landed and passed delta review on 2026-12-30 (all PASS) at `docs/specs/2026-12-30-observatory-gate1-g1-g5-delta-review.md`; the production Ocean Floor renderer gate is open. Do not build from the Claude Design export code or the raw global agent firehose.
- The Ocean Browser program is governed by `docs/specs/2026-07-19-ocean-webkit-browser-program.md` (operator ruling 2026-07-19: a custom WebKit engine with earned Chrome DevTools protocol parity, built outside the Cargo graph in a dedicated repository). The legacy Chromium backend is quarantined behind the default-off `legacy-chromium` feature; the supervised daemon keeps interim browsing via `ops/install-ocean-daemon.sh`. Acceptance gates are fixed in the manifest; do not ship partial-fidelity network capture as parity.
- The active behavior-neutral daemon refactor is governed by `docs/DAEMON_REFACTOR_MISSION.md` and the supporting code-health plan under `docs/specs/`.
- Optimize for cold-agent discoverability: ownership, entry point, critical invariant, and narrow validation must remain findable from the root, `docs/README.md`, and `crates/AGENTS.md`.
- Behavior-neutral extraction requires a written extraction manifest and must not bundle redesign, protocol changes, renames, or opportunistic fixes.
- The daemon core owns one saved message system between sessions: the `session_messages` table, its delivery, the daemon-stamped sender, the parent link, who may reach whom, waiting and wake-ups, cancellation that follows parent links, deadlines, one resume after a restart, and fixed limits. A task is a saved message that gets exactly one result. Core must not learn roles, prompts, crews, graphs, joins, retry policy, model policy, worktrees, scoring or acceptance; those belong to folder agents, extensions or AgentsWorld, which use the same verbs as every session. Do not add a second way for one session or program to start, message, wait for or cancel another session's work; existing routes that do so are listed exceptions until they move. [`docs/SESSION_MESSAGES.md`](docs/SESSION_MESSAGES.md) lists them, and marks which parts of the system are built.
- Once the operator explicitly authorizes an ongoing program, continue through safe approved checkpoints without repeated approval prompts. Close each bounded change with verification, review, commit, upstream reconciliation, and a clean tree; pause only for a concrete blocker or required design decision.
- A feature is not delivered while it exists only in a stash, detached worktree,
  local commit, or unmerged branch. Build and test feature branches normally;
  do not interpret production-deploy provenance rules as permission to skip
  compilation. Close authorized work by reconciling current `origin/main`,
  obtaining fresh review, landing the commit upstream, fast-forwarding the
  canonical checkout, and rebuilding/installing every affected operator-facing
  binary. If an external-action gate blocks landing, report the exact branch,
  commit, remaining command, and blocker; never describe the feature as shipped.
- The Chromium browser backend is quarantined behind the default-off `legacy-chromium` feature (details and validation in `crates/AGENTS.md`) pending the OceanWebKit browser host; default builds must compile no chromiumoxide and must never launch or probe a browser.
- Declared minimum supported Rust is 1.88. Do not lower it without pinning the resolved dependency graph and proving every supported feature; run targeted compatibility checks when changing that contract.
- Routine development and test builds retain line-table debug information for backtraces and disable incremental caches to fit hosted CI disk limits. Release profiles are unchanged.
- Build: `cargo build --workspace --release`.
- TUI change: `cargo build -p ocean-tui --release`.
- Daemon restarts: standing authorization to restart from `main`; use specific-PID kill, not blind `pkill`.
- Daemon health: `GET /health` (not `/v1/health`).
- Supervised daemon (`dev.risingtides.ocean-daemon` LaunchAgent): `ops/install-ocean-daemon.sh` requires a fresh successful fetch and clean exact `origin/main` content (detached checkouts supported), builds the existing `legacy-chromium` release with `--locked` and an explicit component target directory, and publishes a full-revision artifact. It replaces an artifact of the same revision only with a build that has the web app, after the daemon has stopped, by a rename and never in place; it refuses anything else under that name. Installation snapshots that artifact, the previous selection, copied launcher, plist and command link; restart or expected-revision `/health` + `/ready` failure restores those paths and recovers previously loaded supervision while preserving the original failure status. Failed recovery retains its owner-only backup and reports that recovery is unproven. Named-job unload must be proven by launchctl print status 113 (60-second polling) before promotion or rollback bootstrap; retries recheck absence for up to 10 seconds. Daemon RunAtLoad needs no forced kickstart; the updater remains interval-driven, and its installation participates in rollback. Artifact retirement follows verified success and preserves the previous selected artifact. An operator-disabled label is rejected before promotion; installation and recovery never write enable/disable overrides. Do not change provider credentials, durable databases or permission posture as part of installation.
- Before daemon installation, coordinate an intake quiet window. The installer observes zero executing turns and no nonterminal requests immediately before promotion; this snapshot does not atomically drain or disable intake. A named-job restart can still interrupt a newly admitted turn. Existing installation commands touch live launchd and must never be used as fixture tests.
- Installer rollback restores release selection and supervision, not durable database contents. Prove compatibility with the currently operated room/session schema before a runtime upgrade; installer fixture success and production-feature compilation alone do not authorize replacing a newer runtime with older store semantics.
- Supervised daemon updater (`ops/update-ocean-daemon.sh`): require successful `Build Ocean` and `Build Surface` checks for the candidate revision; both always run, and only other checks may be skipped. Prove the built artifact's revision with `ocean-daemon --version` (`ocean-daemon <rev>`, printed before any startup work); a binary without the flag boots instead and is rejected as a revision mismatch. Require verified zero executing turns and only terminal requests within one monotonic idle deadline, including HTTP time and a final observation under the shared installer lock immediately before restart. Busy, malformed or partially unavailable activity defers promotion without rejecting the candidate; only transport-level unreachability of health and both activity endpoints permits recovery, rechecked under the shared lock, on the installed revision when that is main already or main cannot be built now (then timeouts do not count as unreachable); snapshots are non-atomic and intake must remain quiet through restart. Under the shared installer lock, refuse disabled or unknown label overrides; never write enable/disable overrides. Promotion and rollback boot out the named job, wait for explicit print status 113 (default `OCEAN_UPDATE_UNLOAD_TIMEOUT=60` seconds, above the 20-second graceful drain), switch selection and bootstrap the installed plist (default `OCEAN_UPDATE_BOOTSTRAP_TIMEOUT=10` seconds). Reprove absence before each bootstrap, stopping retries if a failed attempt loaded the job. RunAtLoad starts the daemon without kickstart. Reject failed candidates, restore the prior selection even on failed restart, and report verified recovery only after a successful restart and bounded `/health` and `/ready` checks both confirm the previous revision; otherwise record unproven recovery in log and status.
- The daemon must run from a neutral cwd (`$HOME` by default), never the repo. Its startup guard rejects repository cwd so unbound fallback turns cannot bind to ocean-os; do not bypass this with `OCEAN_ALLOW_REPO_CWD=1`.
- Sessions live under daemon authority via `ocean-agent`; session bugs break TUI and ocean-surface together.

- Linux source updater (`ops/update-ocean-daemon.sh`): auto-detect exactly one loaded `ocean-rs.service` or `ocean-daemon.service`; refuse disabled/masked/unknown units. Stop and confirm inactive/failed before selection changes; verify health/readiness and rollback using the shared helper. `ops/install-ocean-daemon-update.sh` installs the 20–25 minute user timer from `deploy/ocean-daemon-update.{service,timer}` without changing daemon policy; provisioning requires the immutable `current` layout. The existing status JSON retains the last verified `updated_at` across later checks. See `ops/README.md` for Linux provisioning and fixture-only validation.
- Updater schedule on macOS: the same `ops/install-ocean-daemon-update.sh` installs or refreshes only the updater LaunchAgent, script and helper. It must never write the daemon's plist, launcher or selection and never unload the daemon. It keeps the installed updater plist's environment variables, refuses a disabled updater label, and puts the previous files and job back when the new job does not load. `ops/install-ocean-daemon.sh` replaces any installed updater script whose content the repository knows and refuses a local change.

- The web app inside the daemon: both source installers build through `build_daemon` in `packaging/npm/ocean-daemon-update-common.sh`, which first builds the app with `packaging/build-web-bundle.sh`. A missing tool or a broken app must never keep a daemon from being built. `bounded` in the same file limits the web build: Ctrl+C and the limit both end it with everything it started. `web_app` in the updater's status JSON says whether the last build has the app inside → `packaging/AGENTS.md`.
- Updater concurrency (`ops/update-ocean-daemon.sh`): release the updater run lock before idle polling. Take and release every lock of updater and installers with `take_lock` and `release_lock` from the shared helper: a lock counts only while the program that its file `owner` names still runs. A finished build waits in `update/pending` for up to 24 hours and later runs install it instead of building a newer main. Immediately before restart, under the shared installer lock, it must not be rejected and the fetched `origin/main` must still contain it; otherwise the run exits successfully with `target-superseded`. A build starts only six hours after the last update (`OCEAN_UPDATE_MIN_AGE`, not for a daemon that refuses or drops every connection) and with 10 GB free.

## Verification

### Fast edit loop

- For docs-check parser and path handling changes, run `cargo test -p xtask docs_check`.
- Run the nearest owning crate's narrow command from `crates/AGENTS.md` or its local contract.
- Soak fault injection (short mode, stub model): `cargo test -p ocean-daemon --test soak_faults`. The 8-hour long mode and its real-model run are in [Reliability soak](docs/RELIABILITY_SOAK.md).
- QA01 evaluator changes: `python3 -B -m unittest discover -s ops -p test_ocean_eval.py`, `-p test_stand_in.py` for its stand-in model and `-p test_score.py` for the score of a build (`ops/score.py`). A change that a case in `ops/eval-fixtures/fixes` fails brings an old fault back: read its `fault` before you touch the case. The [Ops evaluator guide](ops/README.md#offline-coding-agent-evaluation) gives the disposable real-daemon smoke command. The runner uses a private repository and daemon profile, normal permission decisions, and a zero-cost provider allowlist. The `computer-use` subcommand (frozen 20-task set, stub CI run, daemon adapter) is documented in [docs/OCEAN_COMPUTER_USE_EVAL.md](docs/OCEAN_COMPUTER_USE_EVAL.md).
- Missed-rule count (`ops/rule_count.py`): it may print numbers only, never a name, a path or a word of a chat; test it with invented chats. `python3 -B -m unittest discover -s ops -p test_rule_count.py`.
- Count of the owner's days (`ops/ocean_week.py`): it may print and save numbers, dates, versions and the names of Ocean's own tools only. Never run it on real chats to test it; the tests make a home of their own. It has the clients in which a person types from `clients.rs`, and a test compares them: a new client for people needs a line there. `python3 -B -m unittest discover -s ops -p test_ocean_week.py`.
- A new tool needs a row in [`docs/new-tools.toml`](docs/new-tools.toml), whose head explains the fields. `python3 -B -m unittest discover -s ops -p test_new_tools.py` finds the names in the source code, so a tool whose name is neither a string nor a constant has to be explained to that test.
- Whisper STT supervision: `ops/install-whisper-server.sh` provisions Homebrew `whisper-cpp`, requires FFmpeg on the service PATH, rejects directory model destinations, verifies model SHA-256 before atomic replacement, and renders `deploy/dev.risingtides.ocean-whisper.plist` for loopback port 8178. Install/uninstall share a per-user lock through recovery; failed or interrupted reloads restore the previous plist, model, and loaded state, retaining a private backup if recovery is unproven. The selected server must advertise `--tmp-dir`; its owner-only conversion cache is recreated/validated and recordings cleaned at each start and uninstall. After bootstrap, rollback stays armed while the installer verifies that the supervised `dev.risingtides.ocean-whisper` PID exclusively owns listeners reachable on `127.0.0.1:<port>` (including IPv4/dual-stack wildcard listeners while ignoring unrelated IPv4 and IPv6-only sockets) and POSTs a generated 1-second silent 16 kHz mono WAV via `curl -q` on stdin to `http://127.0.0.1:<port>/inference` (up to `OCEAN_WHISPER_HEALTH_ATTEMPTS`, default 30, validated only for install, one second apart), failing with rollback and pointing at `~/Library/Logs/ocean-whisper/stderr.log` unless HTTP 200 returns from the managed listener, then printing the URL for `voice.stt.local_url`. Uninstall retains models unless `--purge` is explicit. Operator setup, logs, idempotent re-runs, and uninstall commands live in [Ops](ops/README.md#local-whisper-transcription-server-macos), with setup, model selection, log inspection, uninstall, and destructive purge in separate copyable blocks; the [voice setup note](docs/OCEAN_RUNTIME_OPERATOR_GUIDE.md#local-whispercpp-stt-server-macos) distinguishes the installer hint from daemon provider selection. Validate with `bash -n ops/install-whisper-server.sh` and `PYTHONDONTWRITEBYTECODE=1 python3 ops/test_install_whisper_server.py`; fixtures never operate live launchd or download models.
- Daemon installer changes: `bash -n ops/install-ocean-daemon.sh` and `PYTHONDONTWRITEBYTECODE=1 python3 ops/test_install_ocean_daemon.py`. Fixtures redirect only the copied script's home-path token, preserve process `HOME`, and substitute build/network/service commands inside a temporary tree; they never install, read auth, or operate live launchd. A real locked production-feature build and merged-revision runtime readback remain separate release checks. The same file's `OpsDocContract` cases pin `ops/README.md` and the uninstall script to steps the code accepts: the tracked plist is an installer-rendered `__OCEAN_HOME__` template that is never copied into `~/Library/LaunchAgents` directly, and a hand-launch hint always leaves the repo first (`cd ~ && …`), because the daemon refuses to start inside a git working tree. Run them with `bash -n ops/uninstall-ocean-daemon.sh` after editing either file.
- The daemon and TUI installers and the supervised daemon's launchd `PATH` (`ops/install-ocean-daemon.sh`, `ops/install-ocean-tui.sh`, `deploy/ocean-daemon.sh`, `deploy/dev.risingtides.ocean-daemon.plist`) prepend only `$HOME/.cargo/bin` (rustup's proxies), never a direct `~/.rustup/toolchains/<name>/bin` directory, so `rust-toolchain.toml` selects the compiler that builds them and matches CI. The same file's `ToolchainPinContract` test enforces this.
- Automatic patch release decisions: `python3 -B -m unittest discover -s ops -p test_auto_release.py`. See [Ops release handoff](ops/README.md#automatic-patch-releases).
- Daemon updater changes: run `bash -n` on `ops/update-ocean-daemon.sh`, `ops/install-ocean-daemon-update.sh` and `packaging/npm/ocean-daemon-update-common.sh`, then run `PYTHONDONTWRITEBYTECODE=1 python3 ops/test_update_ocean_daemon.py`. The fixtures substitute build, check-run API, and launchd calls and exercise promotion and rollback in a temporary tree.
- Onboarding preparation: `ops/onboard-teammate.sh` and `ops/onboarding_files.py` install the published package commands, prepare strict host identity, and run the verified `ocean-update` as the final step. Python 3.11+ owns descriptor-anchored, no-follow atomic owner-only config writes; reject symlink, nonregular, foreign-owned and multiply-linked destinations. The package updater owns scheduling and safe daemon restart. Federation activation, credential-file loading and MCP setup are separate. Identity projection requires PR41 in the installed daemon; configuration is not caller authentication. Verify with `bash -n ops/onboard-teammate.sh` and `PYTHONDONTWRITEBYTECODE=1 python3 ops/test_onboard_teammate.py`; fixtures preserve process HOME, redirect only copied home-path tokens, and mock all package/auth/platform commands.
- Browser pool runtime, lease model and HTTP lease API (`ops/browser-pool/pool_service.py`): Python std-lib only. `DockerRuntime` wraps the `docker` command prefix so `--context colima` works; `PoolService` leases against any runtime with create/remove/list_containers/disk_free_gb, refuses new leases when free disk is below the floor or the query fails, and never mounts host paths (seed profiles are copied into a named volume). `PoolHandler` requires the bearer token on every endpoint including `/health`, caps bodies at 64 KiB and keeps keep-alive connections in sync; `main()` binds before touching Docker and exits 1 when the runtime is unreachable. Verify with `python3 -B -m unittest discover -s ops/browser-pool -p test_pool_service.py`; no Docker needed.
- Browser pool installer (`ops/install-browser-pool.sh`, macOS): converges the dedicated Colima profile `ocean-browsers` to `--cpu 12 --memory 48 --disk 40 --mount none --activate=false` (so the operator's docker context and home stay untouched), refuses any Colima or pool path that resolves under `/Volumes`, builds `ocean-browser:latest` in the `colima-ocean-browsers` context, keeps the bearer token in owner-only `~/.config/ocean-rs/browser-pool.env` (never printed, never in argv), copies `pool_service.py`, `gateway.py` and `desktop_actions.py` out of the checkout, and renders `deploy/dev.risingtides.ocean-browser-pool.plist` (0600, token in `EnvironmentVariables`) bound to `tailscale ip -4` unless `--bind` is given; `0.0.0.0` is accepted only as an explicit `--bind`. Promotion, rollback and the authorized `/health` probe follow the Whisper installer's launchd contract. `--uninstall` unloads the agent and stops the VM; `--purge` also deletes the VM, pool files and token. Validate with `bash -n ops/install-browser-pool.sh` and `PYTHONDONTWRITEBYTECODE=1 python3 ops/test_install_browser_pool.py`; fixtures never run Colima, Docker or live launchd.
  The package and registry mapping are `@kingmaker-systems/ocean` and
  `@kingmaker-systems`; preserve unrelated mappings, including the old personal
  scope, when preparing the org install. Existing personal packages need an
  explicit org install before their updater follows org releases.
  Onboarding checks npm even when Bun is available and refuses a still-installed personal package before credential
  reads or config writes; download the org tarball, remove the personal package,
  then install that local archive before retrying. Never force-overwrite global
  command links or silently remove a working installation. Resolved PATH commands
  are inspected before auth for personal packages from any prefix; after install,
  all three commands must match the bin entries of the installation just updated
  before identity is written (npm package root or Bun global bin links). Never execute those commands to infer provenance.
- For docs-only changes, run `cargo xtask docs-check`; it validates active repo-local Markdown file targets (not heading fragments), archive boundaries, canonical workspace-index parity, non-default-member rationale, `docs/ignored-tests.txt`, and that no file of [`docs/file-size-limits.txt`](docs/file-size-limits.txt) grew.
- Repair a failing test. Only when that takes more than an hour, give it `#[ignore = "#<open issue>"]`. [`docs/ignored-tests.txt`](docs/ignored-tests.txt) names every ignored test and why; docs-check refuses one that is missing there, and more than ten that wait for a repair.

### Targeted completion checks

- `cargo check --workspace`
- Relevant crate tests; use `cargo check --workspace --tests` when shared enums/events fan out across crates.
- Feature-specific checks named by the owning crate contract.
- Use `cargo xtask ci --compatibility` for changes to supported daemon feature/build contracts.
- Use `cargo +1.88.0 xtask ci --msrv` for changes affecting the declared MSRV; these are local tools, not automatic monorepo CI lanes.

### Merge / PR validation

- A pull request needs `Build Ocean` and `Build Surface`. They are green only when every job of the root `.github/workflows/ci.yml` that the change can affect passed: rustfmt, docs-check, script tests, Clippy, `cargo deny` and the tests of every package.
- Run relevant local checks for the actual change. `cargo xtask ci` remains an optional broad developer sweep, not a universal merge prerequisite.
- `cargo xtask ci --dry-run` prints the commands without executing them.
- Fresh reviewer acknowledgement is required for feature, logic, security, protocol, or architecture changes.

The monorepo root `.github/` owns automatic CI; GitHub does not load workflows
from this folder. The MSRV and compatibility matrices stay local tools, not merge
requirements.

## Child devlog Index

- `.ocean/` — Ocean runtime artifacts, config, and session data → `.ocean/AGENTS.md`
- `crates/` — canonical Rust workspace ownership/entry/test index and crate contracts → `crates/AGENTS.md`
- `docs/` — architecture, operator documentation, active plans, and historical archive policy → `docs/AGENTS.md`
- `integrations/` — distributable adapters for external host extension surfaces → `integrations/AGENTS.md`
- `deploy/` — launchd and systemd templates (daemon, updater, local Whisper STT), plus the daemon launcher → `ops/README.md`
- `ops/` — cross-platform daemon updater/timer installation, daemon and TUI operations, local Whisper STT installation, local model configuration, teammate onboarding, offline coding-agent evaluation, automatic patch releases, and the browser pool runtime, lease model and HTTP lease API → `ops/README.md`
- `packaging/` — team distribution: npm wrapper package publishing prebuilt `ocean` + `ocean-daemon` binaries via the active monorepo stable-tag workflow at `../../.github/workflows/release.yml` → `packaging/AGENTS.md`
