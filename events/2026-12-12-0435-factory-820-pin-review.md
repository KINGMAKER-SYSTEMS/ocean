date: 2026-12-12
time: 04:35 EST
agent: ocean-codex
 type: bugfix
area: ocean-daemon room profile GitHub pins
worktree: factory/820-persist-the-owner-approved-githu-c74d90
validation: `cargo test --locked -p ocean-daemon room_profile::tests` passed (7 tests); `cargo fmt --all -- --check` reported unrelated pre-existing diffs in ocean-hashline and ocean-oauth.

Applied all three valid review findings: strict GitHub remote parsing for pinned repos, one complete pin maximum per profile, and resolver-free pinned repo projections.
