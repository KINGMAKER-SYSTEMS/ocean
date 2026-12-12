# Ocean minimizer Cargo golden coverage (#852)

- worktree: factory/852-ocean-minimizer-cover-failing-ca-76155e
- date: 2026-12-12
- time: 22:32 UTC
- agent: codex-rt (codex)
- type: test
- area: Ocean OS minimizer
- validation: `cargo fmt -p ocean-minimizer -- --check`, `cargo test -p ocean-minimizer --test goldens`, and `cargo clippy -p ocean-minimizer --all-targets -- -D warnings`

Captured merged stdout and stderr with color and interactive progress disabled
from an original disposable `cargo-fixture` crate, using Cargo 1.97.0 and Clippy
0.1.100. The captures cover a panic alongside a passing unit test, filtered unit
and integration suites plus a doctest, a build-script warning, and a denied
Clippy lint alongside a compiler warning. Replaced the scratch root with
`/tmp/cargo-fixture` and removed the final blank separator from the multi-suite
capture. Generated the expected files with the current minimizer and checked the
diffs for preserved diagnostics and correct totals. Existing ambiguous-output
cases still check byte-for-byte passthrough.
