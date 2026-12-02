---
name: native-coding-engines
description: Delegate a bounded task to locally installed Grok Build or Cursor through Ocean's existing Bash tool, preserving native credentials, configuration and approvals.
---

# Native coding-engine handoff

Use this skill when the operator requests Grok Build or Cursor specifically.
Use Ocean's native model router for Claude, Codex, GLM and other catalog models;
those are not interchangeable with third-party CLI hosts.

The installed helper is `~/.local/bin/ocean-coding-engine`. First run `discover`
if installation is uncertain. Discovery is not authentication/readiness proof.
For an authorized native task, run one invocation via the normal Bash tool:

```sh
~/.local/bin/ocean-coding-engine run \
  --engine grok-build --cwd /absolute/working/tree \
  --mode edit --timeout-seconds 120 <<'NATIVE_TASK_INPUT'
Complete task, relevant files, acceptance checks, and constraints go here.
NATIVE_TASK_INPUT
```

Use `--engine cursor` for Cursor. `--mode ask` selects native read-only planning;
`edit` preserves native defaults rather than disabling native safety. Supply the
real granted working tree, not a guessed path. For user-controlled multiline
input, use a quoted heredoc whose delimiter does not occur in the input. Allow
the Bash call at least native timeout + 15 seconds for cleanup.

- Include enough task context: the native host has its own session, not the full
  Ocean transcript. Existing host-configured Ocean MCP connections are preserved;
  this helper neither configures nor approves them.
- Native trust/login/tool approvals remain native-owned. Never add bypass flags,
  edit auth/config, log in, or fabricate a result to get past a refusal.
- Return the structured helper facts. A process exit is not a verified patch or
  completed review. Run appropriate independent checks before accepting changes.
- Never automatically retry an uncertain call. A killed parent, lost response,
  timeout or detached native worker may leave native work unresolved. Native
  remote cancellation is not proven by local process cleanup.
- Use separate worktrees for parallel builders. This helper is not a global
  workspace lock, persistent task registry, sandbox or scheduler.
- Do not copy credentials or raw debug output into another model's prompt.
