# Ocean desktop control

An Ocean tool plugin that lets an Ocean agent (in the TUI, the CLI or Surface)
hand a goal to the desktop assistant on this Mac and follow its progress.

**Status: prototype.** It has not passed a live run against real apps, it has been loaded only into a throwaway, isolated instance of the daemon
with a stand-in desktop, never into a running daemon, and CI does not build or test it. What
is verified is listed under [Verify](#verify): unit tests against stand-ins for
the pilot, the helper and the model.

## How the pieces fit

```
Ocean agent -> plugin tool (this plugin) -> pilot control socket -> pilot -> deskd (native helper) -> screen
```

- The plugin is a thin client of the pilot's control socket
  ([PILOT.md](PILOT.md)). It opens one short connection per tool call. It never
  touches the screen and never calls a model provider.
- The pilot plans and acts. It reaches the machine only through `deskd`
  ([PROTOCOL.md](PROTOCOL.md)).
- `deskd` is the only process with device authority. It enforces user-input
  priority, the stop latch and the secure-input rule itself.

## Install

```bash
plugins/ocean-desktop-control/install.sh
```

This makes a self-contained copy in `$OCEAN_PLUGINS_DIR/ocean-desktop-control/`
(default `~/.config/ocean-rs/plugins/ocean-desktop-control/`): `plugin.toml`,
the entry script, the `pilot/` package (without tests or caches) and, once it is
built, the helper from `native/.build/release/deskd` as `bin/deskd`. If the
helper is not built yet, the installer says so and prints the build command
(`cd native && swift build -c release`); run the installer again afterwards.
It does not restart the daemon; restart it yourself to load the plugin.
`install.sh uninstall` removes the copy. The installer refuses to overwrite a
different plugin in that directory.

The pilot runs separately: `python3 -m pilot serve` from the plugin directory.
From an install with a helper, the installer prints the full command, which
sets `DESKD_BIN` to `bin/deskd`. The plugin finds the pilot at
`$DESKTOP_PILOT_SOCKET`, else `~/.local/state/ocean/desktop-control/pilot.sock`.
When the pilot is not running, every tool says so and gives the start command
for the directory the plugin runs from.

## Tools

Read-only (safe to allow on their own):

- `plugin__ocean-desktop-control__desktop_status`: running or not, state,
  current task and step, a review card waiting on screen, the last error, who
  set a stop.
- `plugin__ocean-desktop-control__desktop_tasks`: recent tasks with outcome,
  steps and duration.
- `plugin__ocean-desktop-control__desktop_history`: the step journal of one
  task (no model prompts).
- `plugin__ocean-desktop-control__desktop_wait`: follow a task for up to 25 s.

Acting:

- `plugin__ocean-desktop-control__desktop_task`: send a goal, or a follow-up to
  an earlier task, and follow it for up to 25 s. Long goals return an
  in-progress snapshot; poll with `desktop_wait`.
- `plugin__ocean-desktop-control__desktop_redirect`: correct the running task.

Stop:

- `plugin__ocean-desktop-control__desktop_stop`: stop at once. It is its own
  tool name, so a user can allow stop without allowing any action.

Every result is short text followed by one line of JSON, bounded to about 6 KB.

## Safety

- Ocean's permission gate works per tool name, so reading, acting and stopping
  are separate tools. A user can allow the read-only tools and stop, and keep the
  acting ones on approval.
- There is no tool to approve a review, to resume after a stop, or to change the
  pilot's configuration. Those belong to the person at the screen. This matters
  because a daemon may run with every tool auto-approved.
- Everything the plugin says to the pilot is sent as `source: "agent"`. The
  pilot never takes agent text as an answer to a review, refuses it while a
  review is open (`review_open`) and refuses it while stopped. If a review
  opens between the plugin's status check and its request, the tool result
  says a review is open and only the person at the screen can answer it.
- `desktop_task` refuses while another task runs or after a stop.
  `desktop_redirect` refuses while the assistant is paused (the person is
  using the machine or asked it to wait) and while a review card is open: a correction from
  the person would deny the action under review, and cancelling what the
  person is looking at is their decision, not an agent's. The agent is told to
  ask them.
- Consequential steps (medium and high risk in PILOT.md) open a review card on
  screen. The plugin only reports it and tells the agent to send the user there.

## Limits

- Each call returns within its `wait_s` plus 2 s (the plugin timeout is 30 s).
- Goals and corrections are limited to 2000 characters.
- The plugin keeps no state of its own; task history lives in the pilot's
  journal.

## Verify

From this directory:

```bash
/usr/bin/python3 -m unittest test_ocean_desktop_control test_wire   # plugin and stdio wire
/usr/bin/python3 -m unittest discover -s pilot/tests -t . -p "test_*.py"   # pilot
/usr/bin/python3 -m unittest bench/test_bench.py   # benchmark harness
sh native/test/run.sh   # builds the helper and runs its headless checks
```

The Python tests use a fake pilot, a fake helper and a fake model server; they
never touch the desktop. `native/test/run.sh` needs Screen Recording,
Accessibility and Input Monitoring for the terminal that runs it.
