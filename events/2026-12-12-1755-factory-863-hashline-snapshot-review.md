time: [17:55] [12-12-26]
agent: [ocean-codex] [openai-codex/gpt-6.1-sol]
worktree: [factory/863-unit-test-the-hashline-snapshot-8a67ea] [863-8a67ea]
type: [testing] [review-fix]
area: [ocean-hashline] [snapshot store]

Strengthened the hashline snapshot unit tests per review: partial-range upper-edge coverage, exact four-version retention boundary, refreshed-path LRU order, and repeated same-path byte eviction. No production code changed. Validation: `RUSTC_WRAPPER= cargo test -p ocean-hashline snapshot::tests` passed; `git diff --check` passed.
