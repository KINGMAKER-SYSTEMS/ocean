# Training data from the pilot's own runs

This folder turns recorded journals into chat-format examples (`export.py`) and scores a model on held-out steps (`eval.py`). Both use only the Python standard library, plus the `pilot` package next to this folder.

Journals contain whatever was on the screen, so they are private. Write the output outside the repo, on the Mac that made the journals. The export refuses an output folder inside the source tree.

## Export

```
cd platform/ocean-os/plugins/ocean-desktop-control
python3 -m train.export --journals ~/path/to/state/tasks --results ~/path/to/bench/results \
    --out ~/scratch/pilot-data --heldout 0.25 [--images]
```

The export writes three files:

| File | What it holds |
|---|---|
| `train.jsonl` | Step and grounding examples for training. |
| `valid.jsonl` | Held-out step and grounding examples. mlx-lm and mlx-vlm read this name for validation loss. |
| `heldout-steps.jsonl` | Held-out step examples only, for `eval.py`. |

Every line has this shape:

```json
{"messages": [
   {"role": "system", "content": "<the pilot's system prompt, as journaled>"},
   {"role": "user", "content": "Goal: ..."},
   {"role": "user", "content": "Frontmost app: ...\nElements (number role \"name\" =value flags):\n1 button \"Save\"\n..."},
   {"role": "assistant", "content": "One short thought.\npress 1 ; key cmd+s"}],
 "meta": {"kind": "step", "task": "...", "app": "TextEdit", "verified_by": "bench", "group": "..."},
 "images": ["/abs/path/state/frames/<task>/003.jpg"]}
```

`images` is present only with `--images`, and only when the pilot kept a frame for that look.

### Step examples

A step example is the observation followed by the reply that was sent. The journal does not store the reply text, so it is rebuilt from what ran: the `say` line, then each step written back as a command, with a `goto` collapsed back from the keys it was expanded into. A step is kept only when all of these hold:

- The task's result was verified. That means a benchmark verdict from `results/*/runs/*.json` (matched to the pilot task id through the run's timeline), or the pilot's own on-disk confirmation for a goal that asks to save. A plain "done" does not count.
- The reply parsed. Invalid replies are dropped.
- Nothing in the reply was dropped or interrupted, and no command in it failed.
- The next look did not say "Screen changed since last action: NO".
- The same command line was not sent again later in the task. If it was, only the last copy is kept.
- The rebuild is exact. The number of commands matches the reply's journaled action count, so nothing like a `wait` was missed. No text was truncated by the journal. Every element number in the reply is present in the journaled observation, which is cut at 6000 characters.
- It is not a near-duplicate of an earlier example: same goal, same screen apart from clock times and run stamps, same reply.
- The task is not refused. A task where any text was typed into a secure or credential field, or where text looked like a secret, gives no examples at all.

### Grounding examples

A grounding example asks for an element by role and name ("Which element number is the button "Add Tags"?") and expects its number. These come from every observation, whether or not the task was verified, because the answer is read straight off the list. Each observation gives up to 2 of them (`--ground-per-look`), using only names that are unique on that screen.

### Held-out split

The split is by task group, never by step. With the default `--group-by goal`, every run of the same request goes to the same side, so a model is not tested on a screen it trained on a copy of. `--group-by task` splits by individual task runs instead.

## What the current recordings give

There are 43 journals in total: the 40 named in the brief plus 3 that came in during the same session. They were recorded on 2026-12-20 against the 8 benchmark requests in `bench/tasks/real.json`. Of the 43 tasks, 24 were verified successful by the benchmark, and all 24 still yielded steps after filtering.

With `--heldout 0.25` the export gives:

| | Train | Held out | Total |
|---|---|---|---|
| Step examples | 78 | 37 | 115 |
| Grounding examples | 480 | 183 | 663 |

By app, the step examples are:

| App | Steps |
|---|---|
| Finder | 60 |
| TextEdit | 51 |
| Preview | 2 |
| System Information | 2 |

Grounding examples also come from Settings, Terminal and chat apps that happened to be in front.

These replies were dropped:

| Reason | Replies |
|---|---|
| The task was not verified successful | 213 |
| Retried later | 19 |
| Invalid | 12 |
| The screen did not change | 7 |
| Dropped or interrupted | 5 |
| Not exactly rebuildable | 2 |
| A command failed | 1 |
| Near-duplicates | 18 |

**This is nowhere near enough to tune a model.** There are 115 step examples from 8 distinct requests in 4 apps, and most are the same task repeated. A LoRA trained on them would memorise those 8 requests and their screens. It would not get better at "any app". As a rough guide, published GUI-agent fine-tunes use tens of thousands to millions of grounded steps. Even a narrow, useful behaviour tune of a small model wants a few thousand verified steps across dozens of apps and hundreds of distinct requests. The held-out score on this data also measures recall of the same 8 tasks, not generalisation.

Use the current data only to check that the pipeline runs end to end. More data comes from three sources:

1. Daily use, with the notebook's verification gate deciding what counts.
2. Many more benchmark tasks, including new apps.
3. The grounding examples, which are cheap and plentiful: one per named element per look. They teach reading the element list, which is where small models fail most.

## Evaluate

```
python3 -m train.eval --base-url http://127.0.0.1:8080/v1 --model <model> \
    --heldout ~/scratch/pilot-data/heldout-steps.jsonl [--images] [--details out.jsonl]
```

The endpoint and model always come from the command line. If the server needs an API key, pass the name of the environment variable that holds it with `--api-key-env NAME`.

Each held-out step is sent with temperature 0, and the reply is scored four ways:

| Score | Meaning |
|---|---|
| `parsed` | The reply is a command line the pilot can run. |
| `exact` | The same parsed commands. |
| `equivalent` | The same commands on the same named elements. Numbers are mapped to role and name through the observation, press counts the same as click, and typed text is compared ignoring case and surrounding spaces. |
| `first` | The first command is equivalent. |

It also reports median and p95 latency. Run it with the same file against the base model and then the tuned model.

## Recipe: LoRA on Apple silicon with MLX (not run here)

Nothing below has been installed or run in this repo. The commands are taken from the current docs, checked on 2026-12-20; check them again before use.

### Text-only (mlx-lm)

This path trains on the element list, without screenshots. mlx-lm takes `train.jsonl` / `valid.jsonl` in the `chat` format, `{"messages": [...]}`. Keys it does not expect, like our `meta` and `images`, "will be ignored" ([mlx-lm LORA.md](https://github.com/ml-explore/mlx-lm/blob/main/mlx_lm/LORA.md)). Pointing `--model` at a quantized model gives QLoRA.

```
pip install "mlx-lm[train]"
mlx_lm.lora --model mlx-community/Qwen2.5-3B-Instruct-4bit --train \
    --data ~/scratch/pilot-data --iters 600 --batch-size 1 --num-layers 8 \
    --mask-prompt --grad-checkpoint --adapter-path ~/scratch/pilot-adapters
mlx_lm.server --model mlx-community/Qwen2.5-3B-Instruct-4bit \
    --adapter-path ~/scratch/pilot-adapters --port 8080      # serves /v1/chat/completions on 127.0.0.1
python3 -m train.eval --base-url http://127.0.0.1:8080/v1 --model mlx-community/Qwen2.5-3B-Instruct-4bit \
    --heldout ~/scratch/pilot-data/heldout-steps.jsonl
```

Notes on the flags and commands:

- `--mask-prompt` trains only on the reply, which is what we want. It is supported for `chat` datasets.
- To lower memory, LORA.md advises:
  - a quantized model;
  - batch size 1 or 2, with `--grad-accumulation-steps`;
  - fewer layers (`--num-layers 8` or `4`);
  - `--grad-checkpoint`.
- `mlx_lm.fuse --model <model>` merges the adapter into the model and writes it to `fused_model/`.
- The server takes `--adapter-path`. Its docs say it "is not recommended for production" ([SERVER.md](https://github.com/ml-explore/mlx-lm/blob/main/mlx_lm/SERVER.md), [server.py](https://raw.githubusercontent.com/ml-explore/mlx-lm/main/mlx_lm/server.py)).

### With screenshots (mlx-vlm)

The trainer is now `python -m mlx_vlm.train` ([training docs](https://github.com/Neywa-Labs/mlx-vlm/blob/main/docs/training.md), [train.py](https://raw.githubusercontent.com/Neywa-Labs/mlx-vlm/main/mlx_vlm/train.py)). The project moved from Blaizzy/mlx-vlm to Neywa-Labs/mlx-vlm, and the old `mlx_vlm.lora` entry point is gone. The current release is 0.8.5 ([PyPI](https://pypi.org/project/mlx-vlm/)).

`--data` takes a folder with `train.jsonl` and an optional `valid.jsonl`. Each row is `{"images": [...], "messages": [...]}` with string `content`, which is what `--images` exports. Relative image paths resolve against the folder; ours are absolute.

```
pip install "mlx-vlm[train]"
python -m mlx_vlm.train --model mlx-community/Qwen2.5-VL-3B-Instruct-4bit \
    --data ~/scratch/pilot-data --algorithm sft --train-on-completions \
    --batch-size 1 --gradient-accumulation-steps 4 --iters 300 --learning-rate 1e-4 \
    --lora-rank 8 --lora-alpha 16 --max-memory-gb 24 \
    --adapter-file ~/scratch/pilot-vlm-adapters/weights.safetensors
python -m mlx_vlm.server --model mlx-community/Qwen2.5-VL-3B-Instruct-4bit \
    --adapter-path ~/scratch/pilot-vlm-adapters --port 8080
python3 -m train.eval --base-url http://127.0.0.1:8080/v1 --model mlx-community/Qwen2.5-VL-3B-Instruct-4bit \
    --heldout ~/scratch/pilot-data/heldout-steps.jsonl --images
```

Gotchas and open points:

- **`--adapter-path` means different things in the two tools.** In `mlx_vlm.train`, `--adapter-path` resumes from existing weights; set the output with `--adapter-file` or `--output-path`. In `mlx_vlm.server`, `--adapter-path` loads the trained adapter.
- **Model support is only partly confirmed.** The model folder lists `qwen2_5_vl`, `qwen3_vl`, `qwen3_5` and more. The docs show SFT only on Qwen2.5-VL-3B-4bit, so start there.
- **Unconfirmed in the docs:**
  - how SFT treats the system message;
  - whether rows without `images`, such as text-only grounding examples, mix cleanly with image rows. If they do not, train on the image rows only, or split them into two files.
- **Memory has no official figures.** The docs advise batch size 1, and `--max-memory-gb` stops a run cleanly when memory use passes the limit. As a guess, not a citation: a 3B 4-bit QLoRA fits in roughly 8–12 GB and a 7B in 16–24 GB. Screenshot size drives the vision token count.

After tuning, compare `equivalent` and `first` between the base and tuned models on the same `heldout-steps.jsonl`, then run the live benchmark. Only the benchmark says whether the pilot got better.
