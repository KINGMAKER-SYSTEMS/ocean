# Pilot control contract

The pilot is the long-running loop that turns what the user says into steps on
the screen. It owns timing: listening, planning, acting, pausing for the user,
review, and speaking back. It reaches the machine only through `deskd`
([PROTOCOL.md](PROTOCOL.md)).

Models: local models are called at the OpenAI-compatible endpoints named in
Ocean's mesh configuration (`OCEAN_MESH_PEERS` or `~/.config/ocean-rs/mesh.env`),
read at start and never written. The Ocean daemon cannot yet pass images to
local models, which is why the pilot calls those endpoints itself. It calls
whatever OpenAI-compatible endpoint it is started with (`--model-url`, or a
mesh peer) and has no route through the Ocean daemon yet. It is meant for local
endpoints; pointing it at a hosted model is possible only as an explicit choice
by whoever starts it, and either way the direct call is a known deviation from
Ocean's rule that model calls go through the daemon (see [AGENTS.md](AGENTS.md)).

The endpoint is resolved in this order: `--model-url` / `--model`, then
`DESKTOP_PILOT_MODEL_URL` / `DESKTOP_PILOT_MODEL` (with optional
`DESKTOP_PILOT_VISION_MODEL_URL` / `DESKTOP_PILOT_VISION_MODEL`), then a mesh
peer named by `--model-peer` or `DESKTOP_PILOT_MODEL_PEER`. Each request
carries `reasoning_effort: "none"`, so reasoning models answer without a
thinking phase. `DESKTOP_PILOT_MODEL_EXTRA`, a JSON object, replaces that
default and is merged into every request; set to something that is not a JSON
object, it adds nothing.

Clients (the Ocean plugin, the benchmark runner, the command line, a future
Surface entry) drive the pilot through this contract.

Start it with `python3 -m pilot serve` from the plugin directory.

## Transport

Newline-delimited JSON over a Unix domain socket, default
`~/.local/state/ocean/desktop-control/pilot.sock` (mode 0600, directory 0700),
overridable with `--socket` or `DESKTOP_PILOT_SOCKET`; it is `pilot.sock` in
the state directory, which `--state-dir` or `DESKTOP_PILOT_STATE_DIR` moves.
Same request / response /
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
- When the planner asks the person a question (`ask`), the state goes to
  `idle` with detail `waiting for your answer`, and the next utterance is
  taken as the answer to that task.
- A few short utterances are handled without the planner, from any source:
  a stop word (`stop`, `halt`, `abort`, ...) sets the stop latch; a pause word
  (`pause`, `wait`, `hold on`, ...) pauses the running task until a continue
  word (`continue`, `go on`, ...); a cancel word (`cancel`, `never mind`, ...)
  ends the running task.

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

- `say {text, source?: "text"|"voice"|"agent", fresh?: bool}` →
  `{turn_id, task_id}`.
  Injects an utterance as if it had been heard. `task_id` is the task it was
  routed to, new or existing. A new task carries the previous task's goal,
  steps and outcome as context when that task ended less than 15 minutes ago;
  `fresh: true` starts it without that context. `fresh` has no effect on an
  utterance that goes to a running task. Errors: `stopped`, `review_open`
  (agent source only), `bad_request`.
- `stop {}` → `{state: "stopped", already: bool}`. Always answers at once.
- `resume {}` → `{state}`.
- `decide {decision: "allow"|"deny"}` → `{decision}`; error `no_review` when
  none is open.
- `status {}` → `{state, stopped_by?: "hotkey"|"overlay"|"esc"|"api"|"voice",
  task: {id, goal, step, state, parent} | null,
  review: {task_id, title, detail, risk, opened, timeout_ms} | null,
  last_error: {message, ts, task_id?} | null, session_id,
  models: {planner, vision}, deskd: {version, permissions}, epoch}`.
  `task.step` is the number of steps finished so far. `epoch` counts
  interruptions (utterances, stops, the user's own input); an action planned
  under an older epoch is dropped.
- `history {task_id?, limit?}` → `{task_id, entries: [...]}`. Event entries use
  the same framing as live events, each with `ts`. The other journal records
  (observations, model requests and replies, cycle timings) are included with
  a `record` field naming their kind instead of `event`. Default: the current
  or most recent task, last 200 entries; `limit` at most 1000.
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
  settle, total}, via: "ax"|"vision"|"key", preempted?}`
- `review {title, detail, risk, timeout_ms}` / `review_result {decision, via:
  "key"|"overlay"|"voice"|"api"|"timeout"|"superseded"}`
- `spoke {text}` / `caption {text, role}`
- `interrupted {by: "voice"|"text"|"agent"|"user_input"|"stop", ms,
  abandon_ms}`: `ms` is the time from the trigger to the last input event the
  pilot posted (0 if it posted none after the trigger); `abandon_ms` is the
  time from the trigger until the pilot reported the interruption.
- `task_done {ok, summary, steps, ms, first_action_ms}`
- `error {message}`

## Planning

Each cycle observes the screen, asks the planner once, and runs what it
returns.

- **Observation.** The focused window's accessibility tree as a numbered list
  of elements, with a screenshot when the mode is `vision`, when `auto` finds
  too few labelled elements, or when the pilot wants a fresh look (after the
  user's own input outside `ax` mode, or after an action that changed nothing).
  An app with no
  open window is an ordinary observation: the list is built from the app's
  menu bar and the model is told the app has no window. When the helper
  reports the file or folder a window shows (`window.document`), its path is
  given after the window title. Every such location seen during the task is
  remembered, and the last five other than the current one are listed as
  places seen earlier. Before a task's first look the pilot also asks the
  helper, once, for the front window of every other running app (title and
  location only, no elements, nothing brought forward), so a folder or file
  named in the goal has a known path even if its window never comes to the
  front. The survey stops after `seed_places_ms` (default 300; 0 turns it off)
  or `seed_places_max` (default 6) locations and writes one `places_seeded`
  row to the journal.
- **Reply format.** The model replies with one line of short commands joined
  by ` ; ` (`press 14`, `type 3 "Thursday" ; key return`, `open "TextEdit"`,
  `done "summary"`, `ask "question"`, ...), optionally after one line of prose
  that is shown as a caption. A command may end in ` !medium` or ` !high`, the
  planner's own risk label. A JSON object with `say` and `actions`, a single
  action object, and UI-TARS style strings are still accepted. Actions start
  as soon as their command line (or, in JSON, their object) has streamed in.
- **Batching.** At most `max_batch` (default 5) actions of one reply run
  before the next look; a reply with more than 5 commands is rejected whole. A medium or high action never runs as the second or
  later action of a batch: the batch ends and the planner must propose it again
  after a fresh look.
- **No progress.** The same action twice in a row with no change on screen
  makes the pilot ask the person what to do. An action chosen 3 times among
  the last 6 gets a note telling the planner to try something else; at 5 the
  pilot stops and asks the person. Three rejected or unusable commands in a
  row also end in a question. A task ends as failed after `max_steps`
  (default 40) input actions, or after 3 failed observations or model calls in
  a row.

## Journal

One JSONL file per task under
`~/.local/state/ocean/desktop-control/tasks/<task_id>.jsonl`, owner-only. Each
line is one of the events above plus what was sent to and returned from the
models (prompts without image bytes; images are referenced by hash). The journal
is the evidence for every benchmark number and the source for continuity: a
follow-up loads the last task's goal, steps and outcome. Screen images are not
kept unless `--keep-frames` is set; with it, one JPEG per step is written under
`frames/<task id>/` in the state directory (a `frame` journal row names the
file), including steps where no image was sent to a model. Text typed into a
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
