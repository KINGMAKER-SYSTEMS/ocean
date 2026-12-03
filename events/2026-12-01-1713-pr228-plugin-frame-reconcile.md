time: [12:13] [01-12-26] America/New_York (17:13 UTC)
agent: [Codex desktop] [factory release coordinator]
worktree: [codex/factory-pr228-dec1]
type: [refactor] [handoff]
area: [backend] [testing] [review]

Reconciled PR #228 onto canonical main af8eb605e882814360df82549c28326e247184e4, retaining the original PR head b26f8e18968b47d54e0cfc7a0cf41db8dfd3afd4 and main as parents. The heartbeat's explicit immutable-history contract governs this reconciliation: canonical legacy events.md and all existing dated events remain unchanged. Original PR-only legacy additions are preserved verbatim below.

The original bypass claim was not reproduced and is not the justification for this change: main's take(MAX_MESSAGE_BYTES + 1 - pending.len()) already bounds normal recv input before newline/EOF extraction. The added helper independently enforces the first buffered frame's byte limit before extraction and at EOF, providing a defensive boundary if buffering changes. Updated the source comment and placed the stable plugin contract under the owning crates devlog Work Guidance instead of a PR completion note. Parent ownership and child indexes are unchanged.

Added four Unix subprocess receive fixtures covering exact-limit newline plus a following frame, exact-limit EOF delivered once, oversized newline rejection, and oversized EOF rejection. A helper fixture verifies a valid first frame is not rejected solely because a later buffered frame is oversized; that later frame is rejected when reached. Fixtures emit finite synthetic bytes with bounded receive deadlines and child cleanup. These normal receive cases pin existing protected behavior, not a demonstrated bypass on main.

Validation on the Mac mini: cargo build --locked -p ocean-plugin --example ocean-example-plugin passed, satisfying the existing example-test prerequisite. cargo test --locked -p ocean-plugin passed all 32 tests (21 unit, 3 example integration, 8 plugin integration). Formatting and git diff --check passed. No CI, dependency, provider, runtime service or credential changes. Independent final-head review and fresh required hosted checks follow this receipt. Maintainer approval remains required under #54/#90; no merge, deployment or live product acceptance is claimed. PR226 and PR227 remain frozen under root release custody.

Original PR-only legacy receipts, preserved verbatim as historical text; their bypass claim is superseded by the source finding above:
```text

_________________________________________________________________________________
time: [18:49] [21-11-26]
agent: [swarm200 bugs]
worktree: [swarm200/bugs/agent-tool-result-validation]
type: [bug fix]
area: [backend]

Bound ocean-plugin stdio frames before extracting complete lines, preventing an oversized newline-terminated or EOF-delimited message from bypassing the 16 MiB limit. Added regression coverage for complete, partial, and exact-limit frames.
validation: cargo test -p ocean-plugin transport::tests (3 passed); cargo test -p ocean-plugin (unit tests passed; example e2e blocked by pre-existing target-path lookup)

_________________________________________________________________________________
time: [15:32] [22-11-26]
agent: [Ocean finish-ocean-prs]
worktree: [swarm200/bugs/agent-tool-result-validation]
type: [bug fix]
area: [docs]

Completed PR #228 devlog receipt. Plugin stdio transport checks the first buffered frame before extracting a complete line, including EOF-delimited frames; the payload cap is 16 MiB. Validate with `cargo test --locked -p ocean-plugin transport::tests`.
validation: Reviewed PR diff against main and existing successful applicable CI; git diff --check passed. Documentation-only follow-up; no runtime code changed.

```
