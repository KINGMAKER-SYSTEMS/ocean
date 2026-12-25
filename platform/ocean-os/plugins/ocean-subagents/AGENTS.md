# ocean-subagents — Ocean Tool Plugin

## Purpose

Provide working, permission-gated subagent tools inside ordinary Ocean turns by dispatching bounded child turns through the existing daemon agent APIs.

## Ownership

- `ocean-subagents.py` owns plugin JSON-RPC, durable run metadata, lifecycle refresh, output projection, follow-up turns, token-bound child permission decisions, cancellation, and elapsed-time watchdogs.
- `plugin.toml` owns the model-visible tool contract.
- `agent/ocean-subagent-worker/` owns the fixed child profile that excludes the subagent plugin and prevents recursive delegation.
- `install.sh` installs only this plugin and fixed worker agent under the Ocean config root.
- `CUSTODY.md` owns the proposed (not authorized) manifest for single-owner state custody, unresolved-dispatch holds, storage budgets, migration and rollback. Its acceptance does not authorize source work on its own; the host quiescence prerequisite it names must be proven first.

## Local Contracts

- Use `POST /v1/agent/turns`; never call a provider directly.
- Spawn returns immediately with durable run, turn, and session identifiers.
- Child execution remains an ordinary Ocean session with normal tool permissions; every child turn carries a private decision token, and the plugin accepts permission decisions only for the exact run/request/session/tool tuple.
- `decide` is software's answer, so it never sends `by_person`. The daemon refuses its allow of a call that needs a person (409 `needs_person`); a deny works.
- Enforce fixed worker-profile binding, maximum four active runs, bounded output, and an elapsed-time watchdog.
- `spawn` and `send` share one admission lock held from the capacity check through publishing the accepted turn, so concurrent admissions cannot both take the last slot or start two follow-ups for one run. Queued, running, waiting-for-permission and cancelling runs hold slots; a failed observation keeps its slot. A refused admission starts no turn and leaves a finished target unchanged, and an unknown or refused turn reply is never replayed or published. Lifecycle reads never take the admission lock. Admission is per plugin instance: it is not a cross-process or restart-safe limit (see `CUSTODY.md`).
- The recursion guard fails closed: before every child turn (`spawn` and `send`), confirm the worker profile resolves in the daemon with an allowlist (`config.tools` plus `tools/`) that names at least one always-present built-in tool and no subagent tool, and binds no subprocess capability. The daemon refuses a turn whose named agent does not resolve, but keeps every tool for an agent without an allowlist, and adds subprocess-capability tools after narrowing.
- Persist metadata atomically under `~/.local/state/ocean/subagents` by default. Refreshing an unchanged run writes nothing; inserting a run prunes finished history to the newest 200. Terminal updates do not prune, so newly finished runs can temporarily exceed 200 until the next insertion; active runs are never pruned.
- Do not claim exactly-once execution; daemon request/session truth wins during refresh.
- No path may leave a run active once the daemon cannot finish it. The request registry is volatile, so an active run whose request is absent settles as `lost` from session truth after a short grace, and a cancel answered `ok:false` settles from daemon truth. A run settles even when its session cannot be read; a settled run with no output re-reads the session on later refreshes. A request list that is not a list is an error, never "no requests". The watchdog retries a failed attempt because plugins start before the daemon's listener binds, survives a malformed response, and is re-armed by `refresh` if it gave up; a run already `cancelling` is not cancelled again. A failed watchdog attempt records its error only when the run has none, so the reason a run was being cancelled survives a daemon restart.
- A run becomes `cancelling` only on the daemon's exact acknowledgement: `ok` exactly `true`, the same `request_id`, and `state: cancelling`. `ok:false` is a refusal and settles from daemon truth; any other answer is an error that writes nothing, from both `cancel` and the watchdog. Cancellation errors, including failed registry reads during refusal reconciliation, never carry a daemon response body into tool replies or watchdog state.
- Every lifecycle write that follows daemon I/O names the request it observed (`JsonStore.update(run_id, expect_request=...)`); the check and the write happen under the store lock, so a refresh, cancel acknowledgement, or watchdog result for a turn a follow-up has replaced writes nothing. Neither does one that would take a turn back from an end or from `cancelling`: two threads may read the daemon at once, and the slower one is out of date. A watchdog only ever cancels the request it was armed for. Daemon I/O stays outside the store lock.
- Output is scoped to the latest turn. A `user` transcript row with neither text nor images is a runtime note inside that turn, not the start of one. Text remains the default for new and existing runs. An opt-in `structured_v1` run validates its final assistant reply against the closed worker-result v1 schema after daemon completion. It stores the bounded raw reply and validation outcome in the same request-fenced update; accepted follow-ups inherit the format and clear the previous reply and result. Result fields are data only and confer no permissions.
- `--migrate-legacy-state` is a separate offline command. The daemon and its supervisor must stay stopped, other plugin processes must exit, and migration must hold `runs.json.lock` through backup and replacement.
- `--check` reads state only; it must never start watchdogs or call the daemon.

## Work Guidance

- This plugin is one of the exceptions that [`docs/SESSION_MESSAGES.md`](../../docs/SESSION_MESSAGES.md) lists. It goes when Ocean ships helpers.
- Keep the implementation Python-standard-library only.
- Request fencing and the admission lock work inside one process only. Two plugin processes on one state root can still erase each other's runs; do not claim shared custody until `CUSTODY.md` is accepted and implemented. Keep `CUSTODY.md` describing the plugin as it is when these contracts change.
- Stdout is exclusively JSON-RPC; diagnostics go to stderr.
- Every tool says `writes_files = false`: a child writes under its own chat, and a parent that waits must not count as the author of what changes meanwhile (see `docs/OPERATIONS.md`, "Undo record").
- Keep names, descriptions, schemas, and `writes_files` identical between `plugin.toml` and live `list_tools`.
- The test daemon mirrors the real control contract (volatile registry, HTTP 200 `ok:false` cancel refusals, `cancelling` before `cancelled`, 404 for an unknown session). Change it only alongside the daemon.

## Verification

- `python3 -m unittest plugins/ocean-subagents/test_ocean_subagents.py`
- `python3 -B -m unittest plugins/ocean-subagents/test_ocean_subagents.py -k structured -k manifest` exercises WK01 without binding a listener.
- `python3 plugins/ocean-subagents/test_wire.py`
- `python3 -m py_compile plugins/ocean-subagents/ocean-subagents.py`
- `sh -n plugins/ocean-subagents/install.sh`

## Review repair — WK03 attempt 3

- Accepted spawn replies include the plugin-local run id, and the watchdog is armed after run publication and dispatch settlement without requiring a lifecycle read.
- Online schema-1 adoption is disabled pending a host producer fence and proven legacy-writer exit; loading legacy state refuses without modifying it. A cooperating lock alone cannot fence older writers.
- Regression checks cover returned identifiers and automatic timeout cancellation; current-schema watchdog fixtures include the required dispatch journal.

## Review repair — WK03 attempt 4

- Schema-1 startup and `--check` fail closed before daemon I/O. Host quiescence for online adoption remains unbuilt.
- Accepted spawn and send publish their run and accepted dispatch in one atomic snapshot, so restart cannot retain an extra prepared hold after publication. Unknown acknowledgements remain held and are never replayed.
- Refusal settlement independently retains only the newest 200 refused records, even with zero runs; unresolved records are never pruned by this budget.
- Regression coverage includes legacy refusal without state mutation, post-publication process-death injection for spawn and send, capacity release after restart/completion, and refusal-only retention.

## Review repair — WK03 attempt 5

- Publishing a follow-up compacts accepted journal records to the current request per retained run, independently of finished-run pruning. Prepared, attempting and unresolved holds are never compacted.
- Regression coverage exercises ten follow-ups on one run, verifies the accepted-record bound after each publication and restart, and preserves every unresolved phase unchanged.

## Conflict reconciliation — WK03 attempt 6

- Durable dispatch preserves main's structured-result contract: spawn validates and persists the format, follow-ups inherit it and atomically clear prior parsed/raw results, and payload digests include the format.
- Structured-result regression coverage checks accepted journal compaction and persisted result reset across restart.

## Child devlog Index

No child devlogs.
