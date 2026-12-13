time: [20:10 EST] [2026-12-12] America/New_York
agent: [ocean-codex] [Ocean openai-codex/gpt-6.2-sol] [attempt 3]
worktree: [factory/861-model-list-ready-must-mean-the-p-6067ca]
type: [fix]
area: [ocean-providers] [ocean-protocol] [ocean-agent] [ocean-daemon]

Issue #861: persist real-turn account refusals per provider/credential digest,
with model-specific scoping, reset/six-hour expiry and successful-response clearing.
Catalogs and fallback respect the store; no inference probes compute readiness.
Canonical auth-route opt-in keeps wire aliases and standalone fixtures isolated.

Validation: loopback `cargo test --locked -p ocean-protocol --test account_readiness`
and `cargo test --locked -p ocean-providers --lib refusals::tests` passed.
These cover 402, successful recovery, model-specific 403, credential/provider
isolation, reopened persistence, expiry and fallback. Final checks use Rust 1.97.0.
