# oceanmesh

> **About this copy.** This is the fleet's existing Ocean mesh agent, brought into the canonical repository so it is not lost. It was written on 2026-11-20 and has run since then on the Mac Studio as the login service `com.risingtides.ocean-mesh`, from `~/dev/ocean-bedrock/oceanmesh.py`. That folder had no git remote, so this is the first copy under version control. It is a single Python file that works alongside the Rust daemon: the Studio's agent heartbeats its seven seat daemons to Ocean Bedrock under `/shared/mesh` and runs prompts addressed to `seat@studio` on them. The files are unchanged except that the Studio's tailnet host name in the setup example is now a placeholder. `fake_bedrock.py` is the in-memory Bedrock stand-in the README's recovery tests used.

One address space for every Ocean seat on the tailnet, with Ocean Bedrock as the hub.

Each device runs a small agent. It reports the device and its seats to Bedrock, pulls work addressed to `seat@device`, runs it on that seat's localhost daemon, and writes the answer back. Every connection goes outward from the device to Bedrock, so seats stay bound to `127.0.0.1` and no device opens a port.

Single file, Python 3.9+, standard library only. It uses Bedrock's existing file API; Bedrock itself is unchanged.

## Set up a device

You need a Bedrock token for the device (see the team guide for invites), saved in a 0600 file.

```bash
python3 oceanmesh.py init --device studio \
  --bedrock-url https://<studio-host>.<tailnet>.ts.net:8443 \
  --token-file ~/.config/ocean-mesh/token \
  --routes-json ~/dev/ec/ocean/provider-routes.json
python3 oceanmesh.py agent
```

`--routes-json` turns every available route with a port into a seat. Add others with `--seat NAME=http://127.0.0.1:PORT`. The config lands in `~/.config/ocean-mesh/config.json`; edit it to rename or remove seats.

## Use it

```bash
python3 oceanmesh.py ps                                             # every device and seat
python3 oceanmesh.py send local-mimo@studio "Summarise X" --wait    # ask a seat, print the answer
python3 oceanmesh.py send glm@studio - < brief.md                   # queue it, prints a message id
python3 oceanmesh.py result <id>
```

`send` takes `--cwd` (working directory on the target device) and `--session` (continue a session on that seat). A seat runs one turn at a time; extra messages wait in the inbox.

## What it stores in Bedrock

Plain JSON under `/shared/mesh`. Nothing is deleted.

| Path | Contents |
|---|---|
| `devices/<device>.json` | Heartbeat every 60 s: seats with health and backend, plus counts of Ollama models, Claude Code, Codex and llama-server processes |
| `inbox/<device>/<day>/<id>.json` | One message: sender, target seat, prompt |
| `results/<day>/<id>.json` | Claim, then the answer, written by the device that ran it |

Agents read today's and yesterday's inbox (UTC), so a message older than that is never picked up.

## Trust

Anyone whose Bedrock token can write `/shared` can send a prompt to any seat on the mesh, and the Studio's seats run unsupervised. The `from` field is written by the sender, so `accept_from` in the config filters honest mistakes, not a forged sender. Proper per-seat grants need Bedrock-side endpoints.

## Run it as a service

`oceanmesh.py launchd` prints a LaunchAgent plist (`com.risingtides.ocean-mesh`, restarts on exit, logs to `~/Library/Logs/ocean-mesh.log`). It installs nothing:

```bash
python3 oceanmesh.py launchd > ~/Library/LaunchAgents/com.risingtides.ocean-mesh.plist
launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/com.risingtides.ocean-mesh.plist
```

## When things go wrong

- **Agent killed mid-turn:** the next agent on that device marks the turn as an error on startup. It is never re-run automatically, because the seat may already have changed files.
- **Agent stopped cleanly (SIGTERM, Ctrl-C):** turns still executing are marked as errors before exit. An in-flight final result write keeps its sole writer; shutdown waits up to five seconds for final writers and never overwrites a possibly committed answer. If flushing times out, it logs the unresolved outcome; inspect that result after exit. If it remains claimed, startup recovery closes it conservatively without replay.
- **No working directory:** the Ocean daemon refuses a turn without one. The agent sends the message's `--cwd`, else the seat's `cwd` from the config, else `default_cwd` (default `~/.local/share/ocean-mesh/work`). A `--cwd` that doesn't exist on the target device is an error.

- **Claim write fails:** the agent reads back the result before releasing its local reservation. A confirmed absent claim can be retried on a later poll; an unacknowledged claim belonging to this attempt is closed without executing it. Foreign or unreadable claims are not replayed. `agent --once` reports the failed poll instead of waiting on a nonexistent worker.
- **Result write fails:** the worker retries the same result up to three times (each request has the existing 30-second timeout), holding its seat until persistence finishes or fails. It never repeats the seat invocation. Exhaustion is logged and makes `agent --once` fail; a still-claimed result is left for conservative startup recovery or operator inspection. `--once` waits for final persistence before exiting.

## Not done yet

- Only the Studio is on the mesh. It was verified against the live Bedrock on 2026-11-20 (heartbeat, a real turn on `local-mimo@studio`, a rejected bad address) with token `mesh-studio`, a contributor scoped to `/shared/mesh`. Kill and restart recovery were tested against `fake_bedrock.py` only.
- The Studio's agent runs as the login service `com.risingtides.ocean-mesh` (installed 2026-11-20; launchd restarted it after a `kill -9`). Stop it with `launchctl bootout gui/$(id -u)/com.risingtides.ocean-mesh`. Like the other login services here, it does not start after a reboot until someone logs in.
- The Studio's seat list was written by hand at `init`; `provider-routes.json` listed only three of its seven live seats.
- Claude Code and Codex sessions are counted in the heartbeat but are not addressable.
