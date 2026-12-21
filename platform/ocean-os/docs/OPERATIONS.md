# Ocean OS operations

Status: concise current runbook. For exhaustive configuration, endpoint, and
troubleshooting detail, use
[`OCEAN_RUNTIME_OPERATOR_GUIDE.md`](OCEAN_RUNTIME_OPERATOR_GUIDE.md).

## Prerequisites

- Rust 1.88 or newer (`rust-version` is enforced by CI).
- Provider credentials for the selected model, unless using a test fixture.
- macOS system dependencies from the existing Cargo configuration for the
  default operated path; hosted Ubuntu feature lanes install GLib headers.

Never print, commit, or copy auth files into a worktree. Credential resolution
is owned by `ocean-providers`; inspect its current source and the extended
operator guide rather than maintaining another key-name table here.

## Build

```bash
cargo build --workspace --release
```

Narrow binaries:

```bash
cargo build -p ocean-daemon --release
cargo build -p ocean-tui --release
cargo build -p ocean-cli --release
```

The binaries are:

- `target/release/ocean-daemon`
- `target/release/ocean-tui`
- `target/release/ocean-rs`

## Run locally

The daemon refuses to start inside a Git repository by design. Build in the
checkout, then launch the absolute binary from a neutral directory:

```bash
repo="$(pwd)"
(
  cd "$HOME"
  OCEAN_MODEL=<model-alias> "$repo/target/release/ocean-daemon"
)
```

Default endpoint: `http://127.0.0.1:4780`.

```bash
curl -fsS http://127.0.0.1:4780/health
curl -fsS http://127.0.0.1:4780/ready
curl -fsS http://127.0.0.1:4780/metrics | head
```

In another terminal:

```bash
./target/release/ocean-rs health
./target/release/ocean-rs prompt "Reply with: pong"
./target/release/ocean-tui
```

The TUI startup chooser creates a new session or enters the resume, editor, or
project-graph flow. An explicit TUI session argument bypasses discovery; session
persistence still belongs to the daemon.

## Model and provider selection

Select a model through the supported configuration or `OCEAN_MODEL`. There is
no safe reason for entry-point docs to freeze a copied model list; the current
catalog and aliases live in `ocean-providers::known_models` and are exposed by
the daemon's model routes/TUI picker.

`/ready`, `/v1/models`, and hosted fallback selection honor refusals observed
on real turns for the current credential and affected account or model. This
lookup makes no provider requests. Unready rows can report `unready_reason`
and `ready_again_at` in Unix seconds. Refusals expire at the provider reset
or after six hours, whichever comes first. A new credential has its own
availability. Explicit turns still use configuration readiness, so a success
can clear the account-wide refusal and any refusal for that model.

### Backup accounts for one provider

Someone with two Codex (or Claude, GLM, Kimi, ...) plans can give Ocean both.
When the main login is refused with HTTP 429 (a spent plan or a rate limit),
the same request moves to the next login for that provider with the same model
and context, at any round of a turn. The refused login rests until the reset
the provider gave (30 minutes when it gave none, 60 seconds for a plain rate
limit), and every later request tries the main login first again, so work
returns to it on its own. Only when every login is refused does the turn fall
through to cross-provider failover (`OCEAN_PROVIDER_FALLBACK`).

Set `OCEAN_ACCOUNT_SPREAD=1` to rotate new turns across the provider's ready
logins instead. The rotation is daemon-wide per provider, skips resting logins,
and keeps one turn on its starting login across rounds unless that login is
refused. Unset it or set it to `0` to retain priority-order behavior.

A local or mesh turn never fails over to a hosted model. To keep local chats
answering when one engine is stuck, list other local routes in
`OCEAN_LOCAL_FALLBACK`, in order, for example
`OCEAN_LOCAL_FALLBACK=mesh/qwen4-uncensored:35b-a3b-q4km@studio`. A local turn
that fails before producing any output (connection refused, dropped, or silent
past `OCEAN_PROVIDER_STALL_SECS`) moves once to the first ready entry that is
not the route that failed. Entries that resolve to anything but Ollama,
llama.cpp or a mesh peer are ignored.

A mesh peer gets one request per model at a time, so a second turn on the same
model waits on this daemon until the first request ends. A batching server
(oMLX, vLLM) can take more: set `OCEAN_MESH_PARALLEL` to comma-separated
`peer=n` entries, by name from `OCEAN_MESH_PEERS`, by base URL, or `*` for every
peer, for example `OCEAN_MESH_PARALLEL=studio-fast=8`. Without it, a chat waits
behind every long agent turn already using that model. Leave Ollama peers at 1.

Local servers on this machine are gated the same way: `ollama` and
`llama-cpp` routes, and `openai-compatible` routes whose base URL is loopback
(`127.0.0.1`, `localhost`, `::1`) or is named in `OCEAN_LOCAL_PARALLEL` (use
that for a relay address that reaches a local server). Each gets one request
per model at a time unless `OCEAN_LOCAL_PARALLEL` names the base URL or `*`,
for example `OCEAN_LOCAL_PARALLEL=http://127.0.0.1:8080/v1=4` for a
llama.cpp server started with four slots. Without the gate, a request queued
behind another on a one-slot server receives no bytes, trips the stall timeout,
and is re-sent while the server still runs the abandoned copy. The gate also
spans processes: daemons on one host (one per seat, say) take turns through lock
files in `OCEAN_LOCAL_GATE_DIR`, by default `ocean-model-gate` under the system
temporary directory, so they must share that directory to share the limit.
The queue is per URL and model. When one server is reached by more than one
URL (a direct port and a relay, say), name it in `OCEAN_LOCAL_SERVER` as
`url=name` entries, comma-separated (for example
`http://127.0.0.1:8110/v1=ds41u,http://100.113.218.15:8001/v1=ds41u`), so both
URLs share one queue per model. Nothing is merged unless named there. The slot
count still comes from the URL's `OCEAN_LOCAL_PARALLEL` entry, so give the
aliases the same count.
Each model still has its own queue on a named server. To cap the server as a
whole (one GPU shared by several models), set `OCEAN_LOCAL_SERVER_PARALLEL` to
`name=n` entries; a turn then takes its model slot first and a server slot
second, always in that order.
`ocean-daemon --gate-status` prints one line per queue on this host, as
`model-gate <key> live L/S, queued N, oldest pending <age>`, removes tickets
left by exited processes on the way, and exits 1 with `STUCK` when turns have
waited 15 minutes while a slot is free. A waiting turn logs the same line when
its wait starts and each minute after.
Waiters are served in arrival order, so a long agent loop on one seat cannot
starve a voice turn on another. A crashed daemon's slot and place in line are
freed by the kernel. If the directory is unusable the
daemon logs it and gates only itself. A waiting turn is bounded by the round
timeout; set `OCEAN_LOCAL_GATE_WAIT_SECS` (for a spoken or interactive seat) to
end the wait sooner with a "local model ... is busy" error. That error is a 503,
so the turn moves to the next route in `OCEAN_LOCAL_FALLBACK` when one is set.
A local route, including `openai-compatible` on a loopback URL, never falls
back to a hosted model.

A local route also waits longer for its first token than for later ones: a long
prompt's prefill or a model loading its weights can outlast the 120s stall
window (`OCEAN_PROVIDER_STALL_SECS`). Gated local routes allow
`OCEAN_LOCAL_FIRST_TOKEN_SECS` (default 600) of silence before the first token,
then the normal stall window between tokens. Cloud routes are unchanged. A
local server that stays silent for the whole first-token window is not sent the
request again (that would queue a second copy behind the first); the turn fails
once, and can fail over to `OCEAN_LOCAL_FALLBACK`. A reply that has already
sent its `finish_reason` is kept even if the closing `[DONE]` comes late.

To pick these numbers from real timings, run the opt-in probe while the model
host is otherwise idle:
`OCEAN_TIMING_URL=http://127.0.0.1:11434/v1 OCEAN_TIMING_MODEL=<model> cargo test -p ocean-protocol --test local_timing_probe -- --ignored --nocapture`.
Optional: `OCEAN_TIMING_PROVIDER` (default `ollama`), `OCEAN_TIMING_CONCURRENCY`
(default 2), `OCEAN_TIMING_PROMPT_TOKENS` (default 2000) and
`OCEAN_TIMING_REPORT` (a file to save the report to). It accepts only plain
`http` to a loopback host or a literal IP. It sends one cold request, one warm
request, then the concurrent ones, and prints a TSV of time to headers, time to
first token and total time per request, plus whether the server ran the
concurrent requests one after another. Raise `OCEAN_LOCAL_FIRST_TOKEN_SECS` for
the run if a cold load might take longer than 600s. When it ends, unload the
model with the command the report prints (`ollama stop <model>`, or stop a
server you started by its own PID).

Add a backup login in either of these ways:

- Sign in through the daemon with an account label:
  `POST /v1/auth/providers/codex/login?account=2` (also `claude`). Use a
  browser profile signed in to the second account. The login is stored as
  `openai-codex#2` next to `openai-codex` in Ocean's `auth.json`, refreshed like
  the main login, and never replaces it.
- For Codex, list extra Codex CLI `auth.json` files (one per `CODEX_HOME`) in
  `OCEAN_CODEX_BACKUP_AUTH_FILES`, separated like `PATH`.
- For API-key providers, add `"<provider>#<label>": {"api_key": "..."}` blocks,
  for example `"glm#2"`.

Logins are tried as main, then labels in order (`2` before `10`, numbers before
names). Each switch is a visible `account_switched` turn event naming the
provider, the two account labels, the reason and when the refused login is
expected back, and a daemon log line. `GET /v1/auth/providers` lists every
login and whether it is ready or resting. Failover only uses the logins in this
daemon's own provider setup. `OCEAN_CODEX_BASE_URL` points the Codex route at
another server, for a local stand-in when testing this.

### Login hub

A login hub lets hosts without their own provider logins borrow the logins of
one Ocean daemon. The hub is the mini's daemon by default; it needs its own
provider logins and never relays through another hub. It must be reachable from the other hosts on the private network or tailnet,
never from the public Internet. Exposing a daemon off loopback needs explicit
operator approval (see the trust boundary in
[OCEAN_RUNTIME_OPERATOR_GUIDE.md](OCEAN_RUNTIME_OPERATOR_GUIDE.md)).

A supervised hub is not supported yet. The shipped LaunchAgent leaves
`OCEAN_BIND` unset, so its daemon listens only on `127.0.0.1:4780` and other
hosts cannot reach it. Setting `OCEAN_BIND` to a tailnet address replaces that
loopback listener, which `ops/install-ocean-daemon.sh` and
`ops/update-ocean-daemon.sh` need for their `/health` and `/ready` checks. Until
the daemon can listen on both, run the hub as an operator-started daemon outside
launchd, in place of the supervised daemon on that host, with the approved
`OCEAN_BIND` on its tailnet address and the caller-facing hostname in
`OCEAN_ALLOWED_HOSTS`. Hosts that use the hub can stay supervised.

On every other host set:

- `OCEAN_LOGIN_HUB_URL` — the hub daemon's base URL, for example
  `http://mini:4780` (not a model-server `/v1` URL).
- `OCEAN_LOGIN_HUB_KEY` — the hub daemon's operator bearer key. Blank or absent
  uses the owner-only `operator.key` in this daemon's config directory.

Supervised daemons read both from `~/.config/ocean-rs/mesh.env`
([launcher setup](../ops/README.md#login-hub)).

Only the model call is relayed, through the hub's
`POST /v1/hub/model-stream`. The agent loop, code, files, tools and tests stay
on the job's machine; the hub never runs the job, and provider credentials
never leave the hub.

A host with its own login for a provider keeps using it; the hub is used only
when no local login exists, so a local login is chosen before the hub is
considered rather than as an outage fallback. The hub is probed with
`GET /health` (two-second timeout, cached 15 seconds). When it is unreachable,
the hub-backed provider is not ready and is excluded from fallback. The turn
can still continue on another locally credentialed catalog route when the
agent's fallback policy allows it; otherwise it fails as provider not ready.

Exceptions, which always run their CLI locally with their own login on the
job's machine and never use the hub: Codex (`openai-codex`), Grok, Cursor and
Antigravity native CLIs.

Manual fleet acceptance: with the Claude and Google logins removed from
`rt-server-2`, an agent job on `rt-server-2` completes one turn on Claude and
one on Gemini through the mini's daemon.

## Permissions

Mutating tools are gated unless the operator explicitly enables a trusted mode.
The CLI's non-interactive default is deny; use an explicit permission mode when
a scripted run is intended to approve tools. Do not change this posture merely
to make an automation stop prompting.

## Project instructions

Ocean loads native `AGENTS.md` from the turn directory up to the nearest Git
checkout root. A nested repository or linked worktree has its own root. For a
directory outside Git, the turn directory is the root. An `.ocean/AGENTS.md`
file applies when the turn runs within that `.ocean/` subtree.

Automatic ancestor imports of `CLAUDE.md` and `.pi/instructions.md` have
ended. Move shared instructions into the appropriate `AGENTS.md`, or enable a
named fallback in the operator's daemon `<config_dir>/ocean.toml`.

```toml
[[project_compatibility]]
root = "/absolute/canonical/path/to/worktree"
sources = ["claude"] # eligible fallback is CLAUDE.md
```

Use the physical checkout path from `pwd -P` at the workspace root on Unix.
On Windows, use the canonical extended path (for example
`'\\?\C:\src\worktree'` as a TOML literal string). Give each worktree its own
entry and list each source once. The `codex` source enables
`AGENTS.override.md`. A directory's `AGENTS.md` takes precedence over both.
If both enabled fallbacks exist in a directory without `AGENTS.md`, Ocean
skips that directory's imports and logs the two source names. Pi guidance
can be migrated to native `AGENTS.md`.

Remove a source or its entire entry to revoke it for subsequent turns,
including resumed sessions. Invalid daemon configuration disables
compatibility imports while native guidance remains available. Project-local
settings and project registration do not grant compatibility trust.

The same grants enable project skill manifests: `codex` reads
`.agents/skills/<skill>/SKILL.md`, `opencode` reads
`.opencode/skills/<skill>/SKILL.md`, and `claude` reads
`.claude/skills/<skill>/SKILL.md` at the granted checkout root. OpenCode
has no instruction-file fallback. Imports require YAML frontmatter with
nonempty string `name` and `description`; identity is the trimmed,
case-insensitive name. Native Ocean and repo-local definitions win over
imports. Ambiguous foreign identities are skipped rather than arbitrarily
chosen. Query diagnostics identify the origin and error class without
printing file contents. The fetch ID remains the indexed source path.

Only regular, unlinked UTF-8 Markdown up to 64 KiB is imported; scripts,
adjacent resources and foreign home settings are not imported by this
mechanism. The existing home skill libraries are unchanged. The daemon
re-resolves grants and reads current project manifests on every consultation,
query and fetch.

## macOS supervised daemon

The supported service is `dev.risingtides.ocean-daemon`.

Before installing, make cleanliness and synchronization explicit operator preconditions:

```bash
git fetch origin
test "$(git branch --show-current)" = main
test -z "$(git status --porcelain)"
test "$(git rev-parse HEAD)" = "$(git rev-parse origin/main)"
./ops/install-ocean-daemon.sh
```

The installer itself refuses a non-`main` branch, builds release code, installs the plist, and bootstraps launchd with a neutral working directory. It does not prove that `main` is clean or synchronized with `origin/main`; the preflight above does.

After a reviewed code change has merged to `main`:

```bash
git fetch origin
git merge --ff-only origin/main
cargo build --workspace --release
curl -fsS http://127.0.0.1:4780/metrics | \
  awk '$1 == "ocean_turns_in_flight" { print }'
launchctl kickstart -k "gui/$(id -u)/dev.risingtides.ocean-daemon"
curl -fsS http://127.0.0.1:4780/health
```

Wait for `ocean_turns_in_flight 0` before restarting. Restart only the named
LaunchAgent; do not use a broad `pkill`.

Inspect service state and logs:

```bash
launchctl print "gui/$(id -u)/dev.risingtides.ocean-daemon"
tail -n 200 /private/tmp/ocean-daemon.log
```

Use the actual plist/script paths if local configuration differs; the tracked
installer and `ops/README.md` are authoritative.

## Rooms and federation

Rooms are daemon-local by default: a room, its transcript, roster, artifacts
and attachments live in `rooms.db` beside the config dir (`OCEAN_CONFIG_DIR`,
else `$XDG_CONFIG_HOME/ocean-rs`, else `~/.config/ocean-rs`; `OCEAN_DB_PATH`
overrides the full path). Federation is what lets a room span daemons: invites,
the Bedrock room stream, and the container workspace lane.
`OCEAN_FEDERATION_URL` enables transport for rooms that already hold a Bedrock
credential; `OCEAN_FEDERATION_OWNER_TOKEN` separately lets this daemon bootstrap
an existing Local room as its Bedrock owner. Missing the owner token does not
disable existing credentialed rooms or invite redemption. Missing or invalid
transport configuration moves credentialed non-revoked rooms to `recovering`;
revoked rooms remain revoked. As of 2026-09-01 the tracked plist carries neither
variable, so the operated daemon cannot bootstrap Local rooms and cannot run
transport for any credentials already in `rooms.db`. The mechanics are in
`OCEAN_RUNTIME_OPERATOR_GUIDE.md` under "Federated-room
Bedrock bridge"; this section is the operator's order of operations. The
tracked completion state is the Ocean Rooms section of `../ROADMAP.md`; the
Phase 1 rollout gates remain authoritative in
`specs/2026-08-25-ocean-rooms-phase1-room-agent-authorization-manifest.md`.

### Enable federation

1. Bedrock must be reachable over HTTPS at its origin with its federation
   schema applied: `npm run db:check` there must report `roomMembersReady`
   and `roomComputeReady`, and `operatorRoomsReady` once ocean-bedrock #117 is
   deployed. Production today is `https://ocean-bedrock-production.up.railway.app`.
2. Mint the daemon's owner bearer on Bedrock. Today that is an admin token
   (`npm run token:create` there); Bedrock's own handoff warns that path scopes
   do not constrain an admin token, so it is full-instance authority, and
   ocean-bedrock #117 adds the operator path that will replace it. Treat the
   value as a production secret.
3. Install a supported untracked owner-only login loader for the supervised
   daemon. It must set:
   - `OCEAN_FEDERATION_URL` — the Bedrock origin, nothing after the host.
   - `OCEAN_FEDERATION_OWNER_TOKEN` — the bearer from step 2.

   The loader must read the bearer from an owner-only (`0600`) file or Keychain
   item, call `launchctl setenv` for both values on every fresh GUI login, and
   complete before the daemon's `RunAtLoad` start. Neither the tracked template
   nor the rendered plist may contain either federation value. The repository
   does not ship that loader yet, so production enablement stops here: do not
   substitute a manual edit of either plist.
4. Once that loader exists, use its reviewed install/activation procedure after
   turns drain. It must lint every plist before stopping the healthy daemon,
   inject the variables without printing or recording the bearer in shell
   history or logs, and use the guarded `bootout` → wait → `bootstrap` → `enable` →
   `kickstart` sequence from `ops/install-ocean-daemon.sh`. Stop if any custody,
   ordering, teardown, bootstrap, or health assertion fails.
5. Verify, in this order. First the revision:

   ```bash
   curl -fsS http://127.0.0.1:4780/health
   ```

   Then bootstrap one existing Local room as its Bedrock owner by minting an
   invite from the surface's room invite control, or by POSTing
   `/v1/rooms/persistent/<key>/invites` with the body the operator guide
   documents; the response is the only place the invite code and `onboard_url`
   appear. Then read the room's access state:

   ```bash
   curl -fsS "http://127.0.0.1:4780/v1/rooms/persistent/<key>/snapshot?before_seq=18446744073709551615&limit=1"
   ```

   `access.state` must move from `connecting` to `live` within one reconnect
   interval. A `recovering` that never turns `live` means the origin was
   rejected, the token is invalid, or Bedrock is down; the daemon moves every
   credentialed room there on bad configuration rather than leaving stale
   `live` chrome. Then post a message in that room: it answers 202 and reaches
   the transcript only when Bedrock's ordered stream confirms it, and the
   snapshot's `outbox` must drain to empty.
6. Record the verification in `events.md` with the daemon revision and the
   room key, as the 2026-08-31 install entry did. The runbook is not evidence
   that federation was enabled; keep that operational state explicit in the
   Ocean Rooms roadmap or its accepted successor contract.

### The workspace lane

The daemon proxies a federated room's Bedrock workspace under
`GET|POST /v1/rooms/persistent/{key}/workspace/{leaf}` with the room's own
credential, so no browser ever holds the bearer. It needs the room to be
federated (a credential in `rooms.db`) and Bedrock to run a compute driver with
its runtime Worker deployed. Bedrock's typed refusals (`workspace_absent`,
`repo_unbound`, `federation_unavailable`) are relayed as states, not errors.
Owner verbs (provision, destroy, repo bind and unbind, secrets set) forward
only for the actor that resolves to the credential's own principal. CI pulls
need a `GH_TOKEN` room secret set through `secrets/set`; Bedrock returns no
secret value on any route.

### Reading the bridge without metrics

There are no room or federation counters on `/metrics` yet. Until there are:

- `access.state` on the snapshot is the primary signal: `live` is caught up,
  `recovering` is replaying from the durable cursor or misconfigured, `revoked`
  means this principal's membership was removed and nothing is writable.
- `outbox` on the snapshot: pending rows that age while the state is `live`
  mean the sender is not being confirmed. The ordered SSE stream is the only
  confirmation rail; a ledger 201 never is.
- The daemon log (`/private/tmp/ocean-daemon.log`) carries the bridge's
  reconnects and refusals under the `room_federation` module; jittered
  reconnects cap at 60 s.
- Presence follows the SSE lease: a disconnect downgrades every projected
  member to Unavailable in the same access commit.

### Rollback

Remove the two variables from the protected loader source, have that loader
clear only those named variables from the per-user launchd domain, then repeat
its guarded restart procedure. Never edit either daemon plist. Local rooms are
untouched; credentialed rooms sit in `recovering` with honest chrome; nothing
is deleted. Restoring the protected values through the loader resumes from the
persisted cursor.

### rooms.db migration rehearsal

The Phase 1 manifest's rollout gate 4 asks for a migration rehearsal on a real
**pre-Phase-1 schema**, including rollback. The 2026-08-31 rehearsal in
`events.md` was useful but does not close this gate: its `rooms.db` source had
already been opened by Phase 1 and already carried the additive
`room_agent_bindings` and `room_agent_decisions` tables (both empty). The
downgrade portion exercised the memory migration and proved that an older
daemon ignored those empty additive tables; it did not prove that the candidate
creates the room-agent tables from the pre-Phase-1 schema or that rollback
restores a database without them. The gate remains open until a new
`events.md` entry records the proof below. Procedure:

1. Prefer a retained transactionally consistent backup taken before the Phase 1
   cutover. If none exists, reconstruct the old schema only in an isolated
   online backup of the live database: first require both Phase 1 tables to be
   empty, then drop `room_agent_decisions` before `room_agent_bindings`. Stop if
   either table contains data; that copy cannot honestly stand in for a
   pre-Phase-1 source. Create isolated config roots for both halves of the
   rehearsal; the candidate must not inherit live `titles.db`, extension
   projects, observatory, or any other daemon state:

   ```bash
   rooms_rehearsal_dir="$(mktemp -d /tmp/ocean-rooms-rehearsal.XXXXXX)"
   mkdir -p "$rooms_rehearsal_dir/candidate-config" "$rooms_rehearsal_dir/rollback-config"
   running_ocean_db_path="<OCEAN_DB_PATH from the running launchd job, or empty>"
   running_ocean_config_dir="<effective OCEAN_CONFIG_DIR or resolved default>"
   if [ -n "$running_ocean_db_path" ]; then
     live_rooms_db="$running_ocean_db_path"
   else
     live_rooms_db="$running_ocean_config_dir/rooms.db"
   fi
   test -f "$live_rooms_db"
   sqlite3 "$live_rooms_db" ".timeout 10000" \
     ".backup '$rooms_rehearsal_dir/candidate-config/rooms.db'"
   test "$(sqlite3 "$rooms_rehearsal_dir/candidate-config/rooms.db" \
     "SELECT coalesce(sum(rows),0) FROM (SELECT count(*) AS rows FROM room_agent_bindings UNION ALL SELECT count(*) FROM room_agent_decisions);")" = 0
   sqlite3 "$rooms_rehearsal_dir/candidate-config/rooms.db" \
     "DROP TABLE room_agent_decisions; DROP TABLE room_agent_bindings;"
   test "$(sqlite3 "$rooms_rehearsal_dir/candidate-config/rooms.db" \
     "SELECT count(*) FROM sqlite_master WHERE type='table' AND name IN ('room_agent_bindings','room_agent_decisions');")" = 0
   sqlite3 "$rooms_rehearsal_dir/candidate-config/rooms.db" "PRAGMA quick_check;"
   sqlite3 "$rooms_rehearsal_dir/candidate-config/rooms.db" \
     ".backup '$rooms_rehearsal_dir/pre-upgrade-rollback.db'"
   sqlite3 "$rooms_rehearsal_dir/pre-upgrade-rollback.db" "PRAGMA quick_check;"
   ```

   Resolve both placeholders by reading only the named non-secret path values
   from their protected source or, when they live in the rendered daemon plist,
   with targeted `plutil -extract EnvironmentVariables.OCEAN_DB_PATH raw` and
   `plutil -extract EnvironmentVariables.OCEAN_CONFIG_DIR raw` reads. Never run
   `launchctl print` to discover them: that dumps the whole environment and can
   expose the owner bearer. Use `OCEAN_DB_PATH` first; only when it is absent may
   the source fall back to `rooms.db` under the daemon's effective config dir.
   Replace the angle-bracket placeholders before running the command, and
   require both `quick_check` calls to print `ok`. When
   a retained pre-cutover backup exists, use SQLite's backup API to seed
   `candidate-config/rooms.db` from it, require the `sqlite_master` absence
   query above to return zero, and do not run either the row-count query or the
   two `DROP TABLE` statements: a genuine pre-Phase-1 database has no such
   tables to count. The row-count query belongs only to reconstruction from a
   current database, while its tables still exist and must be proven empty
   before they are dropped.
2. Resolve the exact candidate and previous immutable artifacts under
   `~/.local/libexec/ocean-daemon/`. The rollback artifact must be a revision
   from **before Phase 1**, not merely the artifact preceding the current
   release. Verify both are executable and run the candidate on a spare
   loopback port from the neutral rehearsal directory. Both the candidate and
   rollback binaries refuse to run from any Ocean repository worktree;
   `OCEAN_UNSUPERVISED=1` bypasses the loaded-supervisor guard, not the cwd
   guard.

   ```bash
   candidate_bin="$HOME/.local/libexec/ocean-daemon/ocean-daemon-<candidate-rev>"
   previous_bin="$HOME/.local/libexec/ocean-daemon/ocean-daemon-<pre-phase1-rev>"
   test -x "$candidate_bin" && test -x "$previous_bin"
   (cd "$rooms_rehearsal_dir" && \
     env -u OCEAN_FEDERATION_URL -u OCEAN_FEDERATION_OWNER_TOKEN \
       -u OCEAN_TITLES_DB_PATH -u OCEAN_PLUGINS_DIR \
       OCEAN_CONFIG_DIR="$rooms_rehearsal_dir/candidate-config" \
       OCEAN_DB_PATH="$rooms_rehearsal_dir/candidate-config/rooms.db" \
       OCEAN_BIND=127.0.0.1:18791 OCEAN_UNSUPERVISED=1 \
       "$candidate_bin")
   ```

   Keep this process in its own terminal. Only the copied `rooms.db` enters the
   isolated config root; no production config file is imported. Federation,
   title-database, and plugin-directory overrides are explicitly removed from
   the rehearsal process even if the operator shell exported them, so copied
   credentials, pending outbox rows, or pending redemptions cannot contact
   Bedrock, open the live title registry, or launch production plugins.
3. Through the candidate, list rooms and read one snapshot. Before stopping it,
   require SQLite to report both `room_agent_bindings` and
   `room_agent_decisions`; a clean open alone is not migration proof. Record the
   source room/message counts and the post-open table count.
4. Actually exercise rollback. Stop the candidate, restore the untouched
   pre-upgrade backup into the separate rollback config with SQLite's backup
   API, run `quick_check`, then start the **previous** immutable artifact on a
   second spare port with the same unsupervised and isolation controls:

   ```bash
   sqlite3 "$rooms_rehearsal_dir/pre-upgrade-rollback.db" \
     ".backup '$rooms_rehearsal_dir/rollback-config/rooms.db'"
   sqlite3 "$rooms_rehearsal_dir/rollback-config/rooms.db" "PRAGMA quick_check;"
   test "$(sqlite3 "$rooms_rehearsal_dir/rollback-config/rooms.db" \
     "SELECT count(*) FROM sqlite_master WHERE type='table' AND name IN ('room_agent_bindings','room_agent_decisions');")" = 0
   (cd "$rooms_rehearsal_dir" && \
     env -u OCEAN_FEDERATION_URL -u OCEAN_FEDERATION_OWNER_TOKEN \
       -u OCEAN_TITLES_DB_PATH -u OCEAN_PLUGINS_DIR \
       OCEAN_CONFIG_DIR="$rooms_rehearsal_dir/rollback-config" \
       OCEAN_DB_PATH="$rooms_rehearsal_dir/rollback-config/rooms.db" \
       OCEAN_BIND=127.0.0.1:18792 OCEAN_UNSUPERVISED=1 \
       "$previous_bin")
   ```

   List the same rooms and read the same snapshot through the previous binary;
   room and message counts must match the pre-upgrade backup. Stop it only after
   that read succeeds. This previous-binary read is the rollback proof; merely
   retaining or deleting a backup is not.
5. Record both exact revisions, the pre-open zero and post-open two-table
   results, both `quick_check` results, the room/message counts before candidate
   migration and after rollback, and the two isolated config paths in
   `events.md`. Remove the temporary rehearsal directory only after the evidence
   is captured.

### Bedrock ordering this daemon depends on

ocean-bedrock #117 makes Bedrock's `register()` write `room_members.operator_id`,
so Bedrock migration `db/013` must be applied to its production database before
any deploy containing #117, or legacy room registration (the path the owner
bootstrap above uses) answers 500. Bedrock's `npm run deploy:status` and
`npm run db:check` are the checks; this daemon cannot see either.

## Install the TUI

Feature branches must build and test the TUI normally. Installation is a
separate delivery gate: after review and merge, update a clean checkout whose
HEAD is contained in `origin/main`, then run:

```bash
./ops/install-ocean-tui.sh
```

The installer runs the locked release build, publishes an immutable
revision-named artifact under `~/.local/libexec/ocean-tui/`, verifies its ad-hoc
code signature, and atomically updates `~/.local/bin/ocean`. This avoids stale
or untraceable binaries and avoids overwriting a running Mach-O in place.

After installation, run a real multi-second PTY/TUI smoke rather than treating
`--help` as launch proof. A TUI change is not shipped merely because a release
binary exists under a worktree's `target/` directory.

## Verification

Docs-only:

```bash
cargo xtask docs-check
git diff --check
```

Canonical local merge gate:

```bash
cargo xtask ci
```

Build compatibility:

```bash
cargo xtask ci --compatibility
cargo +1.88.0 xtask ci --msrv
```

CI runs supported-feature/release checks on macOS and Ubuntu, a pinned Rust 1.88
lane on Ubuntu, and `cargo-deny` separately. A local run does not replace those
hosted lanes.

## Recovery rules

- If `/health` fails, inspect launchd state and the daemon error log before
  restarting repeatedly.
- If the daemon reports a repository cwd, fix the service working directory;
  do not bypass the startup guard with `OCEAN_ALLOW_REPO_CWD=1`.
- If a surface appears stale, compare the daemon revision and client revision;
  session/runtime bugs can affect every client simultaneously.
- If a turn is active, preserve it or wait for it to drain before deployment.
- Roll back by rebuilding and deploying a reviewed known-good `main` revision;
  never mix binaries from an uncommitted checkout.
