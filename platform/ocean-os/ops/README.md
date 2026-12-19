# Ocean OS — Ops

## Local Whisper transcription server (macOS)

From `platform/ocean-os`, run `ops/install-whisper-server.sh` to install
Homebrew `whisper-cpp`, download the checksum-verified `large-v3-turbo-q5_0`
model, and supervise `whisper-server` on `127.0.0.1:8178`. Homebrew is required;
FFmpeg must be installed on the service PATH (`brew install ffmpeg`); the
installer checks this and requires the selected server to advertise `--tmp-dir`
before publication (upgrade `whisper-cpp` if it does not). Metal is enabled
automatically on Apple Silicon. Use `--model small.en` for a smaller model, `--port 8179` to change the port, or `--sha256 <64-hex>` to supply
an expected checksum. The default model checksum is pinned; other models use
the official HuggingFace Git LFS pointer. Matching existing models are reused.

The installer renders `deploy/dev.risingtides.ocean-whisper.plist`; never copy
this template directly into `~/Library/LaunchAgents`. Logs are under
`~/Library/Logs/ocean-whisper/`, and models under `~/.local/share/ocean/whisper/`.
`ops/install-whisper-server.sh --uninstall` unloads supervision and retains
models; add `--purge` to remove that model directory too. Both installation and
uninstallation operate live launchd; do not use them as smoke tests.
Install and uninstall share an owner-only `~/.local/share/ocean/.whisper-install-lock`
directory through recovery; concurrent operations fail without changing managed state.
Do not remove a live lock. Failed or interrupted reloads restore the previous
plist and loaded state; failed recovery reports unproven supervision and retains an owner-only plist backup.
Conversion recordings use private `~/Library/Caches/ocean-whisper/`, never the
home working directory. Each server start recreates the cache if absent, rejects
symlinks or foreign ownership, enforces mode 700, and removes abandoned
`whisper-server-*` files before execution. Uninstall removes the cache.

Offline verification: `bash -n ops/install-whisper-server.sh` and
`PYTHONDONTWRITEBYTECODE=1 python3 ops/test_install_whisper_server.py`.
These fixtures redirect the copied script's home token and mock all network,
Homebrew, and launchd commands. HTTP `/inference` readiness is a follow-up,
not an installer success guarantee.

## Automatic patch releases

`auto_release.py` evaluates the exact main commit and job results from its
latest main-push `ci.yml` run. The decision requires all CI jobs to finish,
including the scope job and both build jobs. CI's conditional build skips count
as passing. Use the Auto release workflow's `dry_run` input to preview a tag.

The [workflow handoff patch](patches/1009-auto-release.patch) adds the schedule
and enables stable-tag dispatch in `release.yml`. The active Ocean immutable
release tags ruleset allows new tags with the built-in `GITHUB_TOKEN`. If tag
creation ever requires a bypass, use a maintainer-provisioned GitHub App
installation token with repository Contents and Actions write permissions
whose identity is already authorized under the applicable creation rules.
Keep the immutable tag update and deletion protections in place.

If tag creation succeeds and dispatch is unconfirmed, check existing release
runs for the tag before using `gh workflow run release.yml --ref <tag>`.

## Browser pool

`browser-pool/pool_service.py` leases one Docker browser container per session
to the daemon's remote-browser backend. Python 3.11+ standard library only;
the container runtime is reached through the `docker` CLI (Docker Desktop, or
Colima through its `colima` context).

```sh
export OCEAN_BROWSER_POOL_TOKEN="$(python3 -c 'import secrets; print(secrets.token_urlsafe(32))')"
python3 ops/browser-pool/pool_service.py --host 127.0.0.1 --port 8765 --docker "docker --context colima"
```

Each session gets its own `ocean-browser:latest` container with `--memory 2g
--cpus 1.5` and no host mounts. The image contract this pins: CDP on 9222
(serving `/json/version`), noVNC on 6080, both published on ephemeral ports,
and the browser profile at `/profile` (`OCEAN_BROWSER_PROFILE`). The
container is created stopped, an optional seed is copied in with `docker cp`
(never mounted), and only then is the browser started. Containers carry
`agentsworld.job=<job>` and `ocean.browser-pool.session=<session_id>`.

`--advertise-host` (default `127.0.0.1`) is the address those ports are
published on and named in `cdp_ws_url` and `vnc_url`; set it to the pool's
Tailscale address for a remote daemon. CDP and noVNC are unauthenticated, so
never advertise a public address. A `seed_profile` must resolve to a
directory inside `--seed-root`; `..` and symlinks cannot escape it, and
without a root every seed is refused with 403 `seed_profile_forbidden`.

| Endpoint | Behavior |
| --- | --- |
| `POST /sessions` | Body `{session_id, seed_profile?, headful?}`. Returns 201 `{session_id, cdp_ws_url, vnc_url, expires_at, ttl_seconds}`. |
| `POST /sessions/{id}/renew` | Extends `expires_at` by the TTL from now (default 1800 s). An expired lease is 404 and cleaned up, never resurrected. |
| `DELETE /sessions/{id}` | Removes the container and its profile volume; 503 until both are confirmed gone. |
| `GET /health` | `{status, sessions, max_sessions, ttl_seconds}`. |

- Every endpoint, including `/health`, requires `Authorization: Bearer
  <token>` (`OCEAN_BROWSER_POOL_TOKEN` or `--token`, at least 16 characters),
  compared in constant time. Without it: 401.
- `POST /sessions` refuses with 409 `pool_full` at `--max-sessions` (default
  20), 409 `session_exists` for a leased id, 503 `low_disk` when the runtime
  has less than `--min-free-gb` (default 30) free, and 503
  `runtime_unavailable` when Docker fails; it never leases blind. Free space is
  read with `df` inside a throwaway labelled container, so Colima's VM disk is
  what gets measured.
- Idle leases expire after the TTL and a background sweep deletes their
  container and volume. A lease whose removal is not confirmed stays in the
  table and is retried on the next sweep. Docker calls run outside the lease
  lock, so a slow launch never blocks another session's renewal or release.
- The listening socket is the pool's exclusive ownership of its containers:
  startup removes leftover containers carrying its job and session labels only
  after the port is bound, and SIGINT/SIGTERM drain every lease before exit.

Tests need no Docker: `python3 -B -m unittest discover -s ops/browser-pool -p
test_pool_service.py` drives the service against a `FakeRuntime`.

## Offline coding-agent evaluation

On macOS or Linux, use Python 3.11+, Git, and an Ocean daemon binary built from
the candidate you want to evaluate. From `platform/ocean-os`, choose a fresh
run path outside Git checkouts.

```sh
cargo build --locked -p ocean-daemon
run_dir="$(mktemp -d)/run"
python3 ops/ocean_eval.py run "$run_dir" --daemon target/debug/ocean-daemon
python3 ops/ocean_eval.py resume "$run_dir"
```

The built-in suite deliberately scores one pass and one failure. A run returns
0 when every case passes, 1 for a scored failure, 2 for an error, timeout, or
interrupted case, and 130 when the runner is interrupted. `results.json`
records the pinned commit, candidate binary digest, selected model and profile,
scores, and artifact paths. Each completed case records the daemon revision,
session and turn identifiers, scoped SSE trace, binary-capable Git patch
including unignored new files, and test output.

- `--endpoint scripted` selects the bundled local OpenAI-compatible
  `openai-compatible/qa01-scripted` model. Its deterministic write must receive
  normal daemon permission for the exact fixture arguments. `--endpoint fake`
  selects the daemon's diagnostic `fake-ok` model, which runs without tools.
  `--model` may explicitly select the model for the chosen endpoint.
- `--profile` forwards `cli`, `tui`, `acp-zed`, or `surface-web` as the
  daemon client type. `--timeout` bounds each case attempt, including startup,
  turn collection, and verification. The default is 30 seconds.
- The runner starts and verifies a fresh loopback-only daemon for each case.
  Config, databases, temporary files, and credential lookups are isolated from
  the operator profile. The only accepted cost budget is `--max-cost-usd 0`.
  Paid provider evaluation requires a separate opt-in integration.
- `--suite path/to/suite.json --repo path/to/checkout` selects a trusted local
  fixture. Follow [smoke.json](eval-fixtures/smoke.json) for the schema. Pin
  a full SHA-1 commit and define each case's prompt, verifier argv, and scripted
  relative write. The runner fetches the pinned commit into its own Git
  repository, where each case gets a fresh detached worktree. Use trusted
  repositories, binaries, and verifier commands.
- Resume uses the saved inputs and retains completed results. It can score a
  recorded terminal turn with a verifier that has yet to start. A case with
  an outstanding turn or verifier at interruption is reported as interrupted
  and the remaining cases continue without resubmitting that work. To retry
  an interrupted case, create a fresh run.

```sh
python3 -B -m unittest discover -s ops -p test_ocean_eval.py
OCEAN_EVAL_TEST_DAEMON="$PWD/target/debug/ocean-daemon" \
  python3 -B -m unittest discover -s ops -p test_ocean_eval.py -k real_daemon
```

## Local model sessions

Configure local models in the **Ocean daemon** environment. Each list takes
comma-separated backend model names, including tags. The two servers use
OpenAI-compatible Chat Completions streaming. Ocean stores provider-qualified
IDs in the normal session config and owns the conversation history and tool
permissions. Local provider failures stay in that session without hosted
failover. For each turn and manual compaction, Ocean reads the selected
Ollama model's configured serving context from `/api/show`, falling back to
the loaded runner's context from `/api/ps` when sizing is automatic. On older
Ollama versions, Ocean reads a model-specific `num_ctx` when available.
llama.cpp reports its per-slot context via
`/props` with model autoload disabled. Ocean reserves up to 2,048 tokens for
output on these native routes. If serving metadata is unavailable, the native
fallback is 16,384 tokens. Ocean does not increase the inference server's
configured window.

Set `OCEAN_LOCAL_CONTEXT_WINDOWS` to a JSON object to override the budget for
exact provider-qualified routes. This also works for generic OpenAI-compatible
servers, which have no standard context metadata field. Use the actual serving
window for each model. A valid explicit override takes precedence over
discovery.

| Provider | Picker model list | Base URL override | Default base URL |
|---|---|---|---|
| Ollama | `OCEAN_OLLAMA_MODELS` | `OCEAN_OLLAMA_BASE_URL` | `http://127.0.0.1:11434/v1` |
| llama.cpp | `OCEAN_LLAMA_CPP_MODELS` | `OCEAN_LLAMA_CPP_BASE_URL` | `http://127.0.0.1:8080/v1` |

Add these variables to the daemon environment, then open a normal Ocean session
and select the provider-qualified model in the picker. Example configuration:

```sh
export OCEAN_OLLAMA_MODELS=model:tag
export OCEAN_LLAMA_CPP_MODELS=local-model
export OCEAN_LLAMA_CPP_BASE_URL=http://127.0.0.1:8080/v1
export OCEAN_LOCAL_CONTEXT_WINDOWS='{"ollama/model:tag":262144,"llama-cpp/local-model":32768}'
```

### Discovered models

The daemon also asks each configured endpoint which models it serves
(`GET {base}/models`) and adds them to the picker, so a model pulled later
appears without a restart. An endpoint is asked only when it is configured:
`OCEAN_OPENAI_BASE_URL` (listed as `openai-compatible/<id>`), or a base URL or
model list for Ollama or llama.cpp above (`ollama/<id>`, `llama-cpp/<id>`).

- Ollama backends list only models whose `/api/show` capabilities include
  `tools`, so embedding models stay out. llama.cpp and other backends with no
  capability endpoint list everything they serve.
- Listings are cached for 30 seconds, each request has a 1.5 second budget,
  and an endpoint that is down adds nothing: the bundled catalog is still
  returned. The last good listing is kept for five minutes.
- `POST /v1/model` and a session model change refuse an id that the endpoint
  answered and does not serve. Models named in `OCEAN_OLLAMA_MODELS` or
  `OCEAN_LLAMA_CPP_MODELS` stay selectable regardless.
- One daemon can list several backends. For example, Ollama plus a llama.cpp
  server on another port:

```sh
export OCEAN_OLLAMA_BASE_URL=http://127.0.0.1:11434/v1
export OCEAN_LLAMA_CPP_BASE_URL=http://127.0.0.1:8103/v1
```

### Models on another machine (mesh)

`OCEAN_MESH_PEERS` names model servers on other machines of the tailnet, as
comma-separated `name=url` pairs. Each URL is the server's OpenAI-compatible
base; for Ollama that is `http://<tailnet IP>:11434/v1`. Ollama refuses a
MagicDNS host name in the `Host` header, so use the machine's tailnet IP.

```sh
export OCEAN_MESH_PEERS=studio=http://100.x.y.z:11434/v1
```

For the supervised daemon, put the line in `~/.config/ocean-rs/mesh.env`
(owned by you, `chmod 600`). The launcher reads only `OCEAN_MESH_PEERS`,
`OCEAN_LOGIN_HUB_URL` and `OCEAN_LOGIN_HUB_KEY` from it, and a value already
set in the plist or caller environment wins, even when empty. A value added only to the plist is lost when
the installer re-renders it; the file is not.

This replaces only the `OCEAN_MESH_PEERS` line and keeps the other settings:

```sh
f=~/.config/ocean-rs/mesh.env; mkdir -p "${f%/*}"; touch "$f"
(umask 077; { grep -Ev '^[[:space:]]*(export[[:space:]]+)?OCEAN_MESH_PEERS=' "$f"
  echo 'OCEAN_MESH_PEERS=studio=http://100.x.y.z:11434/v1'; } > "$f.new")
mv "$f.new" "$f"; chmod 600 "$f"
```

- Each peer is discovered like a local endpoint, so its tool-capable models
  appear in the picker as `mesh/<model>@<peer>` (or `<model>@<peer>`). The turn
  runs here, with this machine's tools; only the model calls go to the peer.
- The routes are keyless. The peer must already be reachable from this machine
  over the tailnet: the tailnet is the trust boundary. A daemon never sends an
  API key to a peer.
- This daemon sends one request at a time to each peer model. Extra requests
  wait their turn in arrival order.
- A peer that goes offline keeps its models in the picker, marked not ready.
  A peer this daemon has never reached lists nothing. Neither makes the picker
  fail.
- A mesh session never fails over to a hosted model.
- `OCEAN_LOCAL_CONTEXT_WINDOWS` keys for mesh routes look like
  `"mesh/<model>@<peer>"`.
- A malformed entry stops the daemon at boot and names the entry.

### Login hub

To borrow provider logins from the hub daemon (the mini by default), add the
hub settings to the same `~/.config/ocean-rs/mesh.env`. `OCEAN_LOGIN_HUB_KEY` is
a credential, so this makes the file owner-only before the key is written, then
replaces only the hub lines and keeps any `OCEAN_MESH_PEERS` line:

```sh
f=~/.config/ocean-rs/mesh.env; mkdir -p "${f%/*}"
(umask 077; touch "$f"); chmod 600 "$f"
(umask 077; { grep -Ev '^[[:space:]]*(export[[:space:]]+)?OCEAN_LOGIN_HUB_(URL|KEY)=' "$f"
  echo 'OCEAN_LOGIN_HUB_URL=http://mini:4780'
  echo 'OCEAN_LOGIN_HUB_KEY=<hub operator key>'; } > "$f.new")
mv "$f.new" "$f"
```

The file rules are unchanged: owned by you, not group/other-writable, parsed as
data and never executed. The launcher skips `OCEAN_LOGIN_HUB_KEY` with a warning
unless the file is also not group/other-readable; the other keys still load. Restart the supervised daemon to load it. Hub routing,
unreachable-hub behavior and the providers that must keep a local login are in
[Login hub](../docs/OPERATIONS.md#login-hub).

## Run from source

From the Ocean OS component directory, run `./ocean` to build missing local
release binaries and launch the TUI. Set `OCEAN_DAEMON_BIN` to use an existing
daemon binary.

## ocean-daemon is supervised by launchd (OCEAN-253)

The **daemon** (`crates/ocean-daemon`, built to `target/release/ocean-daemon`) is
the runtime/body: it owns the agent loop, tools, provider calls, **sessions**,
permissions, and events, and it listens on **`127.0.0.1:4780`**.

Previously it was **hand-launched** from the repo root —
`cd <repo> && OCEAN_YOLO=1 ./target/release/ocean-daemon`, logging to
`/private/tmp/ocean-daemon.log` — with **no supervision**. A reboot lost it
entirely, and a crash left it down until someone noticed. There was no
version-controlled supervision spec. **OCEAN-161** put the surface **proxy**
(`:8790`) under launchd but explicitly left the **daemon** out of scope; this
ticket (**OCEAN-253**) does the same for the daemon itself. Both clients (the TUI
and ocean-surface) steer this one daemon, so when it's down, everything is down —
which is exactly why it now runs under a launchd **LaunchAgent** that respawns it
on crash (`KeepAlive`) and starts it at login/reboot (`RunAtLoad`).

| Thing | Value |
|---|---|
| launchd label | `dev.risingtides.ocean-daemon` |
| Version-controlled plist | `deploy/dev.risingtides.ocean-daemon.plist` |
| Launcher it execs | `deploy/ocean-daemon.sh` |
| Installed plist path | `~/Library/LaunchAgents/dev.risingtides.ocean-daemon.plist` |
| Binary run | `~/.local/libexec/ocean-daemon/current` (immutable artifact from reviewed **main**) |
| Working directory | neutral directory outside any git repo (`$HOME` by default; override with `OCEAN_DAEMON_CWD`) |
| Bind address | `127.0.0.1:4780` (binary default; env `OCEAN_BIND` to override) |
| Env | `OCEAN_YOLO=1` (matches the prior hand-launch) |
| Logs (stdout+stderr) | `/private/tmp/ocean-daemon.log` |

> The daemon must **never run from the repository root**. Turns carry their own
> cwd, and the startup guard rejects a repository cwd so an unbound fallback
> cannot silently bind to ocean-os. The launcher resolves the binary by absolute
> path, then runs from `$HOME` or `OCEAN_DAEMON_CWD`.
>
> ### Build and test everywhere; deploy reviewed MAIN
> Feature branches and worktrees **must** compile and run their focused tests.
> The provenance gate applies only to the supervised live daemon deployment; it
> must never be used as a reason to skip feature verification or leave work
> unmerged. The LaunchAgent runs a prebuilt immutable artifact and does not
> recompile on respawn, so shipping requires: review and merge → update
> `origin/main` → run `ops/install-ocean-daemon.sh` → verify `/health` reports
> the merged revision. A rebuild alone does nothing until the running process is
> restarted.

> For the TUI, use `ops/install-ocean-tui.sh` after merge. It atomically updates
> the `~/.local/bin/ocean` command to a revision-named artifact; a feature branch
> build proves the code, but an uninstalled build does not change operator UX.

> ### On KeepAlive and health
> launchd's `KeepAlive` can't natively curl `/health`, so we use the right
> primitive: **respawn-on-exit** (`KeepAlive=true`). Any exit — panic, OOM,
> crash, reboot — brings the daemon straight back. `ThrottleInterval=10` bounds a
> crash loop (a startup-panicking bad binary respawns at most every 10s instead
> of pinning a core). The health endpoint is for *you* to check liveness
> (`curl http://127.0.0.1:4780/health`), not for launchd.

### Install / enable supervision

```bash
ops/install-ocean-daemon.sh
```

This requires `main`, builds the daemon (release), renders both plists'
`__OCEAN_HOME__` placeholders, copies them into `~/Library/LaunchAgents/`, then
bootstraps the daemon job (RunAtLoad starts it) and loads the updater agent.
Before promotion or rollback bootstrap, each named job must disappear
(launchctl print status 113); unload polling allows 60 seconds for graceful
drain and bootstrap retries allow 10 seconds, checking absence each time.
An unproven unload or failed recovery retains private backups. The updater
remains interval-driven and both jobs' prior configuration is restored if
installation fails.

There are no equivalent manual steps. The tracked
`deploy/dev.risingtides.ocean-daemon.plist` is a **template**: its program
path, working directory and `PATH` contain `__OCEAN_HOME__` placeholders that
only `install-ocean-daemon.sh` renders, and it execs a launcher and binary
that only the script promotes into `~/.local/libexec/ocean-daemon/`. Copying
the template straight into `~/Library/LaunchAgents/` and bootstrapping it
execs a non-existent `__OCEAN_HOME__/.local/libexec/ocean-daemon/launch.sh`
and crash-loops under `KeepAlive`.

The installer and both launchd `PATH` values (plist and `deploy/ocean-daemon.sh`)
put `~/.cargo/bin` first — rustup's proxies — and never a direct
`~/.rustup/toolchains/<name>/bin` directory, so `rust-toolchain.toml` picks the
compiler. A toolchain `bin` directory holds the real `cargo`/`rustc` and would
silently override the pin with whatever `stable` is installed, unlike CI.

> **This supersedes the hand-launch.** Once installed, do **not** also run
> `./target/release/ocean-daemon` by hand — you'd get two daemons fighting over
> `:4780`. launchd owns it now.

### The updater agent (`dev.risingtides.ocean-daemon-update`)

The installer also loads the **daemon updater** described in
`ops/update-ocean-daemon.sh`: a second LaunchAgent (`dev.risingtides.ocean-daemon-update`)
that runs the updater every **600 seconds** (`StartInterval`). It keeps the
supervised daemon current with reviewed `main`: each run fails closed — nothing is
restarted unless `main` is ahead of the installed revision **and** its required
checks are green **and** a release binary builds **and** the daemon is idle
(or its health and both activity endpoints are fully unreachable).
Idle requires a valid zero `ocean_turns_in_flight` gauge from `GET /metrics`
and only cancelled, completed or errored requests from `GET /v1/requests`.
The updater logs executing/nonterminal counts and available busy session IDs.
It releases its run lock after preparing the binary so another run can build
while it waits. It checks the local `origin/main` ref during the wait and again
under the shared installer lock immediately before restarting. If the fetched
ref has moved, it records `skip` with reason `target-superseded`.
Its bounded `launchctl` calls use GNU `timeout`, or `gtimeout`, or (stock
macOS, no coreutils) the system `perl`'s `alarm`, with expiry reported as 124
in every case; with none of the three it exits 69 before doing anything.
Malformed observations, HTTP errors, and partial activity outages block promotion.
If both activity endpoints and `/health` fail at the transport layer (connection
refused, timeout, empty response or disconnected socket), the source updater
permits supervised recovery instead of repeatedly deferring a dead daemon.
It must observe idle or full unreachability again under the installer lock;
any busy or malformed response still blocks restart. A daemon already on main
can be recovered without rebuilding or rechecking CI for the installed artifact.
If its listener reports the wrong revision or is not ready, the same recovery
may proceed after a verified idle observation; busy activity still defers it. The monotonic
`OCEAN_UPDATE_IDLE_MAX_WAIT` budget (default 900 seconds, the AgentsWorld
floor's 15-minute ceiling on an Ocean drain) includes HTTP
observations and the final recheck under the shared installer lock. Busy or
unverified activity leaves the current daemon running and does not reject
the candidate: the next scheduled run can retry. These two endpoint snapshots
are not atomic and do not drain or disable intake. Coordinate a quiet-intake
window through restart; a request admitted after the final snapshot can
still be interrupted.

It is a one-shot job, not a service: `RunAtLoad` is false (no run at install or
login), `ProcessType` is `Background`, and there is no `KeepAlive` — a failed
run waits for the next interval instead of respawning.

Promotion and rollback hold the shared installer lock through selection,
restart and revision verification. An operator-disabled label or an unknown
disabled-map observation blocks promotion; the updater never enables or
disables labels. Each restart boots out only the named daemon job and polls
`launchctl print` until exit status 113 proves it absent. The unload window
(`OCEAN_UPDATE_UNLOAD_TIMEOUT`, default 60 seconds, also the bootout command
timeout) allows the daemon's default 20-second graceful drain. Only then
change the selection and bootstrap the installed LaunchAgent plist.
`OCEAN_UPDATE_BOOTSTRAP_TIMEOUT` defaults to 10 seconds; each attempt requires
a fresh absence observation, and a failed bootstrap that nevertheless loads
the job stops retries. RunAtLoad starts the daemon without forced kickstart.
A failed promotion rejects the candidate and restores the prior selection
even if the restart fails. Recovery is verified only after successful
supervision restart and both `/health` and `/ready` confirm the prior revision;
otherwise the log and status report unproven recovery.

| Thing | Value |
|---|---|
| launchd label | `dev.risingtides.ocean-daemon-update` |
| Version-controlled plist | `deploy/dev.risingtides.ocean-daemon-update.plist` |
| Script it runs (installed copy) | `~/.local/libexec/ocean-daemon/update/update-ocean-daemon.sh` |
| Cadence | `StartInterval` 600 (seconds) |
| Updater source clone | `~/.local/share/ocean-daemon/src` (standalone clone, **never** a linked worktree) |
| Updater state | `~/.local/libexec/ocean-daemon/update/state.json`, `.../log` |
| Logs (launchd stdout+stderr) | `~/.local/libexec/ocean-daemon/update/launchd.log` |

The updater runs an **installed copy** of the script (same isolation as the
daemon's `launch.sh`), and its `OCEAN_UPDATE_REPO` points at a **standalone
clone** — the updater refuses linked worktrees and must never build from a dev
checkout's working tree. That clone is created on the updater's first run; it
is not the repo you installed from. Check what the updater last decided with:

```bash
cat ~/.local/libexec/ocean-daemon/update/state.json
launchctl print gui/$(id -u)/dev.risingtides.ocean-daemon-update | grep -E 'state|last exit'
```

There are no equivalent manual steps for this agent either:
`install-ocean-daemon.sh` renders the updater plist's `__OCEAN_HOME__`
placeholders and copies both the rendered plist and the updater script into
place. `uninstall-ocean-daemon.sh` boots this agent out and removes its plist
too, so an uninstalled daemon cannot quietly keep updating itself.

#### Linux user-service updater

The same source updater auto-detects Linux `systemd --user` and exactly one
loaded `ocean-rs.service` or `ocean-daemon.service`. Two loaded units or unknown
service state fail closed. Disabled or masked units are never enabled by the
updater. An enabled (or static) daemon unit is required; every promotion and
rollback stops only that unit, confirms `inactive`/`failed`, clears that unit’s failure/start-limit counters,
atomically changes
`current`, restarts it, then verifies both `/health` and `/ready` at the expected
revision. It uses the same locks, immutable artifacts, rejected revisions and
rollback protection as macOS. A missing launchd job may likewise be bootstrapped
for a fully unreachable daemon, but disabled labels remain untouched.

For an existing Linux daemon, first provision the shared installation layout:
`~/.local/libexec/ocean-daemon/ocean-daemon-<full-40-character-sha>` must be an
executable artifact whose `--version` reports that revision, and `current` must
be a symlink to it. Preserve the previous binary for rollback. The daemon unit's
`ExecStart` must execute `%h/.local/libexec/ocean-daemon/current`, not an ad-hoc
checkout binary, with `WorkingDirectory=%h` (neutral cwd). Retain the existing
arguments, environment, credentials and permission posture. Migrating an ad-hoc
unit and its initial artifact is an operator provisioning step; this timer
installer deliberately refuses to rewrite a daemon unit or restart it.
Coordinate the existing quiet-intake and durable-schema compatibility checks
before that migration, just as for a macOS installation.

From a reviewed checkout, install or refresh **only the update schedule**:

```bash
bash platform/ocean-os/ops/install-ocean-daemon-update.sh
systemctl --user list-timers ocean-daemon-update.timer
cat ~/.local/libexec/ocean-daemon/update/state.json
journalctl --user -u ocean-daemon-update.service -n 30
```

The installer copies the updater and shared helper outside the checkout, copies
`deploy/ocean-daemon-update.service` and `.timer` into
`${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user`, reloads units, and enables only
the updater timer. It requires one enabled daemon unit already using `current`.
The timer has a five-minute boot delay (plus jitter), then runs every **20–25 minutes**
(20 minutes after completion plus up to five minutes randomized delay). If the
boot delay has already elapsed, enabling the timer can start its first run
immediately. The
oneshot has a two-hour build/drain/recovery ceiling. Builds use the repository's
Rust toolchain pin via `~/.cargo/bin`; install Rust, git, Python 3 and curl first.
The private standalone source clone defaults to
`~/.local/share/ocean-daemon/src`; use a systemd service drop-in to set
`OCEAN_UPDATE_REPO`, `OCEAN_UPDATE_BIND` or the other documented updater limits.
The npm updater detects this source timer (installed or active) and leaves daemon
ownership to it, avoiding release/main selection oscillation.

For unattended updates after logout, the user manager must remain running
(`loginctl enable-linger <user>` is a separate administrator decision). Tailscale
membership alone does not install a schedule or grant updater authority.
To remove this schedule without stopping or disabling the daemon:

```bash
systemctl --user disable --now ocean-daemon-update.timer
systemctl --user stop ocean-daemon-update.service
rm "${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user/ocean-daemon-update."{service,timer}
systemctl --user daemon-reload
```

Both supervisors write owner-only, atomically replaced status to the existing
`~/.local/libexec/ocean-daemon/update/state.json`: `checked_at` is the last result
observation, `updated_at` is the last verified install/recovery (retained across
later skips/errors), `installed_sha`/`target_sha` and short revisions identify
selection and candidate, and `result`/`reason` describe failure or recovery.
Success after dead-daemon recovery records `recovered` /
`unreachable-daemon-recovered`; failed rollback explicitly records
`rollback-recovery-unproven`. Fleet readers should inspect this path, not infer
health from the timer being active.

Narrow offline verification (all supervisors and network calls are fixtures):

```bash
bash -n platform/ocean-os/ops/update-ocean-daemon.sh
bash -n platform/ocean-os/ops/install-ocean-daemon-update.sh
bash -n platform/ocean-os/packaging/npm/ocean-daemon-update-common.sh
PYTHONDONTWRITEBYTECODE=1 python3 platform/ocean-os/ops/test_update_ocean_daemon.py
```

The updater fixtures validate timer/service directives and installed paths.
On a Linux release host, unit syntax can additionally be checked without
starting services with `systemd-analyze --user verify` on the two deployed units.

> The updater's source is `origin/main`, not your working tree: it exists so
> machines drift *less*, by one reviewed revision at a time. Feature branches
> and worktrees still build and test everywhere; the updater is not a path to
> ship unreviewed code.

### Check status

```bash
# Is it listening?
lsof -nP -iTCP:4780 -sTCP:LISTEN

# launchd's view (state, pid, last exit code):
launchctl print gui/$(id -u)/dev.risingtides.ocean-daemon | grep -E 'state|pid|last exit'

# Is it loaded at all? (note: a 404 on a path ≠ down; /health is the truth)
launchctl list | grep -i ocean

# Health endpoint:
curl -fsS http://127.0.0.1:4780/health && echo
```

### Restart / read logs

```bash
# Force a restart — e.g. after rebuilding the binary from main to ship new code:
launchctl kickstart -k gui/$(id -u)/dev.risingtides.ocean-daemon

# Tail logs:
tail -f /private/tmp/ocean-daemon.log
```

> A `kickstart -k` **drops whatever turn is in flight**. Persisted sessions remain
> on disk and can resume after restart, but the active turn itself is interrupted.
> Don't restart a live daemon mid-turn unless you mean to.

### Uninstall / stop supervision

```bash
ops/uninstall-ocean-daemon.sh
```

Boots both jobs (daemon and updater) out of launchd and removes both installed
plists. The repo and the built binary are left untouched. After this the daemon
is unsupervised again (won't survive crash/reboot, and the updater no longer
runs) until you re-install.

> **Supervision state on this box drifts** — agents and operators have
> hand-launched things over time. Before assuming the daemon is (or isn't)
> supervised, re-verify with `launchctl list | grep -i ocean` and
> `ps aux | grep '[o]cean-daemon'`. Sibling: the surface proxy (`:8790`) is
> supervised separately in the `ocean-surface` repo (OCEAN-161,
> `dev.risingtides.ocean-surface-proxy`).
