# ocean-factory

## Purpose

Typed in-process factory placement, durable dispatch coordination and GitHub CI gate.

## Ownership

The daemon must supply authenticated peer transport, repository allowlists, room intake and execution before factory dispatch can run; those bindings are not implemented. `ocean-store` owns durable job and attempt rows.

## Local Contracts

- Atomically claim before dispatch; a lost response is uncertain and must never be automatically replayed. Only a definitive unavailable result releases the claim without a spent run.
- Advertisements are capacity data, not peer identity. Daemon transports must authenticate and enforce room and repository policy before use.
- Checkout admits an operator-allowlisted public GitHub HTTPS URL into an exclusive job directory under an owner-only root. Git runs from a pinned directory descriptor with a cleared environment, no user or system Git configuration, no credential helper, no hooks, no redirects, no prompts and a disabled push URL. It cannot clone private repositories. External harnesses remain disabled; worker confinement is not implemented, and future tools must use the returned descriptor rather than reopen a pathname.
- The canary gate reads required checks and the observed head, but merge remains disabled because base and head cannot both be guarded atomically. Never bypass protections.

## Work Guidance

- No shell or arbitrary caller-supplied command crosses the peer boundary.

## Verification

- `cargo build -p ocean-factory && cargo test -p ocean-factory`

## Child devlog Index
