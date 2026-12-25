# ocean-minimizer — Standalone Output Minimization

## Purpose

Own the dependency-free M1 library that conservatively minimizes selected
human command output from already-tokenized invocations.

## Ownership

- **Scope:** `crates/ocean-minimizer/`
- **Parent contracts:** `../../AGENTS.md` and `../AGENTS.md`
- **Does not own:** shell parsing/execution, daemon/runtime/agent/TUI wiring,
  harness policy, capture, configuration, artifacts, or persistence

## Local Contracts

- Preserve unknown, machine-readable, NUL-delimited, oversized, and ambiguous
  captures byte-for-byte.
- For npx first-install output, discard the recognized install header and
  confirmation prompt plus npm chatter before confirmation. Preserve everything
  after the prompt because npm diagnostics and invoked-package output share the
  same stream.
- Keep the public API already-tokenized and deterministic. `general` is the one
  function without an invocation, for the output of any program: it drops terminal
  sequences, keeps the last state of a line that was written over, and puts one
  marker for neighbouring lines that differ only in digits. It never leaves out a
  line about an error, warning, failure or panic, nor a line without letters, and
  has no line cap. The caller must not use it for what a command only reads.
- `original_text` exists only for changed output; accounting is exact.
- Keep the crate dependency-free and compatible with Rust 1.88.
- Fixed filters and the final line cap are compile-time behavior; do not add
  regex, TOML, user configuration, artifact references, or output footers.
- Preserve pinned OMP/RTK attribution and fixture provenance.

## Work Guidance

Prefer passthrough when a shape cannot be proven safe. Any future runtime
integration is a separate reviewed checkpoint and must not be smuggled into
filter work.

## Verification

- `cargo test -p ocean-minimizer filters::tests` checks Cargo progress,
  test results, warning rollups and counts, Git status parsing and condensation,
  Git machine-output flags, trailers, log condensation, npm noise predicates,
  pytest line classifiers (including failure/error banners, named sections, noise,
  and long-run summaries), and argument matching for flags and command paths.
- `cargo test -p ocean-minimizer general` checks the rules for any program.
- `cargo test -p ocean-minimizer --test goldens` checks pytest success,
  assertion failure, and collection errors (exit 2) with import tracebacks.
- `cargo test -p ocean-minimizer`
- `cargo clippy -p ocean-minimizer --all-targets -- -D warnings`
- `cargo +1.88.0 test -p ocean-minimizer` when the pinned toolchain exists

## Child devlog Index

No child boundaries defined.
