# Hooks

A hook is a program that Ocean runs when something happens in a chat. It can be told
about it, tell the model something, or stop a message or a tool. Hooks are entries in
`<config_dir>/ocean.toml`, and only there: a project cannot bring its own. Nothing
runs until you add an entry.

Events, fields and answers have the names of
[Claude Code's hooks](https://code.claude.com/docs/en/hooks), so a script written for
those works here. [What is different](#what-is-different-from-claude-code) is listed
at the end.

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

## Stop a command

This is the example from Claude Code's documentation, unchanged, as
`~/hooks/block-rm.sh`. It needs `jq`.

```bash
#!/bin/bash
COMMAND=$(jq -er '.tool_input.command // ""') || {
  echo '{"hookSpecificOutput": {"hookEventName": "PreToolUse", "permissionDecision": "deny", "permissionDecisionReason": "Hook could not read its input"}}'
  exit 0
}

if echo "$COMMAND" | grep -q 'rm -rf'; then
  jq -n '{
    hookSpecificOutput: {
      hookEventName: "PreToolUse",
      permissionDecision: "deny",
      permissionDecisionReason: "Destructive command blocked by hook"
    }
  }'
else
  exit 0  # no decision; normal permission flow applies
fi
```

```toml
[[hooks.PreToolUse]]
name = "block-rm"
command = "~/hooks/block-rm.sh"
match = ["Bash"]
on_failure = "block"
```

The model reads the reason and goes on without the command. It counts from the next
turn, also when no approval is asked for. A script that looks for words in a command
stops accidents, not somebody who wants to get around it.

## Events

| Event | When | `match` compares | Can stop it |
| --- | --- | --- | --- |
| `SessionStart` | a chat starts with its first turn, or goes on after `SessionEnd` | `source`: `startup`, `resume` | no |
| `UserPromptSubmit` | a turn starts, before a model gets the message | – | yes |
| `PreToolUse` | before a tool runs, and before anybody is asked for approval | `tool_name` | yes |
| `PostToolUse` | after a tool has done its work | `tool_name` | no |
| `PostToolUseFailure` | after a tool has failed | `tool_name` | no |
| `PreCompact` | before a summary takes the place of the older messages (`/compact`) | `trigger`: `manual` | yes |
| `Stop` | before a turn that went well ends | – | see [`Stop`](#stop) |
| `TurnEnd` | after a turn is saved and its chat is free again | `outcome` | no |
| `Notification` | when a running turn needs somebody | `notification_type` | no |
| `SessionEnd` | nobody has used a chat for 30 minutes | `reason`: `other` | no |

The turn waits for its hooks, except for the last three. When you stop the turn, a hook
that it waits for ends at once.

A turn that moves to another model tells nothing twice: `SessionStart` and
`UserPromptSubmit` run once for a turn, and the tool hooks once for a call.
`UserPromptSubmit` does not see what you send into a turn that already runs. Titles,
summaries and the advisor call a model without any hook.

Chats in Ocean never close, so `SessionEnd` stands for a chat that was left alone. If the
daemon stops during the 30 minutes, it is not told, and the next message starts the chat
again if 30 minutes have passed by then.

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
| `command` | An absolute path, a `~/` path or the name of a program on the `PATH`. A relative path is refused, because it could start a file of the project. There is no shell; for one, use `sh` with `args = ["-c", "..."]`. |
| `args` | Its arguments. |
| `name` | What messages and `ocean hooks remove` call it. |
| `match` | Run only for these. Without it, for all. See below. |
| `projects` | Run only for turns in these folders or below them. Absolute or `~/` paths. |
| `kinds` | Run only for `chat`, `foreman`, `factory` or `headless` sessions. |
| `min_secs` | Run only when the tool or the turn has lasted this long. For events that have a `duration_ms`. An `interrupted` turn always runs the hook, because its real length is unknown. |
| `timeout_secs` | 60 by default, at most 600. A `Stop` hook may ask for more. |
| `on_failure` | `"continue"` by default. With `"block"`, a hook that fails stops the action; see [below](#when-a-hook-fails). |
| `env` | Names of variables to pass on from the daemon. Not for `Stop`. |
| `native` | `"allow"` lets [outside programs](#outside-programs) run a turn that this hook cannot check. |
| `enabled` | `false` keeps the entry and does not run it. |

An entry of `match` is read like a matcher in Claude Code. `*` fits everything. Letters,
digits, `_`, `-`, spaces, `,` and `|` are names, such as `Edit|Write`. Anything else is a
regular expression that has to fit somewhere, such as `mcp__notes__.*` or `^Web`; look-around
and back-references do not exist here.

A changed file counts from the next turn. All turns that run keep the hooks they started
with, except that `TurnEnd`, `Notification` and `SessionEnd` always use the newest. A
mistake is logged and listed in `/health` under `settings_problems`; see
[the operator guide](OCEAN_RUNTIME_OPERATOR_GUIDE.md#mistakes-in-oceantoml).
While the whole file is not TOML, the hooks that were last read from it stay in effect.

## What the program gets

JSON on stdin, and the folder of the turn as its working directory, which
`CLAUDE_PROJECT_DIR` names as well:

```json
{
  "version": 1,
  "hook_event_name": "PreToolUse",
  "tool_name": "Bash",
  "tool_input": {"command": "npm test"},
  "tool_use_id": "toolu_01ABC",
  "cwd": "/home/ada/app",
  "session_id": "5f0c...",
  "session_title": "Fix the build",
  "turn_id": "91be...",
  "client_type": "tui",
  "kind": "chat",
  "model": "claude-opus-5-5",
  "permission_mode": "default"
}
```

`agent` appears when the turn runs a named agent. `permission_mode` is
`bypassPermissions` when no approval is asked for, and `default` otherwise; the last three
events do not have it, and neither does `PreCompact`. Each event adds its own fields:

| Event | Fields |
| --- | --- |
| `SessionStart` | `source` |
| `UserPromptSubmit` | `prompt`, as it was written |
| `PreToolUse` | `tool_name`, `tool_input`, `tool_use_id` |
| `PostToolUse` | those, `tool_response` (at most 64 KiB of text) and `duration_ms` of the tool |
| `PostToolUseFailure` | those of `PreToolUse`, `error` and `duration_ms` of the tool |
| `PreCompact` | `trigger` |
| `Stop` | `stop_hook_active`, `last_assistant_message`, `duration_ms` of the turn |
| `TurnEnd` | `outcome`, `duration_ms` of the turn |
| `Notification` | `notification_type`, `duration_ms` of the turn so far |
| `SessionEnd` | `reason` |

New fields may be added without a new `version`.

### Tools

A tool that Claude Code has too is told under that name, and `match` accepts both:

| Ocean | `tool_name` | Added to `tool_input` |
| --- | --- | --- |
| `bash` | `Bash` | `command`, also when the model gave a list of words |
| `read` | `Read` | `file_path` |
| `write` | `Write` | `file_path` |
| `edit`, `hashline_edit`, `ast_edit_apply` | `Edit` | `file_path` |
| `glob`, `grep` | `Glob`, `Grep` | |
| `web_fetch`, `web_search` | `WebFetch`, `WebSearch` | |

The rest of `tool_input` is what the model wrote. `file_path` is always absolute and
without `..`; a link in it is not followed. An edit of several files is told once for each
file, and one refusal stops all of it. For `Bash`, the output is in
`tool_response.stdout`; any other `tool_response` is text.

Tools of tool servers are called `mcp__<server>__<tool>`, as in Claude Code. All other
tools have only their own name. A tool that the model reaches through `call_tool` is told
as itself.

A rule about every change of a file needs more names than `Edit` and `Write`: `Bash` can
change any file, so can the tools of your tool servers, and `lsp` can rename a symbol in
many files at once (`action` is `rename` and `apply` is `true`).

## What the program can answer

- **Exit code 0** and no output: nothing to say.
- **Exit code 2** stops the action. What the program wrote to stderr is the reason.
- **Exit code 0 and one JSON object** on stdout says more:

| Field | Effect |
| --- | --- |
| `decision: "block"`, `reason` | Stops the action. |
| `continue: false`, `stopReason` | The same. For `Stop` it lets the turn end. |
| `hookSpecificOutput.permissionDecision: "deny"`, `permissionDecisionReason` | The same, for a tool. |
| `hookSpecificOutput.permissionDecision: "ask"` | A person has to allow this call, whatever is allowed otherwise. Nobody there means no. |
| `hookSpecificOutput.additionalContext` | The model reads this, at most 8 KiB, beside the message or the result of the tool. |

A message that is stopped goes to no model, and its turn fails with `hook_blocked`. The
model reads why a tool did not run. After a tool, there is nothing left to stop: the model
reads the reason beside the result. From `SessionStart` and `UserPromptSubmit`, output that is
not JSON goes to the model too, and from `PreCompact` it says what the summary should have.

What a hook tells the model is in a frame that says so. The chat does not show it, and it
stays in the saved session.

A hook never allows anything: `permissionDecision: "allow"` leaves the decision where it
was. `updatedInput` and other fields that would change a call or its result have no effect
either. The output of the turn says so, once.

All hooks of an event run side by side. If several stop the action, the first in the file
gives the reason.

### When a hook fails

A hook fails when it does not start, runs out of time, ends with another exit code, or
prints JSON that cannot be read. The action goes on, and the output of the turn names the
hook and the error.

`on_failure = "block"` turns this around for `UserPromptSubmit`, `PreToolUse` and
`PreCompact`: then only a hook that ends well lets the action go on. If such an entry has a
mistake, or sits under a misspelled event, no turn starts until you correct the file. For
the other events it is a mistake too, because their hooks stop nothing.

### Outside programs

Grok, Cursor and Antigravity run their own tools, which Ocean does not see. While a
`PreToolUse` hook with `on_failure = "block"` is there for the chat, their turns are refused,
unless it says `native = "allow"`.

## `Stop`

A `Stop` hook keeps the model at work: its reason is the next message of the turn. So is
its `additionalContext`.

```json
{"decision": "block", "reason": "Run the tests first."}
```

`stop_hook_active` is `true` when such a message started the current round, and
one turn goes on at most four times. An answer without a reason lets the turn end.

`Stop` hooks are older than the others and keep two liberties: they get the daemon's
whole environment, and a program that they leave running goes on.

## How a program runs

Any other hook gets a basic environment (home, path, language, desktop session) and what
`env` names, so the daemon's keys do not reach it. When its program has ended, everything
that it started is stopped. A daemon that has to end at once stops its hooks as well.

## What is different from Claude Code

- Hooks are in `ocean.toml`, not in `settings.json`: `match` is a list, `timeout` is
  `timeout_secs`, `onFailure` is `on_failure`, and there is no `if`. Only commands can be
  hooks.
- The time limit is 60 seconds, not 600.
- `agent` has the name that Claude Code calls `agent_type`. There is no `transcript_path`.
- `Notification` has other types, and `TurnEnd` exists only here. It also takes the place of
  `StopFailure` and `Interrupt`.
- Ocean hides the oldest messages from a model whose window is full, without a summary and
  without `PreCompact`.
