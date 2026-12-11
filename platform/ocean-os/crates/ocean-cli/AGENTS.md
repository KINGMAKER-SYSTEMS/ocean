# ocean-cli

## Purpose

Command-line clients for the Ocean daemon and directly authenticated Room access.

## Ownership

- `src/main.rs` owns command selection and local daemon workflows.
- `src/room_direct.rs` owns the explicit ordering-node mTLS client; it does not host a daemon, proxy a Room listener, or provide Surface authentication.

## Local Contracts

- Direct Room requests use a literal Tailscale IP and port or an explicitly supplied Unix socket, the operator-supplied CA and exact ordering certificate DER SHA-256 pin, and this node's own client certificate and owner-only private key. Unix clients also check the socket peer UID. Verify the CA, server name, and pin before sending any HTTP bytes; disable TLS resumption and never follow redirects or use a proxy. Ocean does not yet expose a production Unix Room listener.
- Room open, transcript, SSE, receipt, message, explicit message cancellation and work calls go directly to ordering. Message/work bodies and the exact original cancellation body come from stdin and require explicit caller identity and event IDs. Do not automatically replay uncertain submissions. Remote server policy and job execution are separate from client transport.
- This client does not solve ordering-host local access or Surface's scoped loopback 503. A loopback proxy is not a substitute for connection-bound peer identity.

## Work Guidance

- Keep CLI identity and output bounded; never print key material or enrollment secrets.

## Verification

- From `platform/ocean-os`, run `cargo test -p ocean-cli`; the direct TLS fixture verifies that a bad pin sends no HTTP bytes.

## Child devlog Index

- None.
