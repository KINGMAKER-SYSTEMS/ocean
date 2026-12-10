# Ocean OS — Ops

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
failover. These routes use a 16,384-token context budget and a 2,048-token
output cap in Ocean.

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

### Idle promotion and graceful restart

`ops/update-ocean-daemon.sh` waits up to `OCEAN_UPDATE_IDLE_MAX_WAIT` seconds
(default 1800) for both zero `ocean_turns_in_flight` from `/metrics` and no
nonterminal requests from `/v1/requests`. Activity reports include executing
and nonterminal counts and the active session IDs (or `unassigned`). Missing,
invalid, or unavailable observations never authorize a restart. A timeout keeps
the existing selection and daemon running, does not reject the revision, and
retries at the next scheduled update. The updater rechecks activity while holding
the installer's shared installation lock immediately before promotion.

**Coordinate a quiet-intake window through restart.** These two API observations
are separate snapshots, not an atomic intake drain: new requests can arrive
between them or after the final check. The lock serializes installers/updaters,
not clients, and cannot guarantee completion of newly admitted work.

Both installer and updater restart only the named job: `bootout`, poll `print`
for service-not-found for up to 60 seconds (longer than the default 20-second
graceful drain), then retry bootstrap at most three times with the installed
plist. Failed bootstrap registrations are also unloaded before retry. A successful
`RunAtLoad` bootstrap is never followed by a forced kickstart. Rollback uses the
same discipline and verifies the previous revision's health and readiness; no
enable/disable override is written.

Offline validation (no live launchd):

```sh
bash -n ops/update-ocean-daemon.sh ops/install-ocean-daemon.sh
PYTHONDONTWRITEBYTECODE=1 python3 ops/test_update_ocean_daemon.py
PYTHONDONTWRITEBYTECODE=1 python3 ops/test_install_ocean_daemon.py
```

Separate live acceptance requires an authorized supervised Mac and a reviewed
candidate: start a 60-second bash turn, initiate an update while that turn is
active, maintain quiet intake thereafter, and verify the turn completes before
any bootout/restart. Confirm the new revision at both `/health` and `/ready` and
one successful bootstrap without a forced kickstart. Fixtures do not establish
this live result.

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

This requires `main`, builds the daemon (release), renders the plist's
`__OCEAN_HOME__` placeholders, copies it into `~/Library/LaunchAgents/`, then
bootstraps + kickstarts the job. Idempotent — safe to re-run after a
pull/rebuild.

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

Boots the job out of launchd and removes the installed plist. The repo and the
built binary are left untouched. After this the daemon is unsupervised again
(won't survive crash/reboot) until you re-install.

> **Supervision state on this box drifts** — agents and operators have
> hand-launched things over time. Before assuming the daemon is (or isn't)
> supervised, re-verify with `launchctl list | grep -i ocean` and
> `ps aux | grep '[o]cean-daemon'`. Sibling: the surface proxy (`:8790`) is
> supervised separately in the `ocean-surface` repo (OCEAN-161,
> `dev.risingtides.ocean-surface-proxy`).
