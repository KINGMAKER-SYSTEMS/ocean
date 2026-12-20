# Pilot control contract

The pilot is the long-running loop that turns what the user says into steps on
the screen. It owns timing: listening, planning, acting, pausing for the user,
review, and speaking back. It reaches the machine only through `deskd`
([PROTOCOL.md](PROTOCOL.md)).

Models: local models are called at the OpenAI-compatible endpoints named in
Ocean's mesh configuration (`OCEAN_MESH_PEERS` or `~/.config/ocean-rs/mesh.env`),
read at start and never written. The Ocean daemon cannot yet pass images to
local models, which is why the pilot calls those endpoints itself. A hosted
model is used only when explicitly selected, and then only through the Ocean
daemon.

Clients (the Ocean plugin, the benchmark runner, the command line, a future
Surface entry) drive the pilot through this contract.

Start it with `python3 -m pilot serve` from the plugin directory.

## Transport

Newline-delimited JSON over a Unix domain socket, default
`~/.local/state/ocean/desktop-control/pilot.sock` (mode 0600, directory 0700),
overridable with `--socket` or `DESKTOP_PILOT_SOCKET`. Same request / response /
event framing as `deskd`. Every connected client receives every event. Times are
unix seconds as floats unless a field name ends in `ms`.

## States

`idle → thinking → acting → (review) → acting … → idle`

- `idle`: no task. `listening` is `idle` with the microphone open; it is a
  resting state and not busy. A person mid-sentence shows up as
  `heard {final: false}` events, not as a state.
- `paused`: the user touched the mouse or keyboard. The pilot posts nothing,
  waits for `resume_after_idle_ms` of quiet (default 1500), looks at the screen
  again and replans from what it sees. It never replays a stale action.
- `stopped`: the stop latch is set. Only `resume` clears it. No utterance from
  any source clears it: a `say` while stopped is refused with error `stopped`.
- `review`: a consequential action is waiting for the person at the screen.
- A new utterance while `thinking` or `acting` is an interruption: speech output
  is cut at once, the step in flight is abandoned before its next input event,
  and the utterance is merged into the task (a correction) or replaces it (a
  new task), as the planner decides.
- A new utterance while `review` is open first denies the pending action, then
  is handled as an interruption. The one exception is a spoken yes or no from
  the microphone (`source: "voice"`), which answers the card. Typed text
  (`source: "text"`) is never taken as an answer. An agent's utterance
  (`source: "agent"`) while a review is open is refused with error
  `review_open` and changes nothing: an agent may not cancel what the person is
  looking at.

## Who may do what

The plugin gives Ocean agents `say`, `stop` and the read methods. It has no
tool for `resume`, `decide`, `shutdown` or configuration, and must send
`source: "agent"`. Approving a review and clearing a stop belong to the person:
the overlay, the hotkeys, their voice, or the command line. The benchmark
runner may call `decide` on scratch data; every decision records how it was
made (`via`), so a run cannot pass off an automatic approval as a human one.

This guards against a model approving its own actions through its tools. It is
not a boundary against other programs running as the same user.

## Methods

- `say {text, source?: "text"|"voice"|"agent"}` → `{turn_id, task_id}`.
  Injects an utterance as if it had been heard. `task_id` is the task it was
  routed to, new or existing. Errors: `stopped`, `review_open` (agent source
  only), `bad_request`.
- `stop {}` → `{state: "stopped", already: bool}`. Always answers at once.
- `resume {}` → `{state}`.
- `decide {decision: "allow"|"deny"}` → `{decision}`; error `no_review` when
  none is open.
- `status {}` → `{state, stopped_by?: "hotkey"|"overlay"|"esc"|"api"|"voice",
  task: {id, goal, step, state} | null,
  review: {task_id, title, detail, risk, opened, timeout_ms} | null,
  last_error: {message, ts, task_id?} | null, session_id,
  models: {planner, vision}, deskd: {version, permissions}}`. `task.step` is the
  number of steps finished so far.
- `history {task_id?, limit?}` → `{task_id, entries: [...]}`. Entries use the
  same framing as live events, each with `ts`. Default: the current or most
  recent task, last 200 entries; `limit` at most 1000.
- `tasks {limit?}` → `{tasks: [{id, parent?, goal, state: "running"|"done"|
  "failed"|"stopped"|"interrupted", ok, steps, started, ended, ms,
  session_id}]}`, newest first; default 20, at most 200.
- `continue {task_id, text, source?}` → `{turn_id, task_id, parent}`. Starts a
  new task that carries the parent's goal, steps and outcome as context.
  Errors: `busy` while another task is running, `stopped`, `review_open`,
  `not_found`.
- `shutdown {}`.

## Events

Every event has `ts`. Every event that belongs to a task has `task_id`.

- `state {state, detail?}`
- `heard {text, source, final}`
- `plan {steps: [{text, state}]}`
- `step {n, action, target?, risk, ok, error?, ms: {observe, plan, ground, act,
  settle, total}, via: "ax"|"vision"|"key"}`
- `review {title, detail, risk, timeout_ms}` / `review_result {decision, via:
  "key"|"overlay"|"voice"|"api"|"timeout"|"superseded"}`
- `spoke {text}` / `caption {text, role}`
- `interrupted {by: "voice"|"text"|"agent"|"user_input"|"stop", ms}`: `ms` is
  the time from the trigger to the last input event the pilot posted.
- `task_done {ok, summary, steps, ms, first_action_ms}`
- `error {message}`

## Journal

One JSONL file per task under
`~/.local/state/ocean/desktop-control/tasks/<task_id>.jsonl`, owner-only. Each
line is one of the events above plus what was sent to and returned from the
models (prompts without image bytes; images are referenced by hash). The journal
is the evidence for every benchmark number and the source for continuity: a
follow-up loads the last task's goal, steps and outcome. Screen images are not
kept after the task ends unless `--keep-frames` is set. Text typed into a
secure field is never attempted, so never recorded; other typed text is
truncated to 200 characters.

## Risk tiers

Every action is classified before it runs.

| Tier | Examples | Behaviour |
|---|---|---|
| `low` | move, scroll, open an app, click a tab, type into a search field | runs |
| `medium` | move to the trash, overwrite a file, close a window with unsaved work, change a setting | review card, proceeds after the countdown unless denied |
| `high` | send or post a message, delete permanently, pay or buy, grant a permission, run a shell command, enter credentials | review card, needs an explicit yes; timeout means no |

Classification uses the target element (role, title, app), the keys involved,
and the planner's own label; the highest of the three wins. The pilot never
types into a secure field and never answers a system permission prompt.
