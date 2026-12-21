# Device helper wire contract (`deskd`)

`deskd` is the only process that touches the machine: screen capture, the
accessibility tree, synthetic pointer and keyboard input, the on-screen overlay,
the microphone and speech output. Everything else (the pilot loop, the Ocean
plugin, the benchmark) is a client of this contract and holds no device
authority of its own.

This file is the shared interface between the workers that build each side.
Change it first, then the code.

## Transport

- `deskd` is started by one owner process and speaks newline-delimited JSON on
  stdin/stdout. Stdout carries only wire lines; diagnostics go to stderr.
- With `--socket <path>` it also listens on a Unix domain socket (mode 0600,
  parent directory 0700) and serves the same protocol to several clients. Every
  client sees every event. `--socket-only` ignores stdin and serves only the
  socket.
- Request: `{"id": <int|string>, "method": "<name>", "params": {...}}`.
- Response: `{"id": <same>, "result": {...}}` or
  `{"id": <same>, "error": {"code": "<snake_case>", "message": "...", "data"?: {...}}}`.
  `data` is present only where a method below says so.
  `result` is an object for every method except `apps`, which answers a bare
  array.
- Each client's requests run in order. `stop`, `state`, `hello`,
  `overlay.decide`, `speak_stop` and `trace.*` never queue behind another
  request; `overlay.review` runs on its own so it does not hold the client's
  queue while it waits for the person.
- Besides the codes listed with each method, any method may fail with
  `bad_request` (malformed request or parameter) or `internal`.
- Event (unsolicited): `{"event": "<name>", "ts": <unix seconds, float>, ...}`.
- EOF on stdin (stdio mode) means the owner is gone: hide the overlay, release
  any held buttons or keys, exit 0.

## Coordinates

All coordinates on the wire are **global screen points**, origin at the top-left
of the main display, y growing downward (the CGEvent / Accessibility space).
`capture` returns pixel images plus the factors that map image pixels back to
points: `x_pt = origin_x + x_px * scale_x`.

## Safety rules the helper enforces itself

These hold no matter what a client asks. A client cannot switch them off.

1. **User input wins.** A listen-only event tap watches real mouse, scroll and
   keyboard input. Events the helper posts carry a private tag in
   `eventSourceUserData` and are ignored by the tap; everything else counts as
   the user (including remote-desktop input). While `idle_ms < guard_ms`
   (default 700) every input method fails with `user_active` and posts nothing.
   A multi-part action (drag, long `type`) that is under way stops between
   parts, releases buttons/keys, and returns `preempted: true`. Rules 1, 2, 4
   and 7 are checked immediately before every single posted event (each drag
   step, each typed character, each key-down and key-up), not only when the
   method starts; whatever the helper pressed is always released.
2. **Stop latches.** The stop hotkey (default `ctrl+option+cmd+.`, and `esc`
   pressed three times within 600 ms), the overlay stop control, or the `stop`
   method set a latch. While latched every input method fails with `stopped`
   and posts nothing; speech output is cut. Only `resume` clears it.
3. **No secure input.** If macOS secure event input is on (a password field has
   focus), `type` and `key` fail with `secure_input`.
   `ax_set_value` fails the same way, and also on any secure text field.
4. **The person's review comes first.** While a review card is open every input
   method fails with `user_active` and posts nothing; an action already under
   way when a card opens stops (`preempted: true, reason: "review_open"`). A
   Return, Escape or click that answers the card does not count as user
   activity for the guard window; input before the card opened, or more than
   350 ms after the answer, still does. A stop latched while a card is open
   denies it. How a card may be answered is under `overlay.review`.
5. **No acting blind.** If the input monitor (the event tap) is not running,
   every input method fails with `not_permitted`.
6. **Bounded.** `type` refuses more than 2000 characters; `drag` and `move`
   refuse durations over 5 s; no method blocks longer than 10 s except
   `overlay.review`. One exception in the current helper: an input method
   waits up to 9 s for an earlier input method to finish before it starts, so
   a call queued behind a long `drag` or `type` can take longer in total.
7. **No answering the system.** While a macOS system prompt is on screen
   (a password, permission or security dialog) every acting method (`move
   click drag scroll key type ax_press menu_press ax_set_value ax_focus ax_select_text activate
   open`)
   fails with `system_prompt` and posts nothing; an action under way stops
   (`preempted: true, reason: "system_prompt"`). Only the person answers the
   system. A prompt is a visible on-screen window (alpha > 0, at least
   120x60 pt) owned by `SecurityAgent`, `UserNotificationCenter`,
   `CoreServicesUIAgent`, `universalAccessAuthWarn`, `coreautha`,
   `coreauthd`, `LocalAuthentication UI`, `authorizationhost` or `tccd`, or a
   `SystemUIServer` window outside the menu-bar layers whose title reads like
   a permission alert. Processes that always own windows (Dock,
   WindowServer, Control Centre, loginwindow, menu extras) never count. The
   check is cached for 150 ms. If the window list cannot be read the helper
   cannot tell, so it refuses in the same way and reports the owner as
   `"window list unavailable"`. `state` and `ax_snapshot` carry
   `system_prompt`, and the `system_prompt` event fires when one appears or
   goes away.

## Methods

### Session

- `hello {}` → `{version, pid, permissions: {screen, accessibility, post_events,
  listen_events, microphone, speech}, displays: [{id, x, y, w, h, scale, main}],
  guard_ms, stop_hotkey, input_monitor}`. Permission values are
  `granted | denied | unknown`. `input_monitor` is true while the event tap
  that watches the user is running. `hello` never triggers a permission prompt.
- `state {}` → `{idle_ms, stopped, stop_source, secure_input, speaking,
  listening, watching, review_open, system_prompt: {owner} | null,
  frontmost: {name, bundle_id, pid}, pointer: [x, y]}`. `system_prompt.owner`
  is the process name of the system prompt on screen (rule 7). `frontmost` is
  the application the person would say is in front: when macOS reports a
  background helper with no window of its own as frontmost (the AutoFill
  panel does this after a click in a form field), the application that owns
  the menu bar is named instead, and `ax_snapshot`, `keyboard` and the input
  target check use the same answer.
- `stop {reason?}` → `{stopped: true}`; emits `stopped {source, reason?}`.
- `resume {}` → `{stopped: false}`; emits `resumed`.
- `configure {guard_ms?}` → current config. `guard_ms` is clamped to
  `[250, 5000]`.

### Seeing

- `capture {display?, region?: [x,y,w,h], keep?: [x,y,w,h], max_width?: int,
  format?: "jpeg"|"png", quality?: 0..1, out?: "path"|"b64", cursor?: bool}` →
  `{path | b64, w, h, origin: [x,y], scale_x, scale_y, ts, change}`.
  With `keep`, everything outside that rectangle (global points) is painted grey
  and the answer has `kept: true`; the picture keeps its size, so places in it
  are still places on the screen.
  The helper's own overlay windows are excluded from every capture. `change`
  is the fraction of an 32x18 luma grid that differs from the previous capture
  of the same display (0..1; 1 on the first capture). Files go under the
  helper's private cache directory and are deleted after 120 s or at exit.
- `watch {fps?: 1..10, max_width?, change_threshold?: 0..1, settle_ms?}` →
  `{watching: true}`. Emits `frame {seq, change, path, w, h, ...}` only when the
  screen changed by more than the threshold, and `settled {seq, quiet_ms}` once
  it has been stable for `settle_ms` (default 250). `unwatch {}` stops it.
- `wait_settled {timeout_ms?, settle_ms?}` → `{settled: bool, waited_ms}`.
  Returns as soon as the screen is stable; used instead of fixed sleeps.
- `ax_snapshot {scope?: "focused_window"|"frontmost_app"|"menu_bar"|"all",
  max_nodes?: int (default 400, at most 5000), max_depth?: int (default 30, at
  most 100), interactive_only?: bool, pid?: int, budget_ms?: number (default
  2500, clamped to [200, 8000]), full_tree?: bool (default true)}` →
  `{snapshot_id, app: {name, bundle_id, pid}, window: {title, frame,
  document?} | null, elements: [{id, parent, role, subrole, title, value,
  description, placeholder, frame: [x,y,w,h], enabled, focused, selected,
  selection?, actions: [..], secure, path?, keyboard_field?, styles?,
  styles_more?}], truncated, ms, timed_out?, unresponsive?,
  blocked_in?, blocked_ms?, full_tree_asked?, system_prompt: {owner} | null}`.
  With `full_tree` (the default) the helper asks the app, once, for its full
  accessibility tree, as VoiceOver does (`AXEnhancedUserInterface` and
  `AXManualAccessibility` on the app element). The iWork canvas and Chromium
  or Electron pages expose their content only after that ask. It is skipped
  where already on, is not persistent, and is withdrawn when the helper exits.
  `full_tree_asked` marks the look that asked; the content can take a moment
  to appear. `selection` is the
  text selected in the focused text field or text area (first 200
  characters), never for a secure field; absent when nothing is selected.
  - Text formatting. An `AXTextArea` with a non-empty, non-secure value
    carries `styles`: the runs of its text that are not plain, read with
    `AXAttributedStringForRange` over at most the first 6000 UTF-16 units.
    Each run is `{at, text, bold?, italic?, underline?, strike?, size?}`:
    `at` is the UTF-16 offset of its first character, `text` is the run with
    inner newlines kept and blanks at either end left out (cut to 160
    characters, ending in `…` when cut), and only true flags appear. Bold
    and italic come from the font name (Bold, Semibold, Demibold, Heavy,
    Black; Italic, Oblique). `size` (points) appears only when it differs
    by 1 pt or more from the body size, the size covering the most
    characters. Plain means none of these. Neighbouring runs of one style
    are merged, also across a gap of whitespace; whitespace-only runs are
    dropped. At most 40 runs; `styles_more: true` when there were more.
    An empty list when the app answered and all of the text is plain;
    absent when the app does not answer. A
    snapshot reads styles for at most 4 text areas and only while more than
    500 ms of its budget is left; `ax_at` reads them for each text area in
    its chain.
  - A panel that has the keyboard. Some panels (the system search panel is
    one) take the keyboard without becoming the frontmost application. With
    no `pid` and scope `focused_window` or `frontmost_app`, the helper asks
    the system which application has the keyboard; if it is another
    application, is not the helper itself and has a focused window, `app`
    and the elements are that application's, and `behind: {name, bundle_id,
    pid}` names the frontmost one. Without such a panel `behind` is absent.
  - Where the keyboard is. When the walk of a `focused_window` or
    `frontmost_app` scope emitted no focused text field, the helper asks the
    app for its focused element. A text field the walk already has is marked
    `focused`; one it does not have (Finder edits an item's name in a field
    that is not among the window's children) is appended last with
    `parent: null`, `focused: true` and `keyboard_field: true`. Cells and
    other non-text elements an app marks focused do not count.
  - In Finder, an element that stands for a file or folder carries `path`
    (its `AXURL`, or that of an item directly inside a row or cell), so a
    client can rate opening it by what it is and not by the name shown. At
    most 300 such look-ups per snapshot.
  - `system_prompt` is non-null while a macOS system prompt is on screen; the
    snapshot is still taken, but every input method fails with
    `system_prompt` (rule 7).
  - `pid` snapshots that application instead of the frontmost one.
  - `window.document` is the path of the file or folder the window shows, when
    the app reports one (its `AXDocument` is a file URL); otherwise absent.
    A Finder window reports none, so the helper reads it from the window's
    path bar when that is shown (the `AXList` whose entries' `AXURL`s form a
    chain from a volume down): the deepest entry whose name is the window's
    title, else the last entry if it is a folder, else its parent, and
    `window.document_source` is `"path_bar"`. This works for an empty
    folder. With no path bar it is the folder that at least 60% of the
    first dozen items shown share (their `AXURL`, path-bar entries left
    out), and `window.document_source` is `"items"`; then an empty folder
    or a window of search results has no `document`. The scans are bounded
    (220 elements and 60 ms for the path bar, 250 elements and 80 ms for the
    items). When the app names no focused window, or names something
    that is no window at all (Finder's desktop, a scroll area), the first
    real window in its list is read. A sheet, drawer, popover or system
    dialog in front is read as it is: a Save sheet is the thing to read,
    not the document behind it.
  - Element `id`s are per client: they stay valid until the same client's next
    `ax_snapshot`, and one client's snapshot never invalidates another's. An
    `id` from another client or an older snapshot fails with `not_found`.
  - Empty or null element fields are left out (`id`, `parent` and `role` are
    always present). Secure text fields carry `secure: true` and never a
    value. Off-screen and zero-size elements are dropped.
  - A hung or slow app never makes the call hang. The walk stops at
    `budget_ms` and returns what it has with `truncated: true` and
    `timed_out: true`. If an attribute read is still blocked when the budget
    runs out, the answer also carries `blocked_in` (the step it was stuck in).
    An app that does not answer at all gives an empty, truncated answer with
    `unresponsive: true`. While an earlier walk of the same app is still
    blocked, the call answers at once with no elements, `timed_out: true` and
    `blocked_ms`.
  - With `scope: "focused_window"`, an app with no window fails with
    `not_found`; clients use `scope: "menu_bar"` for that app instead.
- `keyboard {pid?}` → `{pid, role?, subrole?, frame?, text}`: what holds the
  keyboard in that app (default: the frontmost one), and whether text is typed
  there. An app can put its own editor over a field once the field is clicked
  (a form field in a PDF, a spreadsheet cell being edited); the field itself
  then never reports focus, and this says where keys will land. Reads only.
- `ax_at {x, y}` → the element at a point, with its ancestors (same shape,
  plus `target`, the id of the hit element). Its ids join the client's current
  snapshot. Fails with `not_found` when only the helper's overlay is there,
  and with `timeout` when the app does not answer within 2.5 s or cannot
  complete the look-up. `not_found` means nothing is there; `timeout` means
  unknown, and a client must not treat the two alike.
- `apps {}` → `[{name, bundle_id, pid, frontmost, windows: [{title, frame}]}]`,
  a bare array.
- `window_at {x, y}` → `{pid, top_window_pid, is_deskd}`: `pid` is the process
  that would receive a click there (accessibility hit test, which passes
  through click-through windows; the window list as fallback),
  `top_window_pid` the owner of the topmost visible window containing the
  point, the helper's own included, and `is_deskd` whether `pid` is the
  helper. Either pid may be null.

### Acting

Every method here obeys the safety rules and returns
`{ok, preempted?, waited_ms?}` or an error `user_active | stopped |
system_prompt | secure_input | not_found | not_permitted | bad_request |
target_mismatch`. When several rules refuse at once the error is, in order:
`stopped`, `not_permitted` (input monitor down), `system_prompt`,
`user_active`.

- Actions run one at a time across all clients. A request that cannot start
  within about 9 s because another action is still running fails with
  `user_active`; `waited_ms` reports a shorter wait.
- A preempted action returns `{ok: false, preempted: true, reason, posted,
  user_input_ts, last_post_ts?, preempt_ms?}`: `reason` is `user_input`,
  `stopped`, `system_prompt` or `review_open`; `posted` is the number of
  events sent before it stopped, and `preempt_ms` (only when the user's input
  caused it) is the time from the user's event to the helper's last post,
  negative when the helper stopped first.
- `click`, `drag`, `scroll`, `key` and `type` take an optional `expect_pid`.
  For the pointer methods the process that would receive the event at the
  point (for `drag`, the start point) must be that pid; for `key` and `type`
  the frontmost app must be. Otherwise the call fails with `target_mismatch`
  and posts nothing. `click` results carry `posted_ts`.

- `move {x, y, duration_ms?}`
- `click {x, y, button?: "left"|"right"|"middle", count?: 1..3, modifiers?: [..]}`
- `drag {from: [x,y], to: [x,y], duration_ms?, button?, hold_ms?, dwell_ms?}`. `hold_ms` (default 40) is how long
  the button is held before the pointer moves and `dwell_ms` (default 20) how long it rests at `to`
  before release; both 0 to 2000. With `hold_ms` of 100 or more a first short move is sent before
  the glide, and with `dwell_ms` of 100 or more one more move at `to`, which is what a drag and
  drop between two elements needs to be picked up and taken.
- `scroll {x, y, dx?, dy?}` (lines; positive `dy` scrolls content down)
- `key {combo}`, for example `"cmd+shift+t"`, `"return"`, `"escape"`, `"down"`
- `type {text, interval_ms?}`: Unicode text through keyboard events
- `ax_press {id, action?}`: perform `AXPress` (or a named action) on an element
  from the current snapshot; no pointer movement. Result `{}`, or `{gone: true}`
  when the press took the element away with it (a button that closes its own
  window, sheet or popover): the press ran, although the system reports it failed
- `menus {pid, max_items?, max_ms?, titles_only?}` (read-only: no safety rule applies, nothing is
  opened or pressed) → `{menus: [{title, items: [{title, enabled, shortcut?,
  mark?, alternate?, submenu?: [{title, enabled, shortcut?, mark?,
  alternate?}]}]}], truncated, ms}`. Walks the app's closed menus through
  accessibility, Apple and app menus included, in menu bar order; separators
  are skipped; one level of submenu. Stops at `max_items` items (default 400,
  clamped to [1, 2000]; submenu items count) or `max_ms` (default 250,
  clamped to [50, 2000]) and then says `truncated: true`; a caller that
  resolves a command by name must not trust a truncated listing.
  `titles_only: true` returns the menu names with empty `items`. `shortcut` is a combo `key` accepts (`cmd+shift+n`,
  `cmd+delete`, `cmd+shift+/`), modifiers in the order cmd, ctrl, alt, shift;
  absent when there is none or the key has no name. `mark` is the check
  character (`✓`). `alternate: true` marks an option-key alternate: a sibling
  with the same title as an item with fewer modifiers. Errors: `not_found` (no
  such pid, or no menu bar), `not_permitted`, `timeout` (the app did not
  answer within 2.5 s).
- `menu_press {pid, path: [menu, item] | [menu, item, subitem], expect_pid?,
  exact?: bool}`
  → `{ok: true, title, path: [real titles], shortcut?, unconfirmed?}`: presses
  one menu item with `AXPress` without opening the menu on screen. Gated like
  `ax_press` (same preflight, stop latch, review card, system prompt and
  preemption; a preempted call returns the shape above). With `expect_pid`,
  the frontmost app must be that pid and `pid` must equal it, else
  `target_mismatch` and nothing is pressed. Each path element is matched
  against the titles at its level: exact; else case-insensitively with
  surrounding whitespace and a trailing `…` or `...` ignored; else, for the
  last element only, a title that starts with the text and a space
  (`Compress` finds `Compress “Logs”`). With `exact: true` only the first
  stage runs: every element must equal the real title character for
  character (no case folding, trimming or prefix), so the pressed item is the
  one named. Several hits at the stage that hits
  are `ambiguous`, except copies of one title (an item and its option-key
  alternates), where the one with the fewest modifiers is pressed.
  `unconfirmed: true` means the app took longer than 1 s to answer the press
  (a modal panel it opened can do this); it may have run, so do not repeat it
  blindly. Errors, besides the acting ones: `not_found` with `data: {level,
  candidates}` (the titles at the level that failed, at most 40; also when
  the last element names a submenu, then its items, or a middle one has no
  submenu, then none), `ambiguous` with `data: {level, matches}`, `disabled`
  with `data: {title, path}`, `timeout`. The `not_found` and `ambiguous`
  messages also list the titles in text (about 600 characters at most), for
  clients that keep only `code` and `message`.
- `ax_set_value {id, value}`, `ax_focus {id}`
  `ax_set_value` with a string answers `{applied: bool}` when the element's
  text can be read back: whether it now holds exactly that string. An app can
  accept a value and keep what it had (a spreadsheet's cell editor does); a
  caller must not report the text as entered on `applied: false`. The key is
  left out when the text cannot be read.
  `ax_set_value` with a number (a slider, a stepper) sets a number and answers
  `{applied: bool, value?, min?, max?, settable?}`: what the control holds
  afterwards, its range when the app gives one, and whether the value landed
  within 2% of the range (of the value, with no range). `applied: false` with
  no error when the attribute cannot be set or the app kept what it had.
- `ax_value {id}` (read-only) → `{value?, min?, max?, settable?}` for a
  control that holds a number.
  `ax_focus` answers `{focused: bool}`: whether the keyboard is in that
  element after the request (its own AXFocused, or the app's focused element
  is it or a direct child). An app can accept the request and leave the
  keyboard where it was; a caller must not send keys on `focused: false`.
- `ax_select_text {id, text, occurrence?}` → `{selected, matches, focused}`.
  Selects that text in a text field or text area. The search runs in the
  helper over the element's whole value (a snapshot shows only the first
  500 characters): the exact text first, and ignoring case only if the
  exact text is absent. It selects nothing unless the text is there once or
  `occurrence` (1-based) says which: `no_match`, `ambiguous` (the message
  says how many times), `secure_input` for a secure field. `selected` is
  the selection read back; `focused` as for `ax_focus`.
- `activate {bundle_id | pid}` → `{ok, frontmost}`
- `open {path | url | bundle_id | app}`. `app` (also accepted as `name`) is an
  application name such as `"TextEdit"`, looked up in the standard
  Applications folders, then among running apps; it is never a path. Launching
  an app returns `{ok, pid?, bundle_id?}`, or `{ok: true, pending: true}` if it
  has not finished launching after 8 s. Refusals, all `not_permitted` and all
  before anything is opened:
  - `path` must be absolute (or start with `~`). It is standardised first
    (`~`, `.`, `..`, repeated and trailing slashes, every symlink resolved)
    and the rules apply to both the given and the resolved path; what is
    opened is the resolved path.
  - An application bundle (by `.app` extension or because Launch Services
    says it is one) is refused unless it resolves inside `/Applications`,
    `/System/Applications`, `/System/Library/CoreServices` or
    `~/Applications` (subfolders included), or the sealed cryptex folders
    macOS keeps Safari in (`/Applications/Safari.app` links there).
  - These types are refused anywhere: `.pkg .mpkg .dmg .command .sh .bash .zsh
    .csh .tool .py .rb .pl .jar .scpt .scptd .applescript .workflow .action
    .terminal .shortcut .webloc .inetloc .fileloc .url .prefpane
    .mobileconfig .saver .wdgt` (case-insensitive), and any other file with
    an execute bit.
  - An `app` name containing `/`, `..` or `:`, starting with `.` or `~`, or
    holding control characters (after trimming and dropping `.app`).
  - `bundle_id` and `app` follow the same location rule as `path`: an
    application that is not already running is launched only from the
    folders listed above. One that is already running is only brought
    forward, wherever it lives.
  - URL schemes other than `http`, `https`, `mailto` and
    `x-apple.systempreferences`. `file:` URLs are refused outright, so they
    never bypass the path rules.

### Showing

The overlay is a click-through, always-on-top layer on every display. It never
takes focus. Only the review card and the stop control accept clicks.

- `overlay.status {state: "idle"|"listening"|"thinking"|"acting"|"paused"|
  "review"|"stopped"|"error", detail?}`: the status pill, with the stop control.
- `overlay.caption {text, role: "assistant"|"user"|"status", ttl_ms?}`
- `overlay.pointer {x, y, label?}`: the assistant's own pointer halo
- `overlay.highlight {rects: [{x, y, w, h, label?}], ttl_ms?, style?:
  "target"|"info"|"warn"}`
- `overlay.plan {steps: [{text, state: "todo"|"doing"|"done"|"failed"}]}`
- `overlay.review {title, detail, risk: "medium"|"high", timeout_ms,
  on_timeout: "deny"|"allow", highlight?: [x,y,w,h]}` →
  `{decision: "allow"|"deny"|"timeout", effective: "allow"|"deny",
  via: "key"|"click"|"api"|"voice"|"timeout", ms, user_active, reason?}`.
  Blocks until decided. `timeout_ms` must be within `[1000, 600000]`. Only
  one review is open at a time; a second fails with `bad_request`. A stop
  denies the open review (`via: "api"`, `reason: "stopped"`).
  - Answering. Escape (bare, a fresh press) denies any card. A click on
    Deny denies at once. A click on Allow approves only when the card has
    been visible for at least 600 ms; an earlier one does nothing, so a
    click already on its way when the card appeared cannot approve it. A
    **high** card is approved only by a click on its Allow button or by
    `overlay.decide`; Return never approves it. A **medium** card is also approved by Return
    or Enter, but only when the card has been visible for at least 600 ms
    and the press is fresh: not auto-repeat, and not a key that was already
    down when the card appeared. A Return within 1000 ms of any other key
    press is part of what the person is typing and does not approve; the
    person's last input before the card appeared counts for this too. A Return / Enter / Escape that is ignored
    for these reasons does nothing. Return / Enter / Escape with cmd, ctrl,
    option or shift are not review keys.
  - Swallowing. While the card is open, when `review_opened.keys_captured` is
    true, every bare Return / Enter / Escape key-down is kept from the
    frontmost app, whether it answers the card or is ignored, and so is its
    key-up; the key-up of a key that was already down when the card appeared
    is passed on so the app never sees a stuck key. When `keys_captured` is
    false (the swallowing tap could not be installed) the keys also reach
    the frontmost app, so Return and Enter never approve any card; Escape
    still denies, and approval is by click or `overlay.decide` only.
  - The card says how to answer it: "Click Allow to approve · Esc to
    cancel" on a high card and on any card whose keys are not captured,
    otherwise "Return to approve · Esc to cancel".
  - `user_active` is true when input from the person (anything the helper
    did not post: keys, clicks, pointer moves, scrolls) was seen while the
    card was open, not counting the key or click that answered it.
  - `effective` is what to do: the decision itself; on timeout the
    `on_timeout` value, except that `high` always denies, and a `medium`
    card with `on_timeout: "allow"` denies when `user_active` is true, with
    `reason: "user_active"` (`{decision: "timeout", effective: "deny", via:
    "timeout", reason: "user_active", user_active: true}`). `reason` is
    present only for `stopped`, `shutdown` and this busy timeout.
- `overlay.decide {decision: "allow"|"deny", via?: "api"|"voice"}` →
  `{ok: true}`: resolve the open review from a client (voice). Fails with
  `not_found` when no review is open.
- `overlay.clear {}`

The other overlay calls return `{ok, draw_ms}`, `draw_ms` being the time
spent drawing.

### Hearing and speaking

- `speak {text, voice?, rate?}` → `{utterance_id}`; emits `speak_started`,
  `speak_done {utterance_id, interrupted}`. `speak_stop {}` cuts it at once.
- `listen.start {engine?: "apple"|"pcm", locale?}` → `{listening: true}`.
  `apple` uses on-device recognition only (never the network) and emits
  `speech_start`, `partial {text}`, `final {text, ms, confidence}`,
  `speech_end`. `pcm` emits `speech_start` / `speech_end` from a voice-activity
  detector and writes each utterance to a 16 kHz mono wav:
  `utterance {path, ms}` for an external recogniser. `listen.stop {}`.
- `listen.inject {path}`: run a wav file through the same path as the
  microphone. Test hook; needs no microphone permission in `pcm` mode.

### Measuring (benchmark only)

- `trace.start {moves?: false}` → `{tracing: true, moves}`; `trace.stop {}` →
  `{tracing: false, emitted, moves_coalesced}`. While
  tracing, every discrete input event the tap sees that the helper did not post
  itself is emitted as
  `input {ts, ts_from: "event"|"tap", kind: "mouse_down"|"mouse_up"|"key_down"|"scroll"|"mouse_move", x?, y?, synthetic, source_pid, source_state}`.
  `ts_from` says whether `ts` came from the event itself or is the time the
  tap saw it. `source_pid` is the posting process (0 for hardware); `synthetic`
  is true when the source pid is non-zero or the source state is not the HID
  system state. A process posting with the HID state from a pid the window
  server records as 0 would look like hardware, and events posted to a single
  process (`CGEventPostToPid`) never reach the tap at all. `mouse_move` is coalesced to at
  most 20 per second and only sent when `moves` is true. Key codes, characters
  and modifier state are never reported: only the fact of a key event.
  Tracing changes nothing about the safety rules: a synthetic event from
  another process still counts as user input and still preempts the helper.
  This exists so the benchmark can time another assistant's actions (and a
  person's) on the same clock as the pilot's.

## Events

`user_input {kind: "mouse"|"move"|"key"|"scroll", idle_before_ms}` (`move` is
the pointer moving with no button held; `mouse` is a button or a drag; at most 5 per
second), `stopped {source: "hotkey"|"overlay"|"api"|"esc"}`, `resumed`,
`frame`, `settled`, `speech_start`, `partial`, `final`, `speech_end`,
`utterance`, `speak_started`, `speak_done`,
`review_opened {title, risk, timeout_ms, keys_captured, allow_rect?,
deny_rect?}` (button rectangles in global points; `keys_captured` is true when
Return and Escape are kept from the frontmost app while the card is open),
`review_closed` (same fields as the `overlay.review` result),
`system_prompt {present, owner}` (a macOS system prompt appeared, `owner`
its process name, or went away, `owner` null; rule 7),
`frontmost_changed {name, bundle_id, pid}`, and `input` while tracing.
