# Persistent execution kernel protocol (OMP EX01)

EX01 defines the private v1 wire and callback admission contract for Python
and JavaScript. The [Agent SDK](../../crates/ocean-agent-sdk/src/execution_kernel.rs)
implements the codec and per-cell gate. The execution extension owns kernel
processes. Ocean OS retains tool execution, session and permission authority.
The existing [plugin ABI](../PLUGINS.md) remains request/response.

## Lifecycle

1. Only an admitted, permission-gated kernel tool call can start a worker. The
   extension uses one worker per admitted session and language, bound to the
   originating workspace, principal and admission scope. It assigns a fresh
   random generation ID on every launch and a private channel to that worker.
   `initialize` selects `python` or `javascript`. The worker must return
   exactly one `ready` echoing the complete kernel identity before any cell
   runs. Startup has a 10-second deadline.
2. The host admits one `run` at a time on the generation. Its scope contains
   the kernel identity (session UUID, generation UUID, language), the admitted
   turn UUID, and a fresh random cell UUID. Successful cells and ordinary
   language exceptions retain interpreter state within that generation.
   A language exception reports `finished` with status `error`. Changes made
   before the exception may persist. While idle, the worker has no callback
   authority and may send no frames. Callback closures, background tasks and
   promises retain their immutable creating cell's scope. Invalidate those
   callbacks before finishing the cell, and never relabel old work with a
   later cell's authority.
3. The cell has a 60-second wall-clock deadline, including callback and
   approval waits. On cancellation, timeout, session close, authority or
   workspace change, extension disable, or daemon shutdown, revoke the
   affected cell before closing its channel. Cancel its pending approval and
   tool execution through the same runtime cancellation path and discard
   late frames/results. The extension may send `shutdown` to an idle worker.
   Close the channel and allow at most two seconds for cooperative exit before
   forced termination. Reap the process and its contained descendants and
   remove its owned scratch directory. Keep cleanup ownership and refuse
   replacement while exit or cleanup is unconfirmed. Recycle workers after
   15 idle minutes. On abrupt host exit, worker supervision must terminate
   the generation without depending on a shutdown message.
4. Unexpected EOF, process crash, malformed or out-of-order frames, and
   output overflow fail the active cell and retire its generation. Report the
   reason and state loss to the caller. The next explicitly admitted call can
   start empty after cleanup. Never replay a cell or a callback, and never
   assume potentially committed tool effects were undone.

## Wire and budgets

Each message is a UTF-8 JSON object followed by LF, with
`protocol: "ocean.execution.kernel"`, numeric `version: 1` and a typed
`message` object. Unknown fields, unknown variants and duplicate keys,
including inside arguments, fail closed. The
[host](../../crates/ocean-agent-sdk/tests/fixtures/execution_kernel/host.ndjson)
and [worker](../../crates/ocean-agent-sdk/tests/fixtures/execution_kernel/worker.ndjson)
fixtures show both directions. A transport must enforce the 64 KiB frame
limit (including LF) as bytes arrive, before buffering a whole line. The
SDK applies the same bound when encoding or decoding a complete frame.

The kernel sends one terminal `finished` frame per cell. Its decoded
`stdout`, `stderr`, and `result` are UTF-8 text sharing a 32 KiB budget,
in addition to the frame cap. The worker must bound capture while running.
On overflow it stops capture and reports `finished` with status
`output_limit` and empty output fields. The host rejects that output and
retires the generation, as it does for an over-budget frame.
The extension must separately drain and bound any off-protocol diagnostics,
including during startup and idle time, and keep them out of the protocol
pipe and transcript. A callback reply also fits in one frame. If a tool's
result cannot fit, return `output_limit` and keep the existing Ocean-side
tool record. Binary output, streaming output, and artifact transfer are
outside this wire; any later artifact support uses Ocean's existing
session-scoped storage and access rules.

## Callback admission and dispatch

The runtime authenticates origin through the dedicated channel established
for the spawned worker. Bind the channel identity to the host-owned reader
at launch. The reader supplies it to `CellGate` out of band. The IDs in
the envelope correlate the request and never grant access to a session,
turn, kernel, or cell. A worker may call only within the active scope on
its own channel. Keep the channel private to the host and its worker.
There is no HTTP, relay, loopback bearer token or ambient operator header.

- `callback` carries the exact `scope`, the registered `tool` name, an
  `arguments` object and a `sequence` from 1 through 16. The gate requires
  strictly increasing contiguous sequence numbers and accepts only one
  outstanding callback. The host echoes scope and sequence in
  `callback_result` after the gate matches the pending callback. Serialize
  completion with revocation and retire the generation on reply write failure.
  Ocean records the target outcome. Use `denied` for a permission refusal
  and `tool_error` for execution failure.
- Build the callback catalog from the intersection of the **originating
  turn's effective tool registry** and Ocean's explicitly reviewed callback
  leaf tools. Keep the turn's profile, named-agent ceiling, and per-round
  availability rules. Use exact names, validate arguments against the exact
  registered schema, and default to no callback targets. Exclude kernel
  entry points and tools that could transitively launch a kernel, dispatch
  a session or other tool, install packages, or delegate arbitrary process
  execution. Checking the direct caller's name alone cannot prevent
  an indirect cycle.
- An admitted callback re-enters Ocean's normal runtime tool dispatch using
  the originating turn's existing session context (including cwd and
  authoritative admission), permission policy, cancellation and tool
  accounting. Evaluate the target's own `should_check` / `check` path and
  preserve the runtime's existing approval semantics. Parent approval
  does not approve the callback target. Revalidate live admission and
  cancellation after waits and before executing or returning results.
  Keep nested events attributed to the parent turn/tool call without
  generating unmatched provider transcript messages.
- The wire gate checks origin, order, reviewed target membership, and
  the caller-supplied schema check. Runtime owns the actual schema and
  dispatch. Reject invalid callbacks before permission or tool effects.
  On gate or decode failure the host revokes the cell and closes the
  generation as a protocol failure.

## Launch trust

Use an explicitly selected, preinstalled interpreter and a reviewed
extension/runtime profile. Start from a cleared environment, with
only explicitly configured non-secret platform necessities. Do not
inherit the daemon environment, credential file descriptors, auth
paths, interpreter startup hooks or user/project dependency activation.
Missing runtimes disable the capability. There is no package install,
bootstrap, or environment override method on the wire, and no automatic
package downloads or install hooks. Dependency changes require separate
operator review outside cell execution.

Cells execute trusted local code. Clearing the environment alone cannot
prevent code running as the same OS user from reading files, opening a
network connection, or starting subprocesses. Guest or untrusted project
execution requires a separately reviewed isolation and admission boundary.

## Provenance and integration

The persistent interpreter and session-tool bridge concepts come from
[OMP eval](https://github.com/can1357/oh-my-pi/blob/03c48d073bd4849726cc14750b5aecfa310bdf26/packages/coding-agent/src/tools/eval.ts)
and its [backend contract](https://github.com/can1357/oh-my-pi/blob/03c48d073bd4849726cc14750b5aecfa310bdf26/packages/coding-agent/src/eval/backend.ts)
at revision `03c48d073bd4849726cc14750b5aecfa310bdf26` (MIT, see
[NOTICE](../../NOTICE.md)). The wire and validation code are Ocean-authored.

[EX02](https://github.com/KINGMAKER-SYSTEMS/ocean/issues/446) and
[EX03](https://github.com/KINGMAKER-SYSTEMS/ocean/issues/447) own the
Python and JavaScript integrations. They must verify real registry
dispatch and denial, cancellation and process cleanup, state lifetime,
output capture, and clean interpreter launch against the protocol.
The EX01 fixtures run offline without loading an interpreter or
registering a live runtime capability.
