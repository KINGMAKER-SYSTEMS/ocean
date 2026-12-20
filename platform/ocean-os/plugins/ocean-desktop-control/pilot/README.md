# pilot

The pilot is the desktop assistant's fast control loop. You give it a goal once, typed or spoken. It looks at the screen through `deskd` (the Accessibility tree, plus a screenshot when needed), asks a local model for the next one to three actions, and runs them. You can redirect it or stop it at any time. It uses the Python 3 standard library only, and it runs on `/usr/bin/python3` (3.9) and on newer versions.

The contracts are [../PROTOCOL.md](../PROTOCOL.md) for the helper and [../PILOT.md](../PILOT.md) for the pilot's control socket.

## Run

Run these from the plugin directory (`platform/ocean-os/plugins/ocean-desktop-control`):

```sh
python3 -m pilot serve --model-url http://<host>:<port> [--model <name>] [--mode auto|ax|vision]
python3 -m pilot say --wait "find the three largest files in this folder and put their names in a note"
python3 -m pilot say "actually, sort by name instead"          # correction while it works
python3 -m pilot stop | resume | status | tasks | history [<task_id>]
python3 -m pilot decide allow|deny                             # answer an open review
python3 -m pilot continue <task_id> "now email that to me"
python3 -m pilot watch                                         # events as JSON lines
python3 -m pilot hear clip.wav [--no-send]                     # transcribe a file and say it
```

**Model endpoint.** The pilot takes the first of these it finds:

1. `--model-url` and `--model`.
2. The environment variables `DESKTOP_PILOT_MODEL_URL` and `DESKTOP_PILOT_MODEL`. A separate vision model can be set with `DESKTOP_PILOT_VISION_MODEL_URL` and `DESKTOP_PILOT_VISION_MODEL`.
3. A named mesh peer, given with `--model-peer` or `DESKTOP_PILOT_MODEL_PEER`. Peers are listed in `OCEAN_MESH_PEERS` or in `~/.config/ocean-rs/mesh.env`, in the form `name=url,name=url`. The pilot only reads that file.

If no model name is given, the pilot asks `/v1/models` and uses the first one listed. `DESKTOP_PILOT_MODEL_EXTRA` is a JSON object that is merged into every request. Its default is `{"reasoning_effort":"none"}`.

**Helper.** The pilot uses the first of these it finds: `--deskd`, `DESKD_BIN`, `bin/deskd`, `native/.build/release/deskd`, `native/.build/debug/deskd`. To use a helper that is already running, pass `--deskd-socket <path>` instead.

**State.** The default state directory is `~/.local/state/ocean/desktop-control/`. Override it with `--state-dir` or `DESKTOP_PILOT_STATE_DIR`. The control socket is `pilot.sock` in that directory unless `--socket` or `DESKTOP_PILOT_SOCKET` names another path. Each task gets a journal at `tasks/<id>.jsonl`.

**Speech to text.** Set `DESKTOP_PILOT_STT_CMD` to a command that receives an audio path and prints the transcript. The default is `stt_faster_whisper.py --model tiny.en`, run by `/opt/homebrew/bin/python3.13`. It loads models with `local_files_only=True`, so it never downloads anything.

## Test

```sh
python3 -m unittest discover -s pilot/tests -t .
```

The tests drive a fake helper (`tests/fake_deskd.py`) and a fake streaming model server on 127.0.0.1. They never touch the real desktop.

## Layout

| File | What it does |
|---|---|
| `deskd_client.py` | Speaks the helper's stdio and socket protocol, matches replies to requests, dispatches events, and turns error codes into typed exceptions. |
| `model.py` | Streams from an OpenAI-compatible endpoint. Each action is handed back as soon as its closing brace arrives, and the stream is cut when the reply is complete. Records time to first token and total time. |
| `observe.py` | Builds the numbered candidate list from the AX tree, decides between `ax`, `vision` and `auto`, maps coordinates, and records a screen signature. |
| `actions.py` | Tolerant parsing (code fences, a single action, UI-TARS strings), strict validation, and execution. Tries `ax_press`, `ax_focus` and `ax_set_value` first and falls back to clicking a point. |
| `menus.py` | Menu commands by name for `menu`: the real item for a named command in the helper's `menus` listing, or why not (pure). |
| `places.py` | Folders by name for `goto`: windows seen in the task, items on screen, recently changed folders, an in-memory map of the home folder's folder names, then a bounded walk. No Spotlight. |
| `risk.py` | The deterministic risk gate, plus refusals for secure fields and permission prompts. |
| `loop.py` | The state machine, the epoch guard, pause and stop, reviews, corrections, no-progress detection, timings and journaling. |
| `journal.py` | Per-task JSONL files, the task index, and the context carried into follow-up tasks. |
| `server.py` | The control socket and a small client. |
| `voice.py` | Glue for helper speech events, and the external STT engine (one-shot or a warm serve mode). |
| `prompts.py` | The stable prompt prefix, then the goal. The observation always goes last. |
