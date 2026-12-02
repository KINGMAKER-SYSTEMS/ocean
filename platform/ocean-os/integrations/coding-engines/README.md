# Native coding-engine handoff

A small synchronous execution adapter lets ordinary Ocean turns invoke native
Grok Build and Cursor CLIs through their existing permission-gated Bash tool.
Ocean owns the outer session; each native host owns its own execution, model,
credentials, configuration, trust and transcripts. No new daemon route, plugin,
provider implementation, scheduler or background worker is introduced.

## Interfaces

Python 3.11+ on macOS/Linux, with the selected CLI already installed:

```sh
python3 integrations/coding-engines/worker.py discover
python3 integrations/coding-engines/worker.py run \
  --engine grok-build --cwd /absolute/worktree \
  --mode edit --timeout-seconds 120 <<'TASK'
Review this working tree and report focused checks. Do not publish changes.
TASK
```

Use `cursor` as the engine for `cursor agent`. `ask` uses the native read-only
mode; `edit` does not override host permissions. No force, trust, yolo,
`always-approve` or MCP-approval flags are added. A native host can refuse to run
until its own login or workspace approval is complete. Discovery only checks
executable availability, not authentication, subscription or model readiness.

The adapter uses fixed argv, a sanitized absolute PATH (with an outside-project `~/.local/bin` fallback), DEVNULL native stdin,
separate process-group ownership, bounded capture and a finite deadline. On
controlled timeout, overflow, SIGINT, SIGTERM or SIGHUP it terminates/reaps its owned
process group. SIGKILL cannot be caught; native detached/remote execution may
outlive the frontend. A child with redirected stdio can also survive a normal
frontend exit; successful frontend exit is not proof all native work stopped.
The inherited environment is preserved, not a credential-isolation boundary.
It does not claim an atomic cancel, sandbox, workspace
lock, exactly-once invocation, retry suppression, native transcript import or
native-session continuation. Do not automatically retry an uncertain call.

Only recognized successful JSON result envelopes supply bounded final assistant
text. Raw stderr, arbitrary JSON and unknown output remain withheld. Native
process failure is not guessed to be a login problem or approval refusal, and
process exit is not labeled verified task completion. Prompts are passed through
the vendor's documented argv interface and can be visible to other local
processes; do not place credentials in a task.

## Ocean and Grok Bot integration

Install the executable as `~/.local/bin/ocean-coding-engine` from reviewed merged
source as a new regular executable (copy and `chmod 0700`, not a symlink;
preserve any existing command) and place the supplied `SKILL.md` under the operator's native Ocean skill
library (`~/.config/ocean-rs/skills/native-coding-engines/SKILL.md` by default).
The skill teaches ordinary Ocean turns how to use the existing Bash tool. No
core capability or runtime permission changes are needed.

The Grok Bot gateway optionally accepts a private `native_helper` absolute path.
When configured with an owned non-symlink executable, it advertises
`ocean_native_task_start`. Inputs select `engine`, `workspace`, `controller_model`,
`instruction`, stable `operation_key`, optional `mode` and native timeout. The
MCP adapter creates an ordinary Ocean controller turn with a quoted command to
invoke the helper. The gateway itself never launches the native CLI. Existing
workspace grants, controller model-route validation and operation receipts still
apply. Accepting that turn is not proof the model invoked or the native host
admitted the CLI task; inspect the returned evidence.

Native helper runs are ordinary tool invocations, not durable gateway-managed
native processes. The gateway's operation key suppresses duplicate controller
submissions; it cannot prevent a controller from repeating a Bash call. Paired
Grok Bot account acceptance and actual native host execution are separate from
fixture verification.

## References and verification

Checked against installed `grok --help`, `cursor agent --help`, and current
public [headless scripting](https://docs.grok.com/build/cli/headless-scripting.md)
and [CLI reference](https://docs.grok.com/build/cli/reference.md). Legacy Cursor
documentation URLs now redirect; installed CLI help is authoritative for its
particular version.

```sh
python3 -m unittest discover -s integrations/coding-engines -p 'test_*.py'
python3 -m unittest discover -s integrations/grokbot -p 'test_*.py'
python3 -m py_compile integrations/coding-engines/*.py integrations/grokbot/*.py
cargo xtask docs-check
```

Tests use disposable executable scripts and synthetic output, never live vendor
credentials, authentication, native inference or production working trees.
