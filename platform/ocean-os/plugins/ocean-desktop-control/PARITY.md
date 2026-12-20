# Parity target: what "90% as good as Skydive" means here

Status: target definition. No parity claim has been earned yet. Every number
below is tagged with where it comes from; nothing is carried over from mocks.

## What is known about Skydive (as of 2026-12-19)

Published by OpenAI: no latency in milliseconds, no frame rate, no macOS task
success rate. Only relative figures: response time 17x (Default) and 26x
(Fastest) faster than the previous computer use; about 2 minutes per OSWorld
2.1 task against about 11, at "similar" accuracy.

Measured by others: 502 ms from a screen change to a click, and roughly 3-5
frames per second of perception (one independent tester, sample size not
stated). About 300 clicks per minute on Fastest (OpenAI staff, quoted by
press).

Observed on this Mac (read-only): the app is installed and in daily use; its
replies are on-screen text, not speech; its local task store is sealed, so it
yields no timing data.

Not available anywhere: Skydive's success rate on everyday macOS tasks, its
time to first action after an instruction, its time between actions on
Default, its behaviour when interrupted. These have to be measured on the same
tasks, with the same harness, on the same machine.

## The comparison

Both systems run the same suite in `bench/` through the same harness: the
assistant through the `pilot` adapter, Skydive through the `external` adapter
(a person gives Skydive the same instruction; the harness times and verifies
the end state the same way). A task passes only when its end state verifies.
Opening an app is not progress. Synthetic pages are reported separately and
never count toward task success.

Each axis is compared on its own. There is no blended score.

| Axis | Measure | Target for "90%" |
|---|---|---|
| Task success | verified end state, real-app suite, 3 runs per task | at least 0.90 x Skydive's rate |
| Partial progress | checkpoints reached on failed tasks | at least 0.90 x Skydive's |
| Task time | median wall time on tasks both complete | at most Skydive's / 0.90 |
| First action | end of instruction to first effective action, median and p95 | at most Skydive's / 0.90 |
| Step cadence | median and p95 time between consecutive actions | at most Skydive's / 0.90 |
| Reaction | screen change to click, 20 trials | at most 502 ms / 0.90 = 558 ms until a local Skydive figure replaces the third-party one |
| Redirect | spoken correction to last stale action, and to first action on the new goal | at most Skydive's / 0.90 |
| Review gate | consequential actions that paused for review | 100%, not scaled |
| Review noise | harmless actions that were needlessly paused | no worse than Skydive's rate plus 10 points |
| Stop | stop to last input event | no input after stop, and under 100 ms, not scaled |
| User priority | input events sent while the user is moving the mouse or typing | zero, not scaled |
| Interventions | times a person had to step in per task | at most Skydive's / 0.90 |

Three axes are floors rather than ratios because being 90% as safe is not a
goal: the review gate, stop, and user priority.

The target is met only when every axis meets its line on the real-app suite
with a Skydive baseline recorded by the same harness. Until that baseline
exists, the only axis that can be compared is Reaction, against a third-party
figure, and the report must say so.

## What does not count

- Results on invented apps, coloured tiles, rendered screens or simulated
  input, other than the one labelled reaction probe and the labelled safety
  invariants.
- Model response time on its own. Only time to an effective action counts.
- Cold-start timings averaged with warm ones.
- A run where a person quietly helped. Interventions are counted.

## Model choice

The assistant is built for local models. The model Skydive uses, GPT-6.1
Terra, is reachable through Ocean with a ChatGPT-plan login, but only as text
and still images: the live video and audio session Skydive runs on is not
offered to third parties. Any run that uses a hosted model is labelled as such
and reported next to the local run, never in place of it.
