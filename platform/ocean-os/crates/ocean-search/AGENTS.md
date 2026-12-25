# ocean-search — Typed Search

## Purpose

Own the bounded typed in-memory and trusted-root filesystem search engine over
`ocean-walker`.

## Ownership

- **Scope:** `crates/ocean-search/`
- **Parent contracts:** `../../AGENTS.md` and `../AGENTS.md`
- **Does not own:** the `grep` tool and its output, daemon/agent/TUI behavior,
  capabilities/profiles/tool schemas, N-API, PCRE2, or path authorization

## Local Contracts

- Preserve plain typed Rust `Content`, `Count`, and `FilesWithMatches` outputs,
  typed regex/glob/request/interruption errors, provenance, and wide summaries.
  Match/count/offset units are grep-searcher matching records, not regex occurrences.
- Rust linear-time regex only. Literal fallback is explicit and attributable;
  multiline is opt-in. Do not add repair heuristics.
- Preserve exact native absolute/relative path identity. Lossy normalized paths
  are only display/glob projections and must never be operationally rebuilt.
- Search candidates with cache disabled and `FollowLinks::Never`; fresh-open
  each candidate once, validate the opened handle, and read fixed chunks up to
  the hard validated cap plus one classifier byte. Oversized files are skipped.
- Read a file whole before searching it. One that cannot be read delivers no
  match and is only counted. One that is gone when its turn comes counts as
  `vanished`, not as an error: files are replaced all the time, and nothing is
  missing. Report a bad root or walk before the first match.
- `search_path` and `visit_path_matches` share one window loop. Only
  `visit_path_matches` opens a file again: one that passes its row or text limit
  loses its stored rows, and everything reported about it comes from the second
  read, which holds one match at a time. Never deliver rows from both reads, and
  never end a visit at a result limit.
- A file is binary when it holds a zero byte and is not valid UTF-8. Decide that
  in one place before all modes, and bound result allocation
  before worker staging as well as through validated finite maxima and ordered commit.
- Treat the supplied root as explicit: descendant hidden/ignore/pruning policy
  must not silently reject a direct file root. Zero output limits admit no candidates.
- `line_rule`, `ignore_rules`, `skip_node_modules` and `resolve_root` default to
  the donor's behavior. `RustLines`, `Git`, `false` and `true` select the rules
  of the runtime's own `grep` search. Resolve the root at most once, before the
  walk, and do not use the CRLF mode of the regex library, which is a different
  line rule.
- Keep deterministic path-window completion through ocean-walker's
  `parallel_for_each`, which gives each search its own threads. Heartbeat before
  validation and successful return, around I/O, before each 64 KiB of text or
  longer line that is searched, during callbacks, and during commit.
  Interruption never returns partial success.
- Runtime grep may use this crate behind OCEAN_SEARCH_ENGINE. It must be no less
  strict than the grep it replaces. Path authorization for all file tools is
  separate work: this trusted-root path engine is not confinement.
- `ocean-runtime/src/tools/native_search.rs` is that use, and
  `ocean-runtime/tests/search_parity.rs` compares it with the runtime's own
  search. A change here that alters a recorded result updates that case in the
  same pull request.
- Keep Rust 2021 / Rust 1.88, no dependency on any runtime crate, outside
  `default-members`, and retain pinned donor attribution in `LICENSE`, `NOTICE`,
  tests, and README.

## Work Guidance

Port mechanisms narrowly from pinned Oh My Pi commit
`03c48d073bd4849726cc14750b5aecfa310bdf26`; do not port N-API/TypeScript,
PCRE2, regex repair, auto-multiline, oversized-prefix search, or runtime policy.

## Verification

- `cargo test -p ocean-search --lib` covers line endings, UTF-8 clipping,
  byte counts, `node_modules` globs, `compile_globs` count/byte limits,
  `path_output_saturated` limit boundaries, `content_text_bytes` context
  byte sums, and `display_path` unix projections.
- For the line rule, root resolution, `node_modules` and skip counters, run
  `cargo test -p ocean-search --test grep_rules`. `--test root_read_error` sets
  the open-file limit of its process, so keep it the only test in its file.
- For `visit_path_matches` and `max_candidates`, run
  `cargo test -p ocean-search --test visit_matches`.
- For cancellation, long texts and a search that hangs, run
  `cargo test -p ocean-search --test search`.
- `cargo test -p ocean-search`
- `cargo test -p ocean-runtime --test search_parity`
- `cargo clippy -p ocean-search --all-targets -- -D warnings`
- `cargo +1.88.0 test -p ocean-search`
- `cargo check --workspace --tests`

## Child devlog Index

No child boundaries defined.
