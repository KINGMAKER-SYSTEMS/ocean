time: [00:24] [12-02-26] America/New_York
agent: [Codex] [issue353 builder]
worktree: [codex/issue353-staged-recovery]
type: [workflow]
area: [backend] [testing]

PR #355 at 60a981b615c985194cf8a127409e6ad036872daa became genuinely conflicting
after external PR #352 merged its stale-tag diagnostics. Under explicit custody
handback, fetched and merged canonical main
ca3feedd95e979df694ff21fb8f49d7dda8f10c0, including the intervening unrelated
agent/protocol/LSP work, into this existing isolated branch.

The source conflict was in hashline_edit.rs. Both tag recognition and recovery
now consult the private staged snapshot view, retaining the earlier recovery
repair and upstream known-versus-unknown diagnostics. Both existing test sets
are preserved. A new combined regression stages an intermediate tag, changes its
target in another section, and then refuses an unrecoverable edit against that
known tag with the drift hint. It confirms the failed patch leaves file bytes
and shared snapshot history unchanged. The owning runtime guide states this
combined contract; no parent ownership or index structure changed.

Validation after reconciliation, with CARGO_BUILD_JOBS=1:
- cargo test --locked -p ocean-runtime --test hashline_wiring: 9 passed.
- cargo test --locked -p ocean-hashline: 13 unit and 41 integration tests passed.
- Changed hashline Rust files pass rustfmt --check; staged diff check passes.
The first compile observed stale shared-target metadata reporting no Clone for
SnapshotStore despite the unchanged source deriving Clone. Refreshing only the
owned snapshot.rs modification time forced its dependency rebuild; no source
bytes or broad cache contents were changed for that recovery. All final targeted
tests passed after rebuilding the correct dependency. HOME was preserved and
auth/config paths were isolated.

Existing 0433/0436 events remain unchanged. This new immutable entry precedes
fresh exact-head review and checks. Root receives exclusive release custody
after handoff; prior head approval/review/build evidence is not transferred.
Required independent review, hosted builds and issue #54 approvals remain
separate. No push, PR mutation, merge to canonical main, deployment or live
acceptance is claimed.
