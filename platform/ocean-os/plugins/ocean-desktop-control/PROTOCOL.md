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
  `{"id": <same>, "error": {"code": "<snake_case>", "message": "..."}}`.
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
   parts, releases buttons/keys, and returns `preempted: true`.
2. **Stop latches.** The stop hotkey (default `ctrl+option+cmd+.`, and `esc`
   pressed three times within 600 ms), the overlay stop control, or the `stop`
   method set a latch. While latched every input method fails with `stopped`
   and posts nothing; speech output is cut. Only `resume` clears it.
3. **No secure input.** If macOS secure event input is on (a password field has
   focus), `type` and `key` fail with `secure_input`.
   `ax_set_value` fails the same way, and also on any secure text field.
4. **The person's review comes first.** While a review card is open every input
   method fails with `user_active` and posts nothing. A Return, Escape or click
   that answers the card does not count as user activity for the guard window;
   input before the card opened, or more than 350 ms after the answer, still
   does. A stop latched while a card is open denies it.
5. **No acting blind.** If the input monitor (the event tap) is not running,
   every input method fails with `not_permitted`.
6. **Bounded.** `type` refuses more than 2000 characters; `drag` and `move`
   refuse durations over 5 s; no method blocks longer than 10 s except
   `overlay.review`. One exception in the current helper: an input method
   waits up to 9 s for an earlier input method to finish before it starts, so
   a call queued behind a long `drag` or `type` can take longer in total.

## Methods

### Session

- `hello {}` → `{version, pid, permissions: {screen, accessibility, post_events,
  listen_events, microphone, speech}, displays: [{id, x, y, w, h, scale, main}],
  guard_ms, stop_hotkey, input_monitor}`. Permission values are
  `granted | denied | unknown`. `input_monitor` is true while the event tap
  that watches the user is running. `hello` never triggers a permission prompt.
- `state {}` → `{idle_ms, stopped, stop_source, secure_input, speaking,
  listening, watching, review_open, frontmost: {name, bundle_id, pid},
  pointer: [x, y]}`.
- `stop {reason?}` → `{stopped: true}`; emits `stopped {source, reason?}`.
- `resume {}` → `{stopped: false}`; emits `resumed`.
- `configure {guard_ms?}` → current config. `guard_ms` is clamped to
  `[250, 5000]`.

### Seeing

- `capture {display?, region?: [x,y,w,h], max_width?: int, format?: "jpeg"|"png",
  quality?: 0..1, out?: "path"|"b64", cursor?: bool}` →
  `{path | b64, w, h, origin: [x,y], scale_x, scale_y, ts, change}`.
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
  2500, clamped to [200, 8000])}` →
  `{snapshot_id, app: {name, bundle_id, pid}, window: {title, frame,
  document?} | null, elements: [{id, parent, role, subrole, title, value,
  description, placeholder, frame: [x,y,w,h], enabled, focused, selected,
  actions: [..], secure}], truncated, ms, timed_out?, unresponsive?,
  blocked_in?, blocked_ms?}`.
  - `pid` snapshots that application instead of the frontmost one.
  - `window.document` is the path of the file or folder the window shows, when
    the app reports one (its `AXDocument` is a file URL); otherwise absent.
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
- `ax_at {x, y}` → the element at a point, with its ancestors (same shape,
  plus `target`, the id of the hit element). Its ids join the client's current
  snapshot. Fails with `not_found` when only the helper's overlay is there,
  and with `timeout` when the app does not answer within 2.5 s.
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
secure_input | not_found | not_permitted | bad_request | target_mismatch`.

- Actions run one at a time across all clients. A request that cannot start
  within about 9 s because another action is still running fails with
  `user_active`; `waited_ms` reports a shorter wait.
- A preempted action returns `{ok: false, preempted: true, reason, posted,
  user_input_ts, last_post_ts?, preempt_ms?}`: `posted` is the number of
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
- `drag {from: [x,y], to: [x,y], duration_ms?, button?}`
- `scroll {x, y, dx?, dy?}` (lines; positive `dy` scrolls content down)
- `key {combo}`, for example `"cmd+shift+t"`, `"return"`, `"escape"`, `"down"`
- `type {text, interval_ms?}`: Unicode text through keyboard events
- `ax_press {id, action?}`: perform `AXPress` (or a named action) on an element
  from the current snapshot; no pointer movement
- `ax_set_value {id, value}`, `ax_focus {id}`
- `activate {bundle_id | pid}` → `{ok, frontmost}`
- `open {path | url | bundle_id | app}`. `app` (also accepted as `name`) is an
  application name such as `"TextEdit"`, looked up in the standard
  Applications folders, then among running apps; it is never a path. `open`
  refuses executables, scripts, installers and other files that can run code
  (`not_permitted`), and URL schemes other than `http`, `https`, `mailto` and
  `x-apple.systempreferences`. Launching an app returns `{ok, pid?,
  bundle_id?}`, or `{ok: true, pending: true}` if it has not finished
  launching after 8 s.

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
  via: "key"|"click"|"api"|"voice"|"timeout", ms, reason?}`.
  Return approves, Escape denies. Blocks until decided. `effective` is what to
  do: the decision itself, or on timeout the `on_timeout` value, except that
  `high` ignores `on_timeout: "allow"` and always denies on timeout.
  `timeout_ms` must be within `[1000, 600000]`. Only one review is open at a
  time; a second fails with `bad_request`. A stop denies the open review
  (`via: "api"`, `reason: "stopped"`).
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

`user_input {kind: "mouse"|"key"|"scroll", idle_before_ms}` (at most 5 per
second), `stopped {source: "hotkey"|"overlay"|"api"|"esc"}`, `resumed`,
`frame`, `settled`, `speech_start`, `partial`, `final`, `speech_end`,
`utterance`, `speak_started`, `speak_done`,
`review_opened {title, risk, timeout_ms, keys_captured, allow_rect?,
deny_rect?}` (button rectangles in global points; `keys_captured` is true when
Return and Escape are kept from the frontmost app while the card is open),
`review_closed` (same fields as the `overlay.review` result),
`frontmost_changed {name, bundle_id, pid}`, and `input` while tracing.
