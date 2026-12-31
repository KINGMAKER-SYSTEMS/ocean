# Grok Bot — scoped Ocean control client

## Purpose and ownership

Connect Grok Bot to ordinary daemon-owned Ocean sessions using authenticated
MCP. `control.py` owns client operation receipts and scoped projections;
`transport.py` owns a bounded stateless loopback HTTP MCP server; `run.py` owns
private setup, serving and operator-local permission decisions. This is not an
agent runtime or core scheduler.

## Contracts

- All execution uses existing `/v1/agent/turns`. Optional native handoff submits
  an ordinary controller turn that invokes the installed CLI helper via Bash;
  MCP never starts native processes directly. Native gates remain native-owned. Never call providers, copy their
  credentials, or mutate existing plugin state. Native CLI workers are not
  advertised as available Ocean model routes.
- Operator decision: inherit the daemon's permission policy, including an
  explicitly configured `skip_all`. Do not change global policy, add a separate
  permission ceiling, or claim the gateway makes native tools safer than Ocean.
- One operator per private gateway state root/token; explicit workspace grants
  and optional `workspace_roots` that discover git repositories under those
  directories (symlink-safe, bounded; never Desktop/Documents/iCloud). When
  `github_discovery` is enabled, only checkouts whose remotes match GitHub
  repositories the operator can access (`gh`) are granted, named by repo
  (owner or worktree suffix on collision), and refreshable at start, on
  SIGHUP/`run.py refresh`, or on a configured interval. Listing/attachment is
  confined to granted cwd values. Existing sessions retain their original
  permission owner; continuation gets a new bound token.
- Default 16 active managed tasks, configurable via `max_active_tasks`.
  Multiple tasks may share a workspace unless `allow_shared_workspace` is false.
  These are client limits, not global runtime quotas.
  Retention defaults are 2000 tasks and 20000 operation receipts, both configurable.
- Persist operation keys/digests before dispatch. Unknown ACKs remain unresolved
  occupied holds, including after restart. Every dispatch sends a `message_id`
  derived from the job id and operation key and stored with the job; `refresh`
  may re-post that same request with the same id, which the daemon answers with
  the first turn and starts nothing new. A stored id that is not a UUID was never
  accepted by the daemon and is replaced with a fresh one before re-dispatch.
  Never replay a dispatch under a new id or release an unidentified hold; a job
  without a stored id stays held.
- Never mark cancellation terminal merely from its ACK, or steering consumed
  merely from acceptance. Steering is session-scoped, not an atomic request fence.
- Only matching request/session truth updates tracked state. Latest output must
  match the last submitted prompt digest; foreign follow-ups are not our output.
  A `user` row with neither text nor images is a runtime note, not a prompt.
- One lifetime SQLite writer under a separate, private local Unix state root.
  Owner-local permission admin reads this database read-only. Same-UID hostile
  processes and network filesystems are outside this adapter's custody claim.
- Bind numeric loopback only. HTTPS termination/pairing is separate. Require the
  gateway Bearer credential, bounded strict JSON, allowed Host and no browser
  cookies/origins. Never forward caller headers to the daemon, inherit HTTP
  proxies, follow redirects, log bodies/auth, or put secrets in tool results.
- No model-facing permission-approval tool. Local `approve` verifies the exact
  current run/request/session/tool tuple and uses its private decision token.
- Keep the host's supported transport documented. Grok Bot cloud stdio does not
  execute on the Mac; do not configure it with a Mac-local executable path.

## Verification

From `platform/ocean-os/`:

```sh
python3 -m unittest discover -s integrations/grokbot -p 'test_*.py'
python3 -m py_compile integrations/grokbot/*.py
cargo xtask docs-check
```

Fixtures use synthetic tokens, disposable SQLite roots and local test sockets.
A read-only real-daemon catalog probe is not live inference, remote pairing,
HTTPS deployment, reconnect acceptance or native CLI-worker verification.
