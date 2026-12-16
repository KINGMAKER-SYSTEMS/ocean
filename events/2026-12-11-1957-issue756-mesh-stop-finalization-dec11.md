time: [19:57 UTC] [12-11-26]
agent: [Codex desktop] [oceanmesh756_repair]
worktree: [codex/issue756-mesh-recovery-dec11]
type: [bug report] [refactor]
area: [backend] [testing] [review]

Independent review of PR #757 head9ac19178818b2420e4491ecd857a86dfb0d9f1b6
found shutdown could replace an already persisted answer while the worker awaited
its final PUT response. A deterministic fake persisted done+answer before delaying
the response and reproduced the overwrite on the reviewed head.

The existing agent lock now distinguishes executing seats from sole final-result
writers. Shutdown terminalizes executing seats without waiting for their execution,
but does not race or overwrite an in-flight final writer. An interrupted write can
remain claimed for readback/conservative startup recovery; no invocation is replayed.
Updated the local contract and README with that shutdown boundary. Prior event
files and the reviewed commit are preserved.

Validation: the new delayed-response shutdown regression failed before the fix;
all ten isolated stdlib tests now pass, including running-seat bounded shutdown,
claim failure reconciliation and one-shot final persistence. py_compile and
git diff --check pass. No live endpoints, credentials, provider calls, service
mutation, deployment or merge. Root retains release responsibility after handoff.
