time: [18:44 UTC] [2026-12-30]
agent: [ocean-grok (Ocean grok/grok-4.7-build-fast) on rt-server-1, factory run ocean-2787-74aa57 attempt 1]
worktree: [factory/2787-observatory-admission-answer-ide-74aa57 @ 66fa8b11b]
type: [bug fix]
area: [ocean-observatory] [admission]

# Answer idempotent admission retries before parent phase and revoke the old binding (#2787)

`validate_admission` resolves a recorded idempotency key before it reads the parent snapshot. A matching parent, root, and producer returns the original execution and edge after the parent has finished. A conflicting replay is still `IdempotencyConflict`.

`BindingRegistry::issue` revokes the previous unconsumed token for that execution. `consume_binding` then refuses the token from the first admission.

Validation: `cargo fmt -p ocean-observatory -- --check`, `cargo test --locked -p ocean-observatory --lib -- admission:: binding::` (33 passed), and `cargo clippy --locked -p ocean-observatory --all-targets -- -D warnings`.
