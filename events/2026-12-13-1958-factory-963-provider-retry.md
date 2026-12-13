time: 2026-12-13 19:58 UTC
agent: codex (codex)
worktree: factory/963-per-provider-retry-policy-let-oc-9d0d3b
type: feature
area: Ocean provider retry configuration

Add partial `[provider_retry]` overrides resolved field-by-field from exact
provider/model route to provider, then the process-wide environment policy.
Carry the resolved request-specific policy through every HTTP provider while
preserving the existing quota-exhaustion classification and retry behavior.

Validation: focused ocean-agent provider_retry tests passed (2 tests), and
focused ocean-protocol retry tests passed (12 tests). Formatting and diff checks
passed. Clippy was attempted for both affected crates but is blocked by four
pre-existing `needless_borrow` diagnostics in ocean-providers.
