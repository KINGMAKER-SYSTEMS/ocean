time: [23:33] [12-01-26] America/New_York
agent: [Codex] [issue353 builder]
worktree: [codex/issue353-staged-recovery]
type: [bug report]
area: [backend] [testing]

Issue #353 was created and read back with factory:skip after independent review
6144778133 found a repeated-file recovery regression in externally merged PR #351.
Its final head ae78502924abe1bc07e763f02780b1ed58acd664 was merged at
2026-12-02 04:19:52 UTC as 6832d2ef44b1333ae10398e8dfaa662b4cf7bdd1,
the fresh canonical base pinned for this isolated worktree.

An identical targeted integration reproduction passed on parent
259150cdcef7497884c216c67dba8bb467484f5f and failed on the PR351 head:
two same.txt sections sharing original tag 0063 changed adjacent lines but
the second was rejected as stale (live hash 1DCE). The failed call left disk
and shared snapshots unchanged; the source finding was independently reproduced,
not inferred from an enabled schedule or a successful build.

Preflight now clones SnapshotStore into a private history and records changing
staged sections there. Recovery sees prior in-patch versions, including reused
original tags, intermediate tags and change/undo history. Shared snapshots still
update only after each successful disk write. The actual commit loop, permission
boundary and partial-write error reporting are unchanged; this is not a filesystem
transaction. A late validation failure drops private history without publishing it.

Validation on the Mac mini, one Cargo job and an idle existing cache:
- cargo test --locked -p ocean-runtime --test hashline_wiring: all 7 passed.
  New cases cover original/intermediate tags, undo history, late stale/range/read/
  no-op failures after recovery and multi-file staging, absent staged snapshot
  versions after failure, and successful retry from the original tags.
- cargo test --locked -p ocean-hashline: 13 unit and 41 integration tests passed.
- Changed-file rustfmt --check and git diff --check passed.
- HOME was preserved; auth/config paths were isolated and no live credentials,
  network services or agent turns were used. No universal matrix was run.

Devlog pass: the nearest runtime guide now describes private recovery history
and removes superseded run-specific completion text. SnapshotStore documents
independent clone semantics. Parent ownership/index structure is unchanged.
This new immutable event precedes final-head review; existing events and legacy
events.md were untouched. Prior reviewer scratch tests and other workers'
checkouts were preserved, including separately owned PR342 and PR352 work.

Root receives exclusive release custody at handoff. Independent exact-head review,
required hosted builds and issue #54 approval remain separate gates. No push,
merge, deployment or live acceptance is claimed.
