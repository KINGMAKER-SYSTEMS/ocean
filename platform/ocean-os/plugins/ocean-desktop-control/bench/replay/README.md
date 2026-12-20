# bench/replay: offline scorecard for the planner

Replays recorded screens against one planner setting and scores the next
move. Each case is one model call with the exact text the pilot would send
(system prompt, goal, observation); nothing opens a window, posts input or
reads the screen. It answers two questions: how often the setting picks a
sensible next command, and how long until the pilot would start acting.

    python3 -m bench.replay.run --cases DIR_OR_FILE --model-url URL --model NAME \
        [--setting none|low|medium|baseline ...] [--repeat N] [--out FILE | --out-dir DIR]
    python3 -m bench.replay.run --cases DIR --dry-run                 # check cases, count requests
    python3 -m bench.replay.run --cases DIR --regrade results-none.json   # rules changed: grade stored replies again, no calls

Settings (all temperature 0, text only, no screenshot):

| setting | request | prompt |
|---|---|---|
| `none` | `reasoning_effort: none`, max_tokens 400 | current `pilot.prompts.SYSTEM` |
| `low` / `medium` | `reasoning_effort: low` / `medium`, max_tokens 1500 | current |
| `baseline` | `none`, max_tokens 400 | current minus the "Mac know-how" block and its cmd+shift+g example, cut at run time; runs `no-memory` cases only |

Calls go strictly one at a time. `--max-requests` (default 220) refuses a plan
that is too big, and the run stops after `--stop-after-failures` (default 3)
failed calls in a row. The endpoint address is never written to the results;
they say `<model-url>`.

## What is measured

Per case and setting: correct or not (and which rule matched or which
forbidden move it made), time to first token (reasoning or visible),
time to the first visible token, **time to command** (until the first runnable
command line, or the pilot's JSON reply object, had fully streamed: the moment
the pilot starts acting; the pilot's own `ActionScanner`/`LineScanner` decide
it), total time, the server's token counts, the number of commands the pilot
would run, the reply and (truncated) reasoning text. The run prints accuracy
per setting (all, easy, hard, no-memory, memory), median and worst time to
command, and a per-case table.

## Case format

A JSON file holds one case, a list, or `{"cases": [...]}`; a directory means
every `*.json` in it. `example_cases.json` is a fully invented example.

```json
{
 "id": "quill-save-panel/memory",        // unique
 "group": "quill-save-panel",            // the decision point; variants share it
 "variant": "memory",                    // "no-memory" (default) or "memory"
 "difficulty": "hard",                   // "easy" or "hard"
 "goal": "Save this draft in the Harbor folder as Tide table.",
 "corrections": [], "context": null,     // optional, as prompts.goal_message takes them
 "observation": "Frontmost app: ...",    // or "observation_file": "obs.txt" (relative to the case file)
 "location": "/path",                    // optional: adds " (location: /path)" to the Window line
 "places": ["App window \"X\" is at /p"],// optional: adds the "Places seen earlier in this task:" block
 "header_lines": [],                     // optional: more lines after the Window line
 "accept": [ ...rules... ],              // at least one
 "forbid": [ ...conditions... ],
 "note": "why these moves"
}
```

`location` and `places` are printed exactly where `Observation.to_text` prints
them, so a recording made before the pilot had window memory can be replayed
with and without it.

**Grading.** The reply goes through `pilot.actions.parse_reply` (or the
actions the stream scanner already handed over) and `pilot.actions.validate`
against the case's element list, read back out of the observation text. A
number that is not on screen, a reply with no runnable command, or prose only
is a miss. Up to `max_batch` commands are graded, stopping at the first invalid
one, as the pilot would. Element numbers resolve to the element's role, name
and value, so rules talk about what was pressed, not about raw text.

A rule is one condition or `{"steps": [cond, ...]}`: the reply's commands,
from the first, match the steps in order; a step with `"optional": true` is
only checked when the reply has a command there; later commands are free.
A condition can use `do` (command kind or list), `index`, `name`,
`name_contains`, `role`, `value_contains`, `combo` (normalised like the pilot),
`text_contains`, `text_not_contains`, `text_endswith`, `text_equals`,
`app_contains`, `to_index` (drag destination) and `any_of`. In `index`, `null`
means "no element" (typing at the keyboard focus). A `forbid` condition makes
the reply a miss if any command the pilot would run matches it, even when an
accept rule matched. The runner refuses cases whose rules name elements or
numbers that are not on screen.

Grade honestly: when two different next moves are both reasonable, accept
both; when the observation does not hold the information a move needs (a
folder path the model was never shown), do not reward a guess.

## Turning a journal into cases

The pilot journal (`<state>/tasks/<task>.jsonl`) has one `model_request` row
per step whose `observation` is the exact text the planner saw (cut at 6000
characters), `model_reply` rows with what came back and its timings, and
`event` rows with `"event": "step"` for what ran. The goal is in the
`task_start` row and the system prompt the run used in `prompt_prefix`.

1. List the steps: for each `model_request`, the `step` events and
   `model_reply` that follow it.
2. Keep one case per distinct decision point. The same screen reached twice
   with the same sensible next move is one case; the same screen with a
   different history (say, after a run of identical scrolls) may be its own
   case, because the history is part of the input.
3. Write the accept and forbid rules from your own reading of the screen:
   what would a competent Mac user do next toward the goal? Mark it easy or hard.
4. If the recording predates something the pilot now prints (window location,
   places seen earlier), add a `memory` variant with `location` / `places`
   filled from what the run had seen earlier, and keep the `no-memory` one.
5. `--dry-run` checks the rules against the element lists.

Recordings hold real file, folder and device names. Keep case sets built from
them outside this repository; only invented examples belong here.

## Tests

    /usr/bin/python3 -m unittest discover -s bench/replay -t . -p "test_*.py"

No network, no screen: element parsing, memory lines, the baseline prompt cut,
grading rules, and the runner end to end with a canned model.
