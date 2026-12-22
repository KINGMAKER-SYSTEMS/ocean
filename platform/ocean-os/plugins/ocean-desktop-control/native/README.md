# deskd

The native macOS device helper for the desktop-control plugin: screen capture, the accessibility tree, synthetic pointer and
keyboard input, the overlay, speech output and the guarded microphone paths. It speaks the JSON-lines contract in
`../PROTOCOL.md` over stdin/stdout and, optionally, a Unix socket. Swift, Apple frameworks only, macOS 14+.

## Build and run

```sh
swift build -c release                      # .build/release/deskd, deskd-fixture, deskd-testpost
.build/release/deskd                        # JSON lines on stdin/stdout, logs on stderr
.build/release/deskd --socket ~/.ocean/run/deskd.sock   # also serve a socket (its folder must be yours and 0700)
.build/release/deskd --socket PATH --socket-only        # socket only; stdin is ignored
.build/release/deskd --guard-ms 700 --version
```

EOF on stdin (unless `--socket-only`), SIGTERM, SIGINT or SIGHUP release every held button and key, hide the overlay,
remove the socket and the capture cache, and exit 0. Crash signals release input first, then re-raise.

Run one deskd per binary path. The system keys screen-capture identity by path: if a different build of the same path is
already running, the new process's ScreenCaptureKit calls never answer (see `test/RESULTS.md`). deskd gives up after 3 s with
`not_permitted` and says why.

## Test

```sh
test/run.sh            # release build, then the headless suite on a private copy of the binaries
test/run.sh --bench    # also measure and rewrite test/RESULTS.md
python3 test/deskd_test.py --bin DIR --visible   # adds ONE short on-screen batch (see below)
python3 test/deskd_test.py --bin DIR --visible-review   # on-screen review-card key and busy-timeout checks
python3 test/coldwarm.py DIR                     # cold vs warm capture
.build/release/deskd --selftest-pure             # table-driven checks of the pure safety rules (Policy.swift); no screen, no input
```

`--selftest-pure` exits before the app, the event taps, capture or the overlay start, so it is safe while someone uses the
Mac. `--visible-review` posts Return and Escape only while a review card is open and its swallowing key tap is installed.

The default run is headless: the fixture (`deskd-fixture`) is a transparent, click-through, non-activating panel that is only
read and driven through accessibility, no overlay is shown and no input event is posted. `--visible` waits for 10 s without
user input, shows the fixture small in the bottom-left corner without activating it, and aborts the moment any input arrives
that is not from the test itself; the pointer is put back and everything is closed in a `finally`. Tests that post input only
ever target the fixture, checked by an accessibility hit test first. `deskd-testpost` posts untagged events, so deskd's tap
takes them for the user (preemption, stop hotkey, trace).

## Architecture

- `main.swift`: arguments, NSApplication with the accessory policy (no Dock icon), stdin reader thread, signal handling,
  shutdown.
- `Wire.swift`, `Router.swift`: line reader (4 MB cap), sinks, event fan-out to every client, socket server (same-uid peers
  only, 0600 socket in a 0700 folder). Each client's requests run in order on its own queue; `stop`, `state`, `hello`,
  `overlay.decide`, `speak_stop` and `trace.*` run on the reader thread so nothing queues ahead of them; `overlay.review` runs
  detached.
- `Safety.swift`: a listen-only CGEventTap at the session level on its own thread. Every event deskd posts carries a private
  `eventSourceUserData` tag and is ignored; anything else is the user. It keeps idle time, the guard window, the stop latch
  (API, `ctrl+option+cmd+.`, three Escapes within 600 ms, the overlay's stop control) and the trace stream.
- `Input.swift`: `InputGate`, the only place that posts events. `run()` checks the latch, tap health, guard window, open
  review, permissions and secure input, takes the action lock, and checks again before every event; user input or a stop
  between events ends the action with `preempted`, and every held button and key is released on every path.
- `AX.swift`: snapshots with batched attribute reads, a 0.35 s messaging timeout per element and an overall budget on a
  separate thread, so a hung app returns a partial result instead of blocking; element ids per client; `apps`, `activate`,
  `open`.
- `Capture.swift`: ScreenCaptureKit screenshots that exclude deskd's own windows, a CGWindowList fallback below the overlay,
  scaling, JPEG/PNG, the 32x18 luma change metric, `wait_settled`, `watch`, and a 0700 cache folder swept every 15 s.
- `Overlay.swift`: borderless, click-through, non-activating panels above normal windows on all Spaces: status pill with stop
  control, captions, pointer halo, highlights, plan, and the blocking review card.
- `Speech.swift`: AVSpeechSynthesizer, energy VAD over injected WAV files, and the microphone / Apple recognition paths that
  refuse unless permission is already granted.

## Additions to PROTOCOL.md

All optional; a client that ignores them gets the documented behaviour.

- Acting methods take `expect_pid`; if the window under the point (or the frontmost app, for keys) belongs to another process
  the call fails with `target_mismatch`. Results carry `posted_ts` (click) and, when preempted, `preempt_ms`, `reason`,
  `posted`, `last_post_ts`, `user_input_ts`.
- `window_at {x, y}` -> `{pid, top_window_pid, is_deskd}`.
- `ax_snapshot` takes `pid` and `budget_ms`, and may answer `timed_out`, `unresponsive`, `blocked_in`, `blocked_ms`.
  Empty or null element fields are left out; secure text fields carry `secure: true` and no value.
- `open` also takes `app` (or `name`): an application name looked up in the standard Applications folders, then among
  running apps; never a path. It refuses executables, scripts, installers and URL schemes other than http, https, mailto and
  x-apple.systempreferences.
- The review result carries `effective` (what to do) next to `decision` (which can be `timeout`), and `via`
  (`key`, `click`, `api`, `voice`, `timeout`); `review_opened` carries the button rectangles and `keys_captured`.
  A Return, Escape or click that answers a review does not count as user activity for the guard window; input before the
  card opened, or more than 350 ms after the answer, still does.
- Overlay calls return `draw_ms`. `trace.start`/`trace.stop` as in "Measuring"; `input` events add `ts_from`
  (`event` when the timestamp came from the event itself, `tap` when it is the time the tap saw it).

Trace `synthetic` is true when the event's source pid is non-zero or its source state is not the HID system state. A process
that posts with the HID state from a pid that the window server records as 0 would look like hardware; that has not been seen,
but it is not a guarantee. Events posted to one process (`CGEventPostToPid`) bypass the session tap entirely: deskd cannot see
them, for the trace or for the guard window.

## Permissions

A bare binary has no TCC identity of its own: macOS charges Screen Recording, Accessibility and Input Monitoring to the
*responsible process*, the app that launched it (the terminal, today). Launched by the Ocean daemon or launchd it becomes
responsible for itself and needs its own grants, keyed to its code signature: ad-hoc signing (what `swift build` does) changes
the identity on every rebuild, so sign it with a stable identity or wrap it in an app bundle before asking for grants. The
embedded Info.plist (bundle id `systems.kingmaker.ocean.deskd`, microphone and speech usage strings) is there so a future
microphone prompt does not abort the process. deskd never asks for Microphone or Speech Recognition; `hello` reports their
status and `listen.start` refuses with `not_permitted` until they are granted elsewhere. The one exception is
`deskd --ask-access`, run by the person to set a Mac up: it has macOS show its own prompts for Accessibility, Screen
Recording, Input Monitoring and the microphone, prints what is still missing, and exits.

## Known limits

- Key names map to ANSI key codes; on other layouts letters typed with `key` may differ (`type` sends Unicode and is fine).
- The stop hotkey and Escape are observed, not swallowed: the frontmost app also receives them.
- The microphone and Apple speech paths are written but untested here (not granted on this machine); so is the
  secure-input refusal.
- Capture covers one display per call; the fallback path cannot exclude the overlay if deskd has no overlay window yet
  (it has nothing to exclude then).
- A walk abandoned inside a stuck AX call leaves one thread waiting until that call returns.
