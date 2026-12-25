# ocean-oauth — Provider Login Flows Child Doc

## Purpose

This crate owns browser OAuth 2.0 + PKCE login for provider subscriptions: bind a localhost callback server, hand the caller an authorize URL to open, catch the redirect, exchange the code for tokens, and write the credential block into Ocean's auth file. Sign-out clears local credentials and revokes ChatGPT renewable sessions while preserving registration identity.

## Ownership

- **Scope:** `crates/ocean-oauth/`
- **Parent contracts:** `../AGENTS.md` and `../../AGENTS.md`
- **Primary responsibilities:** authorize-URL construction, PKCE/state generation, localhost callback capture, authorization-code token exchange, atomic auth-file block writes.

## Local Contracts

- Flow constants (endpoints, client ids, scopes, callback ports) mirror OMP's working implementation (`@oh-my-pi/pi-ai` `registry/oauth/{anthropic,openai-codex}.ts`). Do not change them without re-verifying against a working client.
- Claude binds port 54545 with ephemeral fallback; Codex is pinned to `http://localhost:1455/auth/callback` — no fallback, since OpenAI validates the registered redirect URI.
- ChatGPT-plan login is a separate Sign in with ChatGPT public-client flow for the public Responses API. First registration uses `dynamic_agent_client`; retain the callback-issued client id, stable `ext_agent_host_id`, validated OIDC subject/id token, and granted scopes in `openai-chatgpt`. Use loopback `127.0.0.1`, PKCE/state/nonce, request `chatgpt.tokens.use.direct`, and fail closed if that scope is absent. Returning sign-in reuses the issued client id and must match the saved verified subject. See [Sign in with ChatGPT](https://developers.openai.com/siwc/token-sharing-open-source/sign-in).
- Written blocks (`claude-code`, `openai-codex`, `openai-chatgpt`) must stay consumable by `ocean-providers` credential resolution AND `ocean-agent::oauth_refresh` (`type:"oauth"`, `access`, `refresh`, `expires` in epoch ms; `accountId` for Codex; issued registration/account metadata for ChatGPT plan).
- `begin` and `logout` take the label of a backup login, stored as
  `<block>#<label>`; every provider has them. `src/account.rs` refuses a backup of an
  account that is signed in already, because it would share the limits: the same
  account id, or `subject` for the ChatGPT plan. Two people in one ChatGPT workspace
  (`chatgpt_user_id` in the token) and two organizations of one Claude account
  (`organizationId`) have limits of their own and are allowed. For Codex the login
  file of the Codex CLI counts too, while it is in use. The main login may be any
  account. A ChatGPT backup registers on its own with the host identity of the main
  block, and its logout removes the whole block.
- Persist the ChatGPT host identity under auth-file custody before exposing the first authorization URL, including cancelled/failed attempts. Logout retains only host/client/issuer/subject/email registration metadata. It first detaches local credential usability to fence in-flight refresh publication, then retains the detached refresh token only in the bounded in-memory revocation task. Discover the trusted OpenAI revocation endpoint, send the issued client id and refresh token without redirects, retry transport/5xx failures at most three times with backoff and three-second request timeouts, and report confirmed versus unconfirmed remote revocation. Never retain access, refresh, or ID tokens in the signed-out registration.
- This crate performs fresh logins and sign-out. Token refresh lives in `ocean-agent::oauth_refresh` / `ocean-protocol::oauth` — never duplicate it here.
- `CallbackServer`, `BindSpec`, `PastedCallback` and `pkce` are public for the
  sign-in to tool servers in `ocean-mcp::login`, which keeps its own logins. A
  pasted callback passes the same check of `state` as one from the browser.
- Token endpoints honor the same env overrides as the refresh pass: `OCEAN_OAUTH_ANTHROPIC_TOKEN_URL`, `OCEAN_OAUTH_OPENAI_TOKEN_URL`, `OCEAN_OAUTH_CHATGPT_TOKEN_URL`.
- Auth-file writers fresh-read/merge under `ocean-providers::lock_auth_file` and
  use its guard-bound unique create-new publisher, Unix0600 or protected
  current-user-only Windows ACLs at creation. Lock
  failure/timeout refuses the write; unrelated provider blocks survive. Login
  completion runs blocking custody off the async worker, after token exchange.
- Pre-rename failures preserve the old file. Post-rename directory-sync failure
  reports published bytes with durability unconfirmed and never rolls back a
  stale snapshot. Shared custody does not enroll external CLI writers.
- Token-exchange HTTP failures report only the fixed provider classification and
  numeric status, never consume/return arbitrary response bodies in diagnostics.
  Successful exchange parsing and public login APIs retain their existing shape.
- Plain API-key writes also serve isolated feature credentials such as `xai`
  and `openai-realtime`; they retain the same atomic 0600 merge contract and
  must never overwrite unrelated agent OAuth or API-key blocks.
- Tests never touch the real `~/.config/ocean-rs/auth.json` and never hit real provider endpoints.
- A callback with valid state claims the one-shot resolver before receiving a
  success page. A concurrent or later valid callback receives HTTP 409 instead
  of a second success page; the winning browser response still completes before
  token exchange starts.

- Callback connections have a five-second whole-handler deadline. The accept
  task owns and reaps a `JoinSet`; aborting it on server drop also aborts all
  accepted handlers and releases their sockets.

## Work Guidance

- `PublicationFence` retains revocation plus publication custody for one attempt.
  `finish_with_publication` moves the custody guard into the blocking writer;
  aborting its async waiter cannot detach publication from settlement. Callers
  revoke, stop the session task, and settle the retained fence before reporting
  cancellation or removing credentials. Settled successful publication remains
  a succeeded login even when its async waiter was aborted. A cancelled wait may be
  retried on the same fence; revoked queued writers never publish.

- Consumers: `ocean-tui` `/login` (`Action::Login` → `begin`/`finish`) and
  the daemon's operator-only `/v1/auth/providers*` routes
  (`ocean-daemon/src/provider_auth.rs`), which also use `oauth_block_status`
  (token-free block presence/refreshability/expiry) and async `logout` (atomic credential
  detachment plus a token-free remote-revocation outcome; a missing auth file stays missing).
- `begin()` runs ChatGPT registration custody on a blocking worker before the port bind; token exchange remains in `finish()`. Logout callers serialize provider operations through its cancellation-resistant task completion.

## Verification

- `cargo test -p ocean-oauth server::tests --locked` — deterministic write/flush
  barriers assert the winning result stays pending until the browser response
  completes; retain the concurrent-winner HTTP 200/409 test.
- `cargo test -p ocean-oauth`
- `cargo test -p ocean-oauth store --locked -- --test-threads=1`
- `cargo test -p ocean-oauth token_exchange_failures --locked`
- `cargo check --workspace` before merge.

## Child devlog Index

- No child boundaries defined within `ocean-oauth/` at this time.

## Devlog

- 2026-12-01 — ocean-codex (Ocean openai-codex/gpt-6.1-sol), issue #242:
  added an internal async-writer seam and a manually polled response barrier.
  The ordering test checks pending result publication at both write and flush,
  then verifies the complete HTTP response and winning result. Moving the send
  ahead of the response write fails the new assertion; concurrent-winner
  coverage is unchanged. Validation: `cargo test -p ocean-oauth server::tests --locked`.

- 2026-12-01 — ocean-codex (Ocean openai-codex/gpt-6.1-sol), issue #245:
  bounded callback handlers to five seconds and tracked/reaped them in the
  accept task's `JoinSet` so server drop cancels in-flight connections. Raw TCP
  regression tests verify idle EOF, continued callback usability, and drop-time
  socket cleanup before the deadline. Validation: `cargo test -p ocean-oauth`
  (57 unit tests and 2 integration tests passed).

- 2026-12-19 — glm-rt (claude sonnet), issue #1676: test-only change pinning the
  three auth-JSON block keys in a new `status_tests` unit
  `auth_json_keys_are_pinned_distinct_and_round_trip` (`src/lib.rs`), so
  renaming `claude-code`, `openai-codex`, or `openai-chatgpt` cannot silently
  orphan saved logins; the test also asserts the keys stay pairwise distinct and
  every provider still round-trips `label()`/`from_label()`. Validation:
  `cargo test -p ocean-oauth --lib auth_json_key` (from `platform/ocean-os`).

- 2026-12-19 — codex-rt (codex), issue #1838. Six direct store tests cover
  missing and present provider blocks, selective removal, ChatGPT host ID reuse,
  and logout retaining only the five registration fields. All 12 tests passed
  with `cargo test -p ocean-oauth store::`.

- 2026-12-19 — codex (codex), issue #1934: added direct logout outcome tests
  covering exact user-facing messages for every remote-revocation state with
  both local-removal outcomes, plus snake_case serialization of all
  `RemoteRevocation` variants. Validation: `cargo test -p ocean-oauth logout::`.
