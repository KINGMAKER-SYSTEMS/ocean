# Coding engines — bounded native CLI handoff

## Ownership

A synchronous CLI execution adapter invoked by Ocean's ordinary permission-gated
Bash tool. Native hosts own their own sessions, auth, tools and execution. This
is not a daemon plugin, an agent loop, a scheduler or a provider implementation.

## Contracts

- Use current public CLI docs and installed help. Engines: Grok Build (`grok`)
  and Cursor (`cursor agent`). No shell command construction or arbitrary flags.
- Explicit absolute cwd and nonempty bounded instruction. CLI discovery may use
  operator PATH, but child PATH must never resolve an executable from target cwd.
- Preserve native configuration, credentials, trust, sandbox, approval and MCP
  settings. Never add force/yolo/always-approve/trust/approve-mcps flags. Ocean's
  outer tool call inherits its own policy; that does not erase native host gates.
- One foreground native process invocation. Bound elapsed time, total captured
  stdout/stderr and result text. Use DEVNULL stdin to avoid invisible prompts.
- Stop the owned process group on timeout, output overflow, SIGINT, SIGTERM or SIGHUP,
  then reap it. A parent SIGKILL cannot be caught. Do not claim remote provider
  cancellation, detached native-worker termination or durable engine completion.
- A successful native process exit is not a proven patch, accepted review or
  a completed Ocean turn. Mark facts and provenance separately.
- Do not automatically retry or resume an invocation, invent an Ocean session ID,
  register a long-lived worker, create another background service or edit repos.
- Never read provider auth files or log command arguments, raw native stderr,
  arbitrary JSON or debug traces. Return only bounded documented final assistant
  text from successful recognized JSON result envelopes; otherwise withhold it.
- Native helper execution stays within the existing Ocean Bash permission
  boundary. This adapter is not a filesystem sandbox or an authorization gate.

## Verification

```sh
python3 -m unittest discover -s integrations/coding-engines -p 'test_*.py'
python3 -m py_compile integrations/coding-engines/*.py
cargo xtask docs-check
```

Fixtures use disposable executable scripts, no native login, inference, provider
credentials, production cwd or configuration writes. Live inference and native
host approval acceptance remain separate checks.
