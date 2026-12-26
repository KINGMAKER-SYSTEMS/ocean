# ocean-providers — Model and Credential Routing

## Purpose

Own Ocean's provider/model catalog, credential resolution, readiness and shared
auth-file write custody. Provider wire encoding remains in `ocean-protocol`.

## Ownership

- Scope: `crates/ocean-providers/`; parent: `../AGENTS.md`.
- `src/lib.rs` owns routing/catalog and exports the shared custody interface.
- `src/models.rs` owns the table of model names and facts, and
  `src/model_list.rs` the reading of a provider's own model list.
- `src/auth_file.rs` owns cooperating Ocean writers' lease and publication.
- `src/health.rs` owns `provider-health.json`, the one memory of which login can
  answer with which model now. Do not add a second one, in memory or on disk.
  Per login and per model it holds the reason, the end of the rest, the refusals
  in a row and the last success. A login is `provider:SHA-256 of its credential`, or of
  the account and person that a Codex token names (`src/codex_token.rs`), so that its
  limits outlive every renewal; a rejection always belongs to the one token;
  tokens, account names and provider text never enter the file. A stated reset is
  kept for up to eight days. An unstated rest starts at one minute and doubles to
  30, a rate limit rests for a minute at least, and a refusal during a rest does
  not count as another one. A success ends the rest, and is written once a minute
  at most. `renewed` carries the limits over to the token that replaces an
  expired one. When another program renews a Claude token, nothing tells it from the
  login of another account, so its limits start clean and one refused request learns
  them again. A native CLI has one entry, `LoginKey::of_native_cli`, because it keeps its
  login to itself. Only refusals are written there: no turn moves to such a CLI, so its
  answers prove nothing. A file that
  cannot be parsed or has another version is replaced, one that cannot be read is
  left alone. Verify with `cargo test --locked -p ocean-providers health`.
- `src/resting.rs` names the routes that can serve a turn once their limit is over, from
  the same file and the same order as the fallback. Only a quota and a rate limit count:
  the other reasons need a person.
- `HealthTable` is one reading of that file. It overlays configuration-ready
  catalog rows, `/ready` and hosted fallbacks, by the wire id. A provider is
  unready only when all its logins rest, since the account pool can use each.
- `src/usage.rs` says what pays for a request (`login`) and what it costs at list
  price (`list_cost`). Every price in `src/models.rs` is read from the provider's own
  page. Whoever changes one reads that page again and moves its day in
  `price_source`; a price that the page does not state stays out, and a model
  without a price has no cost, never zero. `PriceChange` holds the hours or days in
  which a provider charges a multiple. Verify with
  `cargo test --locked -p ocean-providers usage`.
- `src/native_claude.rs` owns native Claude login discovery and opaque file-renewal snapshots.
- `src/native_cli.rs` owns Grok/Cursor/Antigravity executable discovery and safe readiness
  probes; native turn execution remains in `ocean-protocol`.
- `src/native_abilities.rs` reads what the installed version of such a CLI can do from its
  `--version` and `--help`. A name counts only where the help lists it as an option, a
  command or an alias. `native_cli_abilities` never waits: a thread asks the program, and
  until it has answered the result is `None`. `native_cli_status` asks it too, so that the
  first turn after a start of the daemon finds the answer. An answer belongs to the path and its
  modification time, and is renewed after ten minutes, because the `agy` of Homebrew is a
  wrapper that stays the same when the program behind it updates itself. The fixtures in
  `tests/fixtures` are the real help of Grok 1.0.116 and `agy` 1.6.1; tests start stubs only.
  Verify with `cargo test --locked -p ocean-providers native_abilities`.

## Local Contracts

- `ModelRoute::tier()` classifies the provider and exact wire `model_id`.
  Current primary routes are `featured`, OpenAI review and reserve routes are
  `internal`, and older GPT, GLM and Kimi families (including K2 coding-plan
  aliases) are `legacy`. Unmatched pairs, including local namesakes, are
  `standard`. Tier never changes ids, readiness, routing or fallback.
  Verify with `cargo test -p ocean-providers`.

- A login hub is configured with `OCEAN_LOGIN_HUB_URL` and
  `OCEAN_LOGIN_HUB_KEY`. A blank or absent key uses the daemon config
  directory's owner-only `operator.key`, which only a hub from before the hub keys
  takes. Local logins take precedence.
  Eligible routes use a two-second unauthenticated `GET /health` probe with
  a 15-second per-URL cache. An unavailable hub is excluded from fallback,
  and its selected turn can use another locally credentialed catalog route
  subject to the agent's fallback policy. Verify with
  `cargo test -p ocean-providers hub`. Only the model call is relayed; job
  execution stays local. Codex (`openai-codex`), Grok, Cursor and Antigravity
  native CLIs never use the hub and need their own local login. Operator
  setup is in `../../docs/OPERATIONS.md#login-hub`.

- `hub_keys.rs` owns `<config_dir>/hub-keys.json`, the hashes of the keys with which
  other machines use this Ocean as their hub. The daemon reads it for every request;
  `ocean hub key` changes it. `login_hub.rs::lent_selection` is what a hub resolves a
  borrowed request with; it lends the same providers that `resolve` borrows. Verify
  with `cargo test --locked -p ocean-providers --lib hub`.

- `resolve_browser_pool_token` returns the bearer token for the browser pool:
  env `OCEAN_BROWSER_POOL_TOKEN`, then the auth-file `browser-pool` block
  (`api_key` or `key`). It is resolved on every call, is not a model
  credential and never takes part in routing.

- `turn_fallback_candidates` names the routes a turn can go on with, one per
  provider: the chat's own last route, the last good one of all chats, then
  `OCEAN_PROVIDER_FALLBACK` or the built-in order. A route whose login never answered
  a turn (`last_success` in the health file; for a plan, any login of that provider) is
  used only when the person or the
  agent listed it, or when the login hub is down. A native CLI is never named, and a
  local route only gets `OCEAN_LOCAL_FALLBACK`. `stand_in_providers` names the
  providers among them before a login is known, so that an expired one can be renewed.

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
  through the CLI shows within that window. A probe that gives no answer in
  time keeps what the program said last, because a busy machine says nothing about
  a login. Without an earlier answer the status is `NoAnswer`: the route is not
  ready, but a turn that has no other route tries it.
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
  The same holds for an `openai-compatible` server on the operator's own
  network (`own_network_url`): a loopback, private, link-local or tailnet
  address, a host name without a dot, or a name under `.localhost`, `.local`,
  `.lan`, `.internal`, `.home.arpa` or `.ts.net`. `stays_local` is the stricter test
  for what a `local_only` chat may use: a local engine must have such an address too,
  and a model of Ollama's cloud is not local. For the rest `is_local_route` is the one
  test: `ocean-protocol` uses it for the first-token wait, the context
  probe and printed tool calls, and `ocean-runtime` for its trim.
- Mesh peers (`OCEAN_MESH_PEERS`, comma-separated `name=url` with a lowercase slug name and an http(s) OpenAI-compatible base) are keyless discovery sources for models served on another machine. A peer model's selection id is `<wire id>@<peer>` under the `mesh` provider, so the peer survives persistence, session pins and `catalog_model`; only `mesh_wire_model` (the part before the last `@`) goes on the wire. An unreachable peer's models are listed not-ready, a mesh session never falls back to a hosted model, and malformed entries are rejected by `parse_mesh_peers` (the daemon fails fast on them). No fleet hostname or address belongs in this public crate.
- `OCEAN_LOCAL_CONTEXT_WINDOWS` maps exact provider-qualified local or compatible
  routes to integer context budgets above their reserved output. Missing or invalid
  values preserve the normal route defaults.
- `OCEAN_LOCAL_VISION` maps the same exact routes to `true` or `false` for image
  input and wins over what the backend reports. Anything but a JSON boolean is
  ignored.
- `LocalModelState::endpoint` is additive catalog metadata: the daemon assigns
  the mesh peer name or `local` for non-mesh routes alongside serving state.
- Discovery stays split: this crate names the endpoints that may be asked (`local_model_sources`, configured ones only) and decides how a discovered id routes; the daemon owns the HTTP and cache. An id that goes to the `openai-compatible` endpoint, qualified or bare, is sent verbatim like the local providers' ids. An env OpenAI key beside an `OCEAN_OPENAI_BASE_URL` on another host is that endpoint's key and does not make `openai` routes ready.
- Discovered Ollama routes group tags by endpoint, digest, and configured
  serving context, preferring
  a short alias. Mesh and Ollama picker labels use the Hugging Face repo and
  backend-reported quantization when available (otherwise the tag), followed
  by the peer name or `Local`. All
  served tags keep their original qualified selection ids.
- Quant tag rewriting recognizes compact, underscored and hyphenated GGUF/oMLX
  spellings without treating model names or size segments as quantizations.
- `NAMED_MODELS` in `src/models.rs` is the only list of hosted models known by
  name, and `model_facts` the only answer to what a model can do: context window,
  reply length, thinking levels, pictures, prompt caching and price. The menu, the
  resolver, session pins, fallbacks, the encoders in `ocean-protocol` and the
  daemon's picker read it, so a new model is one new row. Do not add a test on a
  model id anywhere else for one of these facts.
- Names match whatever their case and whether they are written with spaces, dots,
  dashes or underscores, and an id with a release date
  (`claude-haiku-4-5-20251001`) has the facts of the model without it. When a
  provider shuts a model down, move its id into `replacing` of the model that the
  provider names as its successor, so sessions and settings that hold it keep
  running. `ModelSelection::took_the_place_of` reports it, and an `exact_model`
  turn is then refused. Where the provider itself still answers the id with a newer
  model, make it an alias. A model that only leaves the menu loses its label and
  stays in the table. An id that is not in the table goes to its provider as
  written, except on xAI, whose list is complete, and on Kimi Code, which answers a
  wrong id with an older model instead of an error. `model_id_at` is the one rule
  for this: the resolver and `catalog_model` both ask it, so a session pinned to
  such an id keeps its provider.
- An id without a row counts as a newer model than this build: it gets what the
  newest models of its provider share, and no price. Where the provider's own list
  is free to read, that list goes over it: `ListedModel::read` understands the
  entries of the Claude, Gemini, DeepSeek and Kimi APIs, OpenRouter, Vercel's AI
  Gateway, Groq, Mistral, vLLM, llama.cpp and the Codex CLI. `ocean-protocol`
  asks for a turn, and the daemon's discovery for the picker.
- Take every fact of a row from the provider's own page, whose address stands at
  its provider in the table. The reply length is what the provider grants when a
  request names none, not its ceiling: the agent loop keeps that much of the
  window free. A wrong yes on pictures is the worse mistake, because the model then
  refuses every later request of the chat; one that takes none gets a text note
  instead.
- `ModelFacts::thinking` lists a level only when choosing it changes the request.
  `off` is there only where the model can stop thinking, and an empty list means
  that a request cannot steer it (Kimi K2.6, K2.7 Code Highspeed, GPT-4o), which
  clients render as no effort control. `ThinkingLevels::nearest` picks the level to
  request when the chosen one is missing. Change a row together with the encoder:
  `cargo test --locked -p ocean-protocol --lib every_offered_effort` builds a
  request for each level and requires them all to differ.
- `Price` is the API's list price in US dollars per million tokens, also on a plan,
  which does not bill by token. No known price is `None`, never zero.
  `every_named_model_has_a_price_unless_there_is_none` names the rows without one.
- A blank operator setting (`OCEAN_PROVIDER`, a base URL) counts as unset.
- Kimi Code advertises K3.1 Pro, K3.1 Pro Highspeed, K3.2 Flash, K2.8 Preview
  and K2.7 Code Highspeed. The `kimi-coding` and `kimi-code` aliases select K3.1
  Pro. K3 and K3-256K, which Kimi lists as retiring soon, are off the menu. The
  models use the subscription endpoint and its own catalog. Kimi gives one
  address for China, the default here, and one for the rest of the world, which
  `OCEAN_KIMI_CODING_BASE_URL` can set.
- The GLM menu holds GLM 5.4, 5.3 and 5.3 Flash, the only models of the Coding
  Plan, whose address is the default. Z.AI refuses a call to another model there
  or charges the account for it. The older ids still run by name, for an
  operator who sets `OCEAN_GLM_BASE_URL` to the metered API.
- Preserve forward model/catalog routes and feature credential isolation.
- The `openai-codex` menu merges the Codex CLI's own catalog, `$CODEX_HOME/models_cache.json` (default `~/.codex/models_cache.json`), read-only on every `known_models()` call. Each valid slug that `NAMED_MODELS` does not hold is added with its cleaned display name, hidden entries included. Its `context_window` and `supported_reasoning_levels` are the model's facts, for the picker and for the request. Named ids keep their row. A missing, unreadable, malformed or empty file changes nothing and logs nothing. Slugs that are empty, over 64 chars, contain `/` or whitespace, are not already normalized lowercase, or do not resolve back to themselves are ignored; at most 50 are read. Tests inject the home via the `TEST_CODEX_HOME` thread-local, not process env.
- A Codex plan gives GPT-6.2 Sol, GPT-6.1 Sol and GPT-6.1 Terra a 500K window
  and every other model 272K, with 128K for the reply. The same models have
  1,050,000 on the OpenAI API.
- The Codex menu includes GPT-6.3 Astra, GPT-6.2 Sol/Astra, GPT-6.1
  Sol/Terra, GPT-6 Sol/Luna/Astra, GPT-5.6 Luna, GPT-Reserve and
  Codex Auto Review. GPT-6.3 Astra was verified on Codex CLI 0.177.3 with a
  ChatGPT account; the four December additions were verified on 0.169.0. Each
  offers Low through Max in Ocean (the catalog's `ultra` and `persistent`
  efforts are beyond `ThinkingLevel::Max`). GPT-6.3 Sol/Terra/Luna do not exist
  on Codex and must not be added.
- GPT-5.6 Sol/Terra, GPT-5.5, GPT-5.4, GPT-5.4 mini and GPT-5.3-Codex-Spark left
  OpenAI's plans. Without a provider or under `openai-codex` these names run the
  replacement that OpenAI names, or GPT-6.2 Sol for Spark, which has none. The
  API still has the others: `openai/<id>` keeps the model itself.
- Claude Opus and Sonnet aliases track 5.6, Fable aliases 5.2 and Haiku aliases
  5.5; explicit older ids remain routable for pinned sessions. The older
  `claude-code-<model>` names mean the same models. Every Claude model has a 1M
  window and a 128K reply except Haiku 4.5, with 200K and 64K.
- Catalog refreshes record how each new id was verified. 2026-11-13: Claude,
  Codex/OpenAI and GLM ids are live-verified with real turns; DeepSeek
  `deepseek-flash`, MiniMax M3/M3.1 Flash, Kimi K3.1 Pro and the Gemini 4 /
  3.8 Flash ids are docs-verified only (the local keys were revoked or absent).
  2026-12-23: MiniMax M4 and M4 Highspeed, Kimi K3.2 Flash, the Helium id, and
  all limits, effort lists, picture support and successors of retired models are
  docs-verified only.
- The Google API-key menu lists Gemini 4 Neon, Hydrogen, Carbon, Gemini Helium
  and Gemini 3.8 Flash in that order. The 2026-12-11 Generative Language API
  check reported Neon and Carbon in the model list and confirmed inference for
  Hydrogen and 3.8 Flash. Helium's published model code is `gemini-helium`; it
  is docs-verified only. The bare `gemini` alias and default Google fallback
  use Hydrogen. Google answers requests for Argon with Carbon since 2026-12-15.
- `openai/<id>` routes retain API auth; bare ids keep their existing Codex OAuth
  routing. `openai_uses_responses` is the shared selection predicate for runtime
  construction and history replay. It reads the generation from the id: GPT-5 and
  later use the Responses API, so a new model needs no entry.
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
- Readiness catalog responses include additive model-specific `effort_levels`.
- Every public catalog id resolves back to the same wire id and provider.
- The xAI chat catalog exposes `xai/<wire-id>` in both picker lists so bare
  Grok CLI ids retain their existing route. Readiness and voice share the
  `XAI_API_KEY` then Ocean auth-file `xai` key resolver. The default chat
  endpoint is `https://api.x.ai/v1`. `OCEAN_XAI_BASE_URL` explicitly redirects
  chat requests and their bearer credential to an operator-selected endpoint.
  `OCEAN_ANTHROPIC_BASE_URL`, `OCEAN_GOOGLE_BASE_URL` and `OCEAN_DEEPSEEK_BASE_URL`
  do the same, credential included; the first one covers `anthropic` and `claude-code`,
  so a Claude subscription login goes there too.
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
