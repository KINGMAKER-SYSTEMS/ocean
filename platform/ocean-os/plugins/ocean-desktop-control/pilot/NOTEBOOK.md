# The notebook: experience instead of hand-written know-how

`pilot/notebook.py` keeps a notebook for each Mac. It records what actually worked on that Mac, and what did not. The notebook is built from the pilot's own journals, and nobody writes per-app recipes by hand. The same journals become training data through `train/export.py`, described in `train/README.md`.

It is not wired into the loop yet. The proposal below says how it should be.

## What a note is

A note is one JSON line in `<notebook dir>/notes.jsonl`. The folder is owner-only and lives outside the source tree; the constructor refuses a folder inside the repo. There are two kinds of note.

**Recipe.** "In TextEdit, for *title launch notes bold bigger save*, this worked 2 of 2 times:"

```
select <from goal> in textarea ; key cmd+b ; menu "Format > Font > Bigger" ; key cmd+s
```

The commands use the planner's own command language. Element numbers mean nothing on another screen, so they are replaced by the element's role and name: `press button "Add Tags"`, `click row <item> cmd`. Anything that came from the task itself becomes a placeholder:

- typed text becomes `<from goal>` or `<text>`;
- a file or row whose name is in the goal becomes `<from goal>`;
- any other content row becomes `<item>`;
- a folder becomes `<folder>`;
- a path becomes `<path>`;
- a count such as "(3 Items)" is dropped;
- quoted text inside a control name becomes `“…”`.

A recipe also keeps:

- the app;
- every app the task used;
- the goal's content words;
- success and failure counts;
- up to 5 pieces of evidence (task id, verified or claimed, by bench or by disk);
- the median step time;
- the task's wall time;
- when it was last used.

**Pitfall.** For example: "In TextEdit, `menu "Edit > Find > Find & Replace…"` is not a menu command there; what worked instead: `menu "Edit > Find > Find and Replace…"`".

A pitfall comes from one of two sources:

- a command that failed in a way that says something about the app: a missing or greyed-out menu command, or a field that did not take the keyboard;
- a reply that ran and left the screen unchanged. This is a "soft" pitfall.

A pitfall is not written when:

- the planner picked a bad number;
- the person declined a review;
- the element has no name.

## When notes are written

`learn(journal_rows, outcome)` reads one finished task:

- **Recipes need a verified success.** That means a benchmark verdict (`outcome=True`), or the pilot's own disk confirmation for a goal that asks to save. The confirmation is the loop's "saved at … (the file is on disk, written during this task)" note. An unverified "done" writes no recipe; `learn_explained` gives the reason.
- **The recipe is the clean path.** Replies are left out when they:
  - were invalid;
  - were dropped or interrupted;
  - had a failed command;
  - were followed by "Screen changed: NO";
  - were sent again later, in which case only the last copy is kept.
- **Long paths are refused.** A path of more than 10 commands is not stored, because it wandered too much to generalise.
- **Verified failures** count against the recipes they repeat (same app, command overlap ≥ 0.7) and are never stored on their own. A recipe with `fail ≥ ok + 2` is forgotten.
- **Pitfalls come from any task.** The failure itself is a fact. The "what worked instead" part is only added when the task was verified successful.
- **Some tasks teach nothing.** If the goal mentions credentials or holds a secret-looking string, or any text went into a secure or credential field, or any typed text matches `risk.SECRET_TEXT`, nothing is learnt from the task.
- **What notes never contain:** typed text, file contents, or paths.

`Notebook.add(notes)` merges duplicates and adds up their counts. It writes atomically (a temp file, then fsync, then rename, mode 0600). It caps the store at 3000 notes or 2 MB, keeping the notes with the most evidence and the most recent use; older notes lose weight with a 30-day half-life.

## How recall ranks

`Notebook.recall(app, goal, observation_text, limit=3, max_chars=700)` returns a short block of text, or "" when nothing fits well.

1. **Candidates.** Candidates come from an inverted word index, built from the goal's content words. These are lightly stemmed, so "invoices" matches "invoice".
2. **Overlap.** A note needs at least 2 shared words, or 1 when both the goal and the note are tiny.
3. **Score.** The score multiplies these factors:
   - the cosine overlap of the words;
   - the app weight: 1.0 when the note's app is the app in front, 0.7 when it is one of the note's other apps, 0.45 when it is neither, because the task may open the app itself;
   - the success rate, `(ok+1)/(ok+fail+2)`, which must be above 0.5;
   - proof: up to +40% for repeated successes;
   - a length penalty above 8 commands;
   - recency, with a 30-day half-life;
   - a small bonus when names in the note are on screen now.
4. **Threshold.** Notes scoring under 0.3 are dropped.
5. **Pitfalls.** A pitfall is recalled only for the app in front, and only if it is hard or was seen at least twice.
6. **Twins.** Among recipes for nearly the same intent in the same app, the one that agrees most with its twins wins, and the others are hidden. So the usual way shows, not a one-off detour.
7. **Formatting.** Every line goes through `one_line`, so it cannot add lines of its own to the prompt. The ids used are left in `last_recalled` for feedback.

Recall over 3000 notes takes well under 5 ms; a unit test checks this.

## Proposal for wiring it into the loop (for the lead)

1. **Config.** Add `notebook_dir`, defaulting to `<state_dir>/notebook`, and create `Notebook(cfg.notebook_dir)` in `Pilot.__init__`. Any exception should turn the notebook off; it must never break a task.
2. **Recall.** At the start of `_cycle`, on the first cycle and again whenever the front app changes, call `nb.recall(ob.app.get("name"), task.goal, "")`. Pass the result through the existing `note=` path of `ob.to_text` as one extra line. Do not put it in the system prompt, so the cached system prefix stays unchanged.
   - Keep the text on the task (`task.recalled`) so it is shown once per app, not on every step.
   - Journal it: `journal.write(task.id, "recall", {"ids": nb.last_recalled})`.
3. **Learning.** In `_finish`, on a worker thread, call `nb.add(learn(self.journal.history(task.id), outcome))`.
   - `outcome` is `None` in normal use: the journal decides, and only a disk-confirmed save counts.
   - The bench harness can later feed verdicts in with `bench_verdicts(results_dir)`.
   - If the task recalled notes, also call `nb.record(ids, ok)`, but only when the outcome is verified.
4. **Notes are hints.** They do not touch the risk gate. A recalled command still goes through parsing, validation and review like any other.

## Know-how in `prompts.py` the notebook makes unnecessary

These "Mac know-how" lines are per-app recipes. The notebook learnt equivalents from the 40 recorded runs:

- **"Finder, items into a new folder: select them ; menu "File > New Folder with Selection" …"** The notebook learnt a Finder recipe: click rows, then `menu "File > New Folder with Selection"`, then `type <from goal>`, then `key return`.
- **"Finder, tag the selected items: press the Add Tags … key return ; key return …"** The notebook learnt a Finder recipe: `press button "Add Tags" ; type <from goal> ; key return ; key return`.
- **"To format text, select it by naming it and change it in one reply …"** The notebook learnt a TextEdit recipe that worked 2 of 2 times.
- **"The macOS version is under menu "Apple > About This Mac"."** The notebook learnt this as part of a TextEdit checklist recipe. It is weak, since it comes from a single run.
- **"If an app starts on an Open panel, key cmd+n makes the new document straight away."** This is learnt inside the "new note" recipes (`open "TextEdit" ; key cmd+n ; …`).
- **The Find and Replace example in the `menu` line.** This is learnt as a TextEdit recipe, together with the pitfall that "Find & Replace…" is not the menu's name.

These lines are general behaviour, not app recipes, and should stay:

- the `goto` rule (a pilot feature);
- "A window's location is given …";
- `menu` in general;
- cmd-click to select several items;
- `open "Name"` to start apps;
- cmd+up / cmd+down in text;
- joining commands;
- "do not repeat".

Remove a recipe line only after the notebook has a verified note for it on the Mac in question. On a fresh Mac the notebook is empty, so the first run of each kind of task has no help, and the benchmark should be rerun once the lines are gone.
