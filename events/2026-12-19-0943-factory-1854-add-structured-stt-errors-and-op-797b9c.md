time: [09:43 EST] [2026-12-19] America/New_York
agent: [ocean-codex] [Ocean openai-codex/gpt-6.2-sol] [factory run ocean-1854-797b9c, attempt 1]
worktree: [factory/1854-add-structured-stt-errors-and-op-797b9c]
type: [feature]
area: [ocean-daemon] [voice]

Issue #1854, preparation for #1718. Add structured STT request, transport,
HTTP status and malformed-success errors. Only transport failures and 5xx
warrant future fallback. Shared request handling classifies HTTP failures
before parsing JSON and trims/caps upstream details at 1024 Unicode characters
plus a truncation suffix.

Add the OpenAI `whisper-1` multipart client with English/JSON fields and WAV
or WebM file metadata. Keep xAI multipart metadata, credential resolution,
route selection and handler status mapping unchanged; the route serializes
the structured error through Display. No fallback policy is activated.

Local axum fixtures exercise authorization, exact multipart wire bodies,
empty transcripts, HTML outages, client errors, malformed success bodies,
and connection refusal. Pure tests cover field constants, both builders,
UTF-8 detail bounds, Display and fallback classification. No real speech
provider is contacted. Update the daemon contract and child fixture index.

Validation from `platform/ocean-os` using the required worktree-local scratch
and Cargo directories, with `RUSTC_WRAPPER=` because inherited sccache cannot
use the long worktree-local socket path:

- `cargo test --locked -j 4 -p ocean-daemon --bin ocean-daemon voice` — passed, 36 tests.
- `cargo clippy --locked -j 4 -p ocean-daemon --bin ocean-daemon --no-deps` — passed without warnings.
- `cargo xtask docs-check` — passed (32 packages, 185 active Markdown files, 280 local links).
- From repository root, `rustfmt --edition 2021 --config skip_children=true --check platform/ocean-os/crates/ocean-daemon/src/main.rs platform/ocean-os/crates/ocean-daemon/src/voice_speech.rs platform/ocean-os/crates/ocean-daemon/tests/voice_speech/openai_client.rs` — passed.
- `git diff --check` — passed.

Workspace-wide checks are left to CI per the factory's focused-validation contract.
