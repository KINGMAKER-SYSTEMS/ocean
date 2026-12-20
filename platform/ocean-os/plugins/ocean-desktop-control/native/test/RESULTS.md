# deskd measurements

Mac mini M4, macOS 26.5.2, one 1920x1080 display at 1x. Measured 2026-12-19 23:14.
Release build; Python stdio wire client (`test/deskd_test.py`), so round trips include JSON and pipe hops.
Figures are medians with min/max and run count.

```sh
cd platform/ocean-os/plugins/ocean-desktop-control/native
swift build -c release
python3 test/deskd_test.py --bin .build/release --bench --results test/RESULTS.md            # headless
python3 test/deskd_test.py --bin .build/release --visible --bench --results test/RESULTS.md  # + one on-screen batch
```

## Headless (nothing shown, no input posted)

| capture size | image | bytes | round trip ms | in-helper ms |
|---|---|---|---|---|
| full | 1920x1080 | 281893 | median 55.2 (min 47.8, max 76.2, n=12) | 54.7 |
| 1280 | 1280x720 | 125730 | median 46.4 (min 43.4, max 55.9, n=12) | 46.0 |
| 960 | 960x540 | 78084 | median 43.6 (min 41.6, max 47.0, n=12) | 43.3 |

- `ax_snapshot` of the fixture window: median 9.6 (min 9.2, max 10.8, n=12) ms, 41.0 nodes.
- `ax_snapshot` of Finder (read only, scope `focused_window`, default cap 400): median 6.4 (min 4.6, max 11.2, n=12) ms, 26.0 nodes, truncated=False.
- Same with max_nodes 2000: median 7.4 (min 4.6, max 11.0, n=12) ms, 26.0 nodes, truncated=False.
- `stop` request sent to `stopped` event received: median 0.1 (min 0.1, max 0.3, n=12) ms.

## On screen (one short batch)

- `click` round trip (includes the 12 ms hover pause and 8 ms down/up gap): median 26.4 (min 23.9, max 55.7, n=10) ms.
- Request sent to the fixture's button action: median 28.1 (min 24.5, max 62.8, n=10) ms; last posted event (mouse up) to action: median 1.7 (min 0.8, max 7.3, n=10) ms.
- `wait_settled` (settle_ms 200) right after a checkbox click: waited median 321.5 (min 282, max 366, n=4) ms, settled 4/4. Floor is settle_ms: it returns once a 192 px luma grid is unchanged (two-cell tolerance) for 200 ms.
- Preemption, foreign mouse move posted (deskd-testpost, HID tap) mid-drag to deskd's last tagged event: median 19.3 (min 11.9, max 20.4, n=5) ms.
  deskd stops at the next 8 ms step boundary or sooner (its pauses wake on user input), so most of this is the window server
  delivering the posted event to the session-level tap. The split (`preempt_ms`, tap-seen to last post) was not recorded in
  this run; `test/deskd_test.py` now records it.
- Tap delivery for one foreign click: not reported. This run timed it from the poster's first event (a move about 20 ms
  before the press), so the 35.8 ms it printed was wrong; the harness now times from the press. Trace event to client: 0.5 ms.
- Overlay redraw on the main thread (`draw_ms`): median 0.1 (min 0.1, max 2.4, n=10) ms; request round trip median 0.3 (min 0.2, max 43.5, n=10) ms (window-server compositing not included).
- Time on screen for the whole batch: 7.5 s.

## Capture: cold and warm (added after the first live run)

Measured 2026-12-19 23:40 with `python3 test/coldwarm.py <bin dir>` (start deskd, hello,
optional 1 s pause, then one capture and five more), 5 process starts each, `max_width` 1280, JPEG q0.7, `out: path`:

| case | round trip ms |
|---|---|
| first capture of a fresh process, sent right after `hello` | median 73.8 (min 64.1, max 100.8, n=5) |
| first capture 1 s after start (startup prewarm finished) | median 52.7 (min 49.8, max 59.7, n=5) |
| warm, 1280 wide | median 44.7 |
| warm, full 1920x1080 | median 50.1 |

Before the prewarm (startup fetch of the shareable-content list plus one 8x8 screenshot) the first capture was
median 116.6 ms (n=5) whether or not the client waited. The content list is now reused across captures and refreshed in the
background after 10 s, so no request waits on it.

**The 5000 ms ScreenCaptureKit timeouts in the live run were not a cold start.** Reproduced headless: run one deskd from a
path, replace the binary at that path with a different build, start a second deskd from the same path: the second one's
`SCShareableContent` never answers (and the CGWindowList fallback, which goes through the same service on macOS 26, hangs
too), while the first keeps capturing in 75 ms and a byte-identical copy at another path works. The system keys screen-capture
identity by binary path, so two different builds at one path conflict. During the live run the pilot's deskd ran from
`native/.build/release/deskd` while this worker rebuilt that file. Fixes: deskd now gives up after 3 s and answers
`not_permitted` with that explanation instead of waiting 5 s and then hanging in the fallback; run one deskd per binary path,
and test from a copy (`test/run.sh` does).

## Accessibility time limits (added after the first live run)

Every AX call carries a 0.35 s messaging timeout, set on each element before it is read. `ax_snapshot` walks on its own
thread with an overall budget (`budget_ms`, default 2500, max 8000): the request answers by budget + 250 ms at the latest with
what was gathered, `truncated: true` and `timed_out: true`. If the walk is still blocked inside one AX call it is abandoned
(`blocked_in` names where), and later snapshots of the same app answer at once, empty, with `blocked_ms`, until that call
returns. An app that does not answer at all gives `unresponsive: true` instead of an error. `ax_at` is bounded at 2.5 s.
`stop`, `state` and `hello` run on the reader thread and never queue behind a request.

Headless test `h_ax_hang`: the fixture blocks its main thread for 6 s (SIGUSR1), then `ax_snapshot {budget_ms: 1500}` returned
in 1418 ms (truncated, timed_out, 0 elements); `state` and `stop` answered in under 1 ms meanwhile; the next request on the
same client answered in 20 ms; a second snapshot during the hang returned in 1056 ms (budget 800); after the hang a full
snapshot came back. A real save sheet was not used: it would have taken focus from the person's app.

## Stop hotkey

Not measured as a median. Posting ctrl+option+cmd+. needs a keystroke, and a keystroke goes to the person's frontmost app;
after the owner asked for unobtrusive runs no keystrokes are posted. The hotkey and triple-Escape were verified functionally
in the earlier runs listed below. The latch is set inside the tap callback, so its latency is the tap delivery time above plus
microseconds; the `stopped` event is then written from a separate queue.

## Event tap visibility (trace mode)

- Posted at the HID tap: seen. Posted at the session tap: seen.
- A foreign click from deskd-testpost (CGEventSource hidSystemState) arrived with source_pid = the poster's pid, source_state = 1, so synthetic = true. Hardware events carry source pid 0 and state id 1; that was not produced by an automated test (it cannot press a key or move a real mouse).
- deskd's tap is listen-only at the session level, appended at the tail, so it sees what enters the session from HID and from
  session-level posters. Events posted with `CGEventPostToPid` (or at the annotated session tap) go straight to one process and
  are NOT seen: an assistant that posts per-process is invisible to the trace and to the user-input guard.

## Which tests needed the screen

Headless (fixture transparent and click-through, no overlay, no input): wire protocol and errors, ordering, configure,
stop/resume over the API, expect_pid refusals, accessibility snapshot / press / set value of the fixture, open refusals,
capture and the change metric, wait_settled and watch on the live screen (read only), listen.inject VAD and wav output,
microphone/speech refusals, trace start/stop, socket fan-out and permissions, EOF and SIGTERM shutdown.

On screen (the one `--visible` batch): pointer delivery (click, checkbox, scroll direction, drag endpoints), ax_at hit test,
preemption by a foreign mouse move, trace of foreign clicks at the HID and session taps, overlay drawing and its exclusion
from capture, the review card closed by API.

Visible runs: before the owner's request, about eight full on-screen runs while building (these covered the keyboard paths:
type with exact Unicode, key combos, the stop hotkey, triple Escape, review approve/deny by Return/Escape/click and the
overlay stop control). One stray click from a hand-run smoke test landed at (5,5) and one on the desktop; nothing was opened.
After the request: 1 visible batch(es) of a few seconds each, started only after 10 s of quiet.
