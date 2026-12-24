# ocean-walker — Filesystem Walker

## Purpose

Own the native filesystem traversal, filtering, parallel candidate delivery, and
bounded TTL scan-cache library.

## Ownership

- **Scope:** `crates/ocean-walker/`
- **Parent contracts:** `../../AGENTS.md` and `../AGENTS.md`
- **Does not own:** typed content search (owned by `ocean-search`), the runtime
  `grep`/`glob` tools, capability or harness policy, N-API, or shell execution

## Local Contracts

- Preserve traversal, symlink, ignore/filter/pruning, directory-error,
  heartbeat/cancellation, ordering, and parallel/serial semantics.
- `WalkRequest` is the high-level builder; `walk_entries` and
  `collect_entries` are the low-level visitor and owned-entry entry points.
- Shared owned-scan cache keys include an absolute lexically normalized root
  and traversal options, default to a 1,000 ms TTL, recheck empty hits after
  200 ms, and have a strict 16-entry bound. Fresh/hit provenance is explicit;
  age begins after successful scans; generation checks linearize invalidation
  and concurrent publication; failed scans are never cached. Invalidation is
  lexical and deliberately does not canonicalize or follow links.
- Cache configuration is process-global and read once from
  `FS_SCAN_CACHE_TTL_MS`, `FS_SCAN_EMPTY_RECHECK_MS`, and
  `FS_SCAN_CACHE_MAX_ENTRIES`. `OCEAN_WALK_WORKERS` is read once too; `0`
  auto-detects, `1` forces serial work, and values are capped at 32.
- Every parallel call starts its own threads. Calls must not share a pool: one
  that hangs in the file system would hold up all others in the process.
- The serial walk keeps its open folders in a list and reads all of them through
  one buffer. A call or a buffer for each level would let a deeply nested tree
  overflow the stack, which aborts the process, or fill the memory.
- Owned entries retain exact native relative `PathBuf` identity for filesystem
  operations. Lossy normalized UTF-8 fields are display/filter projections
  only and must never be used to reconstruct paths.
- Runtime grep may use this crate behind OCEAN_SEARCH_ENGINE. It must be no less
  strict than the grep it replaces. Path authorization for all file tools is
  separate work: `FollowLinks` and `same_file_system` select a snapshot
  traversal and are not sandbox or root-confinement controls.
- `IgnoreRules::Donor` is the default and keeps the ported ignore behavior.
  `IgnoreRules::Git` returns what `ignore::WalkBuilder` returns with its
  defaults, leaving out `.git` when `skip_git` is set. Parent folders follow
  the root as it is spelled, so callers of the Git rules pass a resolved path.
- Keep Rust 2021, Rust 1.88 compatibility, and warnings denied.
- Keep the crate outside `default-members` and free of dependencies on other
  Ocean crates. `ocean-search` is its only user; `ocean-runtime` reaches it
  through that crate.
- Preserve pinned Oh My Pi attribution in `LICENSE` and `NOTICE`.

## Work Guidance

Port behavior narrowly rather than redesigning it. The ignored donor timing
harness is retained in `tests/perf.rs`, but ordinary validation does not run it:
it creates more than 15,000 files and is intended for explicit release-style,
single-threaded measurement only.

## Verification

- For owned collection heartbeat callbacks and interruption, run
  `cargo test -p ocean-walker --test collect_heartbeat`.
- For directory, file size, and `node_modules` filters, run
  `cargo test -p ocean-walker --test walk_filter`.
- For filtered request limits, run `cargo test -p ocean-walker --test request_limit`.
- For the Git ignore rules compared with `ignore::WalkBuilder`, run
  `cargo test -p ocean-walker --test git_ignore_rules`.
- For the order of visits and errors around links and closed folders, run
  `cargo test -p ocean-walker --test visit_order`.
- For the stack and memory in deeply nested folders, run
  `cargo test -p ocean-walker --test deep_folders`. It counts what its process
  allocates, so keep it the only test in its file.
- For closure-based traversal decisions, run
  `cargo test -p ocean-walker --test for_each_entry`.
- For direct candidate execution, run
  `cargo test -p ocean-walker --test execute_candidates`.
- For per-worker init-state candidate execution, run
  `cargo test -p ocean-walker --test execute_candidates_init`.
- For glob and path helpers, run `cargo test -p ocean-walker --test path_helpers`.
- For same-filesystem helpers, run `cargo test -p ocean-walker --test root_fs`.
- For collected and streaming metadata projections, run
  `cargo test -p ocean-walker --test entry_meta`.
- For per-file visitor coverage, run `cargo test -p ocean-walker --test for_each_file`.
- `cargo test -p ocean-walker`
- `cargo clippy -p ocean-walker --all-targets -- -D warnings`
- `cargo +1.88.0 test -p ocean-walker` when the pinned toolchain exists
- Performance harness (optional):
  `cargo test -p ocean-walker --test perf --release -- --ignored --nocapture --test-threads=1`

## Child devlog Index

No child boundaries defined.
