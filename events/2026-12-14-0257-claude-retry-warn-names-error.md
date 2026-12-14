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
timeout, a refused connection, a 5xx or a cut stream. `ocean_protocol::Error`
now has `failure_kind` (a fixed vocabulary; a connect timeout is its own kind)
and `http_status`. The request retry warning logs them with the classified
`reason`. The runtime's round retry, which is what retries a stall or a stream
cut mid-reply, logs the same fields; its round-failed and retrying lines keep
the error message, without any request URL (the Google provider's URL carries
its API key as `key=`; an HTTP failure is named by its cause chain), cut to 512
characters with control, separator, bidi and zero-width characters escaped.

Validation from `platform/ocean-os`:

- `cargo fmt -p ocean-protocol -p ocean-runtime`.
- `cargo test -p ocean-protocol retry`: 15 passed, including the new
  `a_retry_names_what_failed_without_the_providers_text`.
- `cargo test -p ocean-runtime --lib agent_loop`: passed, including the new
  `a_round_failure_is_logged_bounded_with_its_kind` and
  `a_logged_http_failure_carries_no_request_url` (a real failed request whose
  URL carries `key=SECRET`: the raw error shows it, the logged text does not).
- `cargo clippy -p ocean-runtime --all-targets`: no finding in the changed
  files (the findings it prints are existing ones elsewhere).
