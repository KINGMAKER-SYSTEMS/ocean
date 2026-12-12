time: [02:55pm EST] [12-11-26]
agent: [Codex desktop] [oceanmesh756_repair]
worktree: [codex/issue756-mesh-recovery-dec11]
type: [bug report] [refactor]
area: [backend] [testing]

Issue #756 repairs recovery findings4893037702 and4893037711 from PR #755.
The import merged externally at19:48:48Z as784667161819cabc9bcf4568134acf58b8fe3c24;
head43e1be1d97a83a2aa6ad47272d4017ae0683737b had scopePASS and both builds skipped
in run48861818832. Review6305385260 followed the merge; no APPROVED review was
observed. This entry records the follow-up without rewriting the missing import ledger.

Claim failure now reconciles a possible persisted result and releases phantom local
custody without dispatching ambiguous or foreign claims. Final result writes retry
at most three times without invoking the seat again. Busy custody lasts through final
persistence, and exhausted writes or failed polls produce a failing one-shot exit.
Added tools/oceanmesh devlog ownership and the root/tools child indexes.

Validation on Mac mini: eight deterministic synthetic regressions failed against the
unmodified imported source, including both reported failure modes. All eight pass
with the repair; py_compile and git diff --check pass. Fixtures use fake Bedrock,
mocked seat calls and disposable working directories, with no token or provider access.
No service install, restart, production mutation, merge, deployment or live acceptance.
Concurrent independent mesh processes and per-seat authorization remain outside this
bounded repair; existing shared-file trust limitations are retained.
