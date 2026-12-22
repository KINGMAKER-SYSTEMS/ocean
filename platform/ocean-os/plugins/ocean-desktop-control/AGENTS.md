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

Re-run of the folder and tag tasks after the rename fix (05:27, model host quiet): 4 of 4, in 5.3 to 6.5 s each, no review cards. Caveat that changes how every earlier easy-task pass should be read: until this point the planner's instructions carried recipes written for those very tasks (new folder from a selection, tagging, formatting a title, where the macOS version is). Those passes show the input delivery works; they do not show the planner can work an app it was not coached on.

Change of direction on the owner's instruction (2026-12-20): general skill in any app, no per-app or per-task recipes. What replaced the recipes, all app-agnostic: `find "words"` (the app's own menu commands by meaning, `pilot/discover.py`: 315 of 316 realistic requests in the top three across 13 real apps' menu trees, about 1 ms a search); the system search panel (cmd+space), which the pilot could not see before because it takes the keyboard without becoming frontmost (now a look shows the panel and names the app behind it; checked live, panel read in about 20 ms); elements by name (`press "7"`); a "what changed" readout on every look; and a notebook that learns only from verified outcomes (`pilot/notebook.py`). The recipes are gone from `pilot/prompts.py`.

Free-form requests with no tip behind any of them, live, model host quiet (05:47 and 05:59, once each, fresh state): open the app that shows installed fonts (6.0 s, pass); macOS version (7.1 s, correct); 1847 x 23 in Calculator (first try failed: with the list renumbering as the display filled, the planner sent digits to the wrong keys three times, and replies of nine commands were thrown away whole; after names, a 12-command limit and running the head of a long reply: 42,481, correct, 9.3 s); a new TextEdit document in italics (7.6 s, right, but it also saved the document unasked, as `Untitled 5.rtf` in Documents, which was moved to the Trash by hand; the instructions now say to do what was asked and stop); trackpad settings (47.8 s and 21 steps of wandering before it said, correctly, that this Mac has no Trackpad pane); the app that shows memory per program (2.7 s, pass); the first meaning of a word in Dictionary (7.6 s, right, slightly shortened). Model replies were 0.5 to 1.2 s. Seven of eight outcomes right; these are eight single runs, not a score.

Hard tier (`bench/tasks/hard.json`, `bench/HARD.md`): 33 multi-step tasks across 22 apps judged on the end result, 22 for development and 11 held out in eight apps no dev task touches. Its checkers pass their own tests on hand-built good and bad results; none had been run live when this was written, and several depend on what real exports look like (listed in HARD.md). Tasks that write into Notes, Reminders or Calendar are left out unless asked for: their scratch items sync to the owner's other devices while a run lasts.

Local screen-pointing models on this Mac (2026-12-20, Ollama, one loaded at a time, 156 targets from 12 recorded screens, `bench/grounding`): Holo2-4B hit 37.8% and GUI-Owl-1.5-8B 39.1% of estimated element boxes (rows about 65%, buttons about 30%); Qwen3.5 4B and 9B hit 20% and 23% on 60. Holo2 answered in a median 0.7 s on a screen it had seen and 6.7 s on a new one (GUI-Owl 2.5 s and 11.1 s). The boxes are estimates from element centres, so hit rates are lower bounds, and nothing was scored on a drawn canvas. Consequence: no local screen model is the pilot's eyes for every step; one is wired in only as a fallback (`--sight-url`, `--sight-model`, `--sight-family`) for a named thing the element list does not show. That path passes its tests against a fake screen model and has not run live.

The small local models as the planner (same day, 53 real screens from the free-form runs, text only, this Mac): Qwen3.5-4B gave a runnable reply on 40 of 53 in a median 2.2 s; Qwen3.5-9B on 33 of 53 in a median 4.0 s. Both sent Calculator digits to the wrong keys and one reported a wrong product. The shared Studio planner answered the same screens in 0.5 to 1.2 s and got them right, so it stays the planner; a small model on this Mac is neither faster nor better. Most of their unreadable replies copied the bracketed form the action history prints (`press [13] "4"`), which the parser now reads as the named press.

After the trackpad wander: every look now says so plainly when the last reply changed nothing at all, long tasks are reminded how many steps they have taken, and the instructions say to stop after looking two different ways. Not yet re-run live.

First hard-tier runs on the real apps (2026-12-20 06:12 and 06:28, dev split, no notebook, the shared planner, nobody stepping in, one run each). First batch: 2 of 4. Activity Monitor process id and memory into a file passed in 65 s (19 actions); hex colours to red, green, blue passed in 28 s (8 actions, almost certainly worked out in its head rather than in Calculator's programmer mode: the check reads only the file); combining three memos failed (1 of 4 checks); tidying a downloads folder failed (0 of 3, cut off at 44 steps after 63 s). Second batch after the first fixes: 0 of 4. The step limit was still 40 because the command line's own default overrode the new one, which cut the memos task at 42 s and the downloads task at 52 s, both mid-way. Merging PDFs and de-duplicating photos each went to Terminal, where the shell command was declined and that ended the task. `open "chapter-1.pdf"` failed four times because `open` only took an app. In the downloads task `"Downloads"` matched the sidebar entry rather than the folder row, twice taking the window to the owner's real Downloads folder; it noticed from the window's location and went back, and nothing there was changed (checked: folder untouched since 01:46). In the memos task it could not see whether its headings were bold, and retyped the document three times.

What changed in answer, all general: the step limit is 150 in one place; a list row answers to its first column, so a sidebar entry and a file row of one name are two things and the planner is asked which; `open` and `activate` given a file or a window open it (a double click on its row, its path in the folder shown, or the app's Window menu); a text area's bold, italic, underlined and resized runs are read by the helper (`styles`) and shown to the planner as a `formatting:` line, and a change of formatting alone counts as a change; a declined step no longer ends the task (see PILOT.md, "After a no"); typing at a shell prompt nobody asked for is high; every reply's parsed commands are journalled; the bench cleanup quits any app a task launched and closes unsaved windows it made. Not yet re-run live. The styled-text reading has only its pure tests: whether TextEdit answers it is not checked.

Third batch (2026-12-20 06:50, the same two failing tasks, with the fixes above): 0 of 2, and it did harm outside the scratch folder. Combining memos failed 1 of 4: files opened by name and the `formatting:` line was there on every look (TextEdit answers the styled-text read), but `select "Kitchen rota"` could not say which of two places it meant, the planner marked a plain `select` `!high` (a needless high card, denied by the harness), and `key cmd+a ; key delete` was held back behind the same `cmd+a` every reply until the loop guard asked a question nobody was there to answer; the task sat idle to the 240 s cap. Tidying downloads failed 0 of 3: the planner marked `key cmd+shift+n` `!high` (card, denied), its first drag of five selected files onto the Images folder did nothing, the second moved all five, and it then read the unchanged "0 items" on the folder row as failure. It selected everything and double-clicked the Images row, which is one of the selected rows, so Finder opened every selected item in its default app: three documents in TextEdit, `clip.mov` in QuickTime Player, `backup.zip` in Archive Utility (an error alert), `installer.dmg` attached as a disk (a "not readable" alert, which the helper rightly treated as a system prompt and stopped), and `song.mp3` into the Music app, which copied it into the person's real music library. The harness's cleanup closed none of that; it was cleaned by hand (the image detached, the alert dismissed, the two apps quit, the windows closed). The copy in the music library was left for the owner to remove.

What changed in answer, all general. In the pilot: a double click on one of several selected rows first selects that row alone, so only the item the planner named opens, and opening four or more selected items by key is a medium card; a planner's own `!high` or `!medium` is dropped on kinds of action that change nothing (`select`, `scroll`, `wait`) and on keys that only select, copy, search or start something new and empty (it is kept on everything else, `key cmd+s` and `key return` included); `select "words" 2` picks the second place the words are and the refusal says so; a risky step held back mid-reply is held back once, and reaches its card when it is sent again even behind the same harmless step; a drag from one element onto another holds before it moves and rests on the target before it lets go (`hold_ms`, `dwell_ms` in the helper), its history line names the destination, and the next look says in one line whether the dragged rows left the list; a list row and the name field inside it are reported once in "Appeared" and "Gone". In the bench: cleanup closes scratch documents in every app, closes Finder windows that are new since setup before the folder is removed (Finder reports no folder for a window here, so they are matched by title, position and size against the windows recorded at setup), quits apps the task launched (forced only when nobody touched the Mac during the task), detaches disk images attached from the scratch folder, and records, never deletes, anything created during the task under the person's Music media folder, Desktop, Documents or Downloads; a question nobody answers ends the run after `--ask-grace` seconds (default 10) with `ended_by: "asked"`, scored by the normal checkers.

Fourth batch (2026-12-20 07:21, the same two tasks, after those fixes): 1 of 2, no review cards, nothing left behind and nothing created outside the scratch folder. Combining memos passed 4 of 4 in 40 s (21 actions): files opened by name, the headings made bold with `select`, saved into the bench folder with `goto`. It never said `done`: three replies in a row were a sentence saying the work was finished with no command, so the pilot asked a question and the run ended on `--ask-grace`; the pass is the checker's verdict on the files. Tidying downloads failed 1 of 3: every file went into the right folder in 29 s with three drags, then `press "Compress "Images""` could not be read (a quote inside the name) and, once read, did not match the menu's curly quotes; the compress step never ran. Four other replies were dropped because the planner wrote drags the way the history now prints them (`drag [29] "contract.pdf" to [33] "Documents"`), which the parser did not accept. The first look after each drop came about 200 ms later, before Finder had redrawn the list, so the new outcome line said "moved nothing" when the files had moved; in this run a dropped reply happened to cover the gap. The same thing explains the "first drag did nothing" of the third batch.

What changed in answer: a quote ends a quoted name only where a name can end (before a space, a semicolon or the end of the line), and names match whether their quotes are curly or straight; a drag is read by number, in the history's own form, or by names alone, and a name stands when its number has moved; after a drop onto a list row the pilot waits up to 2.5 s for a dragged row to leave the list before it looks; the note after a reply with no command says how to finish (`done "..."`).

Fifth batch (2026-12-20 07:28, downloads and the PDF merge): 0 of 2. Downloads (1 of 3, 124 actions, 200 s): the same planner on the same task took a different route from the fourth batch (copy and paste instead of a drag, which duplicated the pictures), lost track of the folder it was in, and ended with `done` claiming a zip it never made. On top of that a dozen drags were dropped as "not found again": a click on a half-visible row scrolls the list, every row moves more than the 6 points the re-find allowed. PDF merge (1 of 3, 4 actions): cut short at 13 s by "I keep trying the same thing", because the command identity ignored what was opened, so opening five different files counted as one command five times.

What changed in answer: a list row is found again by its full text when the list has scrolled or re-sorted (only rows; a button elsewhere is still another button); a command's identity includes what it opens, activates or drags onto.

What the fifth batch says about the planner: asked for an up-front plan for five hard goals, with and without 12 s of thinking, it gives the same wrong Mac know-how (copy and paste to move files, invented Automator actions). The gap is knowledge of the Mac, not the shape of the loop. Given Apple's own help text for the task it plans the PDF merge correctly (thumbnails, drag the PDF into the sidebar, delete the blank pages). The help index for every Apple app (92 books, Logic Pro and Numbers included) is already on the Mac under the user's help cache; the step text is on Apple's support site by topic id. `pilot/helpbook.py` and `pilot/guide.py` (built, off by default behind `--help-lookup`; see `pilot/HELPBOOK.md`) reads that.

Not verified: the fixes after the fourth batch on the real apps, the one-row double click and the forced quit and disk-image detach in cleanup (unit tests and fakes only; the slower drag and drop and the window cleanup did run live in the fourth batch), the hard tier beyond those three batches, the other 14 easy real-app tasks, the easy tasks again without the recipes, any comparison with another assistant, vision or voice live, whether Finder list rows report `AXURL` on this macOS (desktop icons do), reading a Finder window's folder when its path bar is hidden and the folder is empty (the disk lookup by name is the fallback), the helper's on-screen review-card checks (`--visible-review`, written, not run), loading by a running Ocean daemon, any CI build, and whether a copied `bin/deskd` keeps its macOS permission grants.

## Native helper

Owned by native/README.md

## Pilot

Owned by pilot/README.md

## Benchmark

Owned by bench/README.md

## Child devlog Index

No child devlogs.

### Sixth and seventh live hard batches (2026-12-20), and what they changed

Both batches were 0 of 2 (hard tier so far: 3 passes in 18 cold runs). What the journals showed, and the general fix for each, all unit-tested and none yet proven live:

- It read nine documents, found the three right ones, then forgot and started again: it now keeps its last twelve sentences in view, not four (`SAID_KEPT`).
- A reply that described the next step in words and stopped was asked for again from scratch and came back word for word. Two changes: its own reply is shown back to it once (`Task.unread_reply`), and a short second call writes the command for what it said (`Pilot._restate`, `prompts.restate_system`; 8 of 10 real ones in 0.5 to 1.2 s). What the second call writes is parsed, checked and reviewed like any reply.
- A false `done`: a task that took eight looks or more is asked once, with time to think, to match each part of the goal to the screen (`Pilot._check_done`, `prompts.DONE_CHECK`). Replayed on two real endings it confirmed the finished one and went to look at the unfinished one.
- The planner does not know the Mac. `pilot/guide.py` has it write the help-article titles it would look for, finds candidates in this Mac's own help books (`pilot/helpbook.py`), has it pick, and shows it those steps with the goal. On six goals across Preview, Finder, Logic Pro, Numbers and QuickTime it picked the right articles in about a second. Text is the copy already on this Mac unless `--help-fetch` is given.
- Still open: Finder's content search finds nothing on this Mac because Spotlight indexing is off, and the planner then opens Terminal to grep, which stops at a high review card. Turning indexing on is the owner's call.


### Eighth to twelfth live hard batches (2026-12-20): what was measured

Hard tier after these: 6 passes in 40 cold runs, one run per task, no notebook. None of this is a comparison with Skydive yet; that baseline has not been run.

| Batch | Setup | Result |
|---|---|---|
| 8 | text planner, help books | 1 of 2 (Downloads tidy-up in 30 s; PDF merge 2 of 3 checks) |
| 9 | text planner, help books | 1 of 7 (reset code from a web page into a note) |
| 10 | + a local pointing model (Holo2-4B) for what the element list cannot show | 0 of 5; each pointing call took about 6 s |
| 11 | text planner reasoning before every reply (`--think-always`) | 1 of 5 (three memos into one formatted document); replies 4 to 5.5 s instead of about 1.5 s; the tidy-up that passed in batch 8 failed |
| 12 | GUI-Owl-1.5-8B (Q4 GGUF, local Ollama on an M4) acting from screenshots (`--mode vision --vision-style owl`) | 0 of 3; about 24 s a step with one earlier screenshot replayed, 11 s with none |

What changed in the code because of them, all unit-tested:

- Static text is shown whole up to 260 characters within a budget per look, and the text of a page or PDF is kept across an app switch (`observe.READING_MAX`, `loop._keep_text`).
- A double-click on a list row waits up to five seconds for the window in front to change (`Pilot._await_window`); it has no unit test yet.
- A `done` with nothing done and no summary is checked against the goal, and the second pass that writes a command for a prose-only reply may not end a task.
- `pilot/owl.py` and `--vision-style owl`: GUI-Owl as an acting model, in its published format. `--owl-image-turns` sets how many earlier screenshots it is shown.

What the runs say about the models, as observed:

- More reasoning time does not help this text planner. It still cannot act on what the accessibility list does not show (spreadsheet cells, an image canvas, PDF form fields).
- The local pointing model is right about plain targets but too slow per call on this Mac to use on every step.
- GUI-Owl acting alone answered in its published format and chose plausible steps, but toggled a menu open and shut seven times, renamed the wrong file, and never finished a task in the time allowed. Its published 52% is for Linux desktops at full resolution; nothing here supports that figure on macOS at 1280 wide.
- In batch 11 a Finder window for a folder outside the test area came to the front mid-task (not opened by the pilot). The pilot dropped the pending drag because its target was no longer there, sent no input to that window, and nothing in that folder changed.

### Thirteenth and fourteenth live hard batches (2026-12-20): the planner was blind and its hands were wrong in spreadsheets

Hard-tier tally after these two: 6 passes in 48 runs, cold, one run each. No pass came from them; the causes they exposed are fixed and re-running.

- Batch 13 (the helper now asks each app for its full accessibility tree): 0 of 5. Numbers shows its table cells only to a client that asks, as VoiceOver does (`AX.askForFullTree`, once per app, withdrawn at helper exit). With cells visible the sales chart reached 2 of 3 checks and all four invoices were read correctly.
- Batch 14 (cells named by place): 0 of 3. Sales chart 2 of 3 again, this time with the exported PDF right and the chart check missed.
- A probe on a scratch sheet settled why filling failed. Numbers accepts the accessibility press on a cell and selects nothing; a real click selects it, and one typed block with tabs and returns then fills the rows exactly. Once its table has the keyboard, Numbers also drops the header row from its cells, so rows are now counted from where the columns start.
- A cell is listed as `B3: text` or `A6 (empty)`. Only empty cells next to what is filled are listed; any other is still reached by place (`click "D9"`, `Observation.extra`).
- A web table lists every cell twice (under columns, then rows); it is now listed once, by row, and its rows are kept with the page's text when the window changes. Before this the planner went back and forth between the browser and the sheet eleven times because the table was never carried over.
- The risk gate read "Empty column headers" in a table style's name as the Empty command. Empty in front of the thing that is empty is now a describing word; Empty, Empty Trash and similar still stop. This change went to an outside review.

Benchmark faults found in the same batches, both mine:

- Numbers saves a new document into iCloud Drive on its own. Batches 13 and 14 left four test sheets there (created 09:25 to 09:46). They were closed through the app's own prompt and moved to the Trash; nothing of the owner's was in that folder besides his four documents from 2025, which were not touched.
- An app holding such a document does not quit politely, was forced to quit, and brought every one back at its next start, so a task could begin with an earlier task's sheet on screen (the invoice task did). Teardown now closes and discards documents created during the task by an app the task launched (`ax-close --born-after`, only when nobody touched the Mac), and the audit watches iCloud Drive.

Open decision for the owner: a stronger brain. The choices are a larger local model on a faster machine, or a hosted model as the planner with these local hands; neither has been tried and both need his say-so.

### Fifteenth and sixteenth live hard batches (2026-12-20): apps that accept a request and do nothing, and replies thrown away

Hard-tier tally: 6 passes in 52 runs, cold, one run each. Batch 15 was 0 of 4. Batch 16 is void, not failed: a macOS privacy prompt was on screen and the helper refused all input, as it should. The fixes below pass their tests and are not yet proven live.

- The prompt ("bash would like to access data from other apps") was traced in the system privacy log to the machine's own long-running Ocean daemon, not to this plugin or the benchmark. Only the person answers a system prompt; nothing here touches it.
- Batch 15 causes, all general: the element list was capped at 120 and the helper walks breadth-first, so a table's deeper cells were cut before sidebar chrome (cells no longer count against the cap); a bare `type` after choosing a cell was held back because no text field takes the keyboard in a table (`Observation.keyboard_in_table`); a PDF form field accepts the accessibility press, focus and value and does nothing, while a real click opens an editor over it (`keyboard` in the helper, `_editor_over`, press and type fall back to a real click and real keys, and `ax_set_value` now reads the value back as `applied`).
- A count over the last 45 journals (1418 steps) put "reply with no command" first, 49 times. Most were not bad syntax. `prose_lines_max` was 4: a reply was cut after four lines without a command, and the planner sorting a table on paper wrote the same list again until the task ran out. It is now 40, `max_tokens` 500, and the lines before a command are kept and shown back on the next look (`working_of`, "Your working from an earlier reply"). Replayed offline on 16 recorded screens that had ended without a command, 15 now end in one. That replay is stateless and is not a live result.
- Also accepted now, because planners write them: `1. click 12`, `double-click 23 "Name"`, `click on 12`, `<key return>`, a trailing HTML comment, `done - what was done`. `press return` stays a sentence, as the safety tests require.
- A row is still the same row when its other columns change (a folder's date moves on when a file is dropped into it): matched by its first column when exactly one row has that name. `open "details.txt"` opens the one file of that name in a folder the task has seen.
- The risk gate's Empty rule was narrowed after outside review: only parts of a table (column, row, cell, header, footer) make Empty a describing word. A click on a cell is dropped when a control or dialog covers it.

Benchmark changes: the audit no longer walks iCloud Drive (other apps' data; reading it can raise a privacy prompt, and it changes when another device syncs); it now notes any top-level name that disappears from the real Desktop, Documents or Downloads during a task. Reason: in an earlier folder-sorting run the planner pressed the sidebar's Downloads and looked at the real folder four times before going back. The journal shows no action taken there. A scratch folder named like a real one is a hazard the task set still has.

### Seventeenth live hard batch (2026-12-20): two folders with one name, and a helper process that claimed the front

Hard-tier tally: 8 passes in 57 runs, cold, one run each. Batch 17 was 2 of 5: the sales chart task passed for the first time (3 of 3 checks) and the folder-sorting task passed (28 actions, 53.9 s). The fixes below pass their tests and are not yet proven live.

- Web table to sheet, and invoices to sheet: the planner did the work correctly (eight rows read from Safari, typed sorted into Numbers; four invoices read from four PDFs) and both failed at the last step. The export panel opened in the previous task's folder, which has the same name as this task's ("Bench"), and a panel shows a name, never a path. Both CSVs were written there; the planner saw no file where it expected one and exported again, five times. General fix (`pilot/panels.py`): the pilot compares the panel's file list with the folder of that name the task knows and says so before the save; after any Save or Export in a file panel it reads the disk and says where the file went, or that none was written.
- The invoice task also read one amount wrong (two invoices given the same amount). Not fixed: it read four PDFs in four looks and carried the numbers in its own notes.
- PDF form: after a real click in a form field macOS reported `AutoFillPanelService`, a background process with no window, as the frontmost app. The pilot saw no window and no elements, typing was refused, and the task ended in an ask. The helper now treats a non-regular process with no window as not in front and names the menu-bar owner (`FocusPolicy.menuOwnerIsInFront`, `AX.frontApp()`); looks, the keyboard check and the input target check agree.
- Text kept from other windows had grown to about 4,000 characters of Finder sidebars and file-panel lists, placed ahead of the current window's elements. Kept text is now reading matter only: no file panels, no folder windows, a repeated line once, 3,600 characters at most.

Benchmark faults found in this batch, both fixed: a test window with a sheet or alert still attached could not be closed, the app was then forced to quit and brought the window back for the next task (the invoice run began inside the previous task's document); and a document the task saved under a name outside the scratch folder stayed on disk unreported. Teardown now presses Cancel on attached sheets before closing, and the audit notes such a file (it never deletes it). One test spreadsheet was left in the person's iCloud Numbers folder by this batch and was moved to the Trash by hand.

### Eighteenth live hard batch (2026-12-20): four of six, and two more general gaps

Hard-tier tally: 12 passes in 63 runs, cold, one run each. Batch 18 was 4 of 6: web table to sheet (2 of 2), PDF form (1 of 1, 9.9 s), combined memos (4 of 4, 46.7 s) and hex colours in Calculator (1 of 1, 37.6 s). The save-panel check, the frontmost fix and the trimmed kept text from batch 17 are now proven live on the tasks they were written for. Nothing was left outside the scratch folder.

- Invoices to sheet failed on one made-up row. The export now lands in the right folder. The first invoice was read and then lost: the planner said "I have INV-1041 data" without writing the figures, and the kept-text rule dropped the PDF's four lines as too short (under 200 characters with no table). Two windows later it typed a date and an amount that were on no screen. A window on a file is now kept however short it is.
- Collect by content failed because Finder's content search returns nothing on a Mac whose Spotlight index is off; the planner then typed `grep` into Terminal, which is a high card and was denied. New general command `search "words"` (`pilot/search.py`): file names and the text of plain documents (txt, md, csv, html, rtf, docx and the like), read from the disk under the folder in front and the folders the task has been in, with what could not be read (PDF, Pages, Numbers) said rather than counted as a miss. It touches nothing. In an offline replay of the recorded first look the planner now chooses it.
- Open design question, in review: whether a plainly read-only shell command may be a medium card instead of a high one when the person's own words ask for the Terminal. A written proposal and an implementation on a side branch exist; it is not merged into this branch and needs a second outside review first.

### Nineteenth live hard batch (2026-12-20): two of seven, and the planner's choices were the cause

Hard-tier tally: 14 passes in 70 runs, cold, one run each. Batch 19 was 2 of 7: invoices to sheet (2 of 2, 46.2 s; the kept-text fix from batch 18 held) and the reset code on a web page (1 of 1, 75.0 s). Nothing was left outside the scratch folder. The five failures were choices, not hands:

- Collect by content: the planner did not use `search`; it used Finder's search field, which lists nothing with the Spotlight index off, then lost its way moving files. A search showing in a Finder window is now answered from the disk in the next look, once per query (`_finder_search_seen`).
- Merge chapters: after nine steps a reply said what it still had to do and then `done` with nothing in it, and that ended the task as finished. A `done` with nothing said is now checked against the goal like a long task's `done`.
- Process id into a file: both figures were read correctly, then typed into a new rich-text document instead of the file the goal named, which was in the folder in front. The save made an empty `.txt` and an `.odt` beside it. Not fixed as such; see planning below.
- Duplicate photos: the planner went to Terminal to compare files; the card was denied; it sent the same line again and the task ended. A declined step sent again is still refused without asking the person twice, but the planner now gets one more reply, with thought, to find another way.
- Crop to the blue panel: the planner cannot see pictures in the run configuration used (no sight model). Open.

Planning before the first step (`_plan_first`, on by default, `--no-plan` to turn off): a goal of twelve words or more is thought through once, with the first look in hand and reasoning on, before anything is done: what is already there, up to eight steps, what done means. The plan joins the goal text for every later look and is shown on screen; the person's correction drops it. Replayed offline on the recorded first looks of the five failures it took 3 to 7 s and chose `search` for the collect task, opened the existing file in the process-id task and stayed out of Terminal in the photos task. That is first-move evidence only; batch 20 is the live test.

The read-only Terminal rule is implemented on the side branch and is not merged. Its author found it would almost never fire on a real window (the helper cuts text values at 500 characters, so the prompt check fails) and that the planner prompt's own `!high` rule cancels it; and it has two unanswered bypasses (a symlink planted in a downloaded folder, and a shell left sitting in a private folder). It stays parked until those are closed and a second outside review has run.

### Twentieth live hard batch (2026-12-20): three of seven with planning on; the planner loses its place

Hard-tier tally: 17 passes in 77 runs, cold, one run each. Batch 20 ran with planning before the first step: 3 of 7. Process id into a file passed for the first time (the plan named the existing file and the planner opened it); combined memos (4 of 4, 34.5 s) and tidy downloads (3 of 3, 38.0 s) passed again. Planning took 4.1 to 12.5 s per task, so first actions came at 5 to 7 s instead of about 1 s. Nothing was left outside the scratch folder.

- Collect by content, 0 of 4: `search` was the first move and found the three files. The planner made the folder, then no longer knew which files they were, and searched seven more times, each time losing its place again; it also took a selected row for an opened folder. What a search found is now kept with every later look.
- Merge chapters, 1 of 3: it found Preview's Insert Page from File, built the five pages and removed the blank one, but did the work in chapter-1 itself and pressed save before Save As, so a chapter file was changed.
- Hex colours, 0 of 1 (passed in batch 18): every number was right, but it could not put the cursor at the end of a line, retyped the whole file, and dropped the first line's label.
- Duplicate photos, 0 of 1: it went to Terminal again; the card was denied; nothing was moved.

The pattern across batches 19 and 20 is the planner's judgement over many steps, not the hands: it reads the right things and then forgets, misreads where it is, or picks a route the goal forbids. Batch 21 measures whether letting it think before every step, not only before the first, changes that.

### Looking at pictures with a local model, and two live runs of the crop task (2026-12-20)

Batch 21 (thinking before every step) was interrupted twice and has no result. The work since is the planner's blindness to pictures: in batch 19 it said "I need to see the image" eleven times on the crop task and never cropped.

`look` is a planner command. The pilot captures the front window, asks a local screen model on this Mac what is drawn and where, and gives the places back as 0-1000 screen pairs that `click X Y` and `drag X1 Y1 to X2 Y2` act on exactly. Measured offline with a Qwen 3.5 9B vision model, thinking off: a large described region comes back within about 1% of its true box; about 1.5 s on a cached image and 5 to 6 s on a new 860 px one.

Crop and annotate, live, three runs (the checker's score, then what happened):
- Batch 19, no sight: 1 of 4. Never cropped.
- First run with `look`: 0 of 4. It found the panel, dragged across it and cropped at 33 s, wrote the red label, resized to 600 wide and exported a JPEG that is correct to the eye. The export went to an earlier run's folder of the same name (a killed batch had left a Preview window on it), the original was overwritten when the planner closed its window (Preview saves in place), and a Save the planner itself marked high was denied and then done with Return. Each look took about 10 s and four of eleven were the same unchanged picture.
- Second run, after the fixes below: 0 of 4. Looks took 5.0 and 5.2 s. It cropped at 23 s, then wrote "let me look at the image" five times with no command, and the second pass had no `look` to turn those words into, so the pilot asked what to do and the run ended at 54 s.

Merge chapters in the same batch: 2 of 3 (batch 20: 1 of 3). It duplicated chapter-1 before working, so the chapter files stayed as they were; the page order in Book.pdf was still wrong.

What changed, all general:
- A no is to the control. After a declined step, the same control under a new number, a click on it, or Return, Enter or Space while it is on screen is refused without asking again; Return in a text area is still a new line. This tightens the gate; nothing in it was loosened.
- A look sends an 800 px picture, and an unchanged picture asked about again is answered from the first look.
- A Save by Return in a file panel is checked on the disk like one by its button.
- The planner is told that document apps write changes into the open file on their own, and to start with File > Duplicate when the original must stay.
- With sight on, the second pass on a reply with no command can answer `look`.
- The bench closes windows an earlier, killed run left open on scratch files before a task starts.

Hard tier after these runs: 17 passes in 80 cold runs. No Skydive baseline has been run.

### Batch 25 (2026-12-20): the planner had been shown only its last six steps

Replayed against 30 recorded single screens, the planner gives a command in about half a second (median 530 ms, worst 1.1 s) and its moves are mostly sensible; the replay grader is out of date (it does not know `goto`, which accounts for 10 of its 14 misses) and has not been fixed, so there is no clean accuracy figure. Single steps are not where long tasks fail.

Each look carried only the last six actions. In a task of 30 to 45 steps everything earlier was gone, which matches what was seen: a folder made and then the files found for it forgotten, a picture cropped and then cropped again. Every look now carries the task's earlier steps, one short line each, oldest first, repeats folded, at most 36 lines (the first eight and the newest); `--earlier-steps 0` turns it off.

Live, one run each, same flags as batch 23 plus this change:
- Collect by content: 4 of 4, pass (batch 20: 0 of 4; batch 23: 2 of 4). 160 s, 54 steps.
- Hex colours: pass (batch 20: fail). 86 s.
- Process ID into a file: pass (passed before). 24 s.
- Merge chapters: 2 of 3, fail. The page order in Book.pdf is still wrong.
- Crop and annotate: 0 of 4, fail. It cropped at 45 s, could not tell that it had, cropped again, undid twice and stopped.

Three of five, against one of five for the same tasks before. One run each, so the difference is an observation, not yet a rate.

After that batch: a before-and-after check. When steps are taken on a picture the planner has just looked at, the pilot captures the window again; an unchanged picture is said so with no model call, and a changed one goes to the local screen model with the earlier capture and the question of what changed. On frames kept from the crop run, a Qwen 3.5 9B vision model named a crop, a new selection and no change correctly, at 11 to 12 s for two full-screen frames (the pilot sends smaller window captures; not yet timed live).

The Studio planner's endpoint returns option probabilities and takes a forced choice (150 to 310 ms for a short question), so a decide-fast, think-when-unsure step can be built on the model already served. JEV, an open decision-model family, is a candidate for that seat; trying it needs a download that has been asked for and not yet approved.

Hard tier after batch 25: 20 passes in 86 cold runs. No Skydive baseline has been run.

### Batch 26 (2026-12-20): the picture check live, and what it cost

Same flags as batch 25 plus the before-and-after picture check, one run each: 2 of 5.
- Combine memos: pass, 33 s. Tidy downloads: pass, 33 s. Both passed before.
- Crop and annotate: 0 of 4, but a different run. One crop instead of four, then the text typed and coloured red by 112 s, each step confirmed by the check. It then meant to close a popover, pressed the window's close button, and lost the window with the document in it; the helper reported that press as "not found" although it ran; a tab left open by the previous task came forward; it asked for `menu "Window > site.png"` six times and was cancelled at 157 s.
- Merge chapters: 0 of 3 (was 2 of 3). Cancelled at 327 s with a six-page Book open: 120 s had gone on looks and 73 s on picture checks, most of them after steps that did not touch a picture (a toolbar toggled, a tab switched, a name typed). It could not tell which page was the blank one and kept listing thumbnails instead of asking.
- Duplicate photos: 0 of 1. No Terminal this time, but it picked three "duplicates" by their names and moved those.

Changed after it, all general:
- The picture check is skipped when the element list or the window title already shows the change, and compares 560 px captures: measured 2.7 s against 5 s at 800 px, with the change still named correctly (448 px misread a word).
- The helper reports a press that takes its own element away (a button that closes its window) as done, `{gone: true}`, not as "not found".
- A window remembered from earlier in a task is described as possibly closed, with where its file is.
- A look repeated on an unchanged picture is answered with a nudge to ask a question about it.
- Know-how: escape closes a popover; the close-window button closes the document's window.
- Bench: windows are closed in rounds until none is left, because tabs of one window come into reach one at a time.

Hard tier after batch 26: 22 passes in 91 cold runs across all builds. No Skydive baseline has been run.

### Batches 27 and 28 (2026-12-20): nine long tasks twice, on a busy shared planner

Nine hard tasks that need no sign-off (collect by content, merge chapters, crop and annotate, process ID, hex colours, combine memos, duplicate photos, tidy downloads, fill a PDF form), one run each, twice: plain (27), then with the planner thinking before every step (28).

Both ran while the shared planner endpoint was several times slower than in batches 25 and 26, with replies of the same length:

| batch | first token, median | whole reply, median | 90th percentile |
|---|---|---|---|
| 25 | 0.73 s | 1.4 s | 3.8 s |
| 26 | 0.64 s | 1.1 s | 3.4 s |
| 27 (plain) | 2.4 s | 5.5 s | 18.7 s |
| 28 (thinking) | 6.2 s | 8.2 s | 23.3 s |

So these two are a measure of the assistant on a busy shared model, not a clean comparison of thinking against not thinking.

- Batch 27: 3 of 9 (process ID, tidy downloads, fill form). The up-front plan hit its 20 s limit on eight of nine tasks, so they ran without one. First actions came at 17 to 33 s.
- Batch 28: 4 of 9 (the same three and combine memos). Merge 2 of 3, collect 2 of 4. Crop and annotate went the whole way for the first time (crop, text, resize to 600, export panel, name typed) and stopped at the last press: the planner itself marked an ordinary Save in the export panel as high risk, the bench declines high cards, and no file was written.
- Duplicate photos and hex colours failed in both.
- Three review cards in 18 runs: two medium (a Replace, a planner-marked Save), one high (that Save).

What this showed and what changed:
- The planner seat sits on a shared machine and its speed moved fourfold within the evening. Nothing in this plugin can fix that; a planner of its own is a decision for the machine's owner.
- A plan that is being written when its deadline comes is now let finish (25 s more at most); one that has not begun is dropped as before.
- The instructions now say that saving or exporting to a new file takes no risk mark. The gate is unchanged: it still honours any mark the planner sets and applies its own rules.

Offline, by hand: on the 30 recorded single screens the planner's next move was right on about 28; the replay grader still does not know `goto` and menu paths, so that is a hand count, not a score.

Hard tier after batch 28: 29 passes in 109 cold runs across all builds. No Skydive baseline has been run.

### Batches 29 and 30 (2026-12-20): the same nine tasks twice more; thinking before every step changed no outcome

The nine tasks of batches 27 and 28, one run each, on the build with the plan grace: plain (29), then with the planner thinking before every step (30). Each batch first waited for a tiny planner request to answer in under 600 ms (it measured 536 and 588 ms) and for the Mac to be untouched.

| batch | first token, median | whole reply, median | 90th percentile | passed |
|---|---|---|---|---|
| 26 | 0.64 s | 1.1 s | 3.4 s | 2 of 5 |
| 29 (plain) | 1.7 s | 3.7 s | 14.9 s | 5 of 9 |
| 30 (thinking) | 6.6 s | 8.6 s | 24.5 s | 5 of 9 |

The tiny request was a poor gate: real prompts still ran about three times slower than in batch 26. The plan before the first step took 12 to 31 s and was dropped once in batch 29 and twice in batch 30.

- Passed in both: process ID, hex colours, combine memos, tidy downloads, fill form.
- Failed in both: collect by content (1 of 4 twice), merge chapters (2 of 3 twice), crop and annotate (1 of 4, 0 of 4), duplicate photos (0 of 1 twice).
- Thinking before every step made each reply about 2.3 times slower and passed the same five tasks. It stays off; the plan before the first step stays on. One run each, on a busy shared planner.
- Review cards: five medium in batch 29, all allowed by the timer (a planner-marked Save, two planner-marked clicks, delete and cmd+delete in Finder); one high in batch 30, declined by the bench.

What the journals showed and what changed:
- Folder jump. The planner copied a whole line from the places it is shown (`Mail = /path`) as the folder's name. No folder has that name, and on the second miss the pilot asked the user, which ended batch 30's collect run. `places.resolve_place` now reads such a line: the path when it is a folder on disk, otherwise the name in front of it.
- Crop, plain: one look, a drag that drew the selection, then twelve more looks. Drawing a selection in a picture changes nothing in the element list, and the before/after picture answer was vague. The pilot now reads the front app's closed menus at every planner turn (`menus`, capped at 200 ms; measured read-only at 10 to 180 ms on Finder, TextEdit and Preview) and adds to "What changed" a new name on the undo command (found by its cmd+z shortcut, so in any language) and the commands that became available or stopped being so. More than ten such changes at once is a panel or another window and is not listed. `Config.menu_changes`, journal row `menu_changes`. Not yet seen live: that an app refreshes those states for a closed-menu read after every step is unproven beyond TextEdit showing its undo command greyed with no document open.
- Crop, thinking: it again went the whole way (crop, text, red, resize to 600, export panel, name, folder) and again the planner marked the export panel's Save as high risk. The bench declined it, and the planner's next try (Return in the same panel) was refused as the same declined step, as designed. The sentence added after batch 28 had been put in front of "The user reviews those", so it read as if saves were reviewed. The instruction now says the user reviews marked commands, and that the Save button of a save or export panel for a new file takes no mark. The gate is unchanged.
- Merge: the planner takes Preview's "Merge All Windows" for combining documents (it makes tabs) and repeated the same open-and-select six times. It does not know how the app combines PDFs. Not fixed.
- Duplicate photos: the local vision model named six thumbnails by colour, two of them grey, in 11 s. The planner did not act on it and switched between list and icon view thirteen times until the time limit. Not fixed. In batch 29 this run was paused three times by the person's own input.
- Collect, plain: files were copied where the goal meant moved, and a misnamed text file was left in the new folder.

Checks after these changes: pilot 568 (3 skipped), bench 76, plugin 45; the two ordinary-step tables (121 and 117 steps) raise no card and miss none of the two steps that must pause.

Hard tier after batch 30: 39 passes in 127 cold runs across all builds. On the build of batches 29 and 30: 10 of 18, five tasks passing both runs and four failing both. No Skydive baseline has been run.

### Batches 31 and 32 (2026-12-20 and 21): the four failing tasks again, and where a run's time goes

- Batch 31 (plain, on the build with the menu read): collect 0 of 4, merge 2 of 3, crop 0 of 4, duplicate photos 0 of 1. Batch 32 (crop, thinking before every step): 0 of 4. No task changed from fail to pass.
- The menu read worked live at 19 to 101 ms a read. It reported "Undo Crop", "Undo Add Text Box", "Undo Change of Bounds" and "Undo New Folder", and Tools > Crop becoming available once a selection was drawn.
- The folder jump took a copied place line and went there without asking.
- Collect: the search listed one of the three files, and the planner ended with a done line claiming a copy that the screen showed had not happened.
- Crop, plain: cropped and added a text box, then sent the same look with no thought until the pilot asked the user. Crop, thinking: switched Instant Alpha on by mistake and spent the run trying to switch it off, so the reworded risk-mark instruction was not reached.
- Duplicate photos: went to Terminal; the typed shell command raised a high card and was declined.

Where the time went in batch 31 (four tasks, 1,170 s): the planner's replies 59% (129 replies; whole reply 2.3 to 4.3 s at the median per task), looks by the local vision model 26% (5 to 11 s each), the plan before the first step 7% (18 to 24 s), picture checks 3%, acting and waiting for apps about 5%.

The planner's speed is set by other load on the shared machine, not by this plugin. Same model, same reply lengths, from the journals:

| batch | start | first token, median | writing speed, median |
|---|---|---|---|
| 25 | 19:33 | 0.72 s | 354 chars/s |
| 26 | 19:50 | 0.64 s | 388 chars/s |
| 27 | 20:16 | 2.6 s | 58 chars/s |
| 29 | 21:55 | 1.7 s | 93 chars/s |
| 31 | 23:33 | 1.7 s | 97 chars/s |

With no run of ours going, at 00:02: 19 to 27 tokens a second on a 260-token reply, and the first token at 1.7 to 2.2 s on recorded planner prompts. The other model loaded on that machine was used twice during that 49 s test. Both models fit in memory; they share time on one GPU.

Prompt reuse: of the 3,900 to 4,600 prompt tokens of a step, only the first 2,309 (instructions and goal) came from the server's cache. With a whole prompt cached the first token came at 0.8 s. The observation is rebuilt every turn with its slow-changing parts (places, the planner's notes, earlier steps) placed among the fast-changing ones. Not changed yet.

An earlier offline trial of the two small local models as the planner, on 53 recorded screens: 2.2 s and 4.0 s a reply at the median on the test Mac, and the first command matched the big planner's on 1 of 53. Those models are not a planner.

Hard tier after batch 32: 39 passes in 132 cold runs across all builds. No Skydive baseline has been run.

### Batch 33 (2026-12-21): the five passing tasks with no plan before the first step

The five tasks that passed in batches 29 and 30, one run each, with `--no-plan`: 5 of 5.

| task | first step, plan (29) | first step, no plan (33) | replies, plan | replies, no plan | whole task, plan | whole task, no plan |
|---|---|---|---|---|---|---|
| process ID | 14.7 s | 4.6 s | 11 | 14 | 71 s | 86 s |
| hex colours | 18.5 s | 7.4 s | 17 | 30 | 152 s | 337 s |
| combine memos | 23.5 s | 4.9 s | 14 | 16 | 84 s | 136 s |
| tidy downloads | 24.3 s | 4.4 s | 26 | 32 | 420 s | 212 s |
| fill form | 27.6 s | 42.7 s | 13 | 22 | 87 s | 120 s |

Without the plan the first step came at 4 to 7 s on four of five tasks instead of 15 to 28 s, the planner needed 114 replies where it had needed 81, and the five tasks took 891 s against 814 s. Both batches ran on the busy shared planner, so the whole-task times carry that noise. The plan is not what makes these five pass; it trades a wait up front for fewer steps. The default is unchanged (plan on).

Hard tier after batch 33: 44 passes in 137 cold runs across all builds. No Skydive baseline has been run.

### Batches 34 and 35 (2026-12-21): five hard tasks never run before, and a closer look

Until now 13 of the 33 hard tasks had ever been run, and nine of them carried almost every result. Batch 34 ran five that had never been run, four of them from the held-out split, one run each, on the build of batch 33 plus the Download rule below.

| task | split | result | time |
|---|---|---|---|
| Safari: find a reset code in a guide, add it to a note | dev (2 earlier runs) | pass | 158 s |
| Font Book: list a family's styles in a file | held out | pass | 173 s |
| Dictionary: add a word's first definition to a list | held out | pass | 48 s |
| Font Book: make a PDF sample sheet of a font | held out | pass | 190 s |
| QuickTime: trim a recording to its sound, export audio | held out | fail, 1 of 2 | cancelled at 102 s |

Nothing in the prompts or the code names these apps or tasks. The four passes are look-it-up-and-write-it-down tasks; the failure is the one that needs something read off a picture.

QuickTime failed the way the crop task does: the planner sent `look "the waveform"` four times on the same picture, got the same box each time, and the pilot asked the user. Shown the whole window, the local screen model (Qwen3.5 9B) said the sound filled the whole bar.

`_close_rect` and the close-up in `_look` (`look_closer`, `look_closer_px`): when a find look returns one thing whose shorter side is 24 screen points or less, or when the planner looks for the same thing again on an unchanged picture, the pilot captures that thing with as much again around it and asks the screen model what is drawn inside. The places come back in screen coordinates. Offline, on the kept QuickTime frame: cut tight around the found box the close-up showed only sound; with the surroundings it gave the sound block at 305 to 692 of 1000 (measured by hand: 261 to 653) and the bar's ends at 12 and 986 (9 and 985). A close-up costs one more screen-model call, 4.8 to 9.4 s live.

Batch 35, the same two picture tasks on that build: both failed again.
- QuickTime (1 of 2): the close-up listed the sound at 280 to 391 and the two trim handles at 155 and 472; the planner said so in its own words and dragged each handle onto the sound. It then sent the same look four more times instead of pressing Trim, and the pilot asked the user at 121 s.
- Crop (0 of 4): the planner looked, then wrote that the crop and the red text were already done when neither was, resized the uncropped picture, asked the screen model whether the picture was 600 pixels wide (it cannot tell), believed the wrong answer and reopened the resize sheet five times.

After batch 35: a look repeated on an unchanged picture, with no close-up left to take, now says that the next command must change something, and lets the planner reason once on its next reply (`think_next`). Tested in `test_look.py`; not yet seen live.

Safety gate, tightened: a button whose whole name is Download, Download All, Download Now or Download and Install raises a high card ("downloads software or content"), as Install and Get already did. A button that names a file (Download PDF) is unchanged. `WHOLE_LABEL_FETCH` in `risk.py`; the ordinary-steps tables still raise no card.

Checks: pilot 571 OK (3 skipped), bench OK, ordinary tables 121 and 117 steps with 0 cards and 0 of 2 must-pause steps missed.

Hard tier after batch 35: 48 passes in 144 cold runs, across 18 of the 33 tasks. Never run: the tasks that write to synced accounts (Notes, Reminders, Calendar), change system settings, save into iCloud (Numbers), use the owner's signed-in browser, run scripts (Terminal, Script Editor, Automator), may install components (Xcode), may raise a location prompt (Maps), and Logic Pro. No Skydive baseline has been run.

### Batches 36 and 37 (2026-12-21): QuickTime again, a tainted run, and a place outside the app

- Batch 36 (QuickTime, with reasoning after a repeated look): fail, 1 of 2, and not a fair run. The recording from batch 35 was still open in trim mode: a window in the middle of a trim answers a close and stays, so `ax-close` reported it closed, QuickTime did not quit, and this run began with that window in front. Not counted in the tally.
- `_sweep_earlier_runs` (bench) now checks again after closing. An app whose every remaining window is a scratch file is quit, forced if it will not, and taken out of `before` so the task's teardown quits it again; one that also shows something of the person's is left alone with a note. Two tests in `bench/test_hard.py`.
- Batch 37 (QuickTime, clean start): fail, 1 of 2, in 154 s, but the whole route was walked for the first time: trim mode, a close-up, one reasoned reply, two drags, Trim, File > Export As > Audio Only, the name, the folder jump, Save, done. Nothing was trimmed, because the two drags were not on the trim bar.
- Those two drags are the finding. The close-up had listed the bar's ends at 30 and 350 across, 155 down. The planner then wrote its own numbers and sent `drag 125 500 to 190 500` and `drag 875 500 to 680 500`: the middle of the screen, in the windows of two other apps the person had open. Both ran at risk low; the second brought the other app to the front, and the planner had to switch back. What the drags did inside those windows is not known.
- Gate, tightened (`_outside_app` in `loop.py`, before a pointer step is rated): a click, drag or type at a place named by coordinates is not run when the helper's `window_at` says that neither the process a click there would reach nor the owner of the topmost window there is the app in front (or the app behind a panel). A drag is checked at both ends. The planner is told the place is in another app's window. A point the helper cannot answer for is not refused. Checked read-only against the real helper at the two places of batch 37: both answer with the other apps. Test in `test_look.py`.

Checks: pilot 572 OK (3 skipped), bench 99 OK, ordinary tables 121 and 117 steps with 0 cards and 0 of 2 must-pause steps missed.

Hard tier after batch 37: 48 passes in 145 cold runs, across 18 of the 33 tasks. No Skydive baseline has been run.

### Batches 38 to 40 (2026-12-21): QuickTime three more times, and three things the pilot got wrong

Each run failed 1 of 2, each for a different reason, and each showed a defect in the pilot rather than only in the planner.

- Batch 38 (390 s): no drag left the app (the new rule held). The planner worked out where the sound was and sent `type 6 "3.68"`, `type 7 "8.82"` to the two trim sliders, six times; every step was reported done and neither slider moved. It trimmed the start only and exported 8 s. Cause: the pilot sent a slider its value as text, the helper set a string, could not read a number back as a string, and answered nothing, which the pilot took for success.
  - Helper: `ax_set_value` with a number sets a number, reads it back with the control's range and answers `{applied, value, min, max, settable}`; `ax_value {id}` reads it.
  - Pilot (`_set_number` in `actions.py`): `type` on a slider, stepper or level sets the number; when the app keeps its value the knob is dragged along the control to where the number lies (twice at most, only when the control's frame is the track, 40 points or more); when neither moved it the step fails with the value it holds.
  - Checked live on a scratch recording (01:37): both trim sliders went from 0 and 12 to 3.2 and 7.9 and the handles moved. Their frames are the 12-point knobs, so for them only the accessibility path applies.
  - Five automatic list looks in that run took 12 to 17 s each on this Mac's vision model (65 s of 390). Not changed.
- Bench: QuickTime was left running after every run, because the trimmed unsaved copy refused the polite quit. Teardown now closes windows with no file behind them in an app the task launched (not when the person used the Mac during the task).
- Batch 39 (36 s): after play, pause and one drag the planner sent `done` with a report naming `interview.m4a` as exported. Nothing had been trimmed or exported. The report was the last line of its own plan, which was a `done` step; the done check only ran for tasks of 8 looks or more.
  - `_done_doubt`: a `done` is checked against the goal when its report names a file (by a list of file endings) that no folder seen in the task, or a folder directly inside one, holds. The planner is told that as a fact, up to twice per task. It is also checked once when fewer than half the plan's steps were run, and as before when it says nothing or the task was long.
  - `plan_lines` drops a numbered step that is only `done`; the "Done when:" line stays.
- Batch 40 (324 s, cancelled): the planner never entered trim mode. It dragged on the picture of the waveform four times, which in the player moves the window: the window went right each time and ended mostly off the screen, where a later drag failed with "not on any display". One drag at the window's corner was refused by the place rule (it belonged to another app).
  - `_window_moved`: after a drag, when the window in front has the same title and size and another origin, the planner is told the drag moved the window itself, by how much, and that places from earlier looks moved with it. Not yet seen live.

QuickTime trimming stands at 0 passes in 8 runs. The five runs of this night each ended differently (whole route with stray drags; start trimmed only; false done; window dragged away), which is the planner's run-to-run variance and not one fault to fix.

Checks: pilot 579 OK (3 skipped), bench 100 OK, ordinary tables 121 and 117 steps with 0 cards and 0 of 2 must-pause steps missed.

Hard tier after batch 40: 48 passes in 148 cold runs, across 18 of the 33 tasks. No Skydive baseline has been run.

### Batches 41 to 45 (2026-12-21): one model that plans and sees

- The planner model on the Studio reads pictures. It had been recorded here as text-only, which was wrong: a second, slower model on this Mac did all the looking. With `--sight-url` and `--sight-model` equal to the planner's, `cfg.planner_sees` is on: while a picture is being worked on, the front window's picture goes into the planner's own request (`_planner_picture`), everything outside that window painted grey by the helper (`capture` with `keep`). A pilot prints which model is its eyes when it starts, or that it has none.
- Give-up rules: three undo keys in one reply no longer count as "the same thing again", and a third reply without a command gets one reasoned turn before the person is asked.
- Batch 41 (planner as eyes only): QuickTime 1 of 2, crop 0 of 4, both cut short by those give-up rules.
- Batch 42 (planner sees): QuickTime 1 of 2 in 109 s. The trim was right for the first time (4.7 s of sound exported), saved one folder up from the one asked for. Crop 0 of 4: cropped, typed the word, then marked "Text Style" as high risk, which the bench denies.
- Batch 43 (DeepSeek V4.1 Flash plans and sees): crop 0 of 4. It had cropped by 25 s, then one reply waited 84 s behind another person's long chat and it kept looking. The QuickTime run was stopped by hand to free the model and is not counted.
- Batch 44 is not counted: started without the sight flags, so the pilot was blind.
- Batch 45 (planner sees, other work on the server): crop 2 of 4 in 206 s, the first time through to the end: cropped, APPROVED in red, a 600-wide JPEG in the right folder. The red text was too small to count and the original had been cropped. QuickTime 1 of 2, cut at 240 s with a median of 11 s per reply; exported to the right folder, not trimmed.
- `panels.elsewhere`: a save panel in a folder this task has not used is pointed out before the button is pressed. It came up in both runs of batch 45, and both files went where they were asked for.
- `_ask_keep` and `_copy_first`: when a file from before the task is open in front, one side question ("change, copy or read") settles what happens to it; before the first change to one that has to stay, the pilot runs File > Duplicate. A reminder alone did nothing (0 of 3). The question is right on 18 of 20 requests; none of the edits in place was taken for a copy. Not yet seen live.
- The planner's speed depends on what else the server does: 29 to 40 tokens a second between video renders and 6 to 13 during one, measured minutes apart. Compare times between batches only with that in mind.
- The up-front plan had not begun to arrive after 20 s in 15 of 86 runs, so those runs lost 20 s for nothing. Not changed yet.

Checks: pilot 589 OK (3 skipped).

Hard tier after batch 45: 48 passes in 155 cold runs, across 18 of the 33 tasks. QuickTime trimming 0 of 11. No Skydive baseline has been run.

### Batch 46 (2026-12-21): QuickTime trimming passes once

No other work on the server, planner sees, one run each.

- QuickTime trim: pass, 2 of 2 in 51 s, the first pass in 12 runs. It looked at the waveform in trim mode, dragged both handles, trimmed, exported and used the folder note.
- Crop: 2 of 4 in 111 s (206 s in batch 45). It pressed the text tool, never typed the word, and then reported the word as there. The original was changed again: the side question answered "change" for this request and for the QuickTime one.
- The side question's last sentence caused that answer and is gone; "change" is defined more exactly instead. Offline: both requests right, 31 of 32 over the table and twelve requests written afterwards. The copy step itself has still not been seen live.

Hard tier after batch 46: 49 passes in 157 cold runs, across 19 of the 33 tasks. No Skydive baseline has been run.

### Batch 47 (2026-12-21): the crop passes, and two wrong checks

Two runs each, planner sees, nothing else rendering on the server: 3 of 4 passed.

- `_copy_first` seen live: the side question answered "copy" in all four runs, File > Duplicate ran before the first change, and the original was untouched every time.
- Crop: 3 of 4 (the red text was left at its default size, too small to count) and 4 of 4, its first pass. The right file was there after 51 s; the run went on exporting and checking until 116 s.
- QuickTime trim: passed twice, 180 s and 100 s. Copying first costs it 10 to 20 s that this app does not need.
- `_done_doubt` cut "interview copy.m4a" to "copy.m4a", called it missing and sent a finished task round again for 80 s. A file whose whole name is in the report now counts.
- `search` looked through the whole home folder once home was one of the task's places, ran out of time and answered "0 files" about a file saved seconds before. Home no longer takes the place of the folders in it, and `search "x in Bench"` looks in Bench.
- `_wrote`: when a goal gives words to write, a done that comes before they were typed or shown is sent back once with that fact.

Hard tier after batch 47: 52 passes in 161 cold runs, across 20 of the 33 tasks. No Skydive baseline has been run.

### Batch 48 (2026-12-21): all 14 safe hard tasks, once each

7 of 14 passed: process id from Activity Monitor, Calculator hex colours, PDF form, reset code from a web page, font styles, dictionary definition, font sample PDF. One run each, 240 s limit, Qwen4 planning and seeing, median reply 0.8 to 3.0 s per task.

Why the other 7 failed:

- Three ended on a high review card, which an unattended run always denies (collect-by-content, crop, QuickTime trim). In QuickTime a "keep or delete this copy?" panel left by an earlier run was in front, and its wording made choosing a folder and cmd+shift+g high. In the crop, the same wording made Save high, and "Remove Background" matched "remove". In collect-by-content the planner itself marked selecting a file high.
- Two were given up by the pilot (merge-chapters, combine-memos). See the fixes below.
- Dedupe-photos reported success with one copy missed: a duplicate under a different name, which it judged by name and thumbnail.
- Tidy-downloads ran out of steps (155).

Fixed after it:

- Select-all no longer counts as a step that did nothing. "Select all, then delete" had ended a task as stuck because the reply before it was select-all alone.
- `menu "Window"` lists that menu's commands. It was answered "no such command", which counted towards giving up.
- Bench cleanup closes an unsaved copy of the run's own file even when someone used the Mac during the task.

Not changed: the review rules. Rating Save, a folder pop-up and cmd+shift+g by what they do, and not by the words around them in a keep-or-delete panel, would make the gate looser in those places. That needs an outside review first.

Hard tier after batch 48: 59 passes in 175 cold runs, across 20 of the 33 tasks. No Skydive baseline has been run.

### Batch 49 (2026-12-21): four of the failed tasks again, twice each

2 of 8: combine-memos passed once (4 of 4, 70 s) and QuickTime trim once (68 s). Collect-by-content and merge-chapters failed both times; merge-chapters has not passed in any run so far.

- Merge-chapters was ended as stuck on `press 1` while the same reply went on to "Insert Page from File". Replies run as they arrive, so the repeat was judged before the rest was in. Now a step that did nothing twice is left out, the rest of the reply runs, and the task is only called stuck when the reply held nothing else. Not tried live yet.
- Collect-by-content finished once with the right three files and the index in the new folder, and failed because it had copied them: the check wants the originals moved. The goal says "gather them in a new folder", which can be read either way. The check is unchanged and the run counts as a failure.
- Two runs ended on a high card the planner asked for itself, on typing text and on Save As. The review rules are unchanged.

Hard tier after batch 49: 61 passes in 183 cold runs, across 20 of the 33 tasks. No Skydive baseline has been run.

### Batch 50 (2026-12-21): merge, memos and the trim, twice each

2 of 6: combine-memos passed both times (the first run took 230 s in all; in the second the checks were met at 70 s). Merge-chapters and QuickTime trim failed both times.

- Both trims ended on `File > Export As > Audio Only`, which the planner marked high itself. The review rules are unchanged.
- Merge-chapters, first run: clicking a page to look at it made a copy of that chapter, and the task was lost in the copy's save dialogs. A press that only picks something out (a row, a page in a list, a line of text, the close button) no longer makes a copy.
- Merge-chapters, second run: all three chapters went into Book.pdf, but the blank page was never found, and the task ended as "Done.". `search` now reads PDFs page by page with the reader macOS has (30 files in about 90 ms) and says which page the words are on. A task that ends without a word after being asked to check itself is reported as unsure.

Hard tier after batch 50: 63 passes in 189 cold runs, across 20 of the 33 tasks. No Skydive baseline has been run.

### Batch 51 (2026-12-21): merge three times, and it harmed the originals

0 of 3, with a chapter file changed or gone in two of the runs (scratch files). The other tasks meant for this batch did not run: one task id was misspelled and the bench refused the list.

- `cmd+delete`, sent to take a page out of a PDF, moved the PDF itself to the Trash. It was a medium card, which goes ahead by itself after 4 s. Outside Finder, with a file open, it is now high, and the planner is first told what it does and that `key delete` removes the selection. The same goes for a "Move to Trash" menu command.
- The new document was built inside a chapter that the copy question had judged "read", and only "copy" was protected. A file the request only reads is now copied before a command that edits it (typing in its text, delete, paste, moving a page, Insert or Rotate commands). Looking, finding, selecting and copying make no copy. The question got 20 of 20 right on new requests, 12 of them edits, at 0.2 s each.
- The planner also loses its place in this task: it opens and closes the same windows and asks for the same look several times. That is not fixed. Merge-chapters has not passed in any run.

Hard tier after batch 51: 63 passes in 192 cold runs, across 20 of the 33 tasks. No Skydive baseline has been run.

### Batch 52 (2026-12-21): the new protections break nothing

4 of 6, once each: hex colours, combine-memos, PDF form and reset code passed, so copying a file before an edit did not get in the way of tasks that edit one. Merge-chapters ran out of its 240 s and crop-annotate ended on high cards (Save in a keep-or-delete panel, and a drag the planner marked itself). No original was changed in either.

Do not read the times as the pilot's. The planner's median reply was 6 to 10 s, against 1.2 to 2.2 s earlier the same night, because another model on the same machine was busy; the pilot's own time per step was 6 ms in the passing runs looked at. Combine-memos took 197 s, against 70 s before.

Hard tier after batch 52: 67 passes in 198 cold runs, across 20 of the 33 tasks. No Skydive baseline has been run.

### Batch 53 (2026-12-21): merge three times with readable files, and a corrected tally

1 of 3: the first pass of merge-chapters. It selected the three files in Finder, used Quick Actions > Create PDF, named the result Book, found the blank page with Preview's own search and deleted it from the new file. No original changed in any of the three.

- The chapter, invoice and contract PDFs named a font without holding it, so on screen their pages were gibberish. A test now checks every PDF a task shows. This was a handicap, not a reason to throw out the earlier merge failures: Preview still gave the pages' words as text, and they were in the element list in all 27 merge runs. One pass in three is too few to say the fix did it.
- Run 1 asked for the Window menu by `press "Window"` three times and was told each time that three controls have that word in their name. A menu's name now lists that menu, for `press`, `click` and `find` alike, in any app; a control with exactly that name still wins.
- Run 1 also lost two minutes: a minute of thinking gave nothing and the same again took another. After a timeout while thinking, the second try answers straight away.
- Run 3 ran out of its 480 s at a median of 16 s per reply. The machine that serves the model was busy; the pilot's own time was not the cause.

**The running tally in the sections above was wrong.** It was added up by hand. The raw results from the first hard run on give 68 passes in 210 runs, with 16 of the 33 tasks passed at least once and 17 run. It also said the spreadsheet tasks had never been run; three of them ran nine times each on the first morning (1 of 9 each). Use `python3 bench/tally.py <results folder>` from here on. No Skydive baseline has been run.

### Batch 54 (2026-12-21): looks that list everything

1 of 6 as scored: crop-annotate passed one of two (4 of 4, 220 s), merge-chapters 0 of 2, duplicate photos 0 of 2. Limit 480 s a run; the planner's median reply was 7 to 16 s all morning.

- `look` listed at most 6 matches and did not say so; 58 of 501 looks on disk stopped at exactly six. It now lists up to 24 and says when it stops. In both photo runs it named all 13 pictures with the right colour, and the planner moved the right three copies.
- **Both photo runs were marked wrong by the bench.** They put Duplicates inside Photos; the check only looked beside it, and the request does not say where. In the first run the folder's contents are on record; in the second the drag of the right three is, and not the folder afterwards. The check now takes either place. These two stay counted as failures; earlier photo runs moved the wrong files and are not affected.
- The three failures of merge and crop all ran out of time. One merge had reached Create PDF, the way that passed in batch 53.
- The first step waited for the up-front plan: 12 s in the middle over 138 tasks, and in 28 of them 20 s for no plan. It now waits 4 s; after that the first steps go ahead and the plan joins the task when it lands. A plan for a request that has since changed is dropped.
- `search "words" in "/a/long/path"` was refused for its length. A search may now name any folder in the home folder by its path.

Hard tier, counted by `bench/tally.py`: 69 passes in 216 runs, 16 of 33 tasks passed at least once, 17 run. No Skydive baseline has been run.

### Batch 55 (2026-12-21): the same three, twice each

1 of 6: duplicate photos passed one of two (189 s), its first pass; merge-chapters 0 of 2, crop-annotate 0 of 2. Limit 600 s. The first step came after 7 to 9 s in the photo runs, about 25 s before; in the two Preview tasks it still took 31 to 54 s, spent on looking.

- One crop run asked `find "crop"` four times in a row and gave up after 33 s. 25 of the 206 recorded tasks ended with the same command three times running, 13 of them a question. A question asked twice (find, a menu's contents, search, help) now gets a turn with time to think, as a repeated look already did. Replayed on 13 real repeats: 4 repeated as before, none with thinking. Taking the planner's own "let me find..." remarks out of its notes was tried too and made no difference (4 of 13), so that was not kept.
- The failed photo run moved eight pictures. The drags took the files they named; the choice was a guess, after two looks had run out of time and lost all they had listed. A look that runs out of time now keeps what it has and says there may be more.
- Both crop and merge runs lost a step to a high card (Save in a keep-or-delete panel, Edit > Delete on a page of the assistant's own copy, OK on a notice). The rules for those cards are unchanged.

Hard tier, counted by `bench/tally.py`: 70 passes in 222 runs, 17 of 33 tasks passed at least once, 17 run. No Skydive baseline has been run.

### Batch 56 (2026-12-21): all 14 tasks the bench may run here, once each

**9 of 14**, against 7 of 14 the last time all were run (batch 48). One run each, so a task or two either way is chance. The model server was also less busy: the middle reply took 2 to 6 s a run, against 7 to 16 s that morning. First step after 7 to 47 s, 8.5 s in the middle.

Passed: activity-monitor-pid, calculator-hex-colours, textedit-combine-memos, finder-dedupe-photos, finder-tidy-downloads (47 s), preview-fill-form, safari-find-reset-code, fontbook-styles, dictionary-definition. Failed: finder-collect-by-content, preview-merge-chapters, preview-crop-annotate, quicktime-trim, fontbook-sample-pdf.

- **Four of the five failures ended at an approval card with nobody there to answer.** Three were at the last save of a new file (crop, trim, font sample); whether those files would have been right is not known. The fourth was inserting pages into the assistant's own copy. The bench declines every high card. The rules for cards are unchanged; changing them needs a person's yes and an outside review.
- The fifth was ours. A file search had found all three files in 3 ms. Searched again later with ~/Documents beside the task's folder, it ran out of time, found one, and that shorter list replaced the full one. Most of that ~/Documents is in iCloud only, and reading such a file downloads it. A search now never opens a file that is in iCloud only (it still matches its name, and says how many it left), folders share the time evenly, and a search cut short keeps what an earlier one found. The same ~/Documents now takes 1.1 s.
- `open "Finder"` was looked for in /Applications and failed all five times it was ever sent. An app that is running but not in the usual folders is now brought forward.

Hard tier, counted by `bench/tally.py`: 79 passes in 236 runs, 17 of 33 tasks passed at least once, 17 run. No Skydive baseline has been run.

### Batch 57 (2026-12-21): all 14 twice, and the model server was full

3 of 28 as scored, and **20 of the 28 never got a working model**: this batch does not show whether batch 56 holds. The model is shared. Until about 09:00 the bench was nearly its only user; then four other machines began sending it agent work, with middle request times of 6 to 15 minutes by the hour. From 09:49 no run got further than one reply.

- Of the 8 runs that did have a model, 3 passed: activity-monitor-pid, calculator-hex-colours, and crop-annotate (4 of 4, its third pass). Replies took 7 to 38 s in the middle. The other five: two ended at a high card, three ran out of time. Someone also used the Mac during the memos run.
- The bench went on asking for two hours, which held the Mac and stood in other people's queue. It now stops after two runs in a row with no answer from the model.
- Each of those runs also sat for six minutes before saying so. The assistant now says the model is slow after the first try, and gives up after two tries when the model has not answered once in the task. A model that has answered still gets three rounds.
- `bench/tally.py` names such runs on their own line. They stay in the count as failures: a person would have seen one.
- **A local model on a shared server is only as fast as the queue.** Batch 56 (9 of 14) and this one differ by who else was using it. An assistant meant to feel instant needs a lane of its own there, or a model on the machine it runs on. The server has another owner; nothing on it was changed.

Hard tier, counted by `bench/tally.py`: 82 passes in 264 runs, 17 of 33 tasks passed at least once, 17 run. 20 of those runs ended because the model server stopped answering; without them, 82 passes in 244. No Skydive baseline has been run.

### Batch 58 (2026-12-21, 15:40): started on a quiet server, which did not stay quiet

1 of 9 run: activity-monitor-pid passed. The batch starts only when the planner answers two one-word requests within 5 s each; it did at 15:40, and within minutes replies took 14 to 75 s in the middle. Four runs got no answer, and after the second two in a row the bench stopped the batch, as it now should. Those runs gave up after 129 s instead of 367 s. The other four ran out of time (collect, calculator, dedupe) or gave up asking (crop) on replies of 20 to 76 s.

- The planner cannot move to this Mac: its file is 36 GB and its picture reader 3.9 GB, and this Mac has 32 GB of memory. The small models here were tried as the planner earlier and are not one.
- **Live testing is now held up by the shared server**, not by the assistant. What would move it: a lane on the Studio that other work cannot fill (its owner's call), or runs at hours when nobody else is using it.

Hard tier, counted by `bench/tally.py`: 83 passes in 273 runs, 17 of 33 tasks passed at least once, 17 run. 24 of those runs ended because the model server stopped answering; without them, 83 passes in 249. No Skydive baseline has been run.

### LFM3-VL-2B as local eyes on this Mac (2026-12-21, offline, no live runs)

Liquid AI's LFM3-VL-2B (Q4_K_M GGUF with its picture reader, 1.3 GB, from the publisher's own Hugging Face page, LFM Open License v1.0) runs in Ollama on this Mac as `desk-lfm3-vl-2b` (context 8192). Its DFlash2 drafter, which the publisher says speeds up writing the reply about 3.4 times, runs only in the publisher's own engine on an M5 chip or newer; this Mac and the laptop are M4, so it was not downloaded or tried.

- **Pointing at a named control** (`bench/grounding`, the same 156 targets from 12 recorded screens): 32.7% inside the estimated box with the Qwen point prompt, against Holo2-4B 37.8% and GUI-Owl-1.5-8B 39.1%. A new screen took 1.86 s at the median, against 6.66 s and 11.08 s; a screen it had seen, 0.39 s. Holo2's prompt left 34 of 156 replies unreadable (25.6%); the Qwen JSON prompt gave 30.8%.
- **Replaying 49 recorded `look` finds** of the Studio planner on the new model, each with the screen picture kept from that step: its first box fell inside the planner's first box on 28 (57%). That is agreement with the planner, not correctness, and the new model saw the step's picture where the planner had a fresh window shot. It answered in 2.5 s at the median (2.0 to 7.3 s); the planner's own looks had taken 3.7 s at the median and up to 42 s while the Studio was busy.
- It is fast enough to stand in when the Studio is slow, and not accurate enough to replace the planner's own eyes.

### Backup eyes, and the overnight round (2026-12-21)

- **Backup eyes** (`--backup-sight-url`, `--backup-sight-model`, `--backup-after`, default 4 s): a `look` (find, ask, or a close-up) that the main eyes have not begun to answer within that time, or that they failed, is asked of a second screen model as well, and the first whole answer is kept; the other request is closed, and a stop ends both. The look's journal row names the model that answered. Checked against the fake model server only; the pilot suite ran 627 tests OK (3 skipped) and the bench suites 85 OK. The second model gets the same Qwen3-VL look prompts, so it must answer boxes in 0..1000 of the picture; `desk-lfm3-vl-2b` on this Mac does. A list look while the planner sees the picture itself asks no model, so it is unchanged. Not yet run live.
- **One reply asking for a move several times chose it once.** The rule that ends a task after the same move five times in six counted each press: live, a reply pressing Previous to step back through the matches of a search on a page was ended as "trying the same thing" partway through. A move repeated within one reply is now counted once; across replies it counts as before.
- **Overnight round (16:37 to 21:24).** Every safe task got one run with a model that answered. Runs with replies at a median of 5 to 9 s passed 5 of 8: combine-memos, fill-form, fontbook-styles, dictionary-definition and fontbook-sample-pdf; the other three were tidy-downloads (time limit, 11 s replies), safari-find-reset-code (ended by the repeat rule above) and quicktime-trim (1 of 2). The six earlier runs, with replies at a median of 13 to 36 s, passed none, all at the time limit (crop-annotate with 3 of 4 checks). Eight more runs got no answer at all.

Hard tier, counted by `bench/tally.py`: 88 passes in 295 runs, 17 of 33 tasks passed at least once, 17 run. 32 of those runs ended because the model server stopped answering; without them, 88 passes in 263. No Skydive baseline has been run.

### First live voice use, on a laptop (2026-12-21)

The owner ran it by voice on a MacBook Air (M4), microphone and speakers both the laptop's own, with LFM3-VL-2B as planner and eyes. It did nothing useful and looped:

- **It heard itself.** Replies to voice tasks were spoken by default; "Replaced by a new instruction" came back through the microphone as "Great.", replaced the task, and was spoken again, about every two seconds. Now nothing is spoken without `--speak`; speech that began while we were talking, or within 0.8 s after, is not an instruction (a stop word still is); and one-word noise ("Great.", "Thank you.", "you") is not one either unless a question or a review is waiting. Hearing a sound no longer cuts our speech off, so talking over it only works for stopping.
- **LFM3-VL-2B cannot plan.** The commands it gave were invalid and no step ran. It is kept for finding things on screen; the planner has to be the larger model.
- `--no-captions` shows only questions, failures and reviews on screen. `clean()` now drops spoken fillers ("uh", "I need you to", "real quick"), and "pull up", "minimize" and "full screen" run without the planner.
- Speech to text (faster-whisper on the CPU, warm, three synthetic sentences, on the test Mac): `tiny.en` 0.14 to 0.19 s, `small` 0.95 to 1.12 s, both correct. On the laptop's real microphone `tiny.en` wrote "crumb" where Chrome was most likely said, so the laptop now uses `small`; not yet compared on real speech.
- Second try, still with the 2B model as planner: "Can you open Chrome?" went to the planner, because only "Google Chrome" was known; the planner sent an element number that was not on the list four times in 28 s; the pilot asked what to do, and a noise heard as "you" was taken as the answer. Now an app is found by the words people use for it when only one installed app has them (and the risk gate also rates the app the short name opens); a command turned down as impossible and sent again ends the task (none of 207 recorded tasks repeated one, so nothing recorded is lost); and noise is never an answer.
- The planner's API key is sent only to the planner's own server, not to a different one used for looks.
- None of this has been spoken to yet. The owner has asked for no more hand-written phrases: understanding what is said is the model's job.

### A hosted planner, by the owner's choice (2026-12-21, evening)

The shared Studio stopped answering, and the owner chose a hosted model over staying local: Qwen 3.8 27B on Cerebras, with their own key. Pictures and text of the screen now leave the machine when it is used. This departs from the local-model goal; the local paths are unchanged and still work. The 2B local model is no longer used for looks.

- **Speed.** Planner replies took 0.3 to 0.7 s at the median across the live tasks, against 2 to 6 s on a quiet Studio and 13 to 58 s on a busy one.
- **Batch 60** (all 14 safe tasks once, on the test Mac, no thinking, one earlier request remembered): **7 of 14** in 12 minutes. Passed: activity-monitor-pid 12 s, calculator-hex-colours 56 s, combine-memos 33 s, dedupe-photos 23 s, tidy-downloads 18 s, fontbook-styles 10 s, dictionary-definition 11 s. Of the seven failures, four said they were done and were not (collect 1/4, crop 2/4, form 0/1, reset code 0/1) and three stopped to ask (merge, trim, font sample). The best single round so far is still batch 56, 9 of 14 on a quiet Studio.
- **By voice on the laptop** the owner had it open an app, move around a web site and search, mostly in 1 to 4 s a request. What failed: only the last request was remembered, so "the spreadsheet" made four requests earlier was not known; apps that are not installed were asked for again and again; and it reported things done without doing them.
- **Fixed since:** the next request is told about the last 8 of the session; a missing app is answered with what is installed; a "done" before any command has run is questioned once; `--think-always` is used with this model; and a connection for the next request is opened ahead of time (208 to 153 ms at the median on small requests).
- Thinking, replayed on nine moments of that session: 0.42 s a reply against 0.30 s without. With it and the longer memory, the three follow-ups that had failed all started with a sensible first command. First commands only; not whole tasks.
- The other two models there: gpt-oss-120b takes no pictures; inkling-2-small answered five of nine with a sentence and no command.

Hard tier, counted by `bench/tally.py`: 95 passes in 309 runs, 17 of 33 tasks passed at least once, 17 run; without the 32 runs the model server never answered, 95 in 277. These mix planners. No Skydive baseline has been run.

- **Batch 61** (all 14 once, thinking on, longer memory): **8 of 14** in 11 minutes; fontbook-sample-pdf joined the seven of batch 60. Two of the six failures were ours:
  - A browser reports everything scrolled out of view as a line one point high on the page's edge. All of it was listed as if it were on screen, so the list showed the top of a page however far it was scrolled, and a scroll was called "nothing changed". The helper now leaves those out and counts them, and the list says which way the page goes on. Checked in Chrome on a page of 60 sections.
  - `click 3 ; type "..."` was two blind steps. In a PDF form every second box stayed empty and the form was reported filled. Typing right after a click on an empty one-line field in the same reply is now typing into that field, which checks that it has the keyboard.
  - Both tasks (preview-fill-form, safari-find-reset-code) then passed 2 of 2; with this planner they had failed 2 of 2.
- Still failing: collect-by-content copied the files where the check wants them moved ("gather" in the goal could be read either way), merge-chapters put a page out of order, crop and trim ran out of ideas.

Hard tier, counted by `bench/tally.py`: 107 passes in 327 runs, 17 of 33 tasks passed at least once, 17 run; without the 32 runs the model server never answered, 107 in 295. These mix planners. No Skydive baseline has been run.

### DeepSeek as planner, and a flow instead of a chat (2026-12-22)

The owner chose DeepSeek V4.1 Flash Ultrafast (through the Vercel gateway, served by Fireworks) after a side-by-side. Replies took 0.27 s without thinking and 0.43 s with it at the median on eight moments of a real session. On 30 to 40 recorded pointing targets it hit about half (19 of 40, 14 of 30); Qwen 3.8 27B on Cerebras hit 0 or 1, which is why picture work had failed with it.

- **Three rounds of the 14 safe tasks: 10, 8, then 12.** The best single rounds before were 9 (local, quiet Studio) and 8 (Cerebras). Most tasks take 8 to 60 s. The third round had everything below but the last bullet; one round each, so the spread between them is noise and fixes together.
- **Not stopping it when it is working.** A task comparing pictures one by one was ended on its fifth "down"; keys that step through something no longer count while the screen moves. A move that gets nowhere is now closed off and the planner told to find another way; the person is asked only after several.
- **Its own replies.** 24 of 430 were blank, having thought until out of room: the next one now answers without thinking. 27 had `</br>` and a second thought after a finished command: cut there.
- **Answers.** With captions off, a synopsis was done in 8 s, cut at 300 characters and shown nowhere. A `done` now carries up to 6000, and a request that asked to be told something gets its answer as a note on the screen (`overlay.note`: a card with a close and a copy button). The planner can also write one (`show`) and put its cursor on a control with a few words (`point`).
- **Its own cursor.** An arrow that glides to where it works with a word or two; the person's cursor is not touched, and none of this is in the pictures the planner gets. The boxes drawn round each target are gone, on the owner's request; an approval still outlines its target.
- **Memory** (`pilot/memory.py`, `--memory FILE`): a Markdown list the person can edit, with Ocean's rules (add, change, forget by id; nothing that looks like or is called a credential). A fact is made only from the person's own words, never from what a screen says, so a page cannot plant one.
- **Skills** (`pilot/skills`, `--skills DIR`): short general notes with Ocean's SKILL.md heading, chosen by the planner from their descriptions in about 0.25 s while the first look is taken. No steps of any one task. The `files` note says that "gather" and "put" mean move, which one benchmark task depends on.
- **After the person stops talking**: the words are worked out during the half second of quiet that ends an utterance, and on Apple's graphics chip where ctranslate2 has it (`small`: 316 ms against 856 ms on the same laptop). By arithmetic the wait falls from about 1.4 s to 0.5 s; not measured with a live microphone.
- `--settle-ms 90` (150 by default) shortens the wait for a still screen after each step, the largest part of a step after the model on the laptop (0.3 s at the median). The third round ran with it.

Still failing: finder-dedupe-photos (passed with other planners) and quicktime-trim. Hard tier, counted by `bench/tally.py`: 137 passes in 369 runs, 17 of 33 tasks passed at least once, 17 run; without the 32 runs the model server never answered, 137 in 337. These mix planners. No Skydive baseline has been run.

### Talking to it while it works (2026-12-22)

Anything said during a task used to halt it, cost a planner call and start the thinking over, and talk with somebody else in the room did the same. Now (`cfg.steer`, on when served from the command line, voice only): it keeps working while the words are sorted into aside, add, change or replace (0.27 to 0.33 s at the median). An aside is let go; an addition joins the goal without a pause, and a `done` that was already on its way is not taken as the end; a change or a replacement halts it. Words that begin with "no", "wait", "don't" and the like halt it first. A new request is also checked, while the first look is taken, for whether it was meant for the assistant at all; when that is unsure it is.

Checked on made-up phrases with the planner: 15 of 16 sorted as intended (the other was sorted "replace" for "change", with the right goal), 29 of 29 told apart as for the assistant or not, twice. Not yet tried with a live microphone.

### How steady it is (2026-12-22)

Two more rounds of the 14 safe tasks with DeepSeek: **12 and 11**, so the last three rounds are 12, 12 and 11, 35 of 42 (83%). Eleven of the tasks passed all three times; safari-find-reset-code passed two of three, and finder-dedupe-photos and quicktime-trim none. Between the first of the three and the other two only small things changed: `click @338,535` and `wait 400ms` are understood (its own steps are written back to it that way), and a blank reply no longer counts as a wrong turn (39 of 911 were blank) and is followed by two plain ones.

The reset code failure was the rule that ended a task at the second identical impossible command, set from another planner's runs. The second time it is now told to read the list again, and the third ends it. That change has not been through a round.

Hard tier, counted by `bench/tally.py`: 160 passes in 397 runs, 17 of 33 tasks passed at least once, 17 run; without the 32 runs the model server never answered, 160 in 365. These mix planners. No Skydive baseline has been run.

### Strips, and what a look showed (2026-12-22)

**A long thin picture made the screen model point wrong.** Measured with coloured squares at known places: in pictures from 800x450 to 800x800 DeepSeek V4.1 Flash is within 4 in 1000; at 800x200 up to 48 off, at 800x100 up to 601 and at 800x50 up to 732, always along the short side. QuickTime's trim window is such a strip, so its bar was reported about 80 in 1000 too high and every drag landed on the title bar. `_cut` now sends a part whose short side is under half its long one inside a better-shaped picture, the rest painted out with the helper's `keep`; a helper that does not know `keep` gets the plain strip, never the surroundings. On a screenshot of a failed run the sound is found at 255 to 664 (truth 256 to 664) and the bar at the right height.

**What a look showed now stays** (`task.saw`, the last 6, names and not places). The first icon look in finder-dedupe-photos named all three pairs of same-coloured pictures; the note was gone a few steps later and it looked about a hundred times more.

Pilot suite 662 OK (3 skipped). Neither change has been through a live task yet.
