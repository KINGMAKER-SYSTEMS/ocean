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
the error message, cut to 512 characters with everything outside printable
ASCII and every backslash escaped.

An HTTP error's text includes its request URL, and the Google provider sends
its API key as `key=` in the query, so a failed Gemini request put the key in
every error copy (logs, the returned turn error). `Error::Http` now holds an
`HttpError` with a private field, built only by `From<reqwest::Error>`, which
drops the query, fragment and user info; the compiler rejects any other
construction (the four streaming providers, the hub provider and OAuth now go
through it). It derefs to the `reqwest::Error` and keeps its cause chain.

Validation from `platform/ocean-os`:

- `cargo fmt -p ocean-protocol -p ocean-runtime`.
- `cargo test -p ocean-protocol retry`: 15 passed, including the new
  `a_retry_names_what_failed_without_the_providers_text`.
- `cargo test -p ocean-protocol --lib`: 256 passed, including the new
  `an_http_error_carries_no_credential_from_its_url` (a real failed request
  whose URL carries `key=SECRET` and a password: reqwest's own text shows
  them, `Error::from` does not, the endpoint path stays, and the cause chain
  stays reachable).
- `cargo check -p ocean-agent --tests`: clean.
- `cargo test -p ocean-runtime --lib agent_loop`: 36 passed, including the new
  `a_round_failure_is_logged_bounded_with_its_kind`.
- `cargo clippy -p ocean-runtime --all-targets`: no finding in the changed
  files (the findings it prints are existing ones elsewhere).
