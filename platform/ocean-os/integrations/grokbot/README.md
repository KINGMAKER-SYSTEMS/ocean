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

Optional `workspace_roots` is a map of short root names to absolute directories,
for example `{"dev": "/Users/you/dev", "home": "/Users/you"}`. Any git repository
directly or nested under a root becomes a grantable workspace after the usual
safety checks: the resolved path must stay inside that root, directory walks do
not follow symlinks, and hidden directories, `Library`, caches, `node_modules` and package bundles such as `.app` or `.logicx` are skipped. Walks are depth-bounded. Listing is bounded (up to 1000 workspaces). Names use the sanitized
relative path and stay bare when that name is unique; otherwise they are prefixed
with the root name (`dev/harbor`, `home/clawd`). When a path sits under more than
one root, the most specific root wins. Explicit `workspaces` entries still work
and keep their configured names if the same path is also discovered.

Walks never enter `Desktop`, `Documents`, `Downloads`, or iCloud/CloudStorage
paths, even if those names appear as a configured root or as a child of `$HOME`.
Those directories have historically blocked `opendir` on some operator machines.

Optional `github_discovery` (default false) makes GitHub the source of truth for
which local checkouts to grant. When enabled, the gateway loads repositories the
operator can access with `gh api --paginate` on `user/repos` (`affiliation=
owner,collaborator,organization_member`) and caches the catalog as mode-0600
`github-repos.json` under the state root. Only local git checkouts whose origin
or any other remote maps to one of those GitHub repositories are granted.
Workspaces are named after the GitHub repository (`harbor`); the owner is
prefixed when two accessible repositories share a name (`kingmaker-systems/harbor`),
and extra checkouts of the same repository get a worktree suffix (`harbor/feature`).
The ordinary (non-worktree) checkout is preferred for the bare name. A stale
catalog is reused if `gh` is unavailable. Discovery reruns at process start,
on `run.py refresh` (which signals the running gateway with SIGHUP), and on an
optional `github_refresh_seconds` interval (default 900 when discovery is on,
or 0 to refresh only at start and on demand). An optional `github_command` may
point at an absolute `gh` binary. A grant that still has an active managed task
is kept until that task finishes, even if a refresh would otherwise drop it.

Optional `max_active_tasks` (default 16) and `allow_shared_workspace` (default
true) control concurrency. Optional `max_retained_tasks` (default 2000) and
`max_retained_operations` (default 20000) raise the previous fixed retention
ceilings of 200 and 2000.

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

Limits: 16 active managed tasks by default (configurable via `max_active_tasks`), multiple tasks in one workspace unless `allow_shared_workspace` is false, 30–1800 seconds per submitted turn, 2000 retained tasks and 20000 operation receipts by default (both configurable), bounded SQLite page budget, 128 KiB HTTP requests, 1 MiB daemon/transport replies and 12 KiB latest output. Terminal/history retention exhaustion refuses new work for operator
maintenance; it never prunes live or unknown work. Deadline cancellation is
best-effort and never equals confirmed completion. Restart reobserves known
requests, retains unknown dispatches, and never starts a replacement turn.
Steering acceptance is session-level, not proof of consumption by a specific
turn; other authorized clients may be using that session. Owner-only local file
custody is not protection from a hostile process with the same OS account.
