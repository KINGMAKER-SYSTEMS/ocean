# Hooks

A hook is a program that Ocean runs when something happens in a turn. Hooks are
entries in `<config_dir>/ocean.toml`, and only there: a project cannot bring its
own. Nothing runs until you add an entry.

## Be told when a turn ends or waits

```bash
ocean hooks add tell-me       # and `ocean hooks remove tell-me`
```

From then on, the computer that runs the daemon shows a desktop alert when

- a turn of more than a minute ends, however it ended;
- the daemon died during a turn, however long that ran;
- a turn waits for you, or has been silent for a long time.

This covers your own chats and the foreman, not worker sessions. The alert shows
the title of the chat, what happened and how long it took, never the text of the
chat. Until a chat has a [title](OPERATIONS.md#chat-titles), it is called by the
start of its first message, also in the alert about its first turn. Alerts need `osascript` (part of macOS) or `notify-send` (Linux).

The command writes the two entries below. It keeps the rest of the file, and it
counts at once, without a restart.

```toml
[[hooks.TurnEnd]]
name = "tell-me"
command = "/home/ada/.local/bin/ocean"
args = ["notify"]
kinds = ["chat", "foreman"]
min_secs = 60

[[hooks.Notification]]
name = "tell-me"
command = "/home/ada/.local/bin/ocean"
args = ["notify"]
kinds = ["chat", "foreman"]
```

### The terminal's own alert

Without the hook, the terminal calls you itself when a tool waits for your
permission: with the bell and, in iTerm2, WezTerm, Ghostty and Warp, with a desktop
alert, "Ocean needs you" and the title of the chat. It does so once for a question,
only in the terminal that started the turn, and only while its window is not in
front. A terminal that does not report whether it is in front stays silent.

One question makes one alert. With `tell-me` the hook speaks, whether or not you are
looking, and the terminal is silent. The terminal still speaks where the hook's
alert would not reach you: in a chat that the hook leaves out, and when you reach
Ocean over SSH or `--url` from another computer. It cannot know what a program of
your own does with a `Notification`, so switch it off if that one alerts you too:

```toml
[alerts]
bell = false      # both are true without this table
desktop = false
```

A change counts from the next question.

## Events

| Event | When | `match` compares |
| --- | --- | --- |
| `TurnEnd` | after a turn is saved and its chat is free again | `outcome` |
| `Notification` | when a running turn needs somebody | `notification_type` |
| `Stop` | before a turn that went well ends | – |

`outcome` is one of

- `completed`, `failed`;
- `cancelled`: somebody stopped it, or the daemon was told to stop and the turn
  did not end in time;
- `max_turns`: it used up its model rounds;
- `repeat`: it kept repeating the same step;
- `interrupted`: the daemon died. This is told after the restart. The turn ran
  for at least `duration_ms`, which counts to the last time it was saved.

Each turn ends once. A daemon that is told to stop gives the hooks of its last
turns five seconds. If it dies between saving a turn and running its hooks, that
one is lost.

`notification_type` is one of

- `permission_prompt`: a tool waits until somebody allows it;
- `question`: the agent opened a form or a choice and waits for the answer;
- `silent`: nothing came from the turn for ten minutes, or for thirty while a
  tool is at work, because a long build often prints nothing. It is told once per
  turn, and not while the turn waits for a permission or an answer.
  `GET /v1/running` calls the same turn `stuck`. `OCEAN_STUCK_SECONDS` in the
  daemon's environment replaces the ten minutes; with a tool it is three times
  that.

## Settings of an entry

| Setting | Meaning |
| --- | --- |
| `command` | An absolute path, a `~/` path or the name of a program on the `PATH`. A relative path is refused, because it could start a file of the project. |
| `args` | Its arguments. |
| `name` | What `ocean hooks remove` calls it. |
| `match` | Run only for these outcomes or notification types. Without it, for all. |
| `kinds` | Run only for `chat`, `foreman`, `factory` or `headless` sessions. Without it, for all. |
| `min_secs` | Run only when the turn has lasted this long. An `interrupted` turn always runs the hook, because its real length is unknown. |
| `env` | Names of variables to pass on from the daemon. |
| `timeout_secs` | 60 by default, at most 600. A `Stop` hook may ask for more. |
| `enabled` | `false` keeps the entry and does not run it. |

`match`, `kinds`, `min_secs` and `env` are for `TurnEnd` and `Notification`.

A mistake is listed in `/health` under `settings_problems` after the next start;
see [the operator guide](OCEAN_RUNTIME_OPERATOR_GUIDE.md#mistakes-in-oceantoml).
One that you make while the daemon runs is logged when the next turn ends or
waits. While the whole file is not TOML, the hooks that were last read from it
stay in effect.

## What the program gets

JSON on stdin, and the folder of the turn as its working directory:

```json
{
  "version": 1,
  "hook_event_name": "TurnEnd",
  "outcome": "failed",
  "cwd": "/home/ada/app",
  "session_id": "5f0c...",
  "session_title": "Fix the build",
  "turn_id": "91be...",
  "client_type": "tui",
  "kind": "chat",
  "model": "claude-opus-5-5",
  "duration_ms": 184000
}
```

`Notification` has `notification_type` in place of `outcome`, and its
`duration_ms` is the time so far. `agent` appears when the turn runs a named
agent. New fields may be added without a new `version`.

`TurnEnd` and `Notification` hooks run beside Ocean and side by side. No turn
waits for one, and what it prints changes nothing. A failure is logged. A hook
gets a basic environment (home, path, language, desktop session) and what `env`
names, so the daemon's keys do not reach it. Its process group ends with it: a
program it left running is stopped.

## `Stop`

A `Stop` hook runs before a turn that went well ends, and the turn waits for it.
Its payload has `version`, `hook_event_name`, `cwd`, `session_id` and
`stop_hook_active`. To let the turn go on with a new message, it prints:

```json
{"decision": "block", "reason": "Run the tests first."}
```

`stop_hook_active` is `true` when such a message started the current round, and
one turn goes on at most five times. Empty output, an error or a timeout lets the
turn end. `Stop` hooks run one after another, get the daemon's whole environment
and are read when the daemon starts.
