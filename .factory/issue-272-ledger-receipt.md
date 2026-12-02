# Pending canonical ledger receipt

Canonical append deferred: this factory run permits writes only inside this
working copy and prohibits a worktree-local events.md.

- 2026-12-01 23:11 | agent: ocean-codex (Ocean openai-codex/gpt-6.1-sol) | type: fix | area: ocean-lsp | worktree: factory/272-lsp-file-uri-handling-only-encod-ad55c0 | issue: #272 | Replace space-only URI handling with url::Url filesystem conversion. Cover Unicode, reserved characters, exact-once decoding, lowercase escapes, native Unix bytes, diagnostics lookup, location rendering and rename edits; update owning devlog. Validation: cd platform/ocean-os && cargo test -p ocean-lsp — 18 unit and 2 integration tests passed; 1 real rust-analyzer smoke test ignored by default. cargo fmt -p ocean-lsp -- --check and git diff --check passed.
