# ocean-desktop-control — Ocean Tool Plugin

## Purpose

Let an Ocean agent hand a goal to the local desktop assistant on macOS and follow its progress, through permission-gated plugin tools that talk to the pilot's control socket.

## Ownership

- `ocean-desktop-control.py` owns plugin JSON-RPC, argument validation, the pilot socket client, event folding into task snapshots, the start hint and output bounding.
- `plugin.toml` owns the model-visible tool contract.
- `install.sh` owns the self-contained install: manifest, entry script, the `pilot/` package (no tests, no caches) and, once built, `native/.build/release/deskd` as `bin/deskd`.
- `test_ocean_desktop_control.py` owns the fake pilot used by the tests; `test_wire.py` owns the real stdio smoke test.
- `PILOT.md` (pilot control socket) and `PROTOCOL.md` (`deskd` wire) are contracts owned by the lead. This plugin reads them and never edits them.
- `native/`, `pilot/` and `bench/` are owned by their own sections below.

## Local Contracts

- Client only: one short-lived Unix socket connection per tool call (connect timeout 1 s) to `$DESKTOP_PILOT_SOCKET`, else `~/.local/state/ocean/desktop-control/pilot.sock`. The plugin never touches the screen, never calls a model provider, and keeps no durable state.
- Three groups of tool names, because Ocean's permission gate is per tool name and a plugin cannot mark a tool read-only. Read-only: `desktop_status`, `desktop_tasks`, `desktop_history`, `desktop_wait`. Acting: `desktop_task`, `desktop_redirect`. Stop: `desktop_stop`, so a user can allow stop without allowing action.
- No tool approves a review (`decide`), clears the stop latch (`resume`), shuts the pilot down, or changes its configuration. Approval and resume belong to the human at the screen. The daemon may auto-approve every tool, so this plugin must never become a way around the assistant's own safety. Tests assert none of those methods is ever sent.
- Every `say` and `continue` carries `source: "agent"`. PILOT.md: agent text is never an answer to a review and is refused while stopped.
- `deskd` enforces user-input priority, the stop latch and secure-input refusal itself; consequential actions (medium and high risk) go to an on-screen review card. The plugin only reports a waiting review and tells the agent to send the user to the screen.
- `desktop_task` refuses in `stopped` and in busy states (`thinking`, `acting`, `paused`, `review`); `idle` and `listening` are resting states. `desktop_redirect` refuses in `stopped`, when no task runs, and while a review is open: the pilot would deny the pending action and then redirect, and cancelling what the person is looking at is not an agent's call. The pilot's own `stopped` and `no_review` errors are reported as plain messages.
- `say` returns the `task_id`; `continue {task_id, text}` is one call that starts a new task and returns `{turn_id, task_id, parent}`. Events are filtered by `task_id`. Inferring the task id from the first event, then from `status`, is kept only as a fallback for an older pilot.
- Status reads `review`, `last_error` and `stopped_by` from `status`; history and tasks use the `{task_id, entries}` and `{tasks}` shapes. Older loose shapes (bare lists, no review in status) are still accepted.
- Every call returns within `wait_s + 2 s` (`wait_s` at most 25, default 20), well inside the 30 s plugin timeout. `desktop_stop` is bounded to 2 s, never waits for a task, and reports `already`. `invoke_tool` runs on its own thread so a stop is never queued behind a long wait; stdout writes are serialized.
- Results are text followed by one compact JSON line, bounded to `MAX_RESULT_CHARS` (6000). Journal entries other than step, review, review_result, interrupted, error and task_done (model inputs and outputs) are never returned.
- Pilot not running (missing socket, stale socket, refused, timeout, hang-up) yields a clear message with the start command for the directory the script runs from (`cd <dir> && python3 -m pilot serve`, with `DESKD_BIN=<dir>/bin/deskd` in an install that has the helper), never a stack trace. Partial lines, garbage lines, unknown events and pilot restarts are tolerated.
- Goals and corrections are at most 2000 characters; arguments are validated against the declared schemas with unknown keys rejected (`-32602`); unknown tools and methods return `-32601`.
- `install.sh` never restarts the daemon, never starts the pilot, and refuses to overwrite a different plugin in its target directory.

## Work Guidance

- Python standard library only; must run on `/usr/bin/python3` 3.9 (no `tomllib`, no `match`).
- Stdout is exclusively JSON-RPC; diagnostics go to stderr.
- Keep names, descriptions and schemas identical between `plugin.toml` and `TOOLS` (the manifest test enforces it), with the group headings in `plugin.toml`.
- The fake pilot mirrors PILOT.md; its `legacy` mode keeps the older shapes covered. Change it alongside PILOT.md.
- Tests and manual checks never use the real pilot socket, the Ocean daemon (127.0.0.1:4780) or the real plugins directory. The install test runs a copy of `install.sh` against a stand-in checkout and a temporary `OCEAN_PLUGINS_DIR`.

## Verification

- `cd plugins/ocean-desktop-control && /usr/bin/python3 -m unittest -v` (runs the unit tests and, through discovery, `test_wire.py`)
- `python3 plugins/ocean-desktop-control/test_wire.py`
- `python3 -m py_compile plugins/ocean-desktop-control/ocean-desktop-control.py`
- `sh -n plugins/ocean-desktop-control/install.sh`

Verified: the plugin against a fake pilot that follows the amended PILOT.md (and its older shapes), the stdio wire through a real subprocess, manifest parity with the live tool list (parsed with `tomllib` when available and a subset parser on 3.9), and `install.sh` with and without a built helper into a temporary `OCEAN_PLUGINS_DIR`.

Not verified: a real pilot, a real `deskd`, loading by a running Ocean daemon, the `swift build -c release` command (no `native/README.md` yet), and whether a copied `bin/deskd` keeps its macOS permission grants.

## Native helper

Owned by native/README.md

## Pilot

Owned by pilot/README.md

## Benchmark

Owned by bench/README.md

## Child devlog Index

No child devlogs.
