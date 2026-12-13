# Persist credential-scoped provider refusal observations

- date: 2026-12-13
- time: 02:40 UTC
- worktree: factory/884-persist-credential-scoped-provid-e566ef
- agent: ocean-glm (Ocean glm/glm-5.4)
- type: feature
- area: platform/ocean-os (ocean-providers)

Storage-only foundation for provider refusal observations (issue #884, part
of #861): `ocean-providers/src/refusals.rs` exposes `account_key(provider,
credential)`, `RefusalStore::record(account, model, refusal, now)` and
`availability(account, model, now)`.

`UnreadyReason` serializes `no_credential`, `unauthenticated`, `no_balance`,
`no_subscription`, `quota_exhausted` and `cli_unavailable`. The store file
(`provider-refusals.json` in the Ocean config directory) persists only a
SHA-256 credential fingerprint, a provider-wide or model-specific scope, the
reason and a Unix-seconds expiry — never the credential or a provider error
body. Expiry is the earlier of the supplied reset or `MAX_REFUSAL_TTL`
(six hours); success clears the provider-wide refusal and that model's entry
only. Writes reuse the auth-file custody lock and atomic publication, so
concurrent recorders merge; publication prunes expired entries and emptied
accounts, and an unreadable store aborts the update instead of replacing it.
No catalog, protocol, fallback or `OCEAN_LOCAL_FALLBACK` behavior changed;
the crate gains only `sha2` and its lockfile line.

Test: `cargo test -p ocean-providers --lib refusals::` — 12 focused tests:
reopen persistence, credential/provider isolation, model and provider-wide
scope, success clearing, exact expiry boundary, reset-versus-cap, concurrent
updates preserved, absence of the secret in the file, abort on an unreadable
store, and expired-entry pruning on publish.
