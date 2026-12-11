time: [10:44pm America/New_York] [12-10-26] / 2026-12-11T03:44:06.386335+00:00
agent: Codex, recovery implementation worker
worktree: codex/pr651-recovery-dec11
type: [bug report], [refactor], [handoff]
area: [backend], [frontend], [testing], [review]

Recovered existing public PR651 / issue532 from e61acf81351d2d9bdf0a178274352adc0db2e2b1 by merging canonical main 0653aa54c76e55b0827912d87bbce40b7293818c in an isolated Mac mini worktree. Root recorded manual recovery custody in PR651 comment7608890688 after the size-only factory release7588986874. The original branch ancestry and other owners' checkouts remain intact; no unmerged PR647 or PR663 work is folded in.

Fixed review4873766909: a definitely rejected project command now clears an obsolete pre-ACK interrupt/uncertainty owner while retaining a separately pending model-save barrier. Busy rejection keeps its unsettled barrier. Regression coverage exercises Esc followed by definite rejection with and without a model save, fresh explicit reinvocation, and the busy case. Baseline failed with Interrupt versus None before the repair.

Fixed review4873766933: the operator-guide quick reference now includes GET /v1/agent/project-commands. The reviewed router baseline and architecture total are153, with61 room routes unchanged. Both source/banner/guide and architecture parity tests failed on152-versus153 before repair. The trusted, bounded daemon-owned command catalog and literal expansion remain the original PR's scope; latest main folder-agent instruction handling is preserved.

Validation completed:9 TUI project-command tests,4 existing definite-failure tests,5 daemon project-command/trust/admission tests and9 router-contract tests passed. cargo check --locked -p ocean-tui and cargo xtask docs-check passed. Scoped rustfmt --check passed across all11 changed Rust files; git diff --check passed. Baseline and fixed logs are /tmp/ocean-pr651-baseline.log and /tmp/ocean-pr651-fixed.log on the Mac mini. Tests used one compiler job, the explicitly handed-off root342 target cache, synthetic absolute auth/config/XDG paths and unchanged HOME; no real provider or CLI was invoked.

The required scoped cargo build --locked -p ocean-tui --release is PENDING at this source freeze. Root authorized independent exact-head review and hosted checks in parallel while PR647 owns the single compiler lane, then release compilation of this unchanged head. This entry does not claim release compilation passed; preserve it unchanged when the result is recorded in the PR/checkpoint. Any necessary source repair must receive new exact-head review and checks.

Devlog: the owning TUI contract now states definite-refusal versus busy/model-barrier behavior; agent/daemon command contracts are retained alongside fresh-main rules. Guide and architecture route inventories match source. Parent indexes and runtime authority boundaries require no additional changes. Existing event files are unchanged. This is local recovery evidence only: not pushed, merged, installed, deployed or live-verified. Required maintainer approval/build/release gates remain; historical automatic-dispatch size limits do not justify removing meaningful coverage or artificial splitting.
