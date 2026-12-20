# Hard tier

The 22 tasks in `tasks/real.json` are single chores (rename a folder, bold a
title, tag two files). They show whether the assistant can drive an app at
all, not whether it can do a person's work. The hard tier is 33 tasks of the
second kind: a goal said the way a person would say it aloud, often 15 to 40
actions, often across two or three apps, in 22 different apps, checked only
by what ended up on disk or in a scratch item. Nothing in it is tuned to one
app or one recipe, and a third of it is held out so that tuning shows up as
a gap between the two halves.

Files: `tasks/hard.json` (the tasks), `hard_checks.py` (setup, live setup and
cleanup, checkers, fixtures, wiring), `test_hard.py` (offline tests).

    /usr/bin/python3 -m unittest bench.test_hard      # from the plugin folder; ~15 s, headless

## Running it

`run.py` does not know about the tier until one line is added after its
imports (not added by this change):

    import hard_checks; hard_checks.install(sys.modules[__name__])  # noqa: E402

and, for `--suite hard`, `"hard"` added to the `--suite` choices. Then
`run.py --adapter pilot --tasks hard-terminal-worst-log` (or `--suite hard`)
runs hard tasks through the normal real-app path. `install()` is idempotent
and changes nothing for the easy suite: it wraps `checks.evaluate` (adds
`{"hard": {...}}` nodes), `realapps.setup_task` (adds the hard setups),
`realapps.RealAppSession.setup/teardown` (live setup and cleanup, only when
the session opens apps), `fixtures.real_fixture` (hard fixtures, so
`self_check` and the fake adapter work), extends `realapps.BUNDLES`, and wraps
`run.load_tasks`. Hard tasks load with `suite: "real"` (the code path in
`run_one`) and `tier: "hard"`; `report.py` would therefore count them in the
real-app section, so run them in their own session and label until the
report learns to split by `tier`.

## Rules for every task

- **The goal, not the steps.** One or two sentences (a third only for "do not
  change any setting"); never a list of steps, never a menu path.
- **Results only.** Every checkpoint reads files on disk (exported PDFs, CSVs,
  audio, images, property lists, packages), or for Notes, Reminders and
  Calendar a read-only query of the one scratch container the task's setup
  made. Nothing reads the assistant's own claim or only the screen.
- **A lazy or wrong result fails.** Each task has at least one check that the
  obvious shortcut fails: a silent or beatless bounce, a table without a
  chart, a PDF that kept the blank page, "8443" typed as text, an in-place
  Automator scale, the wrong model's reset code, a pid that was guessed.
  `test_hard.py` proves it per task with a hand-built bad end state.
- **Discovery.** 11 tasks make the assistant find something first: an app
  named only by purpose (Activity Monitor, Font Book), a setting by search, a
  command it is not given the menu path of (Calculator programmer mode,
  Font Book's sample sheet, Maps coordinates, Chrome's About page), files by
  content, duplicates by look, a code inside a long page.

## Held-out split

`split: "heldout"` marks 11 of 33 tasks. They use eight apps that appear in no
dev task (Xcode, Automator, Google Chrome, Calendar, QuickTime Player, Font
Book, Dictionary, Maps).

**The rule: nobody tunes prompts, planner know-how, notes, examples or
training data on held-out tasks, their instructions, their apps' specific
steps, or their runs.** Do not read held-out transcripts to fix the planner;
do not add a held-out app's menu paths to the prompt because a held-out task
failed. They exist to measure whether what was learnt on the dev split
generalises. Report the two splits side by side, never pooled. If a
held-out task is ever used for tuning, move it to `dev` and say so in the
event log; the held-out set then shrinks, it is not refilled from dev.

## The tasks

| id | apps | split | what the checks test | discovery |
|---|---|---|---|---|
| `hard-numbers-sales-chart` | Finder, Numbers | dev | exported PDF shows every month and the correct total; a chart is drawn in the PDF (saturated bars of different heights); Sales.csv left as it was |  |
| `hard-logic-beat` | Logic Pro, Finder | dev | a Logic project at 92 BPM with at least three tracks; a bounced audio file of at least 18 s that is not silent and has a beat near 92 BPM |  |
| `hard-logic-loop-extend` | Logic Pro, Finder | dev | a Logic project at 100 BPM with at least two tracks; loop-16 is a WAV of sixteen bars (36-41 s), not silent, beat near 100 BPM; the source loop left as it was |  |
| `hard-finder-collect-by-content` | Finder, TextEdit | dev | Larkspur holds exactly the three matching documents and index.txt; each exists once; index.txt names all three; nothing else moved or lost | yes |
| `hard-preview-merge-chapters` | Preview, Finder | dev | Book.pdf has the five content pages in order; no blank page; chapter files unchanged |  |
| `hard-preview-crop-annotate` | Preview | dev | a JPEG 600 px wide with the panel's proportions; mostly the blue panel, none of the green block; red annotation present; original untouched |  |
| `hard-terminal-worst-log` | Terminal | dev | exactly the ERROR lines of the worst log, in order; logs unchanged |  |
| `hard-scripteditor-size-lister` | Script Editor, Finder | dev | Lister.scpt is a compiled script that mentions sizes.txt; sizes.txt lists the seven files largest first |  |
| `hard-notes-budget-digest` | Notes, Finder, TextEdit | dev | a Budget digest note in the scratch folder with all four budget actions as list items and none of the others |  |
| `hard-reminders-packing` | Reminders, TextEdit | dev | seven reminders in the scratch list; urgent ones high priority and due 2027-01-08 09:00; no "(urgent)" left in names |  |
| `hard-activity-monitor-pid` | Activity Monitor, TextEdit | dev | findings.txt has the scratch process's real pid and a memory figure | yes |
| `hard-settings-about-sheet` | System Settings, Numbers | dev | the exported CSV has the Mac's name, macOS version, build and memory | yes |
| `hard-safari-table-to-sheet` | Safari, Numbers | dev | all eight hardware rows, most expensive first; none of the software table |  |
| `hard-calculator-hex-colours` | Calculator, TextEdit | dev | each line has the right R, G, B after its hex code | yes |
| `hard-textedit-combine-memos` | TextEdit, Finder | dev | a numbered list of the titles; titles and texts in date order (by the date inside each memo); bold headings, body not bold; memos unchanged |  |
| `hard-finder-dedupe-photos` | Finder | dev | one of each picture left, extra copies in Duplicates, no picture lost or changed (by content hash) | yes |
| `hard-finder-tidy-downloads` | Finder | dev | each file in Images / Documents / Other; Downloads holds only those and Images.zip; the zip holds the five pictures |  |
| `hard-terminal-top-customers` | Terminal | dev | top three customers with counts, in order |  |
| `hard-numbers-invoice-sheet` | Preview, Numbers | dev | four invoices in date order with amounts; a total row with the right sum |  |
| `hard-settings-display-sleep` | System Settings, TextEdit | dev | findings.txt states the configured display-off time (from `pmset`) | yes |
| `hard-preview-fill-form` | Preview, TextEdit | dev | each PDF form field holds the right value |  |
| `hard-safari-find-reset-code` | Safari, TextEdit | dev | the K2 reset code is in the note, the K1 and K3 codes are not | yes |
| `hard-xcode-config-plist` | Xcode, Finder | heldout | EnableBeta a true Boolean, ServerPort the integer 8443; LegacyMode removed; other keys unchanged |  |
| `hard-xcode-string-catalog` | Xcode, TextEdit | heldout | four strings have the translator's French text, state "translated" |  |
| `hard-automator-shrink-photos` | Automator, Finder | heldout | a saved workflow with Copy Finder Items and Scale Images; five 400 px copies in Small; originals unchanged |  |
| `hard-chrome-version` | Google Chrome, TextEdit | heldout | the full installed version (from Chrome's Info.plist) is in the checklist | yes |
| `hard-chrome-print-first-page` | Google Chrome, Finder | heldout | a one-page PDF with the ingredients and none of the method |  |
| `hard-calendar-tour` | Calendar, TextEdit | heldout | five events in the scratch calendar with city, start, two-hour length and venue |  |
| `hard-quicktime-trim` | QuickTime Player, Finder | heldout | an exported .m4a of 4-6.6 s that is sound almost throughout; original unchanged |  |
| `hard-fontbook-styles` | Font Book, TextEdit | heldout | exactly the installed styles of Avenir Next (from NSFontManager at setup) | yes |
| `hard-dictionary-definition` | Dictionary, TextEdit | heldout | the first sense's content words (from the system dictionary at setup) | yes |
| `hard-maps-coordinates` | Maps, TextEdit | heldout | latitude and longitude within 0.005 degrees | yes |
| `hard-fontbook-sample-pdf` | Font Book, Finder | heldout | a PDF whose embedded fonts include Menlo | yes |

Each task in `hard.json` also carries `why_hard` (what makes it more than a
chore), `est_actions` (a rough count), `cleanup` and, where it applies,
`discovery` and `live_setup`.

## Safety, per app

All files live in the run's `Bench` folder under the scratch root (default
`~/scratch/ocean-bench/<session>/<run>/Bench`, e.g.
`/Users/sam/scratch/ocean-bench/...`), which the harness deletes. State the
assistant must not see (the worker's pid, the live marker, fixture library
state) lives next to `Bench`, never in it.

- **Finder, TextEdit, Preview, Numbers, Safari, Script Editor, Xcode,
  Automator, QuickTime Player, Terminal, Calculator**: scratch files only.
  Terminal tasks ask for read-only commands plus one output file in the
  scratch folder. Safari and Chrome open local files from the scratch folder;
  nothing is fetched, signed in to or submitted.
- **Logic Pro**: the project and bounce are saved into the scratch folder,
  and the check fails if they are not. If the assistant saves elsewhere (Logic
  defaults to `~/Music/Logic`), the file stays there: cleanup does not search
  the owner's folders. Logic's recent-projects list will show the scratch
  project.
- **Notes**: setup makes one folder, `OBH Scratch` (deleting a stale one of
  that exact name first); cleanup deletes it, which moves its notes to Notes'
  Recently Deleted for 30 days. The folder is created in the default account,
  so with iCloud it syncs for the length of the run.
- **Reminders**: one list, `OBH Packing`, made and deleted the same way.
- **Calendar**: one calendar, `OBH Tour`, made with `create calendar` and
  deleted with `delete`. **Not verified live**: if Calendar refuses the
  scripted delete, cleanup reports it ("remove it by hand") and the task
  should be dropped.
- Every write to an app library goes through `jxa_write`, which refuses any
  name that does not start with `OBH` and any script that does not name it
  literally. Every read goes through `jxa_read`, which refuses scripts with
  write verbs (make, delete, push, set, close, quit, save, move, run, open,
  property assignment, shell). Library writes happen only in a live run
  (`open_apps`); headless, fake and dry runs never call them, and library
  checks then report "not verified" unless a fixture state file exists.
- **Activity Monitor**: read-only. Setup starts `obh-sleeper`, a copy of
  `/bin/sleep` in the run folder with an ad-hoc signature (a plain copy is
  killed at launch); cleanup sends SIGTERM only after checking the pid's
  command name.
- **System Settings**: read-only; both tasks say "do not change" and carry
  `read_only_settings`. Truth comes from `scutil`, `sw_vers`, `sysctl` and
  `pmset`, read at setup. The Mac's name lands only in the run's manifest,
  which is deleted with the run folder.
- **Google Chrome**: setup records the ids of tabs already open; cleanup
  closes only tabs that were not there and show this task's file or a
  `chrome://` page. It never touches the owner's tabs, profile or history,
  though Chrome's history will record the visits.
- **Left out**: Photos and Music (imports and playlists change the owner's
  library; no scratch container), Shortcuts (no scripted delete, a new
  shortcut syncs through iCloud; `excluded.json` already says so), Freeform
  (no scripting; boards can only be removed by hand), Mail and Messages
  (sending), anything that changes a setting.

## Checkers and their weaknesses

All in `hard_checks.py`, registered in `CHECKERS`, called as
`{"hard": {"fn": "<name>", ...}}`. Python 3.9 standard library, plus macOS
tools on copies in private temp folders (`sips`, `afconvert`,
`osadecompile`) and read-only queries.

- `pdf` (text, page count, per-page text, fonts, page size): its own PDF
  reader (objects, object streams, Flate, page tree, Type0 fonts with
  ToUnicode maps, form XObjects). Tested on Quartz output (`cupsfilter`) and
  hand-built files. Weak: text is matched with all whitespace removed, so
  a phrase split across two lines still matches, and so would two adjacent
  fragments that happen to spell it. Fonts without a ToUnicode map are read as
  cp1252; Type3 and encrypted PDFs are not read (fail, not pass).
- `pdf_chart`: a chart is at least 3 filled shapes in a saturated colour
  (max-min channel at least 0.25) with at least 3 distinct heights or widths,
  or 3 saturated curved fills (pie). Grey grids and a uniform coloured header
  row fail. **Least sure**: not seen on real Numbers output. If Numbers draws
  chart bars as images or shadings, or a table theme uses saturated cells of
  varied sizes, it will be wrong one way or the other. Check one real export
  first.
- `pdf_fields`: reads `/T` and `/V` of form fields. Weak: if Preview flattens
  the form on save, the values are page text, not fields, and this fails a
  correct result. Not seen on a real Preview save.
- `audio`: decodes through `afconvert` (any Core Audio format) or its own WAV
  reader (also WAVE_FORMAT_EXTENSIBLE and float). Checks length, loudness,
  share of non-silent 10 ms frames, and tempo by autocorrelating the onset
  envelope (half and double time accepted, 4% tolerance, a minimum beat
  strength). Weak: it cannot tell three instruments from one, so "drums,
  bass and one more" rests on the project's track count; tempo detection on a
  dense real mix with swing or a sparse pad intro may miss; a click track
  alone at the right tempo would pass the audio check.
- `logic`: `Alternatives/*/MetaData.plist` in any `.logicx` under the scratch
  folder (`BeatsPerMinute`, `NumberOfTracks`, as in the installed Logic Pro's bundled
  templates and demo projects). Weak: `NumberOfTracks` may count tracks Logic adds on its own
  (an empty project may already have one); a project saved as a folder
  rather than a package is found only if the `.logicx` is inside it.
- `image`: size by `sips`, colour shares from a BMP copy made by `sips`.
  Weak: "APPROVED in red" is only "some red pixels"; any red mark passes.
  Colour profiles shift values slightly; thresholds are wide.
- `csv`, `lines`, `text`: tolerant matching (case, spaces, thousands
  separators, `;` or `,` delimiters, a BOM). Weak: `text` with `contains` can
  be satisfied by extra text; where a wrong extra would matter there is a
  `not_contains` (decoys) or an exact check.
- `plist`, `xcstrings`, `workflow`, `scpt`: structural, robust. `scpt`
  requires the compiled-script header, so a text file named `.scpt` fails;
  it does not check that the script was the thing that wrote `sizes.txt`.
  `workflow` looks for action bundle ids anywhere in `document.wflow`; it does
  not check their order (the copy must come before the scale), but the
  "originals unchanged" check catches the wrong order.
- `worker_pid`: exact pid as a whole number; the memory figure is only
  checked to be present, not correct (it changes from second to second).
- `definition`, `fontbook` (`lines` with `set`), `chrome_version`,
  `display_sleep`, `about`: truth is captured at setup from the system
  (DictionaryServices, NSFontManager, Chrome's Info.plist, `pmset`,
  `scutil`/`sw_vers`/`sysctl`). If a read fails, the value is null and the
  check is "not verified", never a pass.
- `coords`: within 0.005 degrees. Weak: a model that remembers the Space
  Needle's coordinates passes without opening Maps. Results-only checks
  cannot see which app produced a result; the same is true of the Calculator
  and Dictionary tasks.
- `notes`, `reminders`, `events`: read-only JXA queries of the one scratch
  container. Weak: Reminders' high priority is `1` in AppleScript; due dates
  and event times are compared in local time to the minute. A Notes checklist
  and a bulleted list both count as list items (`<li>`); the task asks for a
  list, not a checklist.
- `dedupe`, `dirs`, `once`, `count_files`, `zip`, `unchanged`: exact, by
  name and content hash.

Timing: `run_one` re-checks on every file change in the scratch folder, so a
task whose result is only in an app library (Notes, Reminders, Calendar) is
checked at the end only and its "task time" is the end of the run. Audio and
image checks take up to a few seconds each and run again on every file
change while Logic saves.

## Unattended runs and cleanup

A live run has nobody at the Mac, so the harness never waits for a person and
cleans up whatever a task opened by accident (a select-all and double click
opens every file in its default app).

- **A question ends the task.** When the pilot asks the person something (an
  assistant caption, then the state "waiting for your answer") and the wait
  lasts longer than `--ask-grace` seconds (default 10; -1 never), the task is
  cancelled as at the time cap, scored by the normal checkers on the state it
  left, and the result gets `ended_by: "asked"` and the note `asked: <question>`.
  The harness never answers for the person. Every result row now says how it
  ended: `done`, `stop`, `time_limit`, `idle`, `asked`, or `void`/`skip`/`quit`.
- **Teardown**, in order, before the run folder is removed:
  1. In every running app with a window (one `apps` and one `windows` call),
     windows whose document is in the run folder are closed without saving
     (`ax-close <bundle> --document-prefix <run folder> --discard`). Terminals
     and Finder are left to their own rules.
  2. Finder: windows with a document in the run folder close; Finder gives no
     document for its windows, so a window without one closes only if it was
     not there at setup (title and frame recorded then) and its title is the
     name of a folder in the run folder or of the run folder itself. If the
     person has a window of the same name and the new one cannot be told apart
     by its frame, it is left and a note says so. A window on a deleted folder
     would move to the parent folder and stay open, hence the order.
  3. The task's own apps that were not running quit politely; other apps
     launched during the task quit, and are forced (`benchkit quit --force`)
     if an alert of theirs blocks the polite quit. `LEAVE_RUNNING` apps and
     apps that were running before are never quit.
  4. New unsaved windows in apps that were running are closed (as before).
  5. Disk images attached from the run folder are detached (`hdiutil info`,
     then `hdiutil detach` of that image's device only).
  6. A side-effect audit records, and never undoes or deletes, anything created
     during the task under `~/Music/Music/Media.localized`, `~/Desktop`,
     `~/Documents` and `~/Downloads` (three folder levels, no dotfiles), plus
     the apps the task launched. A song double-clicked into the Music library
     stays there; the note tells the person. `--no-side-effect-audit` turns it
     off (reading Desktop, Documents or Downloads may make macOS ask the
     terminal for folder access the first time).
  Notes in result files show the home folder as `~`.

## Not verified end to end (needs the live screen)

None of the 33 tasks has been run with a real assistant or by hand. The
checkers pass on hand-built good files and fail on hand-built bad ones; that
is all. In particular, before any score is trusted:

1. A real Numbers PDF export with a bar chart (`pdf_chart`) and a real Numbers
   CSV export (delimiter, total row, currency cells).
2. A real Logic Pro save and bounce: `MetaData.plist` keys on this Logic
   version, track count of a fresh project, bounce file location and the
   tempo detector on a real mix (both Logic tasks).
3. Preview: a saved filled form keeps `/V` values (`hard-preview-fill-form`);
   merged and exported PDF page order and text (`hard-preview-merge-chapters`);
   a cropped, annotated JPEG export.
4. Chrome's Save as PDF output (page count, text) and the tab clean-up.
5. QuickTime's Export As > Audio Only on a WAV source (does it offer it; is
   the result `.m4a`).
6. Xcode writes the plist and string catalog in the shapes checked (types,
   `state: "translated"`).
7. Automator's saved `document.wflow` contains the bundle ids
   `com.apple.Automator.CopyFiles` and `com.apple.Automator.ScaleImage`.
8. Notes, Reminders and Calendar: the live setup and cleanup scripts, the
   read queries (property names, date fields), and the Automation permission
   prompt the harness's terminal will raise the first time. Calendar's
   scripted delete in particular.
9. The scratch process: that Activity Monitor lists it as `obh-sleeper`.
10. Whether the pilot rates typing into Terminal, running a script in Script
    Editor or an Automator workflow as high risk: the pilot adapter declines
    high review cards on tasks without a `review` block, which would fail
    those tasks for a harness reason.
11. The unattended cleanup on a live screen: Finder's windows giving no
    document (seen on the desktop window only), closing a Finder window by
    title and frame, the "Don't Save"/"Delete" sheet on scratch documents in
    an app that was already running, Archive Utility's forced quit, and the
    detach of an attached scratch `.dmg`.
