# Ocean computer-use evaluation

`ops/ocean_eval.py computer-use` scores an agent on the frozen 20-task computer-use set in
`ops/eval-fixtures/computer-use/tasks.json` (ten browser tasks over local pages, ten file tasks).
It prints one table: a row per task, then success rate, average steps per task and a count per
failure class (`wrong_click`, `target_not_visible`, `stalled`, `model_error`, `step_budget_hit`,
`check_failed`, `none`). It is a subcommand of the existing evaluator, not a separate tool.

## Stub run (CI, no model)

```sh
python3 platform/ocean-os/ops/ocean_eval.py computer-use --agent stub
```

The stub replays scripted actions against an in-memory file and page environment. It needs no
daemon, browser, model or network and exits 0. It checks the driver, scoring and table, not model
ability: the stub scripts solve the file tasks and two browser tasks, and the other browser tasks
end at once as `check_failed`. Add `--only ID...` to select tasks and `--out DIR` to write
`tasks/<id>.json` per task, `table.txt` and `summary.json`.

## Real local model

The `daemon` agent starts a disposable Ocean daemon per task (private home, loopback port, a fresh
working directory seeded with the task files), sends the task goal as one agent turn, and lets the
model use the browser tools (`browser_navigate`, `browser_click`, `browser_type`,
`browser_read_page` and the rest under `crates/ocean-runtime/src/tools/browser/`) and file tools.
Permission requests raised by that session are allowed automatically; the daemon is disposable and
its workspace is the task directory. The adapter then scores the task:

- Files are read from the task working directory.
- Page checks (`page_url`, `page_text`) use a second read-back turn that asks the model to call
  `browser_eval_js` once and return `{url, text}`. A missing read-back scores as `check_failed`.
- Steps are the tool calls in the turn trace; a repeated identical call three times is `stalled`;
  a turn that does not complete is `model_error`; the per-task timeout is `stalled`.

LM Studio:

```sh
lms server start                      # serves http://127.0.0.1:1234/v1
curl -s http://127.0.0.1:1234/v1/models   # health check: lists the loaded model IDs
lms load <model-id>                   # if the model is not loaded
```

Run from `platform/ocean-os` with a built daemon (`cargo build -p ocean-daemon`, a build with the
browser host available; without it every browser tool returns `browser_host_unavailable`):

```sh
python3 ops/ocean_eval.py computer-use --agent daemon \
  --daemon target/debug/ocean-daemon \
  --endpoint http://127.0.0.1:1234/v1 --model <model-id> \
  --timeout 180 --out /tmp/ocean-cu-run
```

`--agent daemon` requires `--daemon` and `--model`; `--endpoint` defaults to the LM Studio address
above and is passed to the daemon as its OpenAI-compatible base URL. `--timeout` is per task
(1-3600 seconds, default 120). Expected output is the same table as the stub run, plus the per-task
JSON and `daemon.log` and turn traces under `--out/daemon/<id>/`. Start with `--only
file-create-hello` to confirm the model and daemon connect before running all 20 tasks.

## Frozen task set

`tasks.json` and its pages are frozen. A change to a task, its check, its budget or a page needs a
new file version (a new tasks file and pages directory, selected with `--tasks`) and review, so
results from different runs stay comparable.

## Needed from a person:

Running against real local models on the Mac Studio requires live machine access (LM Studio
running with a model loaded, a daemon build with the browser host). No real-model results are
claimed here or anywhere in this repository; the CI path covers only the stub.
