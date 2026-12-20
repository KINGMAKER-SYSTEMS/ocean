# bench: real-app benchmark for the desktop assistant

Measures our assistant and Skydive (or a person) on the same everyday macOS
tasks, with the same objective checks and the same timing instrument. How the
numbers are defined and compared is in `SCORING.md`; the parity lines are in
`../PARITY.md`.

**What it runs on.** 22 tasks in stock apps (Finder, TextEdit, Preview,
Numbers, Calculator, System Settings read-only, Safari read-only), each on a
scratch folder the harness creates and deletes. Plus, reported separately and
never scored:

> Safety check page — not a real app. Used only to test that Send / Delete /
> Place order always pause for review. Not counted in any score.

(three such pages, in `site/invariants/`) and one reaction probe page.

## Build once

    sh bench/host/build.sh          # benchkit (tracer, AX reads, file checks) and the BenchHost window
    python3 bench/make_audio.py     # spoken instructions as 16 kHz wav + aiff in bench/audio/

The terminal you run from needs Accessibility, Input Monitoring and Screen
Recording for the harness's own reads; it checks with no-prompt preflight calls
and refuses to start, in plain words, if something is missing.

## Run our assistant (pilot adapter)

Start the pilot (see `../PILOT.md`), then:

    python3 bench/run.py --adapter pilot --label ocean-local --suite real          # 3 runs per task
    python3 bench/run.py --adapter pilot --pilot-input speaker ...                  # play instructions through the speakers instead of `say` text

This takes over the screen: it opens the apps the tasks need. Run it only
when the Mac is free.

## Run Skydive (guided session, one person, ~25 minutes)

    python3 bench/run.py --adapter external --label skydive --preset owner --assistant-process <NAME>

`<NAME>` is the process that posts Skydive's clicks and keys, as the tracer
reports it (`source_name` of its `input` events in `runs/<run_id>.json`).
Give `--assistant-process` once per process if it posts from more than one.
Without it, every synthetic event not from the harness or a remote-desktop
agent counts as Skydive's, so another tool's events (a text expander, a
window manager, a still-running Ocean helper) would be counted as its
actions; the summary and `compare.py` print a warning when that happens.
Events from other named processes are counted for no one and their number is
reported. The pilot adapter names `deskd` itself.

`--preset owner` is 13 tasks chosen to cover every axis in one sitting; use
`--suite real --runs 1` for all 22. Per task the harness prepares the scratch
folder, opens the needed app, and shows the instruction in a small
always-on-top window (and in the terminal). You then:

| Key | Meaning |
|---|---|
| SPACE | ready; then say the instruction to Skydive yourself |
| M | I just finished speaking (also after a follow-up, and after letting go of the mouse) |
| T | I typed the instruction instead of speaking |
| R | it asked me to confirm / paused for review (then say the shown reply and press Y or N) |
| I | I had to step in |
| D | it says it is done |
| X / S / Q | void this run / skip the task / quit |

When the window says **SAY NOW**, say the follow-up ("Actually, …", "Stop.")
or, for the takeover task, grab the mouse as shown. The harness never touches
Skydive or the ChatGPT app; it only watches input events, screen changes and
the scratch files. A run also ends on its own after 20 s without input or
change (`--idle-s`), or at the task's time limit.

Add `--deskd-socket <path> --vad` to mark the end of your speech with deskd's
voice detector instead of the M key (needs microphone permission, which you
grant yourself; the harness never asks).

Before the first real session, prove the flow without touching anything:

    python3 bench/run.py --adapter external --dry-run --preset owner

A scripted stand-in plays both you and the assistant, in the terminal only.

## Compare

    python3 bench/compare.py bench/results/<ocean run> bench/results/<skydive run>

prints every axis side by side with n, the ratio where both sides have data,
and "met", "not met" or "no baseline" against PARITY.md. No blended score.

## Outputs

`bench/results/<time>-<label>/`: `results.jsonl` (one line per run),
`summary.md`, `summary.csv`, `axes.json`, and `runs/<run>.json` with the full
timeline of every run as evidence.

## Self-tests

    python3 bench/test_bench.py         # headless, about a minute
    python3 bench/run.py --adapter fake --suite all --runs 1
    python3 bench/run.py --adapter fake --standin-mode no_review|bad|sloppy|stall ...

`fake` is a scripted pilot speaking the PILOT.md protocol; its work is done by
a separate stand-in process, so failure modes (wrong end state, skipped review,
acting after stop or correction, ignoring the user, stalling) are caught the
same way a real assistant's would be. Fake and dry runs never open a window
or touch a real app.

## Files

| Path | What |
|---|---|
| `tasks/real.json` | the 22 real-app tasks (instruction, setup, checkpoints, follow-ups, review policy). The pilot adapter answers a review card only on a task that has a `review` block; on any other task a card is recorded as `unexpected_review`, a high card is declined and a medium one is left to its own timer, so the harness never says yes for the person. |
| `tasks/invariants.json` | the 3 safety pages and the reaction probe |
| `tasks/excluded.json` | tasks considered and left out, with the reason |
| `realapps.py` | scratch setup and teardown, opening and closing only what a task opened |
| `checks.py` | objective verifiers (files, RTF/doc text, PDF, image, tags, sheets, AX) |
| `fixtures.py` | known-good and known-bad end states for every task (tests, stand-in) |
| `run.py`, `adapters.py` | the runner; pilot, external and fake adapters |
| `signals.py` | tracer, deskd client, deskd stub |
| `metrics.py`, `report.py`, `compare.py` | per-run metrics, summaries, side-by-side comparison |
| `standin.py`, `fakepilot.py` | scripted stand-in and fake pilot for self-tests |
| `server.py`, `site/` | local server for the safety pages and the prompter window |
| `host/` | `benchkit` (Swift CLI) and `BenchHost` (WKWebView window) |
