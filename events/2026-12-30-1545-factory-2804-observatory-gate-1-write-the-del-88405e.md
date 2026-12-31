time:      [15:45] [12-30-26]
agent:     [ocean-claude] [claude-sonnet-5-5]
worktree:  factory/2804-observatory-gate-1-write-the-del-88405e
type:      [docs]
area:      [platform/ocean-os/docs, platform/ocean-os]

Wrote the Observatory Gate 1 delta review of repairs G1–G5 at `platform/ocean-os/docs/specs/2026-12-30-observatory-gate1-g1-g5-delta-review.md`. Each finding is re-checked against `main` @ `653d51d21` with the repair's file:line, the pinning test and a verdict: G1 (`snapshot_at` reads the watermark inside the reader transaction and refuses historical `at`), G2 (`ReplayEvent` carries the full §7.3 twelve fields), G3+G4 together (scheduled `apply_retention` bounded by the min unfinished `first_cursor`; cursor seeded from events and watermarks, with the reopen-after-full-prune test), G5 (typed 401 with §7.4 headers and §7.1 body) are all PASS, with no remaining gap. `platform/ocean-os/ROADMAP.md` Observatory line is ticked and links the review; `platform/ocean-os/AGENTS.md` and `platform/ocean-os/docs/AGENTS.md` now point at it instead of saying the repairs still need review. No code changed; F7 (#2787) and F8 (#2794) files untouched. Validation: `cargo test --locked -p ocean-observatory --test store` 28 passed; `cargo test --locked -p ocean-daemon --bin ocean-daemon -- observatory:: observatory_auth::` 32 passed.
