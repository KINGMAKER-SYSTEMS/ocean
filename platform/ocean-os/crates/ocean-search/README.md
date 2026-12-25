# ocean-search

Rust 2021 typed byte and filesystem search for Ocean OS (MSRV 1.88). It is a
workspace member outside `default-members` and knows nothing of the runtime, the
daemon or the agent. `ocean-runtime` builds it as the optional `native` engine
behind the `grep` tool.

## Contract

- `search_bytes` / `search_bytes_with_heartbeat` search in-memory bytes.
- `search_path` / `search_path_with_heartbeat` search one file or directory over
  `ocean-walker` with cache disabled, `FollowLinks::Never`, `.git` skipped,
  explicit hidden/gitignore policy, and donor-compatible `node_modules` pruning.
- `visit_path_matches` runs the same search and passes every match to a callback
  in path order. `FileDone` ends each file that has a match with their exact
  number, or with 1 in files mode. The offset and the limits on results are
  ignored. A file with more matches or text than one window may keep for it is
  opened a second time through the same checks, and its matches are passed on
  one at a time. A callback that returns `Wanted::Counts` at the end of a file
  gets only the numbers for the files after it, which takes much less time.
- Four options select the line, ignore and root rules of the agent's `grep`
  tool; their defaults keep the behavior described here. `LineRule::RustLines`
  tests the lines of `str::lines()`, `ignore_rules` takes the walker's
  `IgnoreRules::Git`, `skip_node_modules: false` leaves `node_modules` to the
  ignore rules, and `resolve_root` resolves the root once, so that a linked root
  is searched under the rules of its real folder. Links below the root are never
  followed.
- `SkipCounters` also counts folders that could not be read
  (`directory_errors`), links to files that the filters accept (`linked_files`)
  and files that were gone when their turn came (`vanished`), which is no error.
  A root that is gone or closed to the reader counts as a folder that could not
  be read; any other error on the root ends the search.
- `PatternMode::{Regex,Literal,RegexOrLiteral}` uses Rust's linear-time regex
  implementation only. Multiline is explicit. Fallback provenance is returned.
- `OutputMode` selects real typed `Content`, `Count`, or `FilesWithMatches`
  output; count/file modes do not emit content sentinels. Match/count/offset units
  are grep-searcher matching records (normally matching lines), not individual
  regex occurrences; one multiline record may span several lines.
- Every filesystem result carries an absolute native path, exact native relative
  path, and separate lossy normalized display path. Only the display projection
  participates in glob filtering and display; operational identity never does.
- Strict OR globs normalize basename-only patterns to recursive `**/pattern`. A
  backslash makes the next character count as itself, so `\[id\]` matches a
  folder named `[id]`; on Windows it separates folders.
  `NativeTypeFilter` compares owned native extensions/basenames without path
  reconstruction from lossy text.
- Every candidate is freshly opened once, or twice as described above. Unix leaf
  opens use no-follow and nonblocking flags followed by opened-handle
  regular-file validation. Windows uses the reparse-point open flag and rejects
  reparse metadata on a best-effort basis. Fixed chunks are read through the
  handle that was checked.
- A file that holds a zero byte and is not valid UTF-8 is binary: it is skipped
  and counted in all modes. Files above the validated
  per-file byte cap (4 MiB default) are skipped and counted; no prefix is
  searched. Returned text alone may use lossy UTF-8 and is byte-bounded with
  character-boundary-safe truncation.
- Candidate windows complete through ocean-walker's `parallel_for_each`, with
  threads of their own for each search, before ordinal commit. Each file
  receives a deterministic share of the staged text budget; offset and output
  limits apply in commit order, and saturation stops later windows while
  allowing only the admitted window to overscan.
- The supplied root itself is explicit: hidden/gitignore/`.git`/`node_modules`
  traversal policies apply below directory roots, not to an explicit file root.

All allocation-related request controls are finite and cross-validated against
hard engine ceilings; `max_candidates` bounds accepted candidates, or
`max_global_items` when it is unset, and the result-text budget also bounds text
staged by a path window. Heartbeats run before validation and around traversal,
open, read chunks, each 64 KiB of searched text or longer line, search
callbacks, commit, and successful return. A blocking native filesystem syscall,
candidate sort, regex compilation, or one matcher invocation already in progress
cannot be preempted; cancellation remains cooperative. Non-multiline matching
retains the donor's LF line-terminator behavior by default; returned CRLF
records trim the ending, but regex `$` is not promoted to a separate CRLF-aware
dialect.
`LineRule::RustLines` searches a copy in which each CRLF is a plain LF, and match
positions refer to that copy.

## Security boundary

Runtime grep may use this crate behind OCEAN_SEARCH_ENGINE. It must be no less
strict than the grep it replaces. Path authorization for all file tools is
separate work.

This is a trusted-root, path-based engine, **not root confinement**. Do not infer
path authorization from walker follow-link or same-filesystem selection.

## Donor provenance

Mechanisms and focused tests were adapted from MIT-licensed Oh My Pi commit
`03c48d073bd4849726cc14750b5aecfa310bdf26`. This crate does not claim full donor
parity: PCRE2, regex repair, automatic multiline, oversized-prefix search,
N-API/TypeScript, runtime policy, and timing/performance claims are excluded.
See `NOTICE` and `LICENSE`.

## Validation

```bash
cargo test -p ocean-search
cargo clippy -p ocean-search --all-targets -- -D warnings
cargo +1.88.0 test -p ocean-search
```
