time: [06:59] [03-12-26] America/New_York (11:59 UTC)
agent: [codex]
worktree: [factory/427-omp-ct01-add-scoped-memory-edit-621e97]
type: [feature]
area: [ocean-memory] [ocean-agent]

Issue #427 adds permission-gated local memory edits by ID and revision to
Ocean's existing retain and recall tools. Project memory uses the runtime's
effective cwd and registered project identity. Operator and admitted Room
partitions keep separate authority. Updates keep their insertion sequence.
Invalidation hides a fact from recall, and forget clears the content and
evidence from its tombstone. Retention records the originating session.
Each edit replaces one bounded audit record with its session, timestamp,
operation, and revision.

The explicit edit actions follow Oh My Pi's MIT-licensed memory edit tool
at `057a8f77f268f31a49b7f6f262ee05b106dd969f`, as credited in the Ocean OS
notice. The implementation uses Ocean's SQLite and permission paths.

Validation

- `cargo test --offline --locked -p ocean-memory --lib` passed 34 tests.
  They cover scope denial, stale revisions across SQLite
  connections, persistence after reopen, recall ordering and bounds,
  recognizable credential refusal, and compatibility with typed rows.
- `cargo test --offline --locked -p ocean-agent --lib -- memory owning_project_for_root`
  passed 18 tests covering project selection, ID and revision tool results,
  Room revalidation before and after lock waits, and prompt isolation.
- Rust 1.97.0 formatting and Clippy passed for both crates. Clippy ran with
  `-D warnings -A dead_code -A clippy::unnecessary_map_or` after strict
  linting reported existing warnings outside the changed code.
- Independent source review identified nested project selection and editable
  typed rows as gaps. The revised source binds nested projects and limits the
  edit path to retained text facts.
