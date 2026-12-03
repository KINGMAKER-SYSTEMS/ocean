# Council picker transport compatibility

- date: 2026-12-03
- time: 11:23 local
- worktree: factory/545-backend-longhouse-council-defaul-b9081d
- agent: ocean-codex
- type: review-fix
- area: ocean-surface council roster (#545 / PR #551)

Confirmed the review finding: Longhouse constructs every worker with
`Model::openai_compat`, while the picker previously admitted all ready providers.
Restricted the picker to ready DeepSeek, Kimi, MiniMax, GLM, and OpenAI GPT-4o /
GPT-4o Mini models. Unknown providers and incompatible provider protocols fail
closed. The empty-roster error now distinguishes council compatibility from
credential readiness. Updated the owning Surface guide.

Regression coverage excludes ready Claude, Gemini, Codex, ChatGPT-plan,
Responses-only OpenAI, Kimi Coding, native CLI, unknown and missing-provider
entries, both alone and mixed with supported models. The existing test retains
the unready DeepSeek case and explicit legacy-id submission checks.

Validation from apps/ocean-surface:
- `cargo test --locked -p ocean-surface-ui --bin ocean-surface-ui council::tests`: PASS (3 tests).
- `rustfmt --check --edition 2021 crates/ocean-surface-ui/src/council.rs`: PASS.
- `cargo clippy --locked -p ocean-surface-ui --bin ocean-surface-ui`: PASS; existing room_markdown.rs needless_bool warning. Initial attempts hit tool timeouts while compiling dependencies; final invocation completed.
- `env -u NO_COLOR trunk build --locked`: PASS (real WASM bundle).

No dependency, lockfile, workflow, or provider-execution changes. No paid inference.
