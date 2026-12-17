# Unit-test frontmatter_memory_kind in ocean-memory ingest.rs (#1481)

- worktree: factory/1481-ocean-memory-ingest-rs-unit-test-0f2e06
- date: 2026-12-17
- time: 16:21 UTC
- agent: glm-studio (claude sonnet)
- type: test
- area: platform/ocean-os/crates/ocean-memory
- validation: `cargo test --locked -p ocean-memory
  frontmatter_memory_kind` (1 passed), run from platform/ocean-os;
  `cargo fmt --check -p ocean-memory` clean; `cargo clippy --locked -p
  ocean-memory --tests` exits 0.

Added `frontmatter_memory_kind_maps_concept_types` to the existing
`#[cfg(test)]` module of `ocean-memory/src/ingest.rs`, calling
`frontmatter_memory_kind` directly: "event" maps to MemoryKind::Event;
"fact", the empty string, "Event" (case-sensitive), "preference" and
"unknown" all map to MemoryKind::Fact. No production lines changed.
