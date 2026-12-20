# ocean-desktop-control — Ocean Tool Plugin (prototype)

## Purpose

Prototype for consent-bound desktop automation on macOS (issue #466): an Ocean agent hands a goal to a local desktop assistant and follows its progress through permission-gated plugin tools. The assistant plans each step with a local model and acts through the accessibility tree, with the person at the screen able to interrupt, stop, and answer every consequential action.

Status: a prototype. One real-app task of the 22 in `bench/tasks/real.json` has passed live (below); the other 21 have not been run live. It has been loaded only into a throwaway, isolated instance of the daemon with a stand-in desktop (tools found through `search_tools`, each call held at the permission gate), never into a running daemon, and CI does not build or test it. Apart from that one task, everything below is verified only by the unit tests and stand-ins listed under Verification.

## Ownership

- `ocean-desktop-control.py` owns plugin JSON-RPC, argument validation, the pilot socket client, event folding into task snapshots, the mapping of pilot errors to tool results, the start hint and output bounding.
- `plugin.toml` owns the model-visible tool contract.
- `install.sh` owns the self-contained install: manifest, entry script, the `pilot/` package (no tests, no caches) and, once built, `native/.build/release/deskd` as `bin/deskd`.
- `test_ocean_desktop_control.py` owns the fake pilot used by the plugin tests; `test_wire.py` owns the real stdio smoke test.
- `PROTOCOL.md` is the wire contract of the helper (`deskd`); `PILOT.md` is the control contract of the pilot. Change a contract first, then the code on both sides.
- `PARITY.md` defines the benchmark's comparison target.
- `native/` (the Swift helper, the only process with device authority), `pilot/` (the Python control loop) and `bench/` (the benchmark harness) are owned by their own sections below.

## Local Contracts

- The plugin is a client only: one short-lived Unix socket connection per tool call (connect timeout 1 s) to `$DESKTOP_PILOT_SOCKET`, else `~/.local/state/ocean/desktop-control/pilot.sock`. The plugin never touches the screen, never calls a model, and keeps no durable state.
- The pilot is a separate process started by the person (`python3 -m pilot serve`). It calls the configured OpenAI-compatible model endpoint itself and reaches the machine only through `deskd`. The direct model call is a known deviation from the plugins-level rule that plugins do not call providers: the plugin process itself makes no model call, but the pilot it fronts does, because the daemon cannot yet pass images to local models. Routing those calls through the daemon is required before this is more than a prototype.
- Three groups of tool names, because Ocean's permission gate is per tool name and a plugin cannot mark a tool read-only. Read-only: `desktop_status`, `desktop_tasks`, `desktop_history`, `desktop_wait`. Acting: `desktop_task`, `desktop_redirect`. Stop: `desktop_stop`, so a user can allow stop without allowing action.
- No tool approves a review (`decide`), clears the stop latch (`resume`), shuts the pilot down, or changes its configuration. Approval and resume belong to the person at the screen. The daemon may auto-approve every tool, so this plugin must never become a way around the assistant's own safety. Tests assert none of those methods is ever sent.
- Every `say` and `continue` carries `source: "agent"`. PILOT.md: agent text is never an answer to a review, is refused with `review_open` while a review is open, and is refused with `stopped` while stopped.
- `deskd` enforces user-input priority, the stop latch, secure-input refusal and the open review card itself; consequential actions (medium and high risk) go to an on-screen review card. The plugin only reports a waiting review and tells the agent to send the user to the screen.
- `desktop_task` refuses in `stopped` and in busy states (`thinking`, `acting`, `paused`, `review`); `idle` and `listening` are resting states. `desktop_redirect` refuses in `stopped`, when no task runs, in `paused` (the person's state: an agent's text must not set the assistant moving again) and while a review is open: the pilot would refuse it, and cancelling what the person is looking at is not an agent's call. When the pilot itself answers `stopped`, `review_open` or `no_review` (a change between the plugin's status check and its request), the tool returns a plain refusal (`refused: "stopped"` or `refused: "review_open"`), never a stack trace. The pilot's person-only refusals `paused` and `waiting_for_person` (an agent cannot lift the person's pause or answer a question asked of the person) are reported the same way. At most 8 `invoke_tool` calls run at once; a further call is refused with `-32000`, except `desktop_stop`, which always runs.
- `say` returns the `task_id`; `continue {task_id, text}` is one call that starts a new task and returns `{turn_id, task_id, parent}`. Events are filtered by `task_id`. Inferring the task id from the first event, then from `status`, is kept only as a fallback for an older pilot.
- Status reads `review`, `last_error` and `stopped_by` from `status`; history and tasks use the `{task_id, entries}` and `{tasks}` shapes. Older loose shapes (bare lists, no review in status) are still accepted.
- Every call returns within `wait_s + 2 s` (`wait_s` at most 25, default 20), well inside the 30 s plugin timeout. `desktop_stop` is bounded to 2 s, never waits for a task, and reports `already`. `invoke_tool` runs on its own thread so a stop is never queued behind a long wait; stdout writes are serialized.
- Results are text followed by one compact JSON line, bounded to `MAX_RESULT_CHARS` (6000). Journal entries other than step, review, review_result, interrupted, error and task_done (model inputs and outputs) are never returned.
- Pilot not running (missing socket, stale socket, refused, timeout, hang-up) yields a clear message with the start command for the directory the script runs from (`cd <dir> && python3 -m pilot serve`, with `DESKD_BIN=<dir>/bin/deskd` in an install that has the helper). Partial lines, garbage lines, unknown events and pilot restarts are tolerated.
- Goals and corrections are at most 2000 characters; arguments are validated against the declared schemas with unknown keys rejected (`-32602`); unknown tools and methods return `-32601`.
- `install.sh` never restarts the daemon, never starts the pilot, and refuses to overwrite a different plugin in its target directory.

## Work Guidance

- Python standard library only; must run on `/usr/bin/python3` 3.9 (no `tomllib`, no `match`).
- Stdout is exclusively JSON-RPC; diagnostics go to stderr.
- Keep names, descriptions and schemas identical between `plugin.toml` and `TOOLS` (the manifest test enforces it), with the group headings in `plugin.toml`.
- The fake pilot mirrors PILOT.md, including the `stopped` and `review_open` refusals; its `legacy` mode keeps the older shapes covered. Change it alongside PILOT.md.
- Tests and manual checks never use the real pilot socket, the Ocean daemon or the real plugins directory. The install test runs a copy of `install.sh` against a stand-in checkout and a temporary `OCEAN_PLUGINS_DIR`.
- Do not run the pilot, `deskd`, the benchmark or `native/test/run.sh` on a machine someone is using: they take the screen, open windows or post input.

## Verification

Run from this directory:

- `/usr/bin/python3 -m unittest test_ocean_desktop_control test_wire` (plugin, fake pilot, manifest parity, install, real stdio wire)
- `/usr/bin/python3 -m unittest discover -s pilot/tests -t . -p "test_*.py"` (pilot against a fake helper and a fake model server on 127.0.0.1)
- `/usr/bin/python3 -m unittest bench/test_bench.py` (benchmark harness)
- `native/.build/release/deskd --selftest-pure` (the helper's pure rules: review keys and clicks, system prompts, what may be opened, a window's folder; shows nothing on screen)
- `/usr/bin/python3 -m unittest discover -s bench/replay -t . -p "test_*.py"` (offline planner scorecard)
- `sh native/test/run.sh` (release build of the helper, then its headless checks against a disposable fixture; needs Screen Recording, Accessibility and Input Monitoring for the launching terminal; it opens a small window and posts input, so run it only when the person is not using the machine)
- `python3 -m py_compile ocean-desktop-control.py` and `sh -n install.sh`

Verified: the plugin against a fake pilot that follows PILOT.md (and its older shapes), the stdio wire through a real subprocess, manifest parity with the live tool list (parsed with `tomllib` when available and a subset parser on 3.9), `install.sh` with and without a built helper into a temporary `OCEAN_PLUGINS_DIR`, and the pilot loop against stand-ins. The review gate has had two independent reviews; each way round it that they found is a test in `pilot/tests/test_safety.py`, and `pilot/tests/test_no_step_cards.py` and `test_no_step_cards_web.py` fail if an ordinary step would raise a review card.

Read-only against the real helper on this Mac (2026-12-20, nothing posted, nothing drawn): `hello` reports Accessibility, Screen Recording, event posting and event listening granted; a Finder snapshot by pid returned 26 elements, 15 with a file path, and the window's folder from its items, in a median 12 ms round trip; a plain command (`pilot/instant.py`) went from request to a validated, rated action in a median 30 ms including the look at the screen. Those are decision times, not the time to a posted event.

Live against real apps on this Mac (2026-12-20, local planner on the shared Studio, text only): `textedit-new-note` (write a note in TextEdit and save it by name into a folder shown in another window) passed its two checks four runs in a row, with no review card, in 14.6, 50.8, 23.1 and 17.9 s. Model replies were 7.4 to 34.9 s of that (4 or 5 replies a run, first word 0.8 to 4.7 s as the Studio's load changed); everything else was about 7 s. Two attempts earlier the same night failed: the first could not tell where the folder was (fixed by reading Finder's path bar and by `goto`), the second because a helper change stopped a Save sheet from being read (fixed by `WindowPolicy`; a probe on the real sheet then read 119 elements in about 40 ms). Four passes of one task is not a benchmark result.

A batch of seven other easy tasks (03:16, once each, 90 s cap) scored 0 of 7, and most of that was the harness: the first task ended on an unanswered question, the pilot took each following instruction as that task's answer or correction, and the adapter counted the replaced task's `task_done` as the new task's, so five of the seven never ran as themselves. Fixed since: `say {fresh: true}` ends an open task, the adapter counts only its own task's `task_done` and cancels any task left open at the end of a run. The one clean signal was the planner writing `key cmd+click 30`, which the parser threw away with the whole line; held-key clicks, keys by name, part-valid lines and `menu "File > Compress"` (helper `menus` / `menu_press`, pressed live once: `File > New` in TextEdit, 2-7 ms) came out of that. Re-run at 03:49 (once each, 120 s cap, text only, Studio busy: model replies 2-8 s at the median, 32 s at worst): 3 of 7 passed (tag two invoices red 59 s, zip a folder 28 s with one action `menu "File > Compress"`, find-and-replace 25 s with three actions). The four failures: PDFs into a new folder (used `File > New Folder` instead of `New Folder with Selection`, then lost the thread), bold a title (selected the title 13 times in a ring because the planner could not see its own selection), rotate a sideways PDF page (text only: it cannot see which way a page faces, so it rotated blind and never saved), and the macOS version (opened Terminal and typed `sw_vers`; the benchmark adapter then approved that high-risk card on the person's behalf, which was a harness fault). Since then: the focused field's selected text is shown to the planner, a ring of repeated moves on an unchanged screen is caught, the prompt carries the Finder and formatting moves and forbids reaching for Terminal, and the adapter declines any high card a task did not expect.

A third run of three of those (04:09) failed all three again and each failure was a defect in how the pilot delivered input, not a planning error. The folder task chose every right move in ten seconds (select three, `menu "File > New Folder with Selection"`, type the name, Return) and the name was typed before Finder gave the name field the keyboard, so the folder kept its default name. The title task typed a size into the toolbar's font-size box through accessibility; the app accepted the focus request without moving the keyboard, so the Return that followed went into the document and replaced the selected title, and the planner then reported success. The version task read the version, switched to the note, and no longer knew the number because nothing carried its own words forward. Fixed and tested since: the helper's `ax_focus` reports whether the keyboard really moved and the pilot clicks into the field or types nothing, keys after a `type N` are held when the keyboard is elsewhere, a `type` after a command waits for a text field, and the planner's last four sentences come back to it.

Fourth run of the same three (04:23) with those fixes: 2 of 3 passed. PDFs into a new folder passed in 42 s with 6 actions (three model replies of 15, 23 and 16 s: the shared host was slow). The macOS version passed in 27 s by the harness clock: About This Mac by menu, then the note, with the version carried in its own words; it then spent a further fifteen steps tidying a duplicate line it had typed and raised one needless 4 s card by marking its own save medium. Bold a title failed with no actions: the planner wrote `click 1 1 1 100` for a triple-click three times running at temperature 0 and the pilot gave up. Counting every live run so far, six different easy tasks have passed at least once (new note 4 of 4, tag, zip, find-and-replace, PDFs into a folder, macOS version) and two have never passed (bold a title, rotate a page). No task has been timed against another assistant.

Added after that run and checked live on a scratch note: `select "text"` (the helper's `ax_select_text`, 17 ms in TextEdit, refuses text that is absent or there twice), and the live confirmation of the title bug: `ax_focus` on TextEdit's font-size box answers `focused: false` while the keyboard stays in the document.

Fifth run (04:35), all eight easy tasks once each under a two-minute cap: 4 of 8. Passed: bold a title (all four commands in one 0.9 s reply, checks green 2.3 s after the request), find-and-replace (47 s), new note (59 s), zip a folder (108 s). Failed: PDFs into a new folder and macOS version ran out of time waiting for the model (replies of 50, 41 and 43 s); tagging pressed a row in the tag list and never closed the box, which is what applies the tag; rotate a page pressed the same thumbnail four times, then rotated one way without seeing the page, and never saved. No review cards were raised. The shared model host was busy throughout: of 30 replies, 15 took over 10 s and 6 under 3 s, median 10.5 s, worst 50 s, first word median 3.8 s and 27 s at worst, writing speed between 2.5 and 206 characters a second. The note task was finished at 59 s but the planner then wrote "# Goal Achieved" and a report in place of `done`, and the pilot read it until the cap. Fixed after this run and tested offline: that report is now the done command and a reply of prose only is cut off; a planner's medium mark on a plain save raises no card; the Finder tag steps were worked out live on two scratch files (Add Tags, type the colour, Return twice) and are in the planner's know-how.

Sixth run (04:57), the same eight with those fixes, when the model host was quiet: 7 of 8. Times to green checks: bold a title 2.5 s, tag two files 8.0 s, find-and-replace 12.3 s, zip 12.9 s, new note 18.4 s, macOS version 22.3 s, rotate a page 36.4 s (it rotated left without seeing the page; the right way round was luck). Of 85 replies the median was 1.8 s, 57 were under 3 s and 7 over 10 s. No review cards. Two honest marks against the passes: after the tag was on at 8 s the planner could not see it in the list and kept reopening the tag box until the two-minute cap, and the checklist task took 46 s to say done because it went back to fix a missing space. The one failure, PDFs into a new folder, was the pilot: Finder edits the new folder's name in a field that is not in the window's element tree, the list showed no focused field, the planner typed at the row, the pilot pressed the row, which ended the edit, and the folder kept its default name through 40 steps. The owner also used the mouse twice during that task. Fixed and checked live on a scratch folder: the helper reports the field that has the keyboard, and typing at the row or the field goes in at the keyboard.

Not verified: the other 21 real-app tasks live, any comparison with another assistant, vision or voice live, whether Finder list rows report `AXURL` on this macOS (desktop icons do), reading a Finder window's folder when its path bar is hidden and the folder is empty (the disk lookup by name is the fallback), the helper's on-screen review-card checks (`--visible-review`, written, not run), loading by a running Ocean daemon, any CI build, and whether a copied `bin/deskd` keeps its macOS permission grants.

## Native helper

Owned by native/README.md

## Pilot

Owned by pilot/README.md

## Benchmark

Owned by bench/README.md

## Child devlog Index

No child devlogs.
