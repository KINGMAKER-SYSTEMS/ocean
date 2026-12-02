# ocean-factory

## Purpose

Typed in-process factory placement, durable dispatch coordination and GitHub CI gate.

## Ownership

The daemon must supply authenticated peer transport, repository allowlists, room intake and execution before factory dispatch can run; those bindings are not implemented. `ocean-store` owns durable job and attempt rows.

## Local Contracts

- Atomically claim before dispatch; a lost response is uncertain and must never be automatically replayed. Only a definitive unavailable result releases the claim without a spent run.
- The unhosted serial dispatch loop skips queued jobs without eligible capacity, and cancellation leaves an in-flight claim running. It requires authenticated transport and a confined worker before daemon hosting.
- Advertisements are capacity data, not peer identity. Daemon transports must authenticate and enforce room and repository policy before use.
- Checkout admits an operator-allowlisted public GitHub HTTPS URL into an exclusive job directory under an owner-only root. Git runs from a pinned directory descriptor with a cleared environment, no user or system Git configuration, no credential helper, no hooks, no redirects, no prompts and a disabled push URL. It cannot clone private repositories. External harnesses remain disabled; worker confinement is not implemented, and future tools must use the returned descriptor rather than reopen a pathname.
- The canary gate requires every configured context to succeed on the observed PR head, rejects app-bound contexts it cannot verify, and advances only the configured base by fast-forward Git push with an explicit lease on the observed base. Server protections still apply; a rejected or uncertain push is never reported as merged. A changed PR head does not cancel a push of the already observed commit. Current rule enforcement at push time depends on GitHub protections and credentials that cannot bypass them. The gate is not wired for automatic production use.

- Claude and Codex adapters define fixed argv and parse terminal results through a descriptor-based `ConfinedRunner`; no production runner implements that isolation contract, so they remain unavailable. Uncertain launched outcomes retain their claim.
- `macos_sandbox.rs` contains an offline Seatbelt test profile, not a production runner. Descriptor-bound checkout launch, inherited-descriptor closure, harness provisioning, provider credential custody, and required network/IPC still need production enforcement.
- `cursor-sidecar/` pins `@cursor/sdk` and provides a local sandbox-enabled TypeScript adapter with settings disabled and uncertain-after-send semantics; it is not wired to daemon execution while checkout identity and host credential-read confinement remain unproven.

## Work Guidance

- No shell or arbitrary caller-supplied command crosses the peer boundary.

## Verification

- `cargo build -p ocean-factory && cargo test -p ocean-factory`
- `npm ci --prefix crates/ocean-factory/cursor-sidecar && npm test --prefix crates/ocean-factory/cursor-sidecar`

## Child devlog Index
