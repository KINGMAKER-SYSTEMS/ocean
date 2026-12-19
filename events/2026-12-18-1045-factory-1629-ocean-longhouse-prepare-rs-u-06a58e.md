# Unit-test relevance_evidence scoring in ocean-longhouse prepare.rs (#1629)

- worktree: factory/1629-ocean-longhouse-prepare-rs-unit-06a58e
- date: 2026-12-18
- time: 10:45 EST
- agent: glm-rt (factory run ocean-1629-06a58e, attempt 1)
- type: test
- area: platform/ocean-os/crates/ocean-longhouse/src/prepare.rs
- validation: `cargo test -p ocean-longhouse --lib prepare` (93 passed) from
  platform/ocean-os; `cargo fmt -p ocean-longhouse --check` and
  `cargo clippy -p ocean-longhouse` clean.

Added three direct unit tests for `relevance_evidence` (previously covered only
indirectly through rank paths), building terms with `PromptTerms::from_text`
and `Scoring::TOLERANT`: a no-shared-terms prompt yields score 0 with no
matched terms; a name hit (NAME_HIT + coverage) outscores the same term
matching only the description (DESC_HIT + coverage); a multiword name whose
terms appear contiguously in prompt order sets `exact_name_phrase`, adds
EXACT_NAME_PHRASE_BONUS, and loses both when the terms are out of order.
`matched_prompt_terms` ordering is asserted in each case. No production code
changed.
