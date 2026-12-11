# ocean-room-client

## Purpose

Typed direct Room client transport shared by native clients.

## Ownership

- `src/lib.rs` owns bounded direct mTLS requests and response streams. The daemon owns authorization, ordering and dispatch.

## Local Contracts

- Use a literal Tailscale address or explicitly selected Unix socket. Verify the CA, server name, exact server certificate pin and, on Unix, socket peer UID before sending HTTP bytes. When a client certificate pin is configured, verify the exact parsed leaf certificate before the handshake so same-path replacement cannot change the principal. Never use a proxy, redirect, connection pool or automatic retry.
- Keep private keys in owner-only, no-follow, single-link files; never return or log key material. Exact event IDs and bodies remain caller-owned for uncertain submission recovery.
- A dropped response closes its connection. JSON bodies and SSE frames are bounded. This transport does not grant Room authority and does not make unregistered daemon routes available.

## Verification

- Run `cargo test -p ocean-room-client` and `cargo test -p ocean-cli` from `platform/ocean-os`.

## Child devlog Index

- None.
