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
`~/.local/state/ocean/desktop-control/pilot.sock` (mode 0600),
overridable with `--socket` or `DESKTOP_PILOT_SOCKET`; it is `pilot.sock` in
the state directory, which `--state-dir` or `DESKTOP_PILOT_STATE_DIR` moves.
If the socket's directory does not exist the pilot creates it with mode 0700;
an existing directory's mode is left as it is. Something already at the
socket path is removed only if it is a socket owned by the same user that no
one answers on; anything else (a regular file, a link, another user's socket)
makes the pilot refuse to start. A request line longer than 1 MiB closes that
connection. Same request / response /
event framing as `deskd`. Every connected client receives every event. Times are
unix seconds as floats unless a field name ends in `ms`.

## States

`idle → thinking → acting → (review) → acting … → idle`

- `idle`: no task. `listening` is `idle` with the microphone open; it is a
  resting state and not busy. A person mid-sentence shows up as
  `heard {final: false}` events, not as a state.
- `paused`: the user touched the mouse or keyboard. The pilot posts nothing,
  waits for `resume_after_idle_ms` of quiet (default 1500), looks at the screen
  again and replans from what it sees. It never replays a stale action. When
  the only thing that happened was the pointer drifting with no button down
  (helper event kind `move`), the wait is `resume_after_move_ms` (default
  600, never less than the helper's own guard), the detail reads "paused
  while the pointer moves; carries on when it rests", and the task carries
  on from the look it already had: no screenshot is forced and no note is
  added, since nothing was clicked or typed.
- `stopped`: the stop latch is set. Only `resume` clears it. No utterance from
  any source clears it: a `say` while stopped is refused with error `stopped`.
- `review`: a consequential action is waiting for the person at the screen.
- A new utterance while `thinking` or `acting` is an interruption: speech output
  is cut at once, the step in flight is abandoned before its next input event,
  and the utterance is merged into the task (a correction) or replaces it (a
  new task), as the planner decides.
- A new utterance while `review` is open first denies the pending action, then
  is handled as an interruption. The one exception is a spoken yes or no from
  the microphone (`source: "voice"`): a spoken no denies any card, a spoken
  yes allows a `medium` card only. A spoken yes on a `high` card does not
  allow it; the card stays open and a caption says it must be confirmed on
  the screen. Typed text (`source: "text"`) is never taken as an answer. An
  agent's utterance (`source: "agent"`) while a review is open is refused with
  error `review_open` and changes nothing: an agent may not cancel what the
  person is looking at.
- When the planner asks the person a question (`ask`), the state goes to
  `idle` with detail `waiting for your answer`, and the next utterance from
  the person (`text` or `voice`) is taken as the answer to that task. An
  agent's utterance while the task waits for the person's answer is refused
  with error `waiting_for_person` and changes nothing (no caption, no `heard`
  event, no turn).
- A few short utterances are handled without the planner: a stop word
  (`stop`, `halt`, `abort`, ...) from any source sets the stop latch; a pause
  word (`pause`, `wait`, `hold on`, ...) from any source pauses the running
  task; a continue word (`continue`, `go on`, ...) from the person ends that
  pause; a cancel word (`cancel`, `never mind`, ...) ends the running task.
  While the task is paused, every agent utterance except a stop word is
  refused with error `paused` and changes nothing: only the person lifts a
  pause.
- An agent's correction to a running task reaches the planner marked as coming
  from an Ocean agent, not the person.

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
  `fresh: true` starts a new conversation: no context is carried, and a task
  that is still open (running, or waiting on a question) ends first with
  "Replaced by a follow-up." instead of taking the text as its answer or
  correction. Errors: `stopped`, `review_open`,
  `paused` and `waiting_for_person` (these three for agent source only),
  `bad_request`.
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
- `verdict {task_id, ok}` → `{notes, learnt, verified, by, why_not}`. A
  checked outcome for a finished task, from whoever verified it (the
  benchmark's checkers, or the person). The notebook learns from the task
  as a verified run and counts the notes it recalled as having helped or
  not. Errors: `bad_request`, `not_found`, `busy` while that task runs.
- `shutdown {}`.

## Events

Every event has `ts`. Every event that belongs to a task has `task_id`.

- `state {state, detail?}`
- `heard {text, source, final}`
- `plan {steps: [{text, state}]}`
- `step {n, action, target?, risk, ok, error?, ms: {observe, plan, ground, act,
  settle, total}, via: "ax"|"vision"|"key", preempted?}`. `error` is
  `stale: ... during review` for an approved action that was not run because
  the screen changed while the card was open, and `system_prompt` when the
  helper refused input because a macOS prompt is on screen.
- `review {title, detail, risk, timeout_ms}` / `review_result {decision, via:
  "key"|"overlay"|"voice"|"api"|"timeout"|"superseded"|"card_unavailable"|
  "user_active"}`. `card_unavailable`: the card could not be shown or never
  answered (always a deny). `user_active`: a medium card ran out while the
  person was using the machine (always a deny).
- `spoke {text}` / `caption {text, role}`
- `interrupted {by: "voice"|"text"|"agent"|"user_input"|"stop", ms,
  abandon_ms}`: `ms` is the time from the trigger to the last input event the
  pilot posted (0 if it posted none after the trigger); `abandon_ms` is the
  time from the trigger until the pilot reported the interruption.
- `task_done {ok, summary, steps, ms, first_action_ms, declined}`: `declined` lists the actions a review said no to (or got no answer for) in this task; when the task still finished, the summary names them too
- `error {message}`

## Planning

Each cycle observes the screen, asks the planner once, and runs what it
returns.

- **Reply leniency.** `press` followed by a shortcut written with `+`
  (`press cmd+shift+g`) is read as the `key` command and rated as one.
  `press` followed by words, a bare key name included ("Press Return to
  save" is a sentence), is not a command. A point may be written `467 520`,
  `467,520` or `(467, 520)`.
- **A click with a key held.** `click N cmd` (also `cmd+click N`, and
  `key cmd+click N` as planners write it) is a click with that modifier
  (`cmd`, `shift`, `alt`, `ctrl`, joined with `+`). It is always a real
  click at the element's centre, never an accessibility press, because the
  key changes what the click means (add to a selection, extend it). It is
  rated as a click on that element.
- **Keys by name.** `plus`, `minus`, `comma`, `period`, `slash`, `greater`,
  `less` and their like name the key; a character that needs shift (`+`,
  `>`, `<`, `?`) becomes shift with the key it is on (`cmd+plus` is
  `cmd+shift+=`).
- **A reply that is good up to a point.** When the first command on a line
  parses and a later one does not, the commands before it run and the
  planner is told which one could not be run and why. A line whose first
  command does not parse is still prose. When no line runs, the note names
  the first line that began with a command word and why it failed.
- **Text by naming it (`select`).** `select "Launch notes"` (or `select N
  "text"`) selects that exact text in the field with the keyboard, or in
  the one text area there is. The helper finds it over the field's whole
  value and selects it, or selects nothing and says why: not there, or
  there several times ("give more of the words around it"). Selecting is
  rated low; what is then done with the selection is rated when it is
  sent. Checked live in TextEdit: 17 ms, selection read back. A JSON
  action `{"do": "select", "target": N}` without text is still the click
  some planners mean by it.
- **An element by its name.** `press "Save"`, `click "notes.txt" cmd`,
  `dclick row "Reports"`, `type "Subject" "Hello"`: the planner may give an
  element by name (with an optional role word) instead of by number. The
  name is looked up in the latest look when the command runs: for the first
  command of a reply that is what the planner saw; for a later one it is a
  fresh look, with up to `name_wait_ms` (900) for a sheet or dialog to
  finish appearing. An exact name beats an unnamed element showing exactly
  that text, then a name that starts with it, then one that contains it;
  the role asked for, enabled elements and pressable ones are preferred,
  and a control and its own caption count as one. No match, or more than
  one, runs nothing and says so (with the numbers to choose from). The
  resolved command is validated, rated and reviewed like any other, so a
  named Send still stops for review. Why: numbers shift whenever the list
  changes, and the planner then presses the wrong control; found live in
  Calculator, where digits went to the wrong keys three times running.
- **By sight.** When a click names something that is not in the element
  list and a screen-pointing model is configured (`--sight-url`,
  `--sight-model`, `--sight-family qwen|holo2|guiowl|tars`), the pilot
  takes a screenshot, asks that model to point at the thing, and clicks
  there (`pilot/grounders.py` holds each family's prompt and parser). It
  is a click at a point like any other: looked up with `ax_at`, rated and
  reviewed. The planner is told it was found by sight. Off unless
  configured, and never used for a name the list does have. Measured cost
  on this Mac: about 7 s on a screen the model has not seen.
- **Asking the app what it can do.** `find "export as pdf"` lists the
  frontmost app's own menu commands that match by meaning, with their
  shortcuts, and touches nothing (`discover.py`: an index of the app's live
  menu tree, kept under `<state>/discover`). The rest of the reply waits
  for the answer. `menu` still resolves against a fresh listing, so the
  index never decides what gets pressed; a `menu` name that is not there
  now gets the closest commands by meaning. See `pilot/DISCOVER.md`.
- **What changed.** Every look after the first carries "What changed since
  your last reply": named elements that appeared or went away, fields that
  hold something new, a different window or app. It is how the planner
  judges that a step worked without clicking around to check.
- **What this Mac taught.** `notebook.py` writes down, per app, the path a
  finished task took and what went wrong on the way, and recalls the few
  notes that fit the next goal, once per app per task, as hints. A recipe
  is only learnt from a verified outcome: a save the pilot saw on disk, or
  a verdict passed in with the `verdict` method (the benchmark's checkers,
  or the person). Typed text and names from the goal are replaced by
  placeholders, and a task that touched a secret teaches nothing.
  `--no-notebook` turns both recall and learning off. See
  `pilot/NOTEBOOK.md`.
- **Long replies.** A reply may join up to 12 commands; a longer one runs
  its first 12 and the planner is told where it was cut.
- **A panel that has the keyboard.** The system search panel (cmd+space)
  takes the keyboard but the app behind it stays frontmost, so a look used
  to show only that app and the planner typed blind. A look now shows the
  panel (the helper reports the frontmost app as `behind`) and the list
  says it is a panel over that app. Searching is the general answer to "I
  do not know where it is": the planner is told to search, not to hunt,
  and no app is special-cased.
- **A name being edited in place.** After New Folder with Selection, or
  Return on a selected item, Finder puts the keyboard in a name field that
  is not part of the row; the list used to show no focused element, the
  planner typed at the row, the pilot pressed the row (which ends the edit)
  and the text went nowhere. The helper now reports that field
  (`keyboard_field`), the list marks it "has the keyboard", and `type N`
  at the row or at the field goes in at the keyboard over what the field
  holds. `type N` at a row with no name being edited types nothing and says
  how to rename. Checked live on a scratch folder.
- **A report in place of `done`.** A planner that finishes sometimes writes
  "# Goal Achieved" and a summary and never sends the command; on a slow
  host the pilot then sat a minute reading it. A short line that says only
  that the goal is met, followed by more prose, is now the `done` command
  (the next sentence is its summary), and a reply of four finished lines
  with no command is cut off there (`prose_lines_max`; not for the vision
  model's own format or a reasoning call).
- **A plain save raises no card.** A planner's `!medium` on `key cmd+s` is
  ignored: it read "overwrites" into saving the document it was asked to
  edit. `!high` is kept, and so is a medium mark on anything else.
- **The same unreadable reply twice.** At temperature 0 a planner that is
  told its reply cannot run sends it again. The second time the note says
  so in different words and the next call may reason, so the prompt it
  answers is not the one that produced the bad reply.
- **Typing lands in the field it was meant for, or nowhere.** `type N
  "text"` asks the helper to focus element N and reads the answer. When the
  app accepted the request and left the keyboard where it was (toolbar
  fields do), the pilot clicks into the field, asks again, and only then
  selects its contents and types; if the field still does not hold the
  keyboard nothing is typed and the batch stops (`focus_failed`). A `key`
  or bare `type` that follows a `type N` in the same reply is not sent when
  the fresh look shows the keyboard in a different text field. Before this
  a reply typed a font size into a toolbar box that had not taken the
  keyboard, and its Return replaced the selected title of the document.
- **Typing waits for the field a command opens.** A bare `type` that
  follows a `menu`, `key`, `press` or click in the same reply waits up to
  `type_focus_wait_ms` (default 3000) for a text field to take the
  keyboard, looking again every 120 ms; Finder gives a new folder's name
  field the keyboard a second or two after the menu command. If none does,
  nothing is typed and the batch stops with a note. A `type` that opens a
  reply is sent as before: the planner chose it on a look.
- **Its own words come back.** The planner's one sentence from each of its
  last four replies is shown as "What you said after earlier looks", so a
  fact read in one window (a version number) is still there after the
  window changes. They are the planner's words, never instructions, and
  the risk gate does not read them.
- **What is selected.** The focused text field's selected text is shown on
  its element line as `[selected text: "..."]` and counts as a screen
  change, so a planner can see that its own selection took.
- **The same moves in a ring.** One action chosen again and again is
  caught where it is chosen (`task.same`, `task.keys`). A block of two to
  six different actions repeated back to back, each time chosen on the same
  screen, gets a note at three rounds and the question "I keep repeating
  the same steps without getting further. What should I do?" at five. The
  same moves on a screen that changes each time ("toggle it ten times") and
  blocks of only scrolling or arrow keys do not count.
- **Menu commands by name (`menu`).** `menu "File > Compress"` names a
  menu-bar command; the item alone (`menu "Compress"`) or its menu without
  the submenu also works when exactly one item has that name. Every menu
  action, however it was written, is resolved in `_act` against the
  helper's `menus` listing (`menus.resolve`): exact title, then ignoring
  case and a trailing ellipsis, then a title that starts with the words
  (Finder shows `Compress “Logs”`); option-key alternates the helper marks
  are not separate items. The action then carries the real path, the gate
  rates the real title, and `menu_press` is sent with `exact: true`, so the
  item that runs is the item that was rated. No match, several matches, a
  greyed-out item, or a listing cut short each stop the batch with a note
  (what the menu holds; "select what it should act on first"). The app's
  menu names are shown to the planner as `Menus: ...`, read once per app
  with `titles_only`. `menu_commands` (default true) turns the names off.
- **Plain commands.** A new request that is, in whole, one plain command is
  answered without the planner (`pilot/instant.py`): open or switch to an app
  by its name, `scroll <direction>`, `press <key>`, undo, redo, copy, paste,
  cut, select all, click the one enabled control on screen with exactly that
  name, and, in a browser or Finder only, back, forward, new tab, close tab,
  new window and (browser only) reload. The pilot writes the same command
  line the planner would have, followed by `done`, and that line is parsed,
  validated, rated and run like any reply, so the risk tiers below apply
  unchanged. Anything else, including "open" of something that is not an
  app name, a name two controls share, or a key name that is also a button
  on screen, goes to the planner. The journal records an `instant` entry
  with the rule and the line and no `model_reply`. If the person takes the
  mouse or keyboard while a plain command runs, the task ends there
  ("interrupted") and is not handed to the planner to try again.
  `--no-instant` turns it off.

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
- **Folders by name (`goto`).** `goto "Reports"` names a folder; the pilot
  finds it and writes the keys, so the planner never types a path or hunts
  through a sidebar (`pilot/places.py`). The name is resolved in this order:
  an absolute or `~` path that exists; a window location seen during this
  task (by folder name or window title); a folder listed on screen; the
  folders changed most recently under the home folder (a folder made a
  moment ago is found in a few milliseconds); an in-memory map of the home
  folder's folder names; a level-by-level walk of the home folder bounded by
  `place_search_ms` (default 600). Spotlight is not used, so it works with
  indexing off. In a Save or Open panel, or in Finder, the pilot then runs
  go-to-folder (`key cmd+shift+g`, select what the field holds, type the
  real path, `key return`) with short waits; anywhere else it opens the
  folder. When the same reply pressed cmd+s or cmd+o just before and no
  panel can be seen, the pilot does not wander off to Finder: if the screen
  can be read it stops and tells the planner no panel is open (the document
  may already have a name); if the screen cannot be read at that moment it
  sends the go-to-folder keys anyway (`where: "panel_unseen"` in the
  journal). Those steps are validated, rated and run like any other, count as
  one command toward the batch limit, and appear in the history as one line
  (`goto "Reports" = /path`, with "newest of N with that name" when there
  were several). A name that matches nothing is never typed: the planner is
  told once, and a second miss in a row asks the person where the folder is.
  The journal records a `goto` row (name, path, source, milliseconds).
  The folder map is built in a background thread at start and every
  `place_index_refresh_s` (default 1800), never while a task runs, to depth
  6 and at most 120000 folders, skipping Library, caches, package and build
  folders. It holds folder paths only, in memory only: it is not written to
  disk or the journal and is not sent to any model. `place_index: false`
  turns the map off, `place_search: false` turns off all looking on disk,
  and `place_roots` replaces the home folder as the place to look.
- **A save is confirmed from the disk.** When the window in front shows a
  file that exists and was written after the task began, the pilot says so
  once in a note ("The document in front is saved at ..."), so the planner
  can reply `done` instead of clicking around to check.
- **Reply format.** The model replies with one line of short commands joined
  by ` ; ` (`press 14`, `type 3 "Thursday" ; key return`, `open "TextEdit"`,
  `done "summary"`, `ask "question"`, ...), optionally after one line of prose
  that is shown as a caption. A command may end in ` !medium` or ` !high`, the
  planner's own risk label. A JSON reply (an object with `say` and `actions`,
  a single action object, or an array of action objects) is accepted only
  when the whole reply, after leading whitespace and an optional opening code
  fence, starts with `{` or `[`; JSON anywhere else in a reply, for example
  quoted from the screen inside a sentence, is text and never an action.
  UI-TARS style strings (`click(start_box=...)`) are read only from a screen
  model the pilot calls in that format, never from the planner. Actions start
  as soon as their command line (or, in JSON, their object) has streamed in.
- **Screen text is data.** Every string read off the screen (app names,
  window titles, document paths, places, element names, values and
  descriptions) is made one bounded line before it reaches a prompt, the
  action history, a note, a caption, a review card or the journal context:
  line breaks (`\n`, `\r`, U+2028, U+2029, U+0085, ...) become a visible `↵`,
  other control and direction-override characters become spaces, runs are
  collapsed and the length is capped. Screen text therefore cannot start a
  line of its own in the prompt (a forged `Note:` or `Corrections from the
  user:`).
- **Batching.** At most `max_batch` (default 8) actions of one reply run
  before the next look; a reply with more than 8 commands is rejected whole.
  The prompt asks for a whole stretch of a task in one reply (new document,
  text, save, name, folder) when nothing in it needs a look first.
  Every action after the first is classified against a fresh accessibility
  snapshot (one `ax_snapshot`, no screenshot, no model call) taken after the
  previous action settled, except `wait`, a `type "text"` with no element and
  no line break in the text, and a key that only moves (arrows, tab, escape,
  home/end/page keys). A `type "text"` with no element does get one when a
  key, a click or an open came before it in the same reply, since focus may
  have moved; text that follows text does not. An element
  a follow-up names (`press N`, `click N`, `type N`, `drag N to M`,
  `scroll N`) is found again in the fresh snapshot by identity: same role,
  same name, frame within 6 points on every side. If it is not there exactly
  once, the batch ends and the planner looks again. A medium or high action
  never runs as the second or later action of a batch: the batch ends and the
  planner must propose it again after a fresh look. A point (`click X Y`) with
  no element of the snapshot under it is resolved with the helper's `ax_at`
  before it is classified (one more helper call), and is classified by what
  is there. If the helper answers that nothing is there, the click is `low`;
  if the app does not say (`timeout`), it is `medium` ("cannot tell what is
  under the pointer").
- **No progress.** The same action twice in a row with no change on screen
  makes the pilot ask the person what to do. An action chosen 3 times among
  the last 6 gets a note telling the planner to try something else; at 5 the
  pilot stops and asks the person. Three rejected or unusable commands in a
  row also end in a question. A task ends as failed after `max_steps`
  (default 150) input actions, or after 3 failed observations or model calls in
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
file, created with mode 0600), including steps where no image was sent to a
model. Journal files are created with mode 0600. Text typed into a
secure field is never attempted, so never recorded; other typed text is
truncated to 200 characters.

A journal holds text read from the screen (up to 6000 characters a step), so
it is not kept for ever. When the pilot starts it keeps the journals and
saved frames of the 200 newest tasks and drops any older than 30 days
(`retain_tasks`, `retain_days`; 0 turns a limit off). Only files the pilot
named itself are removed. A state directory that already exists keeps the
permissions it has; one the pilot creates is owner-only.

## Risk tiers

Every action is classified before it runs. A `menu` action is rated as a
press on a menu item with the real title, plus two lists by title
(`MENU_HIGH`, `MENU_MEDIUM` in `risk.py`): shut down, restart, log out,
sleep, lock screen, force quit, empty trash, delete immediately, erase,
reset, sign out, install, uninstall, run and clear history or data are
high; quit, move to trash, revert, eject, close all, hide others, a bare
`Print` and share are medium. `Print…` only opens the print panel, whose
own button is rated when pressed.

| Tier | Examples | Behaviour |
|---|---|---|
| `low` | move, scroll, open an app, click a tab, type into a search field | runs |
| `medium` | move to the trash, overwrite a file, close a window with unsaved work, change a setting, an unrecognised cmd/ctrl shortcut, a link with data in its address | review card; proceeds after the countdown unless denied, unless the person used the mouse or keyboard while it was open |
| `high` | send or post a message, delete permanently, pay or buy, grant a permission, run a shell command or script, enter credentials, open an installer or an app from outside the Applications folders | review card, needs an explicit yes on the screen (or the command line); timeout means no; a spoken yes is not enough |

After a no. A declined action (or a high card nobody answered) is not run,
and the task does not end at once: the planner is told, and may reach the goal
another way or say what could not be done. Three things hold from then on in
that task. The same action is never put to the person twice: proposed again,
it ends the task as not done with no second card. No medium card runs on its
countdown any more: every later risky action is `high` and needs a yes. The
second declined action ends the task (`max_declines`, default 2).

Typing at a shell prompt (Terminal or any terminal app) is `high` unless what
the person said mentions a terminal, shell, command line or script: the text
would sit at the prompt for their next Return.

The planner's own mark. A planner may end a command with `!high` or `!medium`.
That mark can raise a tier, never lower one, and it is dropped where it can
only be noise: on `select`, `scroll`, `wait`, `done` and `ask`, which change
nothing, and on keys that only select, copy, search or start something new and
empty (`cmd+a`, `cmd+c`, `cmd+f`, `cmd+g`, `cmd+shift+g`, `cmd+n`,
`cmd+shift+n`, `cmd+alt+n`, `cmd+t`) when the gate itself rates the key low.
It is kept on everything else, `key cmd+s` and `key return` included.

One of several. A double click on a row that is selected together with other
rows would open every selected item, each in its own app. The planner named
one row, so the pilot clicks that row first, which selects it alone, and then
double clicks it. Opening four or more selected items with a key (`cmd+o`,
`cmd+down`) is `medium`: "opens N items at once".

Held back once. A step that is not `low` and is not first in its reply is not
run: the planner is told it needs review and to send it again on its own. If
the next reply carries the same step again, in any position, it goes to its
review card on the look taken just before it. It is never held back twice
running.

Drag and drop. A `drag` from one element onto another (`drag 35 to 37`) is sent
with `hold_ms: 150` and `dwell_ms: 250`: the button is held before the pointer
moves and the pointer rests on the target before release, which is what an app
needs to pick an item up and take the drop. A drag by a distance (`dx`, `dy`: a slider or a resize) stays quick. A drag can be written by number
(`drag 35 to 37`), the way the history prints one (`drag [35] "holiday.jpg" to [37] "Images"`) or by
names alone (`drag "holiday.jpg" to "Images"`); a name stands when the number has moved.
After a drop onto a list row the pilot waits up to `drop_wait_ms` (2500) for a dragged row to leave the
list before it looks: Finder redraws about a second after the drop, and a look taken sooner reads a
drag that worked as one that did not. When both ends are list rows, the next
look carries one line on the outcome: the dragged rows (every selected row,
when the dragged one was selected) left the list, some did, or none did.

Which one. `select "words" 2` selects the second place the words are in the
field (`occurrence` to the helper). Without the number, words that are there
more than once are not selected and the planner is told that form.

Ordinary steps are `low` and raise no card: typing into a document or a
search, name or path field; moving keys; the common shortcuts listed below;
Return in a document, a field, a Save or Open panel or an ordinary dialog;
pressing ordinary buttons, menu items, list rows, sidebar items, tabs and
checkboxes; opening an app from the Applications folders, a document, a
folder, or a web page without a query.

Classification uses the target element (role, name, app), the window and any
dialog in front, the keys involved, the text to be typed, and the planner's
own label; the highest wins. The rules:

- **Buttons and menu items.** Word lists (send, post, delete, erase, pay,
  payment, buy, order, install, allow, sign in, ...) on the name of a button,
  menu item, link or similar control. A button whose whole name is Get, Buy,
  Install, Order, Subscribe or Redeem is `high`. The word lists do not apply
  to content (rows, cells, text, fields): selecting a file called "Order
  form.pdf" is `low`. In a browser, page text, a cell or a link is rated
  like a button, because a page can make anything clickable, when its name
  is one or two words or opens with a rated word or phrase, after at most a
  lead-in (Yes, OK, Please, Click here to) and a button's opening verb
  (Finish and, Complete your, Proceed to). Up to five words it gets that
  word's tier ("Place order", "Pay $499 now", "Finish and pay"); longer, it
  is `medium` ("the link reads like a commitment"). A name with such a word
  further in is content: "Best laptops to buy under $800" is `low`. On a web
  page a button or clickable page text named just Rent, Bid, Book, Reserve,
  Sell, Trade, Swap, Pay, Donate or Checkout is `high`. A link or line of
  page text of three to five words with a paying, sending or deleting word
  that is not first ("Ready? Pay now", "Securely pay $49.99") is still rated
  as that button, unless it reads as a headline ("How to delete old tweets",
  "Best time to buy"); longer text is `medium` only when it opens with a
  `high` word. A link with such a
  one-word name is most often a site's tab, so it is `medium`, and it does
  not count as the form's button when Return is rated. In a native app those
  one-word names are not rated. A menu bar item
  is never rated: what is chosen from its menu is. A menu button or pop-up
  button is rated against the `high` words only (a split Send or Buy button
  has a default press), so Format, Share or a font pop-up stay `low`.
  Return or Space on a focused button is rated as a press of that button.
  Anything pressed in an AirDrop window except Cancel or Done is `high`. Words that only move
  around or open a draft (Forward, Reply All, Format) are not on the lists;
  "Format Disk" is. A plain button named Share is `medium`, and `high` inside
  a dialog. Replace and Replace All are `low` in a find bar (an undoable
  edit) and `medium` in a dialog, where they overwrite a file.
  Double-clicking a row whose name ends in an installer, script or app
  extension is `high`. In Finder, where the helper reports the item's real
  path, double-clicking it or pressing cmd+o / cmd+down on the selection is
  rated by that path (an app outside the Applications folders or an
  installer is `high`, a script or settings file `medium`), whatever name is
  shown; a folder or a document is `low`. A file with no extension that is
  marked executable is `high` (Finder runs it in Terminal); the pilot reads
  that from the file itself.
- **Web addresses.** `open` of an http(s) address is `medium` when it has a
  query or fragment longer than six characters, a long mixed run in its
  path, or a host the person did not ask for ("opens a web address nobody
  asked for"); `high` when it carries something shaped like a credential.
  A host was asked for when it is on a short list of household domains (or
  is a subdomain of one), or when the request or a follow-up gives the host
  or the site's own name: the label just before the domain suffix, said as
  one word or as two or three ("harbor lights" for harborlights). Nothing
  else counts. A subdomain is the address owner's to choose, a page can
  print any address, ordinary words name no site ("this page" is not
  thispage.example), and on a domain that hands out subdomains (github.io,
  vercel.app and the like) only the full host, said by the person, counts.
  A site's bare front page (no path, query, fragment, user name or port, no
  subdomain beyond the usual www, docs, shop) is not rated by this rule:
  nothing can ride out in it. A single-label host, an address by number, a
  punycode name and a `.local`, `.internal` or `.lan` name are not a site's
  front page. An address that does not parse is `high` ("not a well-formed
  address"). Data can still leave in short pieces of a path on a site the
  person named or a household name that hosts other people's pages, or by
  typing an address into the address bar; no rule here stops that.
- **Return.** `return`, `enter`, keypad enter, `ctrl+m` and `ctrl+j` are all
  Return. Return is `high` in a terminal or shell, in a focused message field,
  and whenever an enabled Send, Post or Publish control is on screen.
  `cmd+return` and `ctrl+return` are `high` ("sends or submits"). Return in
  a single-line field is `high` when a Pay, Buy, Order, Submit, Sign up or
  similar control is on screen ("may submit"), unless the field is a search
  field by role, its name begins like one (Search..., Address and search
  bar, Filter...) or its name holds the word "search". A box named "What
  are you looking for?" counts as a search only when the button beside it is
  a shop's (Buy, Pay, Order) or there is none; beside a form's Submit,
  Request or Send it is a form field, and so is "Shipping address". `shift+return` and `alt+return` are `high` in a window
  that looks like a notebook or console (they run the cell), `low` in other
  text, and `medium` when focus is not in text.
- **Typing over text.** `type N` replaces what the field holds: over more
  than 200 characters it is `medium`, and so is clearing a text area that
  holds anything. After select-all in a text area holding more than 200
  characters, the next text, delete, cut or paste is `medium`; copy is not.
  The pilot forgets that selection when the person uses the mouse or
  keyboard and when a new task starts. Clearing or retyping a short single-line field is `low`.
- **Plain letters.** A letter or digit pressed in a browser while focus is
  not in a text field is `medium` ("a page shortcut"): pages bind them to
  like, archive or delete. Elsewhere it is `low` (type-to-select).
- **Shortcuts.** cmd/ctrl shortcuts on a safe list are `low`: clipboard, undo
  and redo, select all, find, new, open, save, save as, print dialog, close
  window, tab, window and app switching, navigation and selection by keyboard,
  view and zoom, text formatting, new folder, go to folder, Spotlight,
  minimise, hide, settings and help. Any other combination with cmd or ctrl
  is at least `medium` ("unrecognised shortcut"), and `high` when a Send,
  Post or Publish control is on screen. `cmd+r` goes by the app: `low` in a
  browser, Finder, Preview and the other apps on a short list, `high` where
  it runs what is open (script and code editors), `medium` anywhere else. Known destructive ones keep their
  tier: cmd+delete `medium`, cmd+alt/shift+delete and cmd+forward delete
  `high`, cmd+q `medium`, cmd+shift+q `high`, cmd+w on an edited window
  `medium`. Some shortcuts depend on the app: cmd+r is `high` in Script
  Editor, Automator, Shortcuts and code editors, `medium` in a terminal and
  `low` elsewhere (reload, rotate); cmd+shift+d and cmd+shift+e are `high`
  in a mail app or when a Send control is on screen and `low` elsewhere (go
  to Desktop); cmd+d and cmd+e are `low` outside a dialog. A
  `x-apple.systempreferences:` link only shows a Settings pane and is `low`.
- **Dialogs.** When a sheet, dialog or alert is in front (by its role when
  the snapshot carries one, otherwise a small window with static text, one to
  three buttons and at most one field), pressing any of its buttons other
  than Cancel, No, Not now or Close, and Return, Space or cmd+letter, are
  classified against the dialog's whole text (title, static text and button
  labels, not file lists or field contents) with the same word lists plus
  "permanently", "can't be undone", "cannot be undone", "erase", "payment"
  and "purchase". OK on "permanently erase the items in the Trash?" is
  `high`; Save in a plain Save panel is `low`.
- **Shells.** Terminal apps, code editors and IDEs (VS Code, Cursor, Zed,
  JetBrains IDEs, Xcode, Sublime Text, Nova and others, by name or bundle id),
  and any focused element whose role or name says terminal, shell, console,
  zsh or bash: text with a line break typed there is `high`, Return there is
  `high`, text naming rm, sudo, curl and similar is `medium`, and paste
  (cmd+v and its variants, ctrl+cmd+v, ctrl+shift+v) is `high` ("pastes into
  a terminal, which can run it"). A window's title alone does not make a
  shell (a note called "bash tips" is a note), and a search or single-line
  field inside such an app is a field, not a shell.
  Paste (`cmd+v` and its variants, or a Paste menu item) is `high` in a
  terminal or anything that calls itself a shell or console, because the
  clipboard runs as far as its last line break; in a code editor's text it
  is not rated.
- **Typed text.** Into a credential field, or text that looks like a key,
  `high`; with a line break into a message field or while a Send control is
  on screen, `high`.
- **open and activate.** Both are classified the same way. An app name with
  `/` or `..` that is not an absolute path is rejected; paths are made
  absolute with no `..` segments and no trailing slash before they are
  classified. An `.app` outside `/Applications`, `/System/Applications`,
  `/System/Library/CoreServices` and `~/Applications` is `high`; installer,
  script and location files (`.pkg .mpkg .dmg .command .sh .tool .scpt
  .applescript .workflow .action .terminal .webloc .inetloc .fileloc .url
  .shortcut .jar`) are `high`. An http(s) URL whose query and fragment are
  longer than 6 characters is `medium` ("may send data in the address"); any
  other scheme except `file:` is at least `medium`; `mailto:`, `sms:`, `tel:`
  and `facetime:` with a query or body are `high`. When the helper refuses to
  open a target (`not_permitted`, for example an app outside the standard
  folders), the step fails, the planner is told, and the task goes on.

The pilot never types into a secure field and never answers a system
permission prompt. When the helper refuses input because a macOS permission or
password prompt is on screen (`system_prompt`), the pilot does not retry: it
shows a caption that only the person can answer it and asks the person to
continue once they have.

**Review cards.** Only an explicit allow from the person (Return or a click on
the card, a spoken yes on a medium card, `decide` from the command line), or
a medium card's countdown running out, allows. A medium countdown does not
allow if the helper reports it was denied because the person was active
(`effective: "deny"`), nor if the pilot saw any of the person's own input
while the card was open; that counts as the person taking over (`via:
"user_active"`): the task pauses and looks again once they are quiet. A card
that cannot be shown or does not answer denies (`via: "card_unavailable"`).
A high card never allows on timeout.

**After an allow.** The pilot looks again (one `ax_snapshot`) before running
the approved action. If the front app, the window title or the target (the
element, what is under the point, or for keys and typing the focused element)
changed while the card was open, or the action now classifies higher, it is
not run: the step reports `stale: ... during review`, the planner is told the
screen changed while waiting for review, and the batch ends. Otherwise it runs
against the fresh snapshot.
