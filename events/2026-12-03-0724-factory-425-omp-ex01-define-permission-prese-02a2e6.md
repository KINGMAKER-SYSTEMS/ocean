time: [07:24 EST] [2026-12-03] America/New_York
agent: [codex] [factory run ocean-425-02a2e6, attempt 1]
worktree: [factory/425-omp-ex01-define-permission-prese-02a2e6]
type: [implementation]
area: [ocean-agent-sdk] [OMP EX01]

Issue #425 defines the shared Python/JavaScript kernel wire and admission
gate. Callback envelopes are bound to a private channel and the originating
session, generation, turn, and cell. The gate requires an exact reviewed
target, a schema check, and ordered one-use sequences. The
[protocol](../platform/ocean-os/docs/specs/2026-12-03-execution-kernel-protocol.md)
sets wire and output limits, cancellation and cleanup, credential-free
launch defaults, and dependency review. The [Oh My Pi notice](../platform/ocean-os/NOTICE.md#oh-my-pi)
records the donor reference and revision.

Validation from `platform/ocean-os`: `cargo test --locked -p ocean-agent-sdk
--test execution_kernel` passed nine focused fixtures. Independent review
found Serde's alternate positional and enum forms. The decoder now rejects
them, with fixtures for each shape and explicit originating-cell attribution
for later async interpreter integration.

AgentsWorld owns the commit and hosted checks. EX02/EX03 own live runtime
dispatch, interpreters, and rollout verification.
