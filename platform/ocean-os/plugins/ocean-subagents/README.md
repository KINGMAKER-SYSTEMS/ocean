# Ocean Subagents

A real Ocean tool plugin that lets an Ocean agent start and manage other Ocean agents. Child workers are ordinary daemon-owned sessions—not direct provider calls or an alternate runtime.

## Tools available inside Ocean

- `plugin__ocean-subagents__spawn` — start a child turn and return immediately.
- `plugin__ocean-subagents__status` — refresh daemon truth and collect output.
- `plugin__ocean-subagents__wait` — wait up to 20 seconds for progress.
- `plugin__ocean-subagents__send` — continue a finished worker session.
- `plugin__ocean-subagents__permissions` — inspect a child's pending permission requests.
- `plugin__ocean-subagents__decide` — resolve a reviewed child permission through its bound secret. It cannot allow a call that needs a person.
- `plugin__ocean-subagents__cancel` — cancel its active turn.
- `plugin__ocean-subagents__list` — list durable runs.

Every plugin call uses Ocean's existing permission gate. Every child has its own durable Ocean session. The fixed `ocean-subagent-worker` folder agent deliberately excludes the subagent plugin from the child's tool allowlist, preventing recursive fan-out. The daemon keeps every tool when the named agent does not resolve, when its allowlist is empty, or when its allowlist matches no tool that exists (names are exact), and it adds an agent's subprocess-capability tools after narrowing. So `spawn` and `send` first confirm the worker profile resolves, names at least one built-in tool every daemon has, names no subagent tool, and binds no subprocess capability, and refuse otherwise.

## Upgrade schema-1 state

1. Stop Ocean daemon and its supervisor's automatic restarts. Keep the daemon
   stopped until the upgrade is complete.
2. From the new checkout, run `plugins/ocean-subagents/install.sh migrate-legacy-state`
   (equivalent to `python3 plugins/ocean-subagents/ocean-subagents.py --migrate-legacy-state`).
   Use the daemon's `OCEAN_DAEMON_URL` and the plugin's state environment
   (`OCEAN_SUBAGENT_STATE_DIR` or `XDG_STATE_HOME`) if customized.
3. After migration succeeds, run `plugins/ocean-subagents/install.sh`.
4. Start the daemon with its usual supervisor.

Migration refuses if the daemon port is listening, another
`ocean-subagents.py` process is running, or the state lock is held. It saves a
private, timestamped `runs.json.schema-1.*.bak` beside `runs.json`, retains
the runs, and starts an empty dispatch journal. The stopped daemon has no
live request registry, so every nonterminal run becomes `lost`.

## Install

```bash
plugins/ocean-subagents/install.sh
launchctl kickstart -k "gui/$(id -u)/dev.risingtides.ocean-daemon"
```

Then ask Ocean:

```text
Use the ocean-subagents plugin to start a reviewer for this repository. Wait for it and report its findings.
```

Approve the subagent plugin calls when Ocean asks. Child mutating tools remain separately permission-gated: Ocean first calls `permissions`, then calls `decide` with the reviewed permission id and matching tool name. The plugin binds each child turn to a private decision token and refuses cross-run or tool-name-mismatched decisions.

A permission with `person_required: true` needs a person who saw the details, and a parent agent is not one. `decide` can deny it; an allow comes back as HTTP 409 `needs_person` and the call keeps waiting. Deny it and do that step in a session of your own. Ocean denies it after ten minutes.

## Runtime behavior

- Maximum four active children per plugin instance; `send` counts against the same cap. Spawns and follow-ups are admitted one at a time from the capacity check until the accepted turn is recorded, so two cannot both take the last slot and one run cannot get two follow-ups. A refused admission starts no turn and leaves the finished run as it was; a turn reply the plugin cannot read is reported as an error and never retried.
- Default elapsed-time ceiling: 600 seconds; configurable per spawn from 30–1800 seconds.
- `model` is passed to the daemon as given; omit it to use the daemon's current model. A name the daemon cannot route fails the child turn, and the failure lists the ready catalog ids. `send` reuses the run's model, so recover with a new `spawn`.
- `thinking_level` (`off`, `minimal`, `low`, `medium`, `high`, `xhigh`, `max`) sets the child's reasoning effort and is reused by `send`; omit it for the model's default.
- State: `$OCEAN_SUBAGENT_STATE_DIR/runs.json`, `$XDG_STATE_HOME/ocean/subagents/runs.json`, or `~/.local/state/ocean/subagents/runs.json`. Inserting a run prunes finished history to the 200 most recently finished runs; terminal updates can temporarily exceed that count until the next insertion. Active runs are never pruned.
- Schema-1 state adoption is disabled: startup (including `--check`) refuses without changing the snapshot until the host producer fence and legacy-writer exit proof exist. A legacy process ignores a new lock, so do not manually upgrade the schema or treat these repairs as custody rollout approval.
- Dispatch journal: accepted runs and journal acceptance share one atomic publication. Unknown acknowledgements retain capacity across restart and are never replayed. Accepted records are compacted to the current request per retained run when publishing a follow-up; unresolved holds are never compacted. Pre-registration refusals retain at most the newest 200 records independently of run retention.
- Daemon URL: `$OCEAN_DAEMON_URL`, default `http://127.0.0.1:4780`.
- Child default cwd: `$OCEAN_SUBAGENT_DEFAULT_CWD`, otherwise `$HOME`; callers should normally pass their workspace path.
- The daemon launches plugins with a cleared environment (only `PATH` and the plugin directory as cwd), so the three variables above apply when the plugin is started by hand or by a host that sets them. A daemon-launched plugin uses the defaults, including the default daemon URL.
- Completed output is projected from the child's daemon-owned transcript and capped at 24,000 bytes.
- The daemon's request registry is in memory. A run whose request is gone (daemon restart, or a finished turn evicted after an hour) settles as `lost`; its output is whatever the child wrote in that turn, never an earlier turn's answer, and `send` continues it. A cancel the daemon refuses settles the run the same way instead of leaving it `cancelling`. A run is reported `cancelling` only when the daemon acknowledges that exact turn as cancelling; any other answer is an error that leaves the run as it was, and a failed cancel call never repeats the daemon's response body. A run settles even when its session cannot be read at that moment; a later `status` collects the output.
- A late daemon answer about an earlier turn (its completion, failure, or a cancel acknowledgement) never changes a follow-up's status, output, error, or timestamps, and a watchdog never cancels a turn other than the one it was armed for.
- `wait` returns at once for a permission prompt it has not reported yet, including one raised between two waits, and keeps its full budget for a prompt already reported.

This is at-least-once local lifecycle metadata around daemon-owned turns. The daemon remains authoritative for execution and session state.

Admission is per plugin process. State transactions use a file lock, and lost
acknowledgements retain durable unresolved capacity holds. [`CUSTODY.md`](CUSTODY.md)
proposes single-owner custody. Online schema-1 adoption remains disabled pending
host-side quiescence and legacy-writer retirement.

## Worker result contract

Pass `result_format: "structured_v1"` to `spawn` to opt in for that run and its follow-ups. Omit it or pass `"text"` to keep the existing `output` field and text behavior.

For a structured run, `status` and `wait` return the daemon lifecycle `status` alongside `result` and `raw_output`. After daemon completion, the plugin checks the final assistant reply as one JSON object with exactly the fields in one of these variants.

| Kind | Result object |
| --- | --- |
| Worker success | `{"version":1,"kind":"success","summary":"Verified result"}` |
| Worker failure | `{"version":1,"kind":"failure","message":"Could not finish the task"}` |
| Plugin validation error | `{"version":1,"kind":"validation_error","code":"invalid_schema"}` |

The worker may supply success or failure. Both require a nonblank UTF-8 string of at most 4,000 bytes. Validation error codes are `missing_output`, `invalid_json`, `unsupported_version`, `invalid_schema` and `output_too_large`. The validator rejects duplicate keys, nested values, unknown fields and Markdown fences. Worker failure and validation failure leave the daemon lifecycle status at `completed`. Lost, cancelled and daemon-failed turns may have partial raw output and have a null `result`.

The raw reply is an inline artifact in `runs.json` and the tool reply, with `text` and a `truncated` flag. The plugin preserves whitespace and retains at most 24,000 UTF-8 bytes, cutting at a character boundary. If the turn ends on a tool row, the artifact can contain earlier assistant text from that turn for diagnosis. The artifact follows the run's existing retention and is replaced on an accepted follow-up. If a terminal session read fails, a later poll can collect the reply. Worker results are data and supply no tool arguments, approvals or execution authority.

## Verify

```bash
python3 -m unittest plugins/ocean-subagents/test_ocean_subagents.py
python3 plugins/ocean-subagents/test_wire.py
python3 -m py_compile plugins/ocean-subagents/ocean-subagents.py
sh -n plugins/ocean-subagents/install.sh
```
