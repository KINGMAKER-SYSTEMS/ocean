# Device actions

Ocean can run a few agreed actions on another machine over SSH, for example ask
it for its status. Each machine gets a key of its own, and on the machine that
key starts one program, the gate, and nothing else. An agent picks an action by
name. It never writes a command. A question about the machine is answered at once;
every change to it asks a person first.

Nothing is set up by default. Ocean's computer needs macOS or Linux and OpenSSH
8.7 or later.

## Connect a machine

1. On Ocean's computer, make a key for this machine only. It has no passphrase,
   because nobody is there to type one.

   ```sh
   mkdir -p -m 700 ~/.local/state/ocean/devices/keys
   ssh-keygen -t ed25519 -N '' -C ocean-box -f ~/.local/state/ocean/devices/keys/box
   ```

   Ocean's file routes refuse everything in `~/.local/state/ocean`.

2. On the machine, install [the gate](#the-gate), here as
   `/usr/local/bin/ocean-gate`. Then add the public key (`box.pub`) to
   `~/.ssh/authorized_keys` of the account that Ocean will use. The limits stand in
   front of the key, on the same line:

   ```text
   restrict,command="/usr/local/bin/ocean-gate" ssh-ed25519 AAAA… ocean-box
   ```

3. Read the machine's host key on the machine itself, so that Ocean can tell it
   from an impostor:

   ```sh
   cut -d ' ' -f 1,2 /etc/ssh/ssh_host_ed25519_key.pub
   ```

4. Copy [devices.toml.example](devices.toml.example) to `devices.toml` in Ocean's
   config folder and fill in the machine. That folder is `$OCEAN_CONFIG_DIR`, else
   `$XDG_CONFIG_HOME/ocean-rs`, else `~/.config/ocean-rs`. An edit counts from the
   next message, request or room turn.

5. Try it with your operator key. No room is needed:

   ```sh
   curl -sS -X POST http://127.0.0.1:4780/v1/devices/box/actions/status \
     -H "X-Ocean-Operator: $(cat ~/.config/ocean-rs/operator.key)"
   ```

   ```json
   {"ok":true,"status":"ok","result":"allowed","device":"box","action":"status",
    "output":{"disks":[{"name":"/","free_gb":120.5}],"memory_free_gb":9,
              "uptime_hours":700,"services":{"main":"running"}}}
   ```

   This route runs only actions that read. Arguments and a reason go in the body:
   `{"args":{"disk":"/"},"reason":"…"}`.

6. Ask in a chat: "is the box free?" Every action in the file is offered to
   [your own chats](#in-your-own-chats) from the next message on, without a grant.

7. To let a room agent ask, list the grant in its package's `agent.toml`
   (`capabilities = ["device:box:status"]`) and approve it for that agent in the
   room. Ocean checks the approval again on every call. The list limits direct
   turns too, and a device grant gives them no tool: also list what they need, for
   example `builtin:read`. `ocean agents lint` reports a list that leaves a direct
   turn without tools.

## In your own chats

List only actions that you accept from a program that runs as you: such a program
can say that it is the terminal, and then it is offered them too.

- The terminal, the web app, the desktop app and the browser extension have the
  machines, also when you use the web app from a phone that may send. Nothing else
  has: not `ocean-rs`, editors, factory workers, chat adapters, voice, timers or helper
  agents, and not a turn that Ocean starts or resumes by itself. A chat asks the
  machine for its helpers.
- An agent with a `tools` list of its own has them only if the list names
  `device_action`. The same goes for `capabilities`.
- A chat is offered the first 40 actions of the file. The log says how many were left
  out.
- An edit of the file counts from the next message. If an action was removed or
  changed since the turn began, that turn can no longer run it.

## Changes

An action with `writes = true` asks a person every time, in every approval mode.
"Always allow" does not cover it, and `ocean-rs` or a parent agent cannot answer it
for you. The question names the machine, the action, every argument, what is left of
the daily limit, and the agent's reason. Nobody is asked about a change that the limits
forbid. Where nobody can answer, a change is refused at once.

If the last run of the same action was cut off, the question says so: "The last restart
at 14:02 was cut off. It may have run. Check the machine before you allow this." Look
at the machine first. Your yes lets it run again.

## The gate

ssh starts the gate and hands it the wanted command as text in
`SSH_ORIGINAL_COMMAND`, with every word in single quotes. This gate for Linux
compares the whole text, so nothing in it can ever be run:

```sh
#!/bin/sh
case "$SSH_ORIGINAL_COMMAND" in
  "'ocean-gate' 'status' '--requester' 'owner'") ;;
  "'ocean-gate' 'status' '--requester' 'gardener'") ;;
  *) echo '{"error":"refused"}'; exit 1 ;;
esac
export LC_ALL=C
disk=$(df -Pk / | awk 'NR == 2 { printf "%.1f", $4 / 1048576 }')
memory=$(awk '/^MemAvailable/ { printf "%.1f", $2 / 1048576 }' /proc/meminfo)
uptime=$(awk '{ printf "%d", $1 / 3600 }' /proc/uptime)
if pgrep -x nginx >/dev/null; then main=running; else main=stopped; fi
printf '{"disks":[{"name":"/","free_gb":%s}],"memory_free_gb":%s,"uptime_hours":%s,"services":{"main":"%s"}}\n' \
  "$disk" "$memory" "$uptime" "$main"
```

- `status` should report free disk, free memory, uptime and whether the main
  service runs. Replace `nginx` with that service.
- The word after `--requester` says who asks: `owner` for you, otherwise the
  package name of the agent, here `gardener`. A gate that checks names must know
  every one of them.
- The answer is one JSON object on stdout, of at most 64 KiB and with no other text
  around it. If it is not, the result has a `note` in place of `output`. What the
  gate prints on stderr goes to Ocean's log only.
- Refuse everything else with an exit code other than 0 and 255. ssh itself ends
  with 255 when a connection breaks, so Ocean takes that for a broken connection.
- A gate that reads arguments must split the text itself. Never hand it to `eval`
  or to another shell.

Ocean checks that the key really is limited before the first action after a start
or an edit, and then daily. It logs in and sends `echo` with 32 random digits.
Only a machine that refuses this gets the action, so expect one refused `echo` a
day in the gate's log.

## The file

Ocean takes `devices.toml` whole or not at all. If it has a mistake, no machine can
be used; the log and the route from step 5 then name the device, the action and
the broken rule.

| `[devices.<device>]` | |
| --- | --- |
| `host`, `user` | The machine's name or address, and the account there |
| `port` | 22 if left out |
| `host_key` | The machine's own key: type and base64 text, on one line |
| `identity_file` | The absolute path of the key from step 1, without `..`, `%`, `$`, `~`, `"` or `\`. It must be a plain file that belongs to Ocean's account and that nobody else can read |

| `[[devices.<device>.actions]]` | |
| --- | --- |
| `name` | The grant is then `device:<device>:<name>` |
| `argv` | The words to send. The first one is fixed. `"--requester", "{requester}"` must be there once, and Ocean fills in who asks. `"{disk}"` stands for the argument `disk` and is always one whole word |
| `output` | The fields of the answer that are passed on, for example `memory_free_gb`, `services.main`, or `disks.*.free_gb` for that field of every entry in a list. Numbers, true and false, and texts of up to 64 characters from `A-Za-z0-9 ._:/%+-` get through, and 32 entries of a list. Without `output`, only the exit code is passed on |
| `writes` | `true` for an action that changes something. It then needs a cap and a cooldown |
| `daily_cap`, `cooldown_minutes` | Uses per UTC day (1 to 10,000) and minutes between two uses (1 to 527,040). All rooms, chats and you together have one count per machine and action |
| `reason_required` | `true` if the caller must say why. A reason is one line of up to 500 characters |

| `[[devices.<device>.actions.arg]]` | |
| --- | --- |
| `name` | Used in `argv` as `{name}` |
| `pattern`, `one_of`, or `min` and `max` | One rule: a regular expression for the whole value, a list of values, or a range of integers |
| `max_chars` | 4,096 if left out, which is also the maximum |

Names have 1 to 64 lowercase letters, digits, `-` or `_`, and do not start with
`-`. All arguments are strings. None may be empty, start with `-` or contain a
control character. A file may have 256 KiB, 64 devices, 128 actions per device,
and 64 words and 32 arguments per action.

## Results

| Result | Meaning |
| --- | --- |
| `allowed` | The action ran and ended with exit code 0 |
| `device_failed` | It ran and ended with `exit_code` |
| `could_not_connect` | The action was not sent, and the use is not counted. The reason is `wrong_host_key` (another machine answered, or the machine has a new key), `key_refused` (`authorized_keys` does not have the key), `unreachable` (for example switched off) or `connection_lost` (the connection broke, or 30 seconds passed, before the machine had answered the test command; if this happens every time, the gate hangs or ends with 255) |
| `machine_not_limited` | The machine did not clearly refuse the test command, so the action was not sent. Check the line in `authorized_keys`. Some networks answer port 22 themselves and skip that file, as Tailscale SSH does: turn that off for this machine, or use another port |
| `not_known_whether_it_ran` | An action that writes was on its way or running when the connection broke, 30 seconds passed, or the turn was stopped. Look at the machine before anybody tries again. The next question about this action says it too |
| `interrupted` | The same for an action that reads, or the turn was stopped before any action was sent. It can be asked again |
| `key_missing`, `key_not_a_file`, `key_not_yours`, `key_open_to_others` | The key file breaks its rule, and ssh was not started |
| `daily_cap_reached`, `cooldown_active` | The limit from the file |
| `already_running` | The same change is running on this machine right now |
| `earlier_run_unknown` | Another run of this action was cut off after you were asked. The agent has to ask again, and the new question says so |
| `authority_changed` | The turn was stopped, a grant was taken away, or the action no longer stands in the file as it did when the turn began |
| `not_asked` | A change reached this point without a question to a person |
| `ledger_unreadable`, `ledger_unwritable` | Ocean cannot count uses, so nothing ran |

Every other refusal says in its own text what is wrong; nothing ran then either.

Ocean never repeats an action by itself. The daemon log has what ssh and the
machine printed on stderr, in the line `ssh to a device ended`, but never the
answer from stdout.

## Records

Every attempt is written to `device-actions.jsonl` in the state folder
(`$XDG_STATE_HOME/ocean`, else `~/.local/state/ocean`): the time, who asked, the
room or the chat, the action, the names of the arguments, the reason, the result and
the duration. A room agent's attempt also appears in its room, without the reason.
Neither place gets argument values or anything the machine said. Keep secrets out
of reasons. The `device-use-*.json` files beside it, one per machine and action, hold
the counts and the start of a change whose end is not known; keep them with the
ledger. The `device-quota-*.json` files of an older Ocean are no longer read.

## What this does not stop

A program that runs under your account on Ocean's computer can read the keys and
ask for the same actions, and it can claim to be the person who answers a question.
Agree only to actions you would accept from any such program, and let the gate itself
limit the ones that matter.
