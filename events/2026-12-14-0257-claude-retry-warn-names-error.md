# A retry warning names what failed

- date: 2026-12-14
- time: 02:57 UTC
- worktree: claude/retry-warn-names-error
- agent: Claude (claude-opus-5-5)
- type: fix
- area: platform/ocean-os (ocean-protocol retry)

`with_retry_observed` logged `retrying after transient error` with only the
delay and attempt. Diagnosing slow `@studio` mesh turns (one took 368s with
three retries and a stall), the log could not say whether a retry followed a
timeout, a refused connection, a 5xx or a cut stream. The warning now carries
the classified `reason`, a fixed failure `kind` and the HTTP status when one
exists. Like the client-facing notice, it never includes the provider's text.

Validation from `platform/ocean-os`:

- `cargo fmt -p ocean-protocol`.
- `cargo test -p ocean-protocol retry`: 15 passed, including the new
  `a_retry_names_what_failed_without_the_providers_text`.
- `cargo clippy -p ocean-protocol --all-targets`: no finding in
  `ocean-protocol` (the findings it prints are existing ones in
  `ocean-providers`).
