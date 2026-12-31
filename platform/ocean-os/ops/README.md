# Ocean OS — Ops

## Local Whisper transcription server (macOS)

From `platform/ocean-os`, run `ops/install-whisper-server.sh` to install
Homebrew `whisper-cpp`, download the checksum-verified default model
`ggml-large-v3-turbo-q5_0.bin`, and supervise `whisper-server` on `127.0.0.1:8178`. Homebrew is required;
FFmpeg must be installed on the service PATH (`brew install ffmpeg`); the
installer checks this and requires the selected server to advertise `--tmp-dir`
before publication (upgrade `whisper-cpp` if it does not). Metal is enabled
automatically on Apple Silicon. Use `--model small.en` for a smaller model, `--port 8179` to change the port, or `--sha256 <64-hex>` to supply
an expected checksum. The default model checksum is pinned; other models use
the official HuggingFace Git LFS pointer. Re-runs are idempotent: matching
existing models are reused and the managed LaunchAgent is reloaded, not duplicated.

The installer renders `deploy/dev.risingtides.ocean-whisper.plist`; never copy
this template directly into `~/Library/LaunchAgents`. Logs are under
`~/Library/Logs/ocean-whisper/`, and models under `~/.local/share/ocean/whisper/`.
`ops/install-whisper-server.sh --uninstall` unloads supervision and retains
models; add `--purge` to remove that model directory too. Both installation and
uninstallation operate live launchd; do not use them as smoke tests.

Run from `platform/ocean-os` on the macOS host to supervise:

```bash
ops/install-whisper-server.sh
```

Optional: replace the selected model with a smaller English-only model:

```bash
ops/install-whisper-server.sh --model small.en
```

Inspect server errors (`stdout.log` is in the same directory):

```bash
tail -n 60 ~/Library/Logs/ocean-whisper/stderr.log
```

Remove supervision, keeping downloaded models for a later reinstall:

```bash
ops/install-whisper-server.sh --uninstall
```

Alternatively, remove supervision **and delete all downloaded models**:

```bash
ops/install-whisper-server.sh --uninstall --purge
```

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
Homebrew, and launchd commands; they never download models or operate live launchd.
A real install verifies managed listener ownership and HTTP 200 from a silent-WAV
POST to `http://127.0.0.1:8178/inference` before reporting success, then prints
that URL for `voice.stt.local_url`. See the [voice setup note](../docs/OCEAN_RUNTIME_OPERATOR_GUIDE.md#local-whispercpp-stt-server-macos)
for the daemon configuration boundary.

## Automatic patch releases

`auto_release.py` evaluates the exact main commit and job results from its
latest main-push `ci.yml` run. The run must be green, and `Build scope`,
`Build Ocean` and `Build Surface` must have succeeded: a skipped one is not
releasable. A new security advisory for a dependency also turns main red, and
holds releases and daemon updates until the dependency is updated or `deny.toml`
explains why it stays. Use the Auto release workflow's `dry_run` input to preview a tag.

The [workflow handoff patch](patches/1009-auto-release.patch) adds the schedule
and enables stable-tag dispatch in `release.yml`. The active Ocean immutable
release tags ruleset allows new tags with the built-in `GITHUB_TOKEN`. If tag
creation ever requires a bypass, use a maintainer-provisioned GitHub App
installation token with repository Contents and Actions write permissions
whose identity is already authorized under the applicable creation rules.
Keep the immutable tag update and deletion protections in place.

If tag creation succeeds and dispatch is unconfirmed, check existing release
runs for the tag before using `gh workflow run release.yml --ref <tag>`.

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
records the pinned commit, candidate binary digest, selected model, profile and
search engine, scores, and artifact paths. Each completed case records the
daemon revision, session and turn identifiers, scoped SSE trace, binary-capable
Git patch including unignored new files, and test output. `requests.jsonl` holds
each request that the scripted model received, one per line: its provider, login,
size in bytes, how its start compares with the request before, and its body.

- `--endpoint scripted` selects the bundled local OpenAI-compatible
  `openai-compatible/qa01-scripted` model. It answers with the one tool call of
  the case, or plays its [steps](#scripts-of-a-whole-conversation). A write must
  receive normal daemon permission for the exact fixture
  arguments; a read-only call needs none. `--endpoint fake`
  selects the daemon's diagnostic `fake-ok` model, which runs without tools.
  `--model` may explicitly select the model for the chosen endpoint.
- `--profile` forwards `cli`, `tui`, `acp-zed`, or `surface-web` as the
  daemon client type. `--timeout` bounds each case attempt, including startup,
  turn collection, and verification. The default is 30 seconds.
- `--search-engine classic` or `native` starts the daemon with that
  `OCEAN_SEARCH_ENGINE`; without the option the daemon uses its default. The
  engine that ran is in the trace, as `search.engine` in the `metadata_json`
  of the `grep` result.
- The runner starts and verifies a fresh loopback-only daemon for each case.
  Config, databases, temporary files, and credential lookups are isolated from
  the operator profile. The only accepted cost budget is `--max-cost-usd 0`.
  Paid provider evaluation requires a separate opt-in integration.
- `--suite path/to/folder` runs a case from each JSON file in the folder, named by
  the file, in the bundled repository. `--only ID...` leaves the other cases out.
- `--suite path/to/suite.json --repo path/to/checkout` selects a trusted local
  fixture. Follow [smoke.json](eval-fixtures/smoke.json) for the schema. Pin
  a full SHA-1 commit and define each case's prompt, verifier argv, and one of a
  scripted relative write, a scripted call of `glob`, `grep`, `ls` or `read`,
  such as `"call": {"name": "grep", "arguments": {"pattern": "pending"}}`, and
  `steps`. The
  runner fetches the pinned commit into its own Git
  repository, where each case gets a fresh detached worktree. Use trusted
  repositories, binaries, and verifier commands.
- Resume uses the saved inputs and retains completed results. It can score a
  recorded terminal turn with a verifier that has yet to start. A case with
  an outstanding turn or verifier at interruption is reported as interrupted
  and the remaining cases continue without resubmitting that work. To retry
  an interrupted case, create a fresh run.
- `eval-fixtures/computer-use/tasks.json` is the fixed 20-task computer-use set (browser pages under `pages/`, file tasks with seeded files); `validate_computer_use_tasks` in `ocean_eval.py` enforces its schema. `classify`, `summarize` and `render_table` in the same module are the pure scoring layer (failure classes, success rate, per-task table). `check_task` evaluates a task check inside a working directory (traversal raises `EvalError`); `run_task(task, agent, environment, seconds)` drives an `Agent` (`step(observation) -> action`) under the step budget and a wall-clock `deadline` and returns the outcome dict `classify` consumes. `StubAgent` replays scripted actions per task ID against the in-memory `StubEnvironment`, so CI needs no daemon, browser or network; `python3 ops/ocean_eval.py computer-use --agent stub|daemon` runs the set and prints the table; with `--agent daemon`, `--search-engine classic|native` picks the search engine, and `parse_trace` counts per task the `grep` tool calls (`grep_calls`) and the `bash`/`shell` calls whose command runs a search (`shell_searches`: grep, egrep, fgrep, rg, ag, ack, find or git grep, also after a pipe, `&&`, `;` or `cd ... &&`; counted by `search_count.py`), so the table, `tasks/<id>.json` and `summary.json` show both per task, in total and as an average beside the engine; the daemon adapter and real-model run are described in [OCEAN_COMPUTER_USE_EVAL.md](../docs/OCEAN_COMPUTER_USE_EVAL.md).

### Scripts of a whole conversation

A case with `steps` plays a chat with several rounds, step by step.
[`script.json`](eval-fixtures/script.json) has an example of each kind.

```json
{
  "id": "error-then-command",
  "prompt": "Do the task.",
  "model": "anthropic/claude-opus-5",
  "env": {"OCEAN_YOLO": "1"},
  "steps": [
    {"reply": {"status": 503}},
    {"expect": {"start": "unchanged"},
     "reply": {"calls": [{"name": "bash", "arguments": {"command": "echo 42"}}]}},
    {"expect": {"messages.-1.role": "tool", "new": {"has": "42"}}, "reply": "Done."}
  ],
  "test": ["true"]
}
```

| Step | What happens |
| --- | --- |
| `reply` | Waits for the next request to the model, checks it with `expect` and answers it |
| `event` | Waits for the next event of the session (`GET /v1/agent/events`) that is as given |
| `turn` | Sends a message. The fields replace those of `POST /v1/agent/turns` |
| `http` | Sends `"<method> <path>"` with `body` to the daemon. A `GET` with `expect` is repeated until the answer is as expected. The answer's status is in `http` |
| `restart` | `kill` ends the daemon at once, `stop` lets it finish as an update does. A new one starts on the same files |

- `expect` and `event` map a dotted path to a value, or to `has`, `lacks`, `min` and
  `max`. A list takes an index, `-1` for its last item, and `has` a list of things.
  `null` is a place with nothing.
- A request looks the same in each protocol: `provider`, `login`, `model`, `bytes`,
  `tools` (names), `system`, `messages` (each with `role`, `text` and `calls`), `new`
  (the text since the model's last answer), `text` (all of it) and `start`. That is
  `unchanged` when the request begins with the whole request before it, so that a
  provider's cache can serve it, and otherwise names the first thing that changed.
  `body` is the request as it was sent, for what only one protocol has.
- A reply is a text, or an object. An answer has `text`, `calls` and `end`: `cut` breaks
  the stream off, `hold` never ends it, and an object is an error inside it. A refusal
  has `status`, `headers` and `body`. Both take a `delay` in seconds. The `arguments` of a
  call are an object, or a text that is sent as it is, such as broken JSON (not on Gemini).
  `frames` are sent as they are written, before the rest of the answer.
- `keep` gives a name to a value of the request, the event or the answer:
  `{"job": "jobs.0.job"}`, or `{"file": ["new", "artifact://\\w+"]}` for the part of a
  text. Later steps write it as `$job`. `$session`, `$turn` (the last one sent), `$cwd`
  and `$token` (for permissions) are always there.
- The `prompt` is sent first, unless a `turn` comes before the first `reply`. After a last
  `reply` or `turn`, the turn has to complete. A `turn_finished` that no step asks for
  fails the case where the script waits for a request or an event, and so does a request
  that no step answers where it waits for the end of a turn.
- `model` picks the protocol. The stand-in serves `openai-compatible`, `glm`, `minimax`,
  `xai` and `deepseek` as chat completions, `anthropic` and `kimi-coding` as Claude, `google` as
  Gemini and `openai-codex` as Codex. `logins` lists what Ocean may use, such as
  `["glm", "glm#2", "xai"]`; without it, one login of the model's provider.
- `env` adds settings of the daemon, `settings` is the text of its `ocean.toml`, `files`
  maps paths in the folder of its settings to texts, such as `agents/reader/agent.toml`,
  and `profile` overrides `--profile`. Titles are switched off unless `settings` has them.
- [`tool_server.py`](eval-fixtures/tool_server.py) is a tool server for such a case, with
  tools of any name. In `settings`, `$fixtures` is the folder it is in.
- Say what Ocean does, not in which words: roles, calls, tools, sizes, logins and events,
  and texts that the case itself brought in. `test` runs in the worktree, and can
  also read `../requests.jsonl` and `../trace.jsonl`.

A script that Ocean does not follow scores 0, and `error` names the step and what was
there instead.

### Faults that must not come back

[`fixes`](eval-fixtures/fixes) has one case for each of thirty faults that Ocean once had,
named by the pull request, issue or commit that repaired it. `fault` says what went wrong.
Each case failed when its fix was taken out. The job `Daemon` runs them all.

```sh
python3 ops/ocean_eval.py run "$run_dir" --daemon target/debug/ocean-daemon \
  --suite ops/eval-fixtures/fixes --only 2589-message-sent-twice
```

Before you add one, take its fix out, build the daemon and see the case fail, at the step
that is about the fault. A step that waits for something that never comes ends only with the
time limit, so let the next step be one that the fault breaks at once.

### Score of a build, and two scores compared

```sh
python3 ops/ocean_eval.py score new.json --daemon target/debug/ocean-daemon
python3 ops/ocean_eval.py compare old.json new.json
```

`score` plays the same cases, four at a time, and writes for each one how it ended, how many
requests it took and how many bytes they had, with the sums, the daemon's revision and its
SHA-256. A failed case is part of the score, so the command returns 0. A case that takes
over 30 seconds is played once more with nothing beside it, so `timeout` means that it hung
twice. The score takes about half a minute on a Linux runner. A busy machine or a Mac can
reach its limit of 100 seconds; a case that is not through by then is `unfinished`.
The job `Daemon` takes a score as soon as the programs are built, so a build that fails its
tests has one too: the result is in the summary of the run, and the file is its artifact
`score` (`gh run download <run> -n score`). Neither can fail the job.

`compare` returns 1 when a case that passed in the old score does not pass in the new one or
is gone, or when a case takes over 10% more requests or bytes. A case that is `unfinished` in
one of the two says nothing about the build: `compare` names it and, when nothing is worse,
returns 2, no verdict, and says why. Take that score again on an idle Linux machine: when
cases take too long there too, the build probably hangs. Only 0 means that nothing got worse.
Compare scores of the same kind of build, because its features decide which tools a request
holds. A change for the worse that is wanted gets a line in
[`accepted.toml`](eval-fixtures/accepted.toml) with its reason, for one old score.

### Requests of recorded chats

`ocean-turn-replay` sends saved chats through a build of the agent and measures every
request. The recorded replies stand in for the model and the recorded results for the
tools, so no model is asked and no recorded tool runs. Use `score` to see whether a whole
daemon, with its own tools and routes, still does what invented cases expect of it. Use the
replay to see what a change to the prompt, the tool definitions, the history or the
minimizing of command output does to the size of long real chats; a pull request that
promises a saving quotes it.

```sh
cargo build --locked --release -p ocean-agent --features test-observe --bin ocean-turn-replay
target/release/ocean-turn-replay draw --sessions <config folder>/sessions --to <private folder>
target/release/ocean-turn-replay run --recordings <private folder> \
  --revision "$(git rev-parse --short HEAD)" --to new.json
python3 ops/ocean_eval.py compare old.json new.json
```

- `draw` copies up to 50 chats of a person and 150 factory jobs, chosen by a hash of their
  ids. Do it once, and play the same folder with every build: `compare` refuses two results
  of different recordings. The folder holds whole chats, so `draw` makes it for its owner
  alone and refuses a place inside a repository. The result has numbers only.
- `compare` prints a table of the requests, their bytes, what of these are tool definitions
  and tool results, and how much of each request equals the start of the one before, which
  a provider's cache can reuse. Nothing counts as equal when the system prompt or the tools
  changed. It returns 1 as for a score, and also when a chat takes over 10% more bytes that
  no cache can have. In the file, `requests` has the bytes, definitions, results and reuse
  of each request.
- It shows what Ocean sends, not what a model would do with it. The program runs without the
  owner's settings, logins, skills, notes and tool servers, and in an empty folder without
  `AGENTS.md`. The daemon's own tools are missing from the definitions. A call of one, or of
  a tool that the build renamed or did not offer, still counts with its recorded result, and
  `not_called` says how many there are.
- Command output is minimized again, as the turn did it for its own requests. But a result
  that was too long was cut before it was saved, so a change to that cut shows nothing here.
- Chats on a native CLI cannot be played, because the program builds the requests itself.
- Take both results on the same computer: the requests name its temporary folder.

```sh
cargo test --locked -p ocean-agent --test turn_replay
python3 -B -m unittest discover -s ops -p test_stand_in.py
python3 -B -m unittest discover -s ops -p test_ocean_eval.py
python3 -B -m unittest discover -s ops -p test_score.py
OCEAN_EVAL_TEST_DAEMON="$PWD/target/debug/ocean-daemon" \
  python3 -B -m unittest discover -s ops -p test_ocean_eval.py -k real_daemon
```

## Counting missed rules

`rule_count.py` compares the 14 days before a day with the 14 days after it: in
how many chats an agent changed a folder without having its `AGENTS.md`, and how
often eight rules that a program can check were broken. It reads the saved chats
and Git, changes nothing, and prints numbers only.

```sh
python3 -B ops/rule_count.py --sessions <config folder>/sessions --repo . --day 2026-12-25
python3 -B -m unittest discover -s ops -p test_rule_count.py
```

## Counting how much work runs in Ocean

`ocean_week.py` counts each day that is over: how much the owner typed in Ocean and
in Claude Code, Codex and Pi, and what Ocean did. It adds the day to
`~/.local/state/ocean/weeks/<year>-<week>.json`, which only its owner can read, and
prints the last seven days. It only reads, opens no login and uses no network. What
it prints and saves are numbers, dates, the version of Ocean and the names of Ocean's
own tools, which it has from [`docs/new-tools.toml`](../docs/new-tools.toml). Every other
tool is `(another tool)`, because its name can say something.

```sh
python3 ops/ocean_week.py                              # the last seven days that are over
python3 ops/ocean_week.py --from 2026-12-27 --days 7   # seven days from this one on
python3 -B -m unittest discover -s ops -p test_ocean_week.py
python3 -B -m unittest discover -s ops -p test_new_tools.py
```

The first table has a line for each day:

| Column | What it counts |
|---|---|
| Ocean | Messages that a person typed in a client for people. Not what Ocean, a hook or a program sent, and nothing in a folder of the factory |
| share | Their part of all that was typed in the four |
| Claude Code, Codex, Pi | The same there, without helpers, runs of a program such as `claude -p` and `codex exec`, and the factory. Oh My Pi counts as Pi |
| unclear | Messages under a name that people and programs share: AgentsWorld's older name `factory-console`, `ocean` with one command, and old chats without a name |
| work started | Calls of `swarm`, `delegate` and `file_issue`, and tasks for helpers, in a chat in which the owner had typed |
| version | The versions of Ocean that ran on this day, each with the revision it was built from |

The other two tables have the owner's chats (as in Ocean's own lists, also those of
`ocean` with one command), factory jobs and all others, such as helpers, rooms and
background chats: turns and how they ended, rounds, tokens, and the uses of each tool.
Messages in rooms are not in the first table: people at other computers write there too.

A tool that has a row in that file also gets a line of
its own: in how many turns it was offered and used, where the turns are those of the clients
in its row from its first day on, and its uses by all clients beside the number a week that
is expected. When the last two whole weeks were both below that number, the line says to
change the description of the tool or its place, once; after four, to remove it. A week
counts only when each of its days is saved and somebody was offered the tool in it.

Requests and tokens are from `usage.db`, turns and tools from `observatory.db`. A day
that is not in one of them from its first minute on is counted from the saved chats
instead, never from both. `requests_from` and `turns_from` in the file say which it was.
The saved chats do not know how a turn ended, so that day has `null` there, which is not
zero. A turn that waited for its provider and then went on by itself is two turns in
`observatory.db` and one in a saved chat.

A saved day never changes, because its rows disappear: `observatory.db` keeps seven days,
and Claude Code deletes its files after 30 unless it is told otherwise. So run it every
day, and do not go back further than the files do. To count a day again, delete it from
its file. When a file or a database is from a newer Ocean than the script knows, it stops
and saves nothing.

Nothing installs a daily run. On a Mac, save this as
`~/Library/LaunchAgents/ocean-week.plist`, with your own paths, and start it with
`launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/ocean-week.plist`. A Mac that
sleeps at that time runs it when it wakes.

```xml
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>ocean-week</string>
  <key>ProgramArguments</key>
  <array>
    <string>/usr/bin/python3</string>
    <string>/path/to/ocean/platform/ocean-os/ops/ocean_week.py</string>
  </array>
  <key>StartCalendarInterval</key>
  <dict><key>Hour</key><integer>4</integer><key>Minute</key><integer>10</integer></dict>
  <key>ProcessType</key><string>Background</string>
</dict>
</plist>
```

On Linux, save these as `ocean-week.service` and `ocean-week.timer` in
`~/.config/systemd/user/` and start them with
`systemctl --user enable --now ocean-week.timer`.

```ini
[Service]
Type=oneshot
ExecStart=/usr/bin/python3 /path/to/ocean/platform/ocean-os/ops/ocean_week.py
```

```ini
[Timer]
OnCalendar=*-*-* 04:10
Persistent=true

[Install]
WantedBy=timers.target
```

## Results of the old helpers

The plugin that started helpers before Ocean did left their results in
`~/.local/state/ocean/subagents/runs.json`, with the secret of each run.
`archive_subagent_runs.py` writes `runs-archive.json` beside it: every run without
its secret, and `abandoned` if it never ended. It changes and deletes nothing, writes
over no earlier archive, and prints counts only. Nothing runs it but a person.

```sh
python3 ops/archive_subagent_runs.py
python3 -B -m unittest discover -s ops -p test_archive_subagent_runs.py
```

## Browser pool

`ops/browser-pool/pool_service.py` holds the runtime abstraction, the
in-memory lease model and the bearer-authenticated HTTP lease API the daemon's
remote-browser backend leases from. Python std-lib only.

`DockerRuntime` is the only code that talks to Docker. It runs the `docker`
command line through a configurable argv prefix, so `DockerRuntime(("docker",
"--context", "colima"))` targets the same daemon the operator sees. Every
container is pinned to the image contract in the module constants:
`ocean-browser:latest`, `--memory 2g --cpus 1.5`, CDP 9222 and noVNC 6080
published to ephemeral loopback host ports (`127.0.0.1::9222`), labels
`agentsworld.job=<job>` and `ocean.browser-pool.session=<session id>`, and
`OCEAN_BROWSER_PROFILE=/profile`. There are no host mounts: `create()` makes a
named volume per session, copies a seed profile in through a throwaway
container with `docker cp` (the host copy is never mounted read-write), then
starts the browser. `remove()` deletes the container and the volume and only
succeeds once `docker volume ls` confirms the volume is gone. Any failure
after the volume exists discards the container and volume before it
propagates, so a failed launch leaves nothing behind. Docker failures surface
as `RuntimeUnavailable` (a `PoolError` with status 503), never with stderr
attached.

`PoolService` owns leases and never touches Docker directly; it takes any
runtime with `create`, `remove`, `list_containers` and `disk_free_gb`, which
is what keeps the model testable without a daemon.

- `authorize(header)` requires `Bearer <token>` and compares with
  `hmac.compare_digest`. The pool token must be at least 16 bearer
  characters; a shorter one is a configuration error (500).
- `resolve_seed(seed_profile)` returns the directory only when it exists and
  lies inside `--seed-root`, resolving symlinks first; anything else is 400 or
  403.
- `acquire(session_id, seed_profile=None, headful=False)` reserves the slot,
  then launches. It refuses when the pool is draining (503), the isolation
  check is failing (503 `isolation_failed` or `egress_broken`), the session
  already holds a lease (409 `session_exists`) or has a launch or removal
  still running (409 `session_busy`), `max_sessions` is reached (429
  `capacity_reached`), or free disk is below `min_free_gb` (507 `low_disk`). If `disk_free_gb()` itself fails the pool
  refuses closed with 503 rather than leasing blind. A failed launch frees the
  reservation. A lease is a `Lease` (session id, `created_at`, `expires_at`,
  `Container` with its CDP and VNC host ports, `headful`, and a fresh random
  capability for CDP, one for VNC, a control VNC password and a view-only VNC
  password) that expires `ttl_seconds` after it is granted.
- `renew(session_id)` extends `expires_at` by the TTL from now; once the
  lease has lapsed it is 404.
- `release(session_id)` ends the lease and removes the container.
- `expire_idle()` removes every lease whose container outlived its TTL.
  `reconcile()` removes pool containers no lease owns. `drain()` refuses new
  leases and tears everything down. `health()` reports status, session count,
  the disk floor and free space without raising.

### Lease API

`PoolHandler` serves HTTP/1.1 with keep-alive. Every endpoint, `/health`
included, requires `Authorization: Bearer <token>` (compared in constant time)
and answers 401 otherwise, so the endpoint never leaks the host's Docker state.
Bodies are capped at 64 KiB (`MAX_BODY_BYTES`): a larger `Content-Length` is
413, a malformed one or a chunked body is 400, and both close the connection.
Errors are `{"error": <code>, "message": <text>}`; a `PoolError` keeps its own
status (409 `session_exists` or `session_busy`, 429 `capacity_reached`, 503
draining, runtime unavailable, `isolation_failed` or `egress_broken`, 507
`low_disk`, 403 `seed_outside_root`). More than 64 open API connections get
503 `busy`. A request must arrive within 30 seconds or the socket is closed.

| Method and path | Body | Success |
| --- | --- | --- |
| `POST /sessions` | `{session_id, seed_profile?, headful?}` | 201, the lease document |
| `GET /sessions` | none | 200 `{sessions: [{session_id, vnc_url, vnc_view_url, expires_at, headful}]}` |
| `POST /sessions/{id}/renew` | none | 200, the lease document |
| `DELETE /sessions/{id}` | none | 200 `{session_id, status: "released"}` |
| `GET /health` | none | 200, the `PoolService.health()` document |

`GET /sessions` lists every launched lease, oldest first, with its noVNC
links. It is what an operator grid reads. Leases still being launched are
left out.

An invalid session id, bad JSON or a non-boolean `headful` is 400 and never
reaches the runtime. Unknown paths are 404; a known path with the wrong method
is 405 with an `Allow` header (`GET, POST` on `/sessions`).

#### Lease document

| Field | Meaning |
| --- | --- |
| `cdp_ws_url` | The browser's CDP websocket. Connect to it directly; do not read `/json/version`. |
| `vnc_url` | noVNC page with control. Opens with the control password in the URL fragment. |
| `vnc_view_url` | The same page with `view_only=1` and the view-only password. Keys and clicks sent through it are ignored by the server. |
| `expires_at` | RFC 3339 UTC. `renew` pushes it out by the TTL from now. |

Each lease gets its own random control and view-only passwords (8 letters and
digits). They sit in the URL fragment, which browsers never send to a server,
so they stay out of access logs. Give the operator `vnc_view_url` to watch and
`vnc_url` only to take over.

#### Session gateway

The box ports are published on the pool host's loopback only, because CDP has
no authentication. A gateway makes them reachable from another machine. It
listens on `--gateway-host` (default: the advertise host) and `--gateway-port`
(default 8766 when run by hand; the macOS installer passes 8768, because 8766
was already taken on the Studio). Lease links look like:

- `ws://<advertise>:<gateway port>/b/<session>/<cdp capability>/cdp/devtools/browser/<id>`
- `http://<advertise>:<gateway port>/b/<session>/<vnc capability>/vnc/vnc.html#...`

Each lease has one random capability per kind. An unknown session and a wrong
capability both get 404. The gateway sets the `Host` header the box's
DevTools needs, pipes bytes both ways, and closes a tunnel when its lease ends
or expires (checked once a second). It allows 128 tunnels at once (503 past
that), waits 10 seconds in total for a request head (408), and ends a tunnel
idle for 30 minutes. A response from `/json` inside a box still names
`127.0.0.1` URLs; use the lease document's URL instead. All sessions share the
gateway's one web origin. `--no-gateway` turns it off, and links then point at
the pool host's loopback ports (useful only on the pool host itself).

Start the pool with `python3 platform/ocean-os/ops/browser-pool/pool_service.py`.
It binds the API and gateway sockets before touching Docker, removes
containers no lease owns, and exits 1 when the runtime is unreachable or a
port cannot be bound. `--advertise-host` and `--gateway-host` must be an IP
address or `localhost`, because Chromium DevTools refuses DNS names; anything
else is a usage error (exit 2). A background sweep runs every 60 seconds: it
expires idle leases, removes containers, volumes and networks no lease owns,
and re-runs the isolation check when due. SIGINT or SIGTERM stops the gateway
and the API, then drains the pool.

| Flag | Default |
| --- | --- |
| `--host` | `$OCEAN_BROWSER_POOL_HOST`, else `127.0.0.1` |
| `--port` | `$OCEAN_BROWSER_POOL_PORT`, else `8765` |
| `--token` | `$OCEAN_BROWSER_POOL_TOKEN`; required, at least 16 bearer characters |
| `--max-sessions` | `20` |
| `--ttl-seconds` | `1800` |
| `--min-free-gb` | `30` |
| `--image` | `ocean-browser:latest` |
| `--docker` | `docker`; a command prefix such as `docker --context colima` |
| `--advertise-host` | `$OCEAN_BROWSER_POOL_ADVERTISE_HOST`, else the bind host (`127.0.0.1` for a wildcard bind) |
| `--seed-root` | `$OCEAN_BROWSER_POOL_SEED_ROOT`, else `~/.ocean/browser-pool/seeds` |
| `--job-label` | `$AGENTSWORLD_JOB`, else `ocean-browser-pool` |
| `--gateway-host` | `$OCEAN_BROWSER_POOL_GATEWAY_HOST`, else the advertise host |
| `--gateway-port` | `$OCEAN_BROWSER_POOL_GATEWAY_PORT`, else `8766`; `0` picks a free port |
| `--no-gateway` | off by default; lease links then use the pool host's loopback ports |
| `--egress-fix-command` | `$OCEAN_BROWSER_POOL_EGRESS_FIX`; command that re-applies the VM firewall when the isolation check fails |
| `--no-isolation-check` | off by default; development only |

The pool removes `OCEAN_BROWSER_POOL_TOKEN` from its own environment after
reading it, so child processes never see it.

### Desktop actions

Agents can use the whole computer in their box, not only the browser. The pool
runs a fixed list of actions inside the box with `docker exec` (argv only, no
shell): `screenshot`, `screen_size`, `move`, `click`, `drag`, `type`, `key` and
`scroll`. Send `POST /sessions/{id}/desktop` with a body such as
`{"action": "click", "x": 100, "y": 200}`. A screenshot answers `image/png`;
everything else answers `{"result": ...}`.

Coordinates must be inside the 1280x800 screen, `type` takes at most 2000
characters, and `key` takes a name from a fixed list with optional modifiers
(for example `ctrl+c` or `alt+f4`). An unknown action or parameter is 400
`invalid_action`. One action runs at a time per box. Each has a timeout and an
output cap (504 `action_timeout`, 502 `output_too_large`). Actions are refused
with 503 while the pool is draining or the isolation check is failing, and
with 404 `not_found` when the session holds no live lease.

Input uses `xdotool`, the one package this adds to the box image (under 1 MB,
estimated). Screenshots need no package: Xvfb keeps the screen in a file on
the box's tmpfs (`/tmp/ocean-screen`) and the pool turns it into a PNG. Rebuild
the box image after updating; an older image has no `xdotool`.

### Isolation

Session networks use `10.213.0.0/16` (one /24 each, bridges named `obp-*`).
The VM firewall installed by `ocean-pool-egress apply` blocks boxes from the
pool host, the tailnet and private ranges, and from the VM's own services on
the bridge gateway. Internet egress stays open. The pool proves this at
startup and every 10 minutes, and after a lease ends by reconcile. A
throwaway container of the pool image on a fresh pool-style network tries to
connect to the pool host's canary port, the API and gateway ports, the host
LAN address and the bridge gateway's port 22, and to resolve and reach
`example.com:443`.

- A box can reach the pool host: the pool runs `--egress-fix-command`, probes
  again, and if it still leaks refuses new leases with 503
  `isolation_failed`.
- A box cannot reach the internet: same steps, 503 `egress_broken`. A leak
  wins over broken egress.
- The probe cannot run: 503 `isolation_failed`.

`GET /health` reports the result in `isolation` (`ok`, `isolation_failed`,
`egress_broken`, or `null` when no check is configured), with the reason in
`isolation_detail`. `status` carries the same code while it fails. Leases
resume once a later probe passes. This fails closed: no probe result, no
leases. The probe was exercised against fakes only; it has not yet run
against a real Docker VM.

### Box hardening

Each box runs with `--memory 2g --cpus 1.5`, `--pids-limit 512`,
`--cap-drop ALL` with nothing added back, `no-new-privileges`, and a
read-only root filesystem. `/tmp` and `/home/browser` (256 MiB, owned by uid
1000, mode 0700) are tmpfs; everything the box writes goes there. The
profile volume is mounted read-only and copied into the tmpfs profile at
start. Helper containers (seed copy, disk check, isolation probe) are
hardened the same way with a 16-task limit. In the first live test
(2026-12-21) the read-only root held, and a box used 142-214 tasks of its 512
with up to three real sites open.

### Seed profiles

`seed_profile` in `POST /sessions` is a directory path on the pool host. It
must exist and resolve (after symlinks) to a directory strictly inside
`--seed-root`. Missing or not a directory is 400 `invalid_seed`; outside the
root, or the root itself, is 403 `seed_outside_root`. The directory is copied
into the session's volume with `docker cp`; it is never mounted writable. Seed
profiles hold logged-in cookies, so keep the root private to the pool user.

### Headful and disk floor

Every box runs headful on its own Xvfb display, whatever `headful` says, so an
operator can always watch and take over. The `headful` field is recorded and
shown in `GET /sessions`.

The disk floor (`--min-free-gb`, default 30) is measured on the disk that backs
the containers: a throwaway container runs `df` on its own root, so under
Colima this is the VM's data disk, not the host's. The result is cached for 30
seconds. If it cannot be read, leases are refused (503). Below the floor,
leases get 507 `low_disk` and `/health` reports `low_disk`. A small VM disk
needs a lower floor: with a 40 GiB data disk and a 1.7 GiB image, the default
leaves about 8 GiB for containers.

### Live smoke test

`ops/browser-pool/smoke_live.sh` checks a running pool end to end. Run it on
the pool host after every install or image change:

```sh
OCEAN_BROWSER_POOL_URL=http://<advertise-ip>:8765 \
OCEAN_BROWSER_POOL_TOKEN=<token> \
DOCKER='docker --context colima-ocean-browsers' \
platform/ocean-os/ops/browser-pool/smoke_live.sh
```

Optional: `LIMA_HOST_GATEWAY` (default `192.168.5.2`) and `SMOKE_INTERNET_URL`
(default `https://example.com/`). It leases one session and checks: CDP works
through the gateway; an https page loads by name from the box; the view-only
password cannot type or click (the control password can, as a positive
control); the box cannot reach the pool host; the root is read-only, no IPv6,
and tasks stay under 80% of the limit; after release nothing of the session is
left. Exit 0 means every check passed. It uses the standard library only and
needs a non-loopback pool URL. It has not been run yet.

Run the checks from `platform/ocean-os`; no Docker is required:

```sh
python3 -B -m unittest discover -s ops/browser-pool -p 'test_*.py'
```

### Install on macOS

`ops/install-browser-pool.sh` sets up the whole pool on a Mac: a Colima VM, the
`ocean-browser` image, an egress firewall inside the VM, and a LaunchAgent that
runs `pool_service.py` and the session gateway. Run it from a checkout:

```sh
platform/ocean-os/ops/install-browser-pool.sh
```

Installing on a shared host, such as the Studio, needs the host owner's OK
first. It starts a 48 GiB VM and can use 60 GiB of disk.

| Flag | Meaning |
| --- | --- |
| `--bind ADDRESS` | IPv4 address to listen on. Default: the Mac's `tailscale ip -4`. `0.0.0.0` is accepted only when given here; the pool then advertises the Tailscale address and prints a warning. |
| `--port PORT` | Pool API port, 1-65535. Default `8765`. |
| `--gateway-port PORT` | Session gateway port on the advertised address, 1-65535. Default `8768`. Must differ from `--port`. |
| `--uninstall` | Unload the LaunchAgent and stop the VM. Keeps the token, the pool files, seed profiles and the VM disks. |
| `--purge` | With `--uninstall` only. Also deletes the VM, the pool files, logs, seed profiles and the token. |

There is no `--dry-run`. Without `--bind`, the installer stops if it cannot read
a Tailscale address. If another program holds either port, it stops and keeps
the previous pool running. Installing needs Homebrew only when `colima` or
`docker` is missing.

**VM size.** The VM is the Colima profile `ocean-browsers` (docker context
`colima-ocean-browsers`) with 12 CPUs, 48 GiB of memory, a 40 GiB data disk and
a 20 GiB root disk. That is 60 GiB of host disk at most. Before it touches
anything, the installer checks the host has room for all of it and that
`COLIMA_HOME` does not resolve under `/Volumes`.

The VM lives in a Colima home of its own, `~/.local/share/ocean/colima`, not
in `~/.colima`. Every VM in one Colima home shares one virtual network, and on
a Mac that already runs Colima VMs that sharing let the new VM's address land
on another VM during the first live test. Setting `COLIMA_HOME` picks another
directory, but the installer refuses any home that holds a profile other than
`ocean-browsers`. `--uninstall` and `--purge` use the same home, and `--purge`
deletes the default one. It starts the VM with
`--mount none`, so the VM sees none of your files, and refuses a Colima that
lacks that option or `--root-disk`. It does not switch your active docker
context. A running VM with the wrong size or any mount is restarted with the
right ones.

**Egress firewall.** `ops/browser-pool/ocean-pool-egress` runs as root inside
the VM and is installed at `/usr/local/sbin/ocean-pool-egress`. It drops
traffic from session networks (`obp-*` bridges, `10.213.0.0/16`) to the Mac's
loopback, the tailnet, private and link-local ranges and the VM's own
services. It keeps internet access and DNS to the resolvers Docker uses.

- `ocean-pool-egress apply` installs the rules. It does nothing when they are
  already in place, so it is safe to repeat. The installer adds it to the VM's
  Colima provision list so it runs on every VM start. The pool also runs it
  as `--egress-fix-command` when its isolation check finds a leak.
- `ocean-pool-egress check [HOST]` exits 0 only when every rule is in place
  and a throwaway box can reach `HOST` (default `example.com`) on port 443.

The installer runs `apply` and then `check` before it loads the LaunchAgent,
and stops if either fails. It edits only its own marked provision block in
`$COLIMA_HOME/ocean-browsers/colima.yaml` and refuses to touch provision
entries it did not write.

**Token.** The installer creates `OCEAN_BROWSER_POOL_TOKEN` in
`~/.config/ocean-rs/browser-pool.env` (owner-only) and reuses it on later runs.
It never prints the token. The service gets it through the LaunchAgent
environment, not on its command line. Put the same token in the daemon's auth
file as `{"browser-pool": {"key": "<token>"}}`, or in its environment as
`OCEAN_BROWSER_POOL_TOKEN`.

**After a reboot.** The LaunchAgent starts the pool service at login. If Docker
does not answer, the service starts the `ocean-browsers` VM with the installer's
own command (`--runtime-start-command`), re-proves isolation, then leases. While
the VM boots (under a minute) the API accepts connections but does not answer.

The service does the same when Docker stops answering for three sweeps (about 3
minutes), so a VM you stop by hand comes back; unload the LaunchAgent first to
keep it down. If Docker is still silent after the start, the service forces the
VM to stop and starts it once more. That ends every box, so it happens at most
once an hour, also across restarts of the service. Do not start the VM by hand with a plain
`colima start`: without `--mount none` Colima mounts the home folder.

**What the installer sets.** It copies `pool_service.py`, `gateway.py` and `desktop_actions.py` to
`~/.local/share/ocean/browser-pool/` (seed profiles go in `seeds/` there), builds
the image from the checkout, and loads the LaunchAgent
`dev.risingtides.ocean-browser-pool`. It passes `--min-free-gb 5`, because the
VM's data disk is small and already holds the image. The health check needs
the job to own both the API and the gateway port. Re-running is safe: a failed
health check restores the previous LaunchAgent and files. Logs are in
`~/Library/Logs/ocean-browser-pool/stderr.log`.

**Measured** (2026-12-21, Mac Studio M5 Ultra, Colima 0.10.3, Chromium 156):

| What | Result |
| --- | --- |
| First install (VM create, image build, firewall, LaunchAgent) | 1 min 42 s |
| Re-install with nothing changed | 15.8 s |
| `--uninstall --purge` | 8.2 s |
| Image | 1.74 GB on disk, 459 MB of content |
| Box cold start (lease request to Chromium answering CDP) | about 1 s |
| Box memory, idle | 258 MiB |
| Box memory, 3 real sites open | 576 MiB |
| Box memory cap | 2 GiB |

At about 0.6 GiB a busy box, the default 20 sessions fit the 48 GiB VM.

When it finishes it prints the daemon's pool address. Paste this into the
daemon's `ocean.toml`, using the printed address:

```toml
[browser]
backend = "remote"
pool_url = "http://<pool-host>:8765"
```

Then run `ops/browser-pool/smoke_live.sh` on the pool host (see the live smoke test in the Browser pool section).

Remove everything with `ops/install-browser-pool.sh --uninstall --purge`.
Checks that need no Docker or Colima: `bash -n ops/install-browser-pool.sh` and
`python3 -B ops/test_install_browser_pool.py`.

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

A local model gets pictures and screenshots only when its server says it takes
them: `vision` in the capabilities Ollama's `/api/show` lists, or
`modalities.vision` in llama.cpp's `/props`. Other models get a short note in
place of each picture. Servers with no such report (MLX, vLLM, LM Studio and
other OpenAI-compatible ones) count as text only. Set `OCEAN_LOCAL_VISION` to a
JSON object of `true` or `false` for exact routes to decide it yourself; it wins
over the server's report. A model that cannot see may refuse or ignore the
pictures you turn on for it.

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
export OCEAN_LOCAL_VISION='{"openai-compatible/my-model":true}'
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
- `OCEAN_LOCAL_CONTEXT_WINDOWS` and `OCEAN_LOCAL_VISION` keys for mesh routes
  look like `"mesh/<model>@<peer>"`.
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
  echo 'OCEAN_LOGIN_HUB_KEY=<the key that the hub made for this host>'; } > "$f.new")
mv "$f.new" "$f"
```

On the hub itself the same file says where the daemon listens. Keep the loopback
address first, because the installer and the updater ask there:

```sh
OCEAN_BIND=127.0.0.1:4780,<private address>:4780
OCEAN_ALLOWED_HOSTS=mini
```

These two need the launcher of a release that knows them, so run
`ops/install-ocean-daemon.sh` once if the daemon log says that it skipped a line.

The file rules are unchanged: owned by you, not group/other-writable, parsed as
data and never executed. The launcher skips `OCEAN_LOGIN_HUB_KEY` with a warning
unless the file is also not group/other-readable; the other keys still load. Restart the supervised daemon to load it. Hub routing,
unreachable-hub behavior and the providers that must keep a local login are in
[Login hub](../docs/OPERATIONS.md#login-hub).

## Browser-pool computer image

`browser-pool/` holds the per-session computer the browser pool leases: a
`debian:bookworm-slim` image (publishes linux/amd64 and linux/arm64) with
Chromium headful on Xvfb, openbox, x11vnc bound to loopback, and noVNC.
`browser-pool/entrypoint.sh` starts them in that order and exits if any child
stops. Chromium's profile is a temporary directory under `/tmp`, which must be
a tmpfs mount (`--tmpfs /tmp`); the entrypoint refuses to start otherwise.

```bash
docker build -t ocean-browser-pool platform/ocean-os/ops/browser-pool
docker network create ocean-browser-pool-session-1
docker run -d --name ocean-browser-pool-session-1 \
  --network ocean-browser-pool-session-1 \
  --tmpfs /tmp --shm-size=1g \
  -e VNC_PASSWORD='<pick one>' \
  -p 127.0.0.1:9222:9222 -p 127.0.0.1:6080:6080 \
  ocean-browser-pool
curl -fsS --retry 30 --retry-delay 1 --retry-all-errors http://127.0.0.1:9222/json/version
curl -fsS -o /dev/null --retry 30 --retry-delay 1 --retry-all-errors http://127.0.0.1:6080/vnc.html
docker rm -f ocean-browser-pool-session-1
docker network rm ocean-browser-pool-session-1
```

- Runtime contract (isolation): CDP has no authentication. Each session must
  run on its own user-defined network (`--network`), never the default bridge,
  and no other session or container may join it. Host access stays on the
  loopback `-p` mappings. Do not share one network between sessions.
- Startup waits until `/json/version` on 9222 and noVNC on 6080 both answer, and
  exits non-zero if either never becomes ready. Only then does it log `ready`.
- SIGTERM or SIGINT stops the container promptly and removes the profile.

- CDP on 9222: Chromium is started with `--remote-debugging-address=0.0.0.0`,
  but headful Chromium keeps DevTools on loopback, so the entrypoint forwards
  the container's non-loopback address to it on the same port.
- noVNC on 6080 (`/vnc.html`). The VNC password is `VNC_PASSWORD` when set;
  otherwise a random value is printed once to the container log.
- No host mounts and no credentials are baked in. Chromium runs with
  `--no-sandbox` because the container has no user namespaces by default.
- Measured size (arm64, Debian 12, Chromium 156): 459 MB of image content
  (compressed), but 1.74 GB of on-disk footprint (`docker image ls --tree`
  disk usage on the overlay2 backend). The disk figure is the one for capacity
  planning and exceeds the 1.5 GB target. Chromium (about 280 MB installed,
  with about 90 MB of resources) and its Mesa and GTK stack are most of it.
  The amd64 build was not run on this host.
- Contract checks: `cd platform/ocean-os/ops && python3 -B -m unittest test_browser_pool_image`.

## Phone pool (prototype)

Status: a design and an offline prototype. Nothing is deployed, no phone has
ever been started, and no Docker image has been built. The design is in
[`docs/specs/2026-12-21-ocean-vm-phone-box.md`](../docs/specs/2026-12-21-ocean-vm-phone-box.md).

`ops/phone-pool/` holds code for a disposable Android phone per agent session.
`PooledPhoneRuntime` extends the browser pool's `DockerRuntime` and
`PhonePoolService` extends its `PoolService`, so phones get the same lease
cap, disk floor, idle expiry, restart reconcile and isolation check as
desktops. Each session is two containers on its own Docker network:

- The phone: a privileged redroid container (`redroid/redroid:14.0.0_64only-240527`)
  with `/data` on a named volume.
- The viewer: an unprivileged sidecar (`ocean-phone-viewer`) that shares the
  phone's network namespace. It runs adb, scrcpy on Xvfb, x11vnc and noVNC
  (port 6080). The phone's adb port 5555 is never published. Only noVNC is
  published, on `127.0.0.1`.

The viewer has a control VNC password and a separate view-only one, so x11vnc
itself enforces view-only. Agent actions run adb inside the viewer from a
closed list: `tap`, `swipe`, `type`, `key`, `open_url`, `launch`,
`install_apk`, `screenshot`, `ui_dump`, `list_packages` and `screen_size`.
Arguments are checked and shell-quoted first. Apps that need Google Play
services do not work, and nothing here passes Play Integrity.

The browser pool serves phones when it is started with
`--phone-docker "<docker command for the phone VM>"` (or
`OCEAN_PHONE_POOL_DOCKER`). Related flags: `--phone-max-sessions` (default 4),
`--phone-min-free-gb` (default 10), `--phone-apk-root` and
`--phone-egress-fix-command`. Without `--phone-docker` a phone request answers
503 `phone_unavailable` and desktops work as before.

- `POST /sessions` takes `"kind": "phone"` (default `"desktop"`; anything else
  is 400 `invalid_kind`). A phone takes no seed profile (400
  `seed_unsupported`). The lease is handed out once Android has booted.
- `DELETE /sessions/{id}?kind=phone` and `POST /sessions/{id}/renew?kind=phone`
  address the phone. A session can hold a desktop and a phone at once.
- `POST /sessions/{id}/phone` runs one action from the list above, with the
  same answers and refusals as a desktop action.
- `GET /sessions` shows each lease's `kind`. `GET /health` has a `phone` block
  (`null` without a phone runtime) with `status`, `sessions` and
  `max_sessions`.
- Phone watch and control links go through the same gateway port as desktops,
  under `/p/`.

In `ocean.toml`, `[browser] backend = "remote"` gives agents the `desktop_*`
tools; add `phones = true` for the `phone_*` tools. The operator's Computers
grid shows each phone as its own tile beside the session's computer.

Stage 0 is the one-time operator step on the host that will run phones. Do it
before anything else. It needs the host owner's OK on a shared machine.

1. Create a dedicated VM with no host mounts:
   `colima start --profile ocean-phones --vm-type vz --arch aarch64 --cpus 8 --memory 16 --disk 40 --mount none --runtime docker`.
2. Install `linux-modules-extra-$(uname -r)` in the VM, make `binder_linux`
   load at boot with `devices=binder,hwbinder,vndbinder`, and load it now.
3. Pull the pinned redroid image and build `ocean-phone-viewer` from
   `ops/phone-pool` (it needs the `SCRCPY_SERVER_SHA256` build argument).
4. Run the proof commands in section 7 of the spec (`uname -r`, `dpkg -s`,
   `modprobe`, `ls /dev/binder*`, `getconf PAGESIZE`, `/proc/filesystems`,
   `docker images`). If the page size is not 4096 or the binder devices are
   missing, stop: the design does not hold on that host.

The exact commands are in section 8 of the spec. Checks run offline, with no
Docker:

```sh
cd platform/ocean-os
python3 -B -m unittest discover -s ops/phone-pool -p 'test_*.py'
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

| Thing | Value |
|---|---|
| launchd label | `dev.risingtides.ocean-daemon` |
| Version-controlled plist | `deploy/dev.risingtides.ocean-daemon.plist` |
| Launcher it execs | `deploy/ocean-daemon.sh` |
| Installed plist path | `~/Library/LaunchAgents/dev.risingtides.ocean-daemon.plist` |
| Binary run | `~/.local/libexec/ocean-daemon/current` (immutable artifact from reviewed **main**) |
| Working directory | neutral directory outside any git repo (`$HOME` by default; override with `OCEAN_DAEMON_CWD`) |
| Bind address | `127.0.0.1:4780` (binary default; env `OCEAN_BIND` to override, several with commas) |
| Env | `OCEAN_YOLO=1` (matches the prior hand-launch) |
| Logs (stdout+stderr) | `~/.local/state/ocean/logs/daemon.log`. launchd opens `/private/tmp/ocean-daemon.log`; the daemon moves its output from there when it starts. |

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
> (`curl http://127.0.0.1:4780/health`), not for launchd. A daemon that hangs
> without exiting ends itself, so that launchd starts a new one: see
> "A daemon that hangs" in `docs/OCEAN_RUNTIME_OPERATOR_GUIDE.md`.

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

### The web app inside the daemon

`install-ocean-daemon.sh` and `update-ocean-daemon.sh` first build the web app for
[connected devices](../docs/OCEAN_RUNTIME_OPERATOR_GUIDE.md) with
`packaging/build-web-bundle.sh`, then the daemon with the app inside. This needs Trunk
in the version that the script names, and the Rust target `wasm32-unknown-unknown`:

```bash
cargo install --locked trunk@0.21.14
(cd ../../apps/ocean-surface && rustup target add wasm32-unknown-unknown)
```

The first time it also needs the internet, for the tools that Trunk fetches. If a tool
is missing or the app cannot be built, the daemon is built without the app and one line
in the log says so. The updater's `state.json` has `web_app`, which says whether the
last build has the app inside; `GET /health` says it for the running daemon. An updater
that was installed before this needs `ops/install-ocean-daemon-update.sh` once.

If the installed daemon has no app, install the tools and run `install-ocean-daemon.sh`
again: it replaces the program of the same commit. It never replaces one by a build
without the app. The updater adds the app with the next version of `main`.

To put the app into a daemon by hand:

```bash
packaging/build-web-bundle.sh /tmp/ocean-web    # an empty folder
OCEAN_WEB_BUNDLE=/tmp/ocean-web cargo build --locked --release -p ocean-daemon
```

### The updater agent (`dev.risingtides.ocean-daemon-update`)

The installer also loads the **daemon updater** described in
`ops/update-ocean-daemon.sh`: a second LaunchAgent (`dev.risingtides.ocean-daemon-update`)
that runs the updater every **600 seconds** (`StartInterval`). It keeps the
supervised daemon current with reviewed `main`: each run fails closed — no new
version is installed unless `main` is ahead of the installed revision **and** its
required checks are green **and** a release binary builds **and** the daemon is idle
(or its health and both activity endpoints are fully unreachable). Apart from
updates, a run also restarts a dead daemon on the installed version (see below).
To keep the daemon stopped, disable its label.
Idle requires a valid zero `ocean_turns_in_flight` gauge from `GET /metrics`
and only cancelled, completed or errored requests from `GET /v1/requests`.
The updater logs executing/nonterminal counts and available busy session IDs.

A finished build waits for an idle daemon, also across runs: `update/pending`
holds its revision, and the next run uses it instead of building a newer one.
Otherwise a busy daemon would never get an update, because `main` moves on before
it is idle. A waiting build is dropped when it is 24 hours old, was rejected, is
not newer than the installed revision (so also on the first run after it was
installed), or when `origin/main` no longer contains it. If it is still the newest
`main`, it is taken again without a second build. The last condition is
checked again under the shared installer lock right
before the restart (`skip`, reason `target-superseded`).
A new build starts only six hours after the last update or recovery
(`OCEAN_UPDATE_MIN_AGE`, default 21600 seconds, reason `updated-recently`) and
with 10 GB of free disk space (reason `disk-low`).
The updater releases its run lock before it waits, so a run by hand is possible
meanwhile. Both locks are folders whose file `owner` names the program that holds
them, so a lock counts only while that program runs: the next run, or the next
install, takes over what a killed one left. A lock without that file is one of an older
version, or of the daemon while it deletes the build, and counts for a day.

Its bounded `launchctl` calls use GNU `timeout`, or `gtimeout`, or (stock
macOS, no coreutils) the system `perl`'s `alarm`, with expiry reported as 124
in every case; with none of the three it exits 69 before doing anything.
Malformed observations, HTTP errors, and partial activity outages block promotion.
If both activity endpoints and `/health` fail at the transport layer (connection
refused, timeout, empty response or disconnected socket), the source updater
permits supervised recovery instead of repeatedly deferring a dead daemon.
It must observe idle or full unreachability again under the installer lock;
any busy or malformed response still blocks restart.
A daemon that refuses or drops every connection is dead. It gets the new revision
when one is ready or can be built, whatever the age of the last update. Otherwise,
for example while checks are pending, it comes back on the installed revision
without a build. Timeouts alone neither start a build within six hours of an
update nor restart the installed revision while a newer `main` waits, because an
overloaded daemon can still be in the middle of a turn.
If a daemon already on main reports the wrong
revision or is not ready, the same recovery may proceed after a verified idle
observation; busy activity still defers it.
The updater takes the daemon's address, the first one, from `OCEAN_BIND` in the
installed plist or in the systemd unit's `Environment=`, so that a daemon on another address does not
look dead; `OCEAN_UPDATE_BIND` overrides it. The monotonic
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
After a new version passes its health check, the updater waits up to
`OCEAN_UPDATE_GUARD_TIMEOUT` (default 150 seconds) for `delete_guard.state` in
`/health` to leave `starting`. `broken` is a failed promotion with reason
`delete-guard-not-working`, because bash would refuse every command. A version
without that field passes. The check runs only after a new version starts, so a
guard that breaks later never causes a restart. The npm package's updater does
the same, and its scheduled runs try a revision again only once a day after its
guard failed.
A failed promotion rejects the candidate and restores the prior selection
even if the restart fails. Recovery is verified only after successful
supervision restart and both `/health` and `/ready` confirm the prior revision;
otherwise the log and status report unproven recovery. In all of these checks a
`/ready` that is not ok only because the login is at a provider's limit
(`ready_again_at` is set) counts as ready: no other version could end that.

| Thing | Value |
|---|---|
| launchd label | `dev.risingtides.ocean-daemon-update` |
| Version-controlled plist | `deploy/dev.risingtides.ocean-daemon-update.plist` |
| Script it runs (installed copy) | `~/.local/libexec/ocean-daemon/update/update-ocean-daemon.sh` |
| Cadence | `StartInterval` 600 (seconds) |
| Updater source clone | `~/.local/share/ocean-daemon/src` (standalone clone, **never** a linked worktree) |
| Updater state | `~/.local/libexec/ocean-daemon/update/state.json`, `.../log`, `.../pending` (last finished build) |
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

There are no equivalent manual steps for this agent either: the installers
render the updater plist's `__OCEAN_HOME__` placeholders and copy the plist, the
updater script and its helper into place. `uninstall-ocean-daemon.sh` boots this
agent out and removes its plist too, so an uninstalled daemon cannot quietly keep
updating itself.

From a reviewed checkout, install or refresh **only the updater agent**:

```bash
ops/install-ocean-daemon-update.sh
```

This never restarts the daemon and never changes its plist, `launch.sh` or
`current`. It needs an enabled daemon job that runs
`~/.local/libexec/ocean-daemon/launch.sh`, and it refuses an updater agent that
somebody disabled (`launchctl disable`). Environment variables in the installed
updater plist stay, so set `OCEAN_UPDATE_MIN_AGE`, `GITHUB_TOKEN` and other
updater settings there. launchd keeps the variables it loaded, so run this script
again after an edit. `install-ocean-daemon.sh` writes both plists again from
their templates. If the new agent does not load, the previous files and job come
back. To remove only the updater agent:

```bash
launchctl bootout gui/$(id -u)/dev.risingtides.ocean-daemon-update
rm ~/Library/LaunchAgents/dev.risingtides.ocean-daemon-update.plist
```

#### Commands in the background after the daemon has stopped

They go on after `systemctl --user stop`, `launchctl bootout` and an uninstall, as after a
restart. Each ends by itself, after its own limit or six hours. To end them all at once,
do this before you stop the daemon:

```bash
curl -s "http://127.0.0.1:4780/v1/jobs?running=true" |
  python3 -c 'import json, sys; [print(j["job"]) for j in json.load(sys.stdin)["jobs"] if j["state"] == "running"]' |
  while read -r job; do curl -s -X POST "http://127.0.0.1:4780/v1/jobs/$job/stop"; done
```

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
be a symlink to it. Preserve the previous binary for rollback.
`deploy/ocean-daemon.service` is a unit for the daemon. One of your own must have
its `ExecStart`, not an ad-hoc checkout binary, its `WorkingDirectory` (neutral cwd)
and its `KillMode=process`: with the default, systemd kills the commands that go on in
the background at every restart of the daemon. Retain the existing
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
tail -f ~/.local/state/ocean/logs/daemon.log

# If the daemon does not start, its reason is here:
tail -n 50 /private/tmp/ocean-daemon.log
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
