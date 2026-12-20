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
  client sees every event.
- Request: `{"id": <int|string>, "method": "<name>", "params": {...}}`.
- Response: `{"id": <same>, "result": {...}}` or
  `{"id": <same>, "error": {"code": "<snake_case>", "message": "..."}}`.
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
4. **Bounded.** `type` refuses more than 2000 characters; `drag` and `move`
   refuse durations over 5 s; no method blocks longer than 10 s except
   `overlay.review`.

## Methods

### Session

- `hello {}` → `{version, pid, permissions: {screen, accessibility, post_events,
  listen_events, microphone, speech}, displays: [{id, x, y, w, h, scale, main}],
  guard_ms, stop_hotkey}`. Permission values are `granted | denied | unknown`.
  `hello` never triggers a permission prompt.
- `state {}` → `{idle_ms, stopped, stop_source, secure_input, speaking,
  listening, frontmost: {name, bundle_id, pid}}`.
- `stop {reason?}` → `{stopped: true}`; emits `stopped`.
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
  max_nodes?: int (default 400), max_depth?: int (default 30),
  interactive_only?: bool}` →
  `{snapshot_id, app: {name, bundle_id, pid}, window: {title, frame},
  elements: [{id, parent, role, subrole, title, value, description, frame:
  [x,y,w,h], enabled, focused, selected, actions: [..]}], truncated}`.
  `id`s are valid until the next `ax_snapshot`. Secure text values are never
  returned. Off-screen and zero-size elements are dropped.
- `ax_at {x, y}` → the element at a point, with its ancestors (same shape).
- `apps {}` → `[{name, bundle_id, pid, frontmost, windows: [{title, frame}]}]`.

### Acting

Every method here obeys the safety rules and returns
`{ok, preempted?, waited_ms?}` or an error `user_active | stopped |
secure_input | not_found | not_permitted | bad_request`.

- `move {x, y, duration_ms?}`
- `click {x, y, button?: "left"|"right"|"middle", count?: 1..3, modifiers?: [..]}`
- `drag {from: [x,y], to: [x,y], duration_ms?, button?}`
- `scroll {x, y, dx?, dy?}` (lines; positive `dy` scrolls content down)
- `key {combo}`, for example `"cmd+shift+t"`, `"return"`, `"escape"`, `"down"`
- `type {text, interval_ms?}`: Unicode text through keyboard events
- `ax_press {id, action?}`: perform `AXPress` (or a named action) on an element
  from the current snapshot; no pointer movement
- `ax_set_value {id, value}`, `ax_focus {id}`
- `activate {bundle_id | pid}`, `open {path | url | bundle_id}`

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
  `{decision: "allow"|"deny"|"timeout", via: "key"|"click"|"api"|"voice"}`.
  Return approves, Escape denies. Blocks until decided. `high` ignores
  `on_timeout: "allow"` and always denies on timeout.
- `overlay.decide {decision}`: resolve the open review from a client (voice).
- `overlay.clear {}`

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

- `trace.start {moves?: false}` → `{tracing: true}`; `trace.stop {}`. While
  tracing, every discrete input event the tap sees that the helper did not post
  itself is emitted as
  `input {ts, kind: "mouse_down"|"mouse_up"|"key_down"|"scroll"|"mouse_move", x?, y?, synthetic, source_pid}`.
  `source_pid` is the posting process (0 for hardware); `synthetic` is true
  when the event did not come from hardware. `mouse_move` is coalesced to at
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
`utterance`, `speak_started`, `speak_done`, `review_opened`, `review_closed`,
`frontmost_changed {name, bundle_id, pid}`.
