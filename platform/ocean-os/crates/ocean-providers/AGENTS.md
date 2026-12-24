# ocean-providers — Model and Credential Routing

## Purpose

Own Ocean's provider/model catalog, credential resolution, readiness and shared
auth-file write custody. Provider wire encoding remains in `ocean-protocol`.

## Ownership

- Scope: `crates/ocean-providers/`; parent: `../AGENTS.md`.
- `src/lib.rs` owns routing/catalog and exports the shared custody interface.
- `src/auth_file.rs` owns cooperating Ocean writers' lease and publication.
- `src/refusals.rs` owns credential-scoped storage in `provider-refusals.json`.
  It fingerprints credentials with SHA-256 and uses auth-file custody for
  atomic writes. Refusals expire at the supplied reset or after six hours,
  whichever comes first; each publication prunes expired scopes and accounts.
  Refusal-store tests cover concurrent writes, credential redaction, missing and
  unreadable files, expiry pruning across reopening, and injected config-directory
  selection without process environment mutation. Verify with
  `cargo test -p ocean-providers refusals`.
- `RefusalProjection` overlays remembered availability on configuration-ready
  catalog rows and hosted fallbacks using the selected credential and wire id.
- `src/native_claude.rs` owns native Claude login discovery and opaque file-renewal snapshots.
- `src/native_cli.rs` owns Grok/Cursor/Antigravity executable discovery and safe readiness
  probes; native turn execution remains in `ocean-protocol`.

## Local Contracts

- `ModelRoute::tier()` classifies the provider and exact wire `model_id`.
  Current primary routes are `featured`, OpenAI review and reserve routes are
  `internal`, and older GPT, GLM and Kimi families (including K2 coding-plan
  aliases) are `legacy`. Unmatched pairs, including local namesakes, are
  `standard`. Tier never changes ids, readiness, routing or fallback.
  Verify with `cargo test -p ocean-providers`.

- A login hub is configured with `OCEAN_LOGIN_HUB_URL` and
  `OCEAN_LOGIN_HUB_KEY`. A blank or absent key uses the daemon config
  directory's owner-only `operator.key`. Local logins take precedence.
  Eligible routes use a two-second unauthenticated `GET /health` probe with
  a 15-second per-URL cache. An unavailable hub is excluded from fallback,
  and its selected turn can use another locally credentialed catalog route
  subject to the agent's fallback policy. Verify with
  `cargo test -p ocean-providers hub`. Only the model call is relayed; job
  execution stays local. Codex (`openai-codex`), Grok, Cursor and Antigravity
  native CLIs never use the hub and need their own local login. Operator
  setup is in `../../docs/OPERATIONS.md#login-hub`.

- `resolve_browser_pool_token` returns the bearer token for the browser pool:
  env `OCEAN_BROWSER_POOL_TOKEN`, then the auth-file `browser-pool` block
  (`api_key` or `key`). It is resolved on every call, is not a model
  credential and never takes part in routing.

- `provider_accounts` lists one provider's usable logins in failover order:
  the normal resolver's credential labeled `main`, then auth-file blocks named
  `<account_block>#<label>` (numeric labels first), then for Codex the
  `OCEAN_CODEX_BACKUP_AUTH_FILES` CLI files. Expired or duplicate tokens are
  left out. It never decides when to switch; `ocean-agent::account_pool` does.
  Label ordering (`account_label_order`: numeric labels by value, numbers
  before names, otherwise lexical) has direct unit tests in
  `backup_account_tests`.
  Verify with `cargo test --locked -p ocean-providers --lib backup_account`.

- `resolve_credential_origin` projects only the fixed `CredentialOrigin` enum
  from the same private resolver used by runtime credentials. Keep tokens,
  credential blocks, file paths, and environment names out of this projection.
  Its synchronous file/native work belongs on a blocking worker at async callers.

- `default_state_dir` is the one rule for Ocean's state folder
  (`$XDG_STATE_HOME/ocean`, else `~/.local/state/ocean`, else the config
  directory); it does no filesystem access either.
- `default_config_dir` is shared by Agent state and default Ocean credentials:
  explicit `OCEAN_CONFIG_DIR`, then `XDG_CONFIG_HOME/ocean-rs`, then selected
  home `.config/ocean-rs`. Windows selects absolute `HOME` or `USERPROFILE`;
  Unix HOME behavior is unchanged. Codex and native Claude defaults use the
  same home selection; explicit auth/CLI config overrides retain precedence.
  Directory selection performs no I/O; only Agent retains its historical cwd
  fallback. Native Claude uses its captured environment and never borrows a
  different account after an explicit home/config selection.
  `config_dir_from(ocean, xdg, home, profile)` is the same selection over
  explicit values: `default_config_dir` is that resolver applied to the live
  environment, and clients that mirror the daemon's store (`ocean-tui`
  session discovery) inject values through it in tests instead of mutating
  process environment variables. Keep both names pointing at one body; a
  precedence change here moves every consumer. Its tests inject a native
  absolute HOME (`std::env::temp_dir()`): Windows refuses a rooted-but-not-
  absolute path there and falls to `USERPROFILE` or no directory, which would
  fail the shared precedence test on that platform.
- Grok, Cursor and Antigravity are subscription-native CLI routes with CLI-owned auth and no
  Ocean credential. Discover `grok`, `cursor-agent` and `agy` on PATH, then selected-home
  `.local/bin`. Readiness may run only bounded, output-capped `grok models`,
  `cursor-agent status` or `agy login --status`; never read their credential files
  or send a prompt. Antigravity requires a successful exit and a case-insensitive
  `Signed in as` marker. Discard the account output and cache only the status.
  A probe's result stands for 60 s per provider, executable and HOME
  (`STATUS_FRESH_FOR`): the catalog asks several times per `/v1/models`, and
  `grok models` can take seconds where it reaches xAI. Signing in or out
  through the CLI shows within that window.
  Grok's verified signed-in catalog is `grok-4.7` (default), `grok-4.7-build-fast`,
  `grok-4.6` and `grok-4.5`; Cursor and Antigravity advertise their CLI-owned `auto` models.
  Bare `auto` selects Cursor. Use `antigravity/auto` for Antigravity.
  For signed-in Antigravity model discovery, the catalog may run only the
  bounded `agy models` through the same runner. Cache listings by executable
  and HOME for 10 minutes, or 60 seconds when the listing fails or is empty.
  Each `agy models` row is an id and a label separated by a single TAB
  (agy 1.5.29); split on the first tab and trim both parts. Only a row with
  no tab falls back to the first run of two or more spaces.
- Filter fallback routes by the turn's model policy before selecting the
  first ready model per provider. Preserve fallback order and local-only
  routing for failed local and mesh models.
- Configured Ollama and llama.cpp routes keep exact wire IDs beneath their provider-qualified picker IDs. A local inference failure never falls back to a hosted model.
- Mesh peers (`OCEAN_MESH_PEERS`, comma-separated `name=url` with a lowercase slug name and an http(s) OpenAI-compatible base) are keyless discovery sources for models served on another machine. A peer model's selection id is `<wire id>@<peer>` under the `mesh` provider, so the peer survives persistence, session pins and `catalog_model`; only `mesh_wire_model` (the part before the last `@`) goes on the wire. An unreachable peer's models are listed not-ready, a mesh session never falls back to a hosted model, and malformed entries are rejected by `parse_mesh_peers` (the daemon fails fast on them). No fleet hostname or address belongs in this public crate.
- `OCEAN_LOCAL_CONTEXT_WINDOWS` maps exact provider-qualified local or compatible
  routes to integer context budgets above their reserved output. Missing or invalid
  values preserve the normal route defaults.
- `OCEAN_LOCAL_VISION` maps the same exact routes to `true` or `false` for image
  input and wins over what the backend reports. Anything but a JSON boolean is
  ignored.
- `LocalModelState::endpoint` is additive catalog metadata: the daemon assigns
  the mesh peer name or `local` for non-mesh routes alongside serving state.
- Discovery stays split: this crate names the endpoints that may be asked (`local_model_sources`, configured ones only) and decides how a discovered id routes; the daemon owns the HTTP and cache. A qualified `openai-compatible/<id>` route, and a bare id under an ambient `openai-compatible` pin, is sent verbatim like the local providers' ids. An env OpenAI key beside an `OCEAN_OPENAI_BASE_URL` on another host is that endpoint's key and does not make `openai` routes ready.
- Discovered Ollama routes group tags by endpoint, digest, and configured
  serving context, preferring
  a short alias. Mesh and Ollama picker labels use the Hugging Face repo and
  backend-reported quantization when available (otherwise the tag), followed
  by the peer name or `Local`. All
  served tags keep their original qualified selection ids.
- Quant tag rewriting recognizes compact, underscored and hyphenated GGUF/oMLX
  spellings without treating model names or size segments as quantizations.
- Route retired DeepSeek Flash aliases to deepseek-flash and expose only the current wire ID in new picker entries. Keep old qualified pins resolvable.
- Kimi Code advertises K3.1 Pro, K3.1 Pro Highspeed, K2.8 Preview and K2.7
  Code Highspeed. The `kimi-coding` and `kimi-code` aliases select K3.1 Pro.
  K3 and K3-256K remain routable for pinned sessions ahead of their 2026-12-18
  retirement. The models use the subscription endpoint and its own catalog.
- Preserve forward model/catalog routes and feature credential isolation.
- The `openai-codex` menu merges the Codex CLI's own catalog, `$CODEX_HOME/models_cache.json` (default `~/.codex/models_cache.json`), read-only on every `known_models()` call. Each valid slug not in the static list is added with its cleaned display name, hidden entries included; the context window and effort list come from `context_window` / `supported_reasoning_levels` (efforts `ThinkingLevel` cannot express, such as `ultra`, are dropped). Hard-coded ids keep their own limits. A missing, unreadable, malformed or empty file changes nothing and logs nothing. Slugs that are empty, over 64 chars, contain `/` or whitespace, are not already normalized lowercase, or do not resolve back to themselves are ignored; at most 50 are read. Tests inject the home via the `TEST_CODEX_HOME` thread-local, not process env.
- Explicit `openai-codex` and `codex` routes for GPT-6.2 Sol, GPT-6.1 Sol
  and GPT-6.1 Terra use 500K context / 128K output. Other explicit Codex ids
  use the 400K / 128K fallback with a provider pin. GPT-6.3 Astra, GPT-6.2
  Astra, GPT-Reserve and Codex Auto Review use 272K / 128K under their bare
  and picker ids.
- The Codex menu includes GPT-6.3 Astra, GPT-6.2 Sol/Astra, GPT-6.1
  Sol/Terra, GPT-6 Sol/Luna/Astra, GPT-5.6 Sol/Terra/Luna, GPT-Reserve and
  Codex Auto Review. GPT-6.3 Astra was verified on Codex CLI 0.177.3 with a
  ChatGPT account; the four December additions were verified on 0.169.0. Each
  offers Low through Max in Ocean (the catalog's `ultra` and `persistent`
  efforts are beyond `ThinkingLevel::Max`). GPT-6.3 Sol/Terra/Luna do not exist
  on Codex and must not be added. GPT-5.5 left the menu 2026-11-13 after live
  Codex requests started returning 400. It stays routable.
- Claude Opus aliases track 5.5, Fable aliases track 5.2 and Haiku aliases
  track 5.5 (all 1M/128K); explicit older
  ids remain routable for pinned sessions. Explicit Anthropic/Claude Code
  Fable 5.2/5.1, Opus 5.5, Sonnet 5.5 and Haiku 5.5 routes retain the same
  1M/128K limits as the catalog. Sonnet aliases track 5.5.
- Catalog refreshes record how each new id was verified. 2026-11-13: Claude,
  Codex/OpenAI and GLM ids are live-verified with real turns; DeepSeek
  `deepseek-flash`, MiniMax M3/M3.1 Flash, Kimi K3.1 Pro and the Gemini 4 /
  3.8 Flash ids are docs-verified only (the local keys were revoked or absent).
- The Google API-key menu lists Gemini 4 Neon, Hydrogen, Carbon and Gemini 3.8
  Flash in that order. The 2026-12-11 Generative Language API check reported
  Neon and Carbon in the model list and confirmed inference for Hydrogen and
  3.8 Flash. Neon uses Hydrogen's 1M context and 8,192-token output cap.
  The bare `gemini` alias and default Google fallback use Hydrogen.
  Argon stays resolver-only for existing pins after Google stopped serving it
  to new users.
- Explicit OpenAI API-key GPT-6/5.6 routes retain API auth and published
  1,050,000/128,000 limits. `openai_uses_responses` is the shared exact-model
  selection predicate for runtime construction and history replay; bare ids
  keep their existing Codex OAuth routing.
- `openai-chatgpt` is a distinct ChatGPT-plan OAuth route to the public
  Responses API. It reads only the `openai-chatgpt` auth block and never falls
  back to Codex CLI credentials, the `openai` API key, or Codex request headers.
  The daemon's ChatGPT model readiness additionally requires that the signed-in
  account lists the model through `/v1/models`.
- Hosted model labels name the model and variant. Keep transport and plan
  names in provider metadata. Use `model_display_label` for discovered names
  only, leaving qualified IDs, wire IDs and aliases unchanged.
- `model_routes` owns provider-qualified picker ids (`provider/model`), wire
  `model_id`, legacy aliases and separate API/subscription choices. Qualified
  selections override ambient `OCEAN_PROVIDER`; bare ids retain prior routing.
  `catalog_model` validates membership without credentials. Readiness is resolved
  per auth route and never inherits a global provider pin.
- `model_effort_levels` lists a level only when choosing it changes the request
  the encoder builds. Levels the encoder folds into another are omitted, `off`
  appears only where thinking can be turned off, and a route whose encoder
  sends no effort parameter (MiniMax, Kimi K2.x/K3.1, GPT-4o, Gemini) has an
  empty list, which clients render as no effort control. Change
  it with the encoder.
- Readiness catalog responses include additive model-specific `effort_levels`;
  advertise max only where Ocean's encoder supports the provider vocabulary.
- Every public catalog id resolves back to the same wire id and provider.
- The xAI chat catalog exposes `xai/<wire-id>` in both picker lists so bare
  Grok CLI ids retain their existing route. Readiness and voice share the
  `XAI_API_KEY` then Ocean auth-file `xai` key resolver. The default chat
  endpoint is `https://api.x.ai/v1`. `OCEAN_XAI_BASE_URL` explicitly redirects
  chat requests and their bearer credential to an operator-selected endpoint.
  Credential readiness remains separate from account entitlement and live inference.
- Claude Code credential precedence is explicit environment, valid Ocean OAuth,
  then native login. Default macOS discovery reads `Claude Code-credentials`
  through `/usr/bin/security` with a two-second deadline and 32 KiB cap, then
  checks the native `.claude/.credentials.json`. Native tokens require future
  expiry and `user:inference`. Turn-time renewal may refresh the selected native
  credential file through an opaque snapshot, retaining rotated refresh tokens,
  scopes and CLI metadata. Bind reads/publication to the resolved symlink target;
  preflight sibling replacement under custody before exchange, then release it.
  Fresh-read/compare before owner-only publication; never import or log tokens.
  `CLAUDE_CONFIG_DIR` selects only its own credential file and bypasses the
  default keychain. Native subscription auth never supplies Anthropic API keys.
- OAuth login/API-key storage and Agent refresh acquire `lock_auth_file` before
  fresh read/merge/publication. Never hold custody across network I/O or await.
- The process mutex and exclusive sibling file lock share a five-second
  contention deadline. Open/lock/timeout errors refuse the write; there is no
  unlocked fallback. Dropping custody never removes the shared lock file.
- A guard binds its configured auth path and publishes unique create-new sibling
  files, Unix0600 or protected current-user-only Windows ACLs at creation,
  file sync then atomic replacement. Windows reuses Observatory's checked
  credential-file creation primitive through a target-only dependency; this
  initializes no store and changes no provider routing or credential discovery.
  Only owned temporary files receive bounded best-effort cleanup.
- Pre-rename failure preserves the previous file. Post-rename Unix directory-sync
  failure means published bytes with durability unconfirmed; do not restore a
  stale snapshot. Directory fsync remains unsupported off Unix.
- Errors carry fixed classes/kinds, never credential bytes or provider bodies.
- This coordinates cooperating Ocean writers; external CLI writers are not
  automatically enrolled. Tests use disposable synthetic files only.

## Work Guidance

- Keep custody separate from catalog/model changes and provider login routes.

## Verification

- Configured picker readiness: `cargo test -p ocean-providers --test configured_catalog_readiness`.
- Run `cargo test -p ocean-providers operator_key` for Unix operator key reads and file validation.
- Run `cargo test -p ocean-providers --test login_hub` for bearer key validation and URL rejection without echoing input.
- Login-hub readiness probe (200/503/unreachable/cached) against a local raw-HTTP fixture: `cargo test --locked -p ocean-providers --lib login_hub::tests`.
- Run `cargo test -p ocean-providers --test claude_fallback_matching` for Claude subscription fallback eligibility and policy vetoes using an explicit, credential-free environment.
- Local model tags and endpoint matching: `cargo test --locked -p ocean-providers --lib local_model_tag_tests`.
- `cargo test -p ocean-providers auth_file --locked -- --test-threads=1`
- `cargo test -p ocean-providers --locked`
- Credential consumer changes also require OAuth store and Agent refresh tests.
- Native file discovery/renewal: `cargo test -p ocean-providers native_claude --locked`.
- Native Windows profile fixtures: `cargo test -p ocean-providers profile --locked`.

## Child devlog Index

- No child boundaries.
