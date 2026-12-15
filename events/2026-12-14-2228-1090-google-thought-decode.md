time: [22:28] [12-14-26]
agent: [ocean-luna] [openai-codex/gpt-6-luna]
worktree: [factory/1090-ocean-protocol-google-rs-decode-339ea2]
type: [repair] [issue-1090]
area: [ocean-protocol/google]

Decoded Gemini thought parts as non-visible thinking and retained a preceding part's thought signature for the first unsigned function call in its candidate, leaving inline per-call signatures intact. Added stream/replay coverage and documented the contract. Validation: `cargo test --manifest-path platform/ocean-os/Cargo.toml -p ocean-protocol --lib providers::google::tests` (37 passed); `cargo fmt --manifest-path platform/ocean-os/Cargo.toml --check` passed. Clippy was attempted but is blocked by four pre-existing `needless_borrows_for_generic_args` errors in `crates/ocean-providers/src/lib.rs` (outside this change).
