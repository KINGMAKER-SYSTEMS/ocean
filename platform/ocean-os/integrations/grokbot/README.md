# Grok Bot controlling Ocean

A small authenticated MCP gateway lets Grok Bot select Ocean models and manage
Ocean sessions. It uses the existing daemon agent APIs: Ocean retains model
credentials, execution, tools and transcripts. It does **not** call providers or
create a second worker runtime.

## What it does

- List ready native Ocean model routes and granted workspace names.
- Start an ordinary Ocean turn with an explicit model and workspace. That turn
  has normal Ocean connections and can use the existing subagent tools.
- Poll status and bounded output, request cancellation, queue session steering,
  or continue a terminal session with a different model.
- List session metadata within granted workspaces and attach an existing session
  for control. This does not obtain another submitter's permission token.
- Inherit current daemon permission policy, including operator-selected
  `skip_all`. It never changes global policy or silently adds another ceiling.

Native Grok Build/Cursor CLI handoff uses the optional
[`coding-engines`](../coding-engines/README.md) adapter through an ordinary Ocean
controller turn. Set private `native_helper` to its explicit installed absolute
path to advertise `ocean_native_task_start`. These CLIs are **not** native model
routes; native authentication/trust and actual invocation remain separate gates.

## Local preparation

Python 3.11+ on macOS/Linux; a local Ocean daemon is required. From the component:

```sh
python3 integrations/grokbot/run.py init \
  --workspace posting=/absolute/path/to/posting \
  --workspace campaign=/absolute/path/to/campaign
python3 integrations/grokbot/run.py check
python3 integrations/grokbot/run.py serve
```

State defaults to `~/.local/state/ocean/grokbot`; `--state-root` before the
subcommand selects a different private local root. Init refuses existing config
or credentials. It starts no listener, makes no provider request and grants no
workspace implicitly. Configuration and the separate `connector.token` are mode
0600; the directory is 0700. Keep both private. Models default to ready routes;
an optional `models` array in private `config.json` narrows that list. An optional
`agent` pins a named controller profile which must resolve before dispatch.

The HTTP listener is `127.0.0.1:4792`. `/health` is only a minimal listener check,
not a daemon health or account-readiness claim. `/mcp` requires its Bearer token.
It implements bounded stateless Streamable HTTP JSON responses, initialization,
tool discovery/calls and ping; it does not offer SSE, sampling, elicitation,
subscriptions, OAuth, multi-account tenancy or push notifications.

## Grok Bot connection

[Current host documentation](https://docs.grok.com/grok-bot/mcp) supports remote
Streamable HTTP with static Bearer/custom headers. Cloud stdio runs on the Bot's
cloud computer, not the Mac. Accordingly:

1. Put a deliberate HTTPS reverse proxy in front of **this gateway**, never the
   raw Ocean daemon. Route only the dedicated connector and rewrite upstream
   Host to `127.0.0.1:4792`. Do not trust forwarded Host or expose provider auth.
2. In the signed-in Grok Bot account, add that HTTPS `/mcp` endpoint and set the
   connector's Authorization header from the private token file. Never paste the
   token into a chat, source file, public URL or issue. The connector backend,
   not a prompt or Bot cloud filesystem, should hold it.
3. Verify initialization and discovery, then request a bounded canary task.
   HTTPS availability alone is not account pairing or task acceptance proof.

This package does not create tunnels/DNS, install a login item, change a desktop
app's private settings, or log into an account. Those are separate deployment
steps. Revocation currently means stopping the listener/proxy or replacing the
private token and restarting the gateway. Same-account Bots share the operator's
connector authority; use separate state/tokens and grants for separate owners.

## Example chat workflow

Ask the Bot to discover models/workspaces, then use `ocean_task_start` with a
stable `operation_key`, `workspace`, `model`, and complete `instruction`. Ask it
to poll `ocean_task_status` and return the evidence. After completion use
`ocean_task_continue` with a new operation key and a different model to review
the same session. Separate working trees need separate workspace grants.

A stable operation key is required for start, continuation and steering. Retry
the same tool/arguments/key after a lost reply; do not create a fresh key to
"retry" an unresolved dispatch. The receipt suppresses repeat submissions; it
does not prove exactly-once execution. Unknown dispatches occupy their slot
until an operator reconciles them from daemon truth; there is deliberately no
blind reset/retry tool. Never delete the database to clear a live hold.

## Permissions and lifecycle

If daemon policy raises a gate, the model can inspect only pending metadata.
An operator can resolve a known owned gate locally:

```sh
python3 integrations/grokbot/run.py approve \
  --task-id TASK --permission-id PERMISSION --expected-tool TOOL --decision allow
```

Use `deny` to refuse. The tuple is checked against current daemon truth; tokens
never cross MCP. Attached foreign turns keep their original permission owner.
With `skip_all`, no additional gateway approval layer is invented.

Limits: four active managed tasks, one per canonical workspace, 30–1800 seconds
per submitted turn, 200 retained tasks, 2000 operation receipts, bounded SQLite
page budget, 128 KiB HTTP requests, 1 MiB daemon/transport replies and 12 KiB latest
output. Terminal/history retention exhaustion refuses new work for operator
maintenance; it never prunes live or unknown work. Deadline cancellation is
best-effort and never equals confirmed completion. Restart reobserves known
requests, retains unknown dispatches, and never starts a replacement turn.
Steering acceptance is session-level, not proof of consumption by a specific
turn; other authorized clients may be using that session. Owner-only local file
custody is not protection from a hostile process with the same OS account.
