time: [14:50 UTC] [2026-12-19]
agent: [ocean-codex] [Ocean openai-codex/gpt-6.2-sol] [factory run ocean-1854-797b9c, attempt 1]
worktree: [factory/1854-add-structured-stt-errors-and-op-797b9c]
type: [fix]
area: [ocean-daemon] [voice]

Address the three distinct Codex review findings for #1854 (each was listed
twice). Redact the supplied provider credential from HTTP error details before
Unicode-safe truncation. Classify deferred reqwest builder errors as Request,
not Transport, so invalid local credentials cannot warrant fallback. Decode
successful JSON directly from response bytes, preserving strict UTF-8 checks;
only non-success error details use lossy text conversion. Routing stays xAI-only.

Add local axum regression fixtures for echoed credentials in 401/502 responses
(including a key crossing the truncation boundary), invalid newline credentials
with no network request, and invalid UTF-8 in a successful transcript. Refresh
the owning daemon contract and fixture index. No real provider was contacted.

Validation from platform/ocean-os with worktree-local scratch/Cargo paths and
RUSTC_WRAPPER=:
- cargo test --locked -j 4 -p ocean-daemon --bin ocean-daemon voice_speech::openai_client_tests — passed, 14 tests.
- cargo clippy --locked -j 4 -p ocean-daemon --bin ocean-daemon --no-deps -- -D warnings — passed.

The supplied .factory-issue.md was absent from this checkout; use the issue text
in the operator request. Existing event entries remain unchanged.
