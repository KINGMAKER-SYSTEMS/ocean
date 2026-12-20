# Grounding benchmark

Can a small local vision model, given a screenshot and a description such as
`the "Save" button`, say where to click? This measures that on the pilot's own
recorded screens, against any OpenAI-compatible endpoint. The prompt formats
and coordinate conventions live in `pilot/grounders.py` (and its tests in
`pilot/tests/test_grounders.py`), so the pilot and the benchmark use the same
code.

Python 3.9 standard library only. Image scaling and the debug drawings use
macOS `sips`.

## 1. Build a test set

The pilot must have run with `--keep-frames`, so its state directory has
`tasks/*.jsonl` and `frames/<task>/NNN.jpg`.

    python3 -m bench.grounding.build STATE_DIR OUT_DIR [--per-screen 30] [--draw 12]

Only steps that sent a screenshot to the planner can be used: those
observations list each element's centre as `@x,y` in 0..1000 of the
screenshot. The frame for each such step is found by recomputing the
`image` hash the journal records, so the pairing is exact. An element becomes
an example when its role is a click target (button, row, option, pop-up,
checkbox, text field, link, ...), it has a name that is unique on that screen,
and its centre is on the image. The same element on a near-identical later
screen is dropped, and at most `--per-screen` examples (seeded sample) come
from one screen.

The journal keeps centres, not sizes, so each `box` is an estimate
(`box_source: "estimated"`): centred on the element, reaching halfway to the
nearest element on the same line and in the same column, clamped by role. It
is usually smaller than the real control. `--draw N` writes annotated PNGs to
`OUT_DIR/check/` (red: box, green: centre) so the mapping can be checked by
eye. The images are someone's real screen: keep `OUT_DIR` outside the repo.

## 2. Score a model

    python3 -m bench.grounding.score OUT_DIR --base-url http://127.0.0.1:11434/v1 \
        --model MODEL --family holo2|guiowl|qwen|tars [--style point|json] \
        [--max-width 960] [--limit 60] [--seed 7]

The examples are shuffled with a fixed seed, so `--limit 60` is a prefix of
`--limit 200`. Each answer is appended to
`OUT_DIR/results/<model>-<family>-<style>-<width>.jsonl`; a rerun skips what
is there, so a stopped run resumes. `--extra '{"max_tokens": 64}'` merges
fields into every request (the family defaults are temperature 0, a small
`max_tokens`, and `reasoning_effort: "none"` for the Qwen-based families,
which turns thinking off on Ollama). With an Ollama model, give it a small
context (`PARAMETER num_ctx 8192` in a Modelfile): some GGUFs default to their
full 262k context and then reserve tens of GB.

Requests are streamed, one at a time.

## What the numbers mean

- `hit`: share of examples whose point lies inside the estimated box. Because
  the boxes are small, this is a lower bound; a click on the far end of a wide
  row counts as a miss.
- `nearest`: the point is closer to the target's centre than to any other
  element's centre on that screen, and within 60 px of it. Kinder to wide
  controls, harsher where controls are crowded.
- `parsefail`: replies with no readable point. `errors`: timeouts and HTTP
  failures (also counted as misses).
- `med_s`, `p90_s`: seconds from request to the last token.
- `ttft_med`: seconds to the first token of any kind.
- `cold_med`: seconds for the first question about each screen in the run.
  Servers that cache the image (Ollama does) answer later questions about the
  same screen much faster (`warm_med`). The pilot looks at a new screen almost
  every step, so `cold_med` is the number to plan with.
- `dist_px`: median distance from the point to the element's centre, in
  pixels of the recorded frame.

Every figure is per run on one machine with one model loaded; a different
load on the machine changes the timings. Ground truth comes from the
accessibility tree: an element that is present but drawn only on hover, or
whose frame an app reports wrongly, is an example no model can hit, so the
best possible score is below 100%.
