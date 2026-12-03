# ocean-factory

## Purpose

Typed in-process factory placement, durable dispatch coordination and GitHub CI gate.

## Ownership

The daemon must supply authenticated peer transport, repository allowlists, room intake and execution before factory dispatch can run; those bindings are not implemented. `ocean-store` owns durable job and attempt rows.

## Local Contracts

- Atomically claim before dispatch; a lost response is uncertain and must never be automatically replayed. Only a definitive unavailable result releases the claim without a spent run.
- The unhosted serial dispatch loop skips queued jobs without eligible capacity, cools down definitive unavailable results for five seconds per process so other jobs can run, and leaves an in-flight claim running on cancellation. Oversized worker results hold the claim as uncertain while unrelated jobs continue; store errors stop the loop. It requires authenticated transport and a confined worker before daemon hosting.
- Advertisements are capacity data, not peer identity. Daemon transports must authenticate and enforce room and repository policy before use.
- Checkout admits an operator-allowlisted public GitHub HTTPS URL into an exclusive job directory under an owner-only root. Git runs from a pinned directory descriptor with a cleared environment, no user or system Git configuration, no credential helper, no hooks, no redirects, no prompts and a disabled push URL. Clone output is discarded instead of captured without a bound. It cannot clone private repositories. A retained parent descriptor rejects a replaced or renamed reservation at clone completion and supports later point-in-time identity checks; those checks cannot prevent a subsequent rename. External harnesses remain disabled; worker confinement is not implemented, and future tools must use the returned descriptor rather than reopen a pathname.
- The unhosted canary gate requires the job's expected PR head, green required checks on both PR reads and an expected-old-base fast-forward Git lease. It pins the push credential separately from a policy inspector, verifies distinct user identities and the push user's built-in write role, and requires admin-enforced classic protection with checks. Unknown policies, active rulesets and unverifiable app-bound checks fail closed. `GhCommand` refuses every push until a real verifier proves check source and the push credential cannot forge it; a fake verifier is only a test fixture. The operator must provision a read-only inspector and a push credential unable to bypass server protections. PR head and check state can still race the push; strict-success-at-push needs server enforcement, not a local fixture. A rejected or uncertain push is never reported as merged. The gate is not wired to dispatch.
- The unhosted no-PR ref gate reads app-bound check suites and runs through the independent inspector for the exact candidate head, rereads refs, policy and checks, and reserves a file-backed factory job receipt before the expected-base CAS push. Readback of the resulting base confirms the receipt; all uncertain outcomes remain held and are never automatically replayed. The receipt binds job, repo, both refs and OIDs, app IDs and credential identities. `GhCommand` still refuses every push because push/check authority is unverified; the gate is not wired to dispatch. GitHub protection must enforce checks at push time to close the remote check-state race.

- `provider_broker.rs` is an unhosted per-job egress prerequisite whose public start fails closed until every loopback alias is reserved for the listener lifetime: it binds IPv4 loopback and reserves the same IPv6 loopback port, authorizes a fresh dummy worker capability, accepts only fixed POST paths, caps request/response sizes and one in-flight request, rejects byte-identical request repeats using at most 128 process-local fingerprints, retains the real selected key, strips untrusted headers, and uses direct TLS without proxies, redirects or retries. Drop cancels active streams. The fingerprints do not detect semantic re-encoding or survive a restart. It is not a launcher or proof of no replay, CLI endpoint override or confinement; launcher integration must establish those and account for all loopback aliases.
- Claude and Codex adapters define fixed argv and parse terminal results through a descriptor-based `ConfinedRunner`; no production runner implements that isolation contract, so they remain unavailable. Uncertain launched outcomes retain their claim.
- `macos_sandbox.rs` contains an offline Seatbelt test profile, not a production runner. Descriptor-bound checkout launch, inherited-descriptor closure, harness provisioning, provider credential custody, and required network/IPC still need production enforcement. A same-UID process outside that sandbox can replace the authorized pathname after spawn and expose hard-linked host files through the replacement, even when descriptor and path matched immediately after spawn; owner-only mode and `fchdir` alone do not make the sandbox subtree an inode lease.
- `cursor-sidecar/` pins `@cursor/sdk` and provides a local sandbox-enabled TypeScript adapter with settings and SDK-internal agent retries disabled and uncertain-after-send semantics; it is not wired to daemon execution while checkout identity and host credential-read confinement remain unproven.

## Work Guidance

- No shell or arbitrary caller-supplied command crosses the peer boundary.

## Verification

- `cargo build -p ocean-factory && cargo test -p ocean-factory`
- `npm ci --prefix crates/ocean-factory/cursor-sidecar && npm test --prefix crates/ocean-factory/cursor-sidecar`

## Child devlog Index
