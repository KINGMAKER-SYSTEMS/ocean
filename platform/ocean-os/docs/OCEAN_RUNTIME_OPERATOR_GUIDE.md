# Ocean runtime operator guide

Status: extended configuration/API/troubleshooting reference. Start with the
current concise runbook in [`OPERATIONS.md`](OPERATIONS.md). This file contains
more detailed subsystem guidance accumulated over time; exact routes, fields,
model aliases, and deployment behavior remain subordinate to current typed
source, tracked scripts, and tests.

This guide is for operators running the `ocean-rs` Rust-native agent runtime and
its clients.

## Operating model

`ocean-daemon` is the runtime authority. It owns agent execution, sessions, request state, permission waiters, and event emission. Clients (`ocean-rs`, `ocean-tui`, GUI clients, curl) should treat the daemon as the source of truth and should not run a second agent loop.

`ocean-tui` is the active terminal workbench over this harness. Operators steer turns, inspect native sessions, edit/browse project files, use the graph and terminal dock, and handle approvals while the daemon keeps runtime authority.

Current crates in the operator path:

- `ocean-daemon` — local HTTP daemon, default bind `127.0.0.1:4780`.
- `ocean-agent` — in-process prompt/runtime facade used by the daemon.
- `ocean-tui` — the program `ocean`: ratatui chat/session/files/editor/graph/terminal workbench, and the commands of `ocean-cli`.
- `ocean-cli` — the commands of `ocean`; also builds `ocean-rs`, a second name for them without the terminal.
- `ocean-core` — shared protocol types for health, prompts, requests, permissions, sessions, and events.

## Startup

Build in the repository, then start the absolute daemon binary from a neutral
working directory. Do not bypass the repository-cwd guard: an unbound fallback
turn must never inherit this checkout accidentally.

```bash
cargo build -p ocean-daemon
export OCEAN_DAEMON_BIN="$(pwd)/target/debug/ocean-daemon"
(cd "$HOME" && "$OCEAN_DAEMON_BIN")
```

The daemon logs a listening line similar to:

```text
ocean-daemon listening addr=127.0.0.1:4780
```

If another daemon is already bound to the same address, startup fails with `Address already in use`.

For a different bind address:

```bash
(cd "$HOME" && OCEAN_BIND=127.0.0.1:4781 "$OCEAN_DAEMON_BIN")
```

`OCEAN_BIND` takes several addresses, separated by commas. The first one has to be
there; the daemon waits for the others and serves them when they come up.

Keep `OCEAN_BIND` loopback-only unless the operator has explicitly approved remote exposure and a security layer. CORS is now restricted to a localhost whitelist by default (see [Trust boundary](#trust-boundary-permissions--cors)); the daemon should still be treated as local-only.

## Configuration

### Trust boundary: permissions & CORS

The daemon is a local trust boundary. Two env vars control how strict it is.
**Both default to the safe setting** — you only set them to loosen the daemon.
Neither changes port 4783, which leads in from your private network. It is closed
until you open it and has checks of its own: see [Connected devices](#connected-devices).

#### Permission approval modes

The daemon owns one persisted global approval mode, captured when each turn
starts. In the TUI, run `/permissions` and choose:

- **Manually approve** (`manual`) — pause for every known tool action.
- **Automatically approve** (`automatic`, the default) — run safe/read-only
  tools and pause for tools the runtime classifies as mutating or side-effecting.
- **Skip all approvals** (`skip_all`) — run every tool, even unsafe ones, and
  pause only for [calls that need a person](#calls-that-need-a-person).
  The [delete guard](OPERATIONS.md#delete-guard) still refuses to delete
  protected folders, in every mode.

A mode is captured when a turn starts. If the TUI is already waiting on a
permission and the daemon confirms `skip_all`, the TUI authorizes only the
already-active request and releases its pending and later same-turn prompts
through the normal token-bound decision endpoint, except those for
[calls that need a person](#calls-that-need-a-person). That bridge authorization
is cleared when the request finishes and never applies to a new turn.

The call active lane is stricter and independent of that wrapper: every
`client_type: "call-voice"` turn uses the Voice harness profile, forces
`yolo: false`, and disables the complete tool registry. `OCEAN_YOLO=1` does not
loosen this posture, so a call answer cannot execute tools or raise a permission
request.

```bash
# Read the saved and effective mode.
curl -s http://127.0.0.1:4780/v1/settings/permissions
# {"ok":true,"persisted":null,"effective":"automatic"}

# Persist a choice for subsequent turns.
curl -s -X POST http://127.0.0.1:4780/v1/settings/permissions \
  -H 'content-type: application/json' -d '{"mode":"manual"}'
```

`persisted` is the saved choice (`null` before the first selection), `effective`
is what a new turn will use, and `env_override` appears when `OCEAN_YOLO` masks
the saved mode. Existing `yolo_pref=true/false` files migrate on read to
`skip_all`/`automatic`. The legacy `GET/POST /v1/settings/yolo` boolean adapter
remains available and writes the same underlying choice.

`OCEAN_YOLO=1` forces `skip_all`. `OCEAN_YOLO=0` prohibits `skip_all`, but keeps a
saved distinction between `manual` and `automatic`; a saved `skip_all` becomes
effectively `automatic`. The legacy `PromptRequest.yolo` wire flag is inert and
cannot escalate daemon authority.

Permission decisions remain bound to the submitting turn's `decision_token`
(OCEAN-185); only a [connected device](#connected-devices) answers without it. A voice turn without a token is accepted only in effective
`skip_all` mode; otherwise the daemon rejects it up front rather than hanging on
a prompt the spoken interface cannot answer.

#### Answer a question

The card in the terminal says what the call does and shows all of it: the whole
command, or the change as a diff.

- `Ctrl-Y` allows this one call.
- `Ctrl-R` allows every call of the tool until the run ends. The card offers it only
  where it counts: not in `manual` mode, not for the launch of a native CLI and not
  for [calls that need a person](#calls-that-need-a-person).
- `Ctrl-N` denies it. You can add a sentence, which the agent reads. `Enter` sends
  the no, and `Esc` goes back to the question.

A yes first moves through a card that is longer than the window. It counts once all
of the card has been on screen for a second. Your editor offers the same three
answers, without the sentence.

While you look away, the terminal [calls you](HOOKS.md#the-terminals-own-alert).

#### Language servers

The tool `lsp` asks a language server such as rust-analyzer about the code. Starting one
needs approval, because it can run build scripts of the project, and so does everything
that writes: a new name for a symbol, a new name for a file together with the imports that
name it, and one of the numbered changes that a server offers, such as a repair, a missing
import or formatting. Each is made in all its files or in none, only inside the project,
and only while the files are as the agent saw them. Ocean never runs a command that a
server offers. Questions to a running server need no approval. All chats share the servers. Two
run at once, one that has nothing to do for ten minutes is closed, and one that ended by
itself gets three more tries within ten minutes. While a server runs, an agent is told
the errors that its changes brought.

#### Calls that need a person

A few calls wait for a person who saw what they would do, in every approval mode:
applying a structural edit, [an action that changes a machine](DEVICE_ACTIONS.md#changes),
the room tools that stop, answer, land or pause AgentsWorld work, and any call for which a
[hook](HOOKS.md) answers `ask`. For such a call:

- Every screen that can allow it shows all of its fields: the terminal card, the
  full card of the web client, the room card, `ocean prompt` and the question
  in your editor.
- An Allow is for this one call. The same call asks again, and there is no
  "allow for the session".
- `skip_all`, `ocean prompt --yolo`, `--permission-mode allow`, the web client's
  compact card and a parent agent cannot allow it. Without a terminal,
  `ocean prompt` denies it at once.
- It is denied when nobody answers within ten minutes.

A client that does not know this rule yet gets `409` with
`"error": "needs_person"` for its Allow, and the call keeps waiting. Update or
reload that client, then answer there.

This stops automatic and blind answers. It is not a security boundary: the
client says that a person answered (`by_person`), and a program running as you on
this computer can still claim to be a person.

#### `OCEAN_ALLOWED_ORIGINS` — CORS whitelist (OCEAN-53)

The daemon previously reflected **any** browser origin (`Access-Control-Allow-Origin: *`),
letting any web page the operator visited drive the local daemon cross-origin.
It now only accepts:

- Loopback web origins on **any** port — `http(s)://localhost`, `http(s)://127.0.0.1`,
  `http(s)://[::1]` (covers `trunk serve` :8080, vite :5173, the surface proxy
  :8790, and the daemon itself).
- The Ocean side-panel extension, `chrome-extension://iceinejoihmodmloohgboeheflhcdgmg`
  (its ID is fixed by the public `key` in its `manifest.json`). Every other
  extension is refused like any unknown website, for reads and writes; add its
  full origin to `OCEAN_ALLOWED_ORIGINS` to allow it. A side panel installed
  before the ID was fixed must be reloaded once
  (see [Ocean-Chrome](OCEAN_CHROME.md#extension-id-and-the-one-time-reload)).
- Tauri webview origins `tauri://localhost` and `https://tauri.localhost`.
- Anything listed in `OCEAN_ALLOWED_ORIGINS` (comma-separated, exact match,
  trailing slash optional) — e.g. a tunnel hostname for phone access.

```bash
# Add a tunnel/host origin for remote (e.g. phone-over-tunnel) access:
(cd "$HOME" && OCEAN_ALLOWED_ORIGINS="https://ocean.mytunnel.dev,https://app.example.com" \
  "$OCEAN_DAEMON_BIN")
```

The surface proxy and other native HTTP callers do not send a browser `Origin`. Direct browser, extension, and Tauri webview requests are origin-checked against the policy above.

### Daemon URL for clients

Clients default to `http://127.0.0.1:4780`.

Override with either:

```bash
OCEAN_DAEMON_URL=http://127.0.0.1:4781 cargo run -p ocean-cli -- health
```

or:

```bash
cargo run -p ocean-cli -- --url http://127.0.0.1:4781 health
```

### Model selection and downloads

The daemon resolves model selection in this order (`resolve_model_selection` in `crates/ocean-providers/src/lib.rs`):

1. `OCEAN_MODEL` — the explicit choice. The persisted last-used selection is injected here on startup, so a machine that has picked a model before carries it forward as `OCEAN_MODEL`.
2. `OCEAN_DEFAULT_MODEL` — a cold-machine fallback for a box that has never selected anything.
3. **Error.** There is **no** hardcoded default model. With neither variable set (and no persisted selection), the daemon returns `ProviderConfigError::NoModelSelected`:

   > `no model selected — set OCEAN_MODEL or pick one via POST /v1/model (the daemon never defaults to a model for you)`

So a cold start with no model anywhere fails fast rather than silently picking one. Set `OCEAN_MODEL`, or pick a model via `POST /v1/model` (which persists the selection so it flows back in as `OCEAN_MODEL` next time).

For a model already listed by the configured local Ollama endpoint, send
`{"route":"ollama/qwen3:8b"}` to `POST /v1/models/load` under the same daemon
bearer authentication as `/v1/model`, **plus** an `X-Ocean-Operator` header
containing the owner-only `operator.key` from the daemon's runtime config
directory (`$OCEAN_CONFIG_DIR`, otherwise `$XDG_CONFIG_HOME/ocean-rs`, otherwise
`$HOME/.config/ocean-rs`). Bearer authentication alone returns
`503 operator_credential_missing` before contacting Ollama.
It checks `/v1/models` and `/api/ps`, then
returns `202 {"ok":true,"state":"loading","endpoint":"local","loaded_before":[...]}`
without waiting for generation. The background `/api/generate` request contains
only `{"model":"qwen3:8b"}` (no prompt or keep-alive override); completion or
failure is logged. After either outcome, discovery re-lists that local or mesh
source immediately, so the next `/v1/models` reports its current `loaded` state
without waiting for cache expiry. A 202 means accepted, not loaded. Unknown/malformed local
routes or unlisted models return 404; unavailable listing or running-model
state returns 502; other providers or bases without `/v1` return 400. This is a
human-menu API, not an agent tool, and never changes the selected model.

Only one preload per Ollama root can run in this daemon at a time, including
routes that share a local/peer endpoint. A second valid request returns
409 naming the model already loading:

```json
{"ok":false,"error":"the <endpoint> endpoint is already loading `<model>`","state":"loading","endpoint":"<endpoint>","loading":"<model>"}
```

The slot is released after success or failure;
loads on different endpoints remain independent.

A configured `OCEAN_MESH_PEERS` peer is preloaded the same way with
`{"route":"mesh/qwen3:8b@studio"}`; the route is split at its last `@`, and only
a configured peer name is accepted, never a caller-supplied URL. The peer's
`base_url` must end in `/v1` and is sent no bearer. The daemon first probes the
peer's `/api/tags`; if it does not answer successfully with a `models` array
(including an unreachable peer), the response is the same 400 `loading is only
supported for Ollama models`. Past the probe, an unlisted model is 404 and an
unavailable listing or `/api/ps` is 502. Unknown peers, malformed routes and
empty models are 404. The 202 names the peer in `endpoint` (`"studio"`) and the
background `/api/generate` sends the bare model id. Ollama shares a peer's
memory between users, so loading a model there may unload models other clients
are using; `loaded_before` lists what was running.

Send `{"endpoint":"local","name":"qwen3:8b"}` to `POST /v1/models/pull`.
Use `local` or a configured Ollama mesh peer name as the endpoint. Model names
can also use the `hf.co/` form. `context` is optional: omit it or send null for
a plain download, `"max"` for the model's trained context, or a positive token
count, capped at the trained maximum when Ollama reports one. Any other value
returns 400. A server gets one download at a time, and further ones wait in line. A
download beyond sixteen waiting ones returns 409.

A successful start returns 202 with `{"ok":true,"job":"<id>"}`. Poll
`GET /v1/models/pull/{id}` for `pulling`, `creating`, `done`, or `failed` and
the total and completed bytes. A job that waits in line is `pulling` with the model
before it in `waits_behind`. `DELETE` on that path stops a job, which ends as `failed`
with the error `cancelled`; `x` does it in the terminal's model list. Ocean asks Ollama
again for a download that got no new byte for 60 seconds, and Ollama goes on with what
it has. After five times in a row without a new byte the job fails. The response includes tool capability, a warning
when the model cannot call tools, an error on failure, and `long_context_model`.
After a pull, a model with tools whose served context is below the target gets a
copy named `<base>:long-context` (tag and `hf.co/<org>/` removed, lower case),
made with `/api/create` and `num_ctx`. A name holding different weights is
skipped for `<base>-2:long-context` and so on; the same weights are remade in
place. A model without tools, or `"max"` with no trained context reported, makes
no copy (the latter warns). A create failure reports Ollama's error. Discovery
refreshes after the whole job, listing the original and the copy. Unknown jobs and jobs finished at least an hour ago
return 404. Job history resets when the daemon restarts.

Do not copy the model inventory into operational docs: it changes independently of this guide. `ocean-providers::known_models` and `resolve_model_selection` are authoritative, and clients should use the daemon's model catalog/readiness routes. Unknown model IDs use the OpenAI-compatible provider only when `OCEAN_OPENAI_BASE_URL` is set; otherwise they are rejected.

Historical note: earlier audits found `deepseek-v4-flash` falling through to the generic OpenAI-compatible path, and stale Pi-era model environment could shadow the operator's intended model. Ocean now keys off `OCEAN_MODEL` only, and maps `deepseek-v4-pro` explicitly so V4 Pro does not silently become Flash.

### API keys

For DeepSeek models, the daemon looks for a credential in this order (`credential_env_names` in `crates/ocean-providers/src/lib.rs`):

1. `OCEAN_DEEPSEEK_API_KEY` (preferred)
2. `DEEPSEEK_API_KEY`
3. The Ocean auth file, resolved as `$OCEAN_CONFIG_DIR/auth.json` → `$XDG_CONFIG_HOME/ocean-rs/auth.json` → `$HOME/.config/ocean-rs/auth.json`. The DeepSeek key is read at JSON pointer `/providers/deepseek/api_key`, falling back to `/deepseek/api_key` then `/deepseek/key`. (There is no `~/.pi/agent/auth.json` — that path is never used.)

The same `OCEAN_`-prefixed-first precedence holds for the other providers:

- OpenAI / OpenAI-compatible: `OCEAN_OPENAI_API_KEY` → `OPENAI_API_KEY`
- Anthropic: `OCEAN_ANTHROPIC_API_KEY` → `ANTHROPIC_API_KEY`
- MiniMax: `OCEAN_MINIMAX_API_KEY` → `MINIMAX_API_KEY`
- Kimi / Moonshot: `OCEAN_MOONSHOT_API_KEY` → `MOONSHOT_API_KEY` → `KIMI_API_KEY`
- Kimi Code plan: `OCEAN_KIMI_CODING_KEY` → `KIMI_CODING_API_KEY`. Ocean uses Kimi's address for China. With an account from elsewhere, set `OCEAN_KIMI_CODING_BASE_URL=https://api.kimi.ai/coding`.
- Google / Gemini: `OCEAN_GOOGLE_API_KEY` → `GOOGLE_API_KEY` → `GEMINI_API_KEY`
- OpenAI Codex: no env API key — uses the OAuth token from the `openai-codex` block of the auth file

The current health endpoint reports daemon availability and backend name; it does not fully prove provider credential readiness. Run a prompt smoke test before declaring the runtime healthy.

### Provider retries and round timeouts

HTTP-backed providers share a request-level retry helper (`crates/ocean-protocol/src/retry.rs`), and the agent loop enforces a per-attempt round timeout ceiling (`crates/ocean-agent/src/lib.rs`, `crates/ocean-runtime/src/types.rs`, `crates/ocean-runtime/src/agent_loop.rs`).

#### Retry policy (`OCEAN_RETRY_*`)

Within the HTTP request helper (`with_retry_observed`), transient HTTP `429`, HTTP `5xx`, and connection/timeout errors (`Error::Http`) are retried with exponential backoff (`base_delay * 2^min(attempt, 6)` using a 1-based `attempt` counter, so without a stated wait or a lower `max_delay` cap, the first wait after attempt 1 fails is `2 * base_delay` — `1000` ms with defaults). The policy is resolved once on first use (`ocean_protocol::retry::retry_config`):

| Env var | Field | Default | Notes |
|---|---|---|---|
| `OCEAN_RETRY_MAX_ATTEMPTS` | `max_attempts` | `3` | Total HTTP request-helper attempts (initial try + request retries); clamped to `>= 1` (`1` disables request-helper retries only — it does not disable agent-loop round replays or account switching). |
| `OCEAN_RETRY_BASE_BACKOFF_MS` | `base_delay` | `500` | Exponential backoff base multiplier in milliseconds (with 1-based `attempt`, the first wait without a stated wait or a lower cap is `2 * base_delay`, i.e., `1000` ms by default). |
| `OCEAN_RETRY_MAX_BACKOFF_MS` | `max_delay` | `60000` | Backoff ceiling in milliseconds (60s); raised to `base_delay` if configured lower. It does not shorten a wait that the provider states. |

- Unset or blank values keep the defaults above. Daemon startup (`validate_u64_envs` in `crates/ocean-daemon/src/startup.rs`) parses each nonblank value as a `u64` and fails fast if any of these three variables is not a non-negative integer that fits in `u64` (so inputs such as `-1`, `0.5`, non-numeric text, or values exceeding `u64::MAX` prevent startup).
- If a retryable response states a wait, Ocean waits that long instead of the exponential step, also when it is longer than `max_delay`. It reads the `retry-after-ms` header, then `Retry-After` (seconds or an HTTP date), then the body (`resets_in_seconds`, `resets_at`, OpenAI's "try again in 11.054s", Google's `RetryInfo`). The stated waits of one request loop add up to at most 60 seconds. One that would pass that ends the loop at once, so another account or provider can take the turn, and the account rests for the stated time (90 seconds at least). `x-should-retry: false` ends the loop too.
- `OCEAN_RETRY_*` only governs retries inside the HTTP request helper (`RetryScope::Request`). The agent loop decides separately whether a failed model round is sent again (`RetryScope::Round`, see below).
- Note: the supervised LaunchAgent template (`deploy/dev.risingtides.ocean-daemon.plist`) sets `8` / `400` / `8000` for degraded residential links, which overrides the binary defaults when running under launchd.

#### When a failed round is sent again

`crates/ocean-runtime/src/round_retry.rs` holds the rule:

| Failure | Sent again |
|---|---|
| Any, after a `native-cli` client showed output or ran a tool | Never |
| A spent quota or balance, a rejected login, a model outside the plan, refused content, or a busy local model | Never |
| An idle stall, a dropped stream or the per-attempt ceiling; a rate limit or an overload after visible output | Once per round, after `500` ms |
| A rate limit, an overload or a failed connection before any output | After `500` ms and `1` s, unless the request helper has already given up |
| The same, when the turn has a finished round or [has waited](OPERATIONS.md#when-a-provider-stops), and the route is not `native-cli` | Also after `30`, `60` and `60` s, with one request each time |
| Any other failure, in the last round of a turn | After `500` ms and `1` s |

A longer wait that the provider states takes the place of any of these. One round waits at most 300 seconds in all, or 60 seconds when the turn has neither a finished round nor waited. A new provider has to read the whole conversation again without its cache, so a turn with finished rounds waits longer before it moves. After the wait [another provider](OPERATIONS.md#when-a-provider-stops) takes the round. Halt ends a wait at once.

With a login hub the same rule applies, because the hub reports what the provider's refusal means and how long to wait, also inside a reply, and passes a broken reply on as a broken one. After a long wait the hub sends one request too. A hub that shuts down counts as an overload, or as a dropped stream when a reply was already under way. A hub older than this rule reports every refusal as an overload, and a reply that fails behind it is not sent again, so update the hub first.

#### Spent accounts are not retried

`crates/ocean-protocol/src/failure.rs` holds one table of what a provider refusal means. A response that names a spent quota (for example `usage_limit_reached`, `insufficient_quota`, Z.AI `1310`, a Google `google.rpc.QuotaFailure` with a per-day `Generate…` quota id, or Anthropic's HTTP `400` for a reached API spend limit), an empty balance (any HTTP `402`, `insufficient_balance`, Z.AI `1113`, or Anthropic's HTTP `400` whose message starts with "Your credit balance is too low to access the Anthropic API"), or a model outside the plan is final for that account. Neither the HTTP request helper nor the round retry sends it again. `ocean-agent`'s account pool switches to another configured account for the same provider; when none can take the request, the turn moves to another provider.

A refusal of the account is remembered in `provider-health.json`, also over a restart, so automatic fallback skips the provider meanwhile. It lasts until the stated reset. Without one it lasts a minute first and doubles up to 30 minutes with every further refusal. An explicit request still goes out and ends it when it succeeds. See [Model and provider selection](OPERATIONS.md#model-and-provider-selection).

#### Per-attempt round timeout ceiling (`[provider_round_timeout_secs]`)

Each stream attempt inside a model round's retry loop is bounded by a per-attempt wall-clock ceiling (`provider_round_timeout_secs` in `crates/ocean-agent/src/lib.rs`, config schema in `crates/ocean-agent/src/config.rs`, enforced per attempt in `crates/ocean-runtime/src/agent_loop.rs`). Resolution order (first match wins):

1. `[provider_round_timeout_secs]` exact route key `"<provider>/<model>"` in `<config_dir>/ocean.toml` (positive integer seconds, `>= 1`).
2. `[provider_round_timeout_secs]` provider key `<provider>` in `<config_dir>/ocean.toml` (positive integer seconds, `>= 1`).
3. `OCEAN_PROVIDER_ROUND_TIMEOUT_SECS` environment variable (positive integer seconds; `0` or non-numeric is ignored).
4. `OCEAN_TURN_TIMEOUT_SECS` environment variable (historical alias, positive integer seconds).
5. Built-in default (`crates/ocean-runtime/src/types.rs`): **`1800` seconds** (`AgentConfig::DEFAULT_TURN_TIMEOUT_SECS`) for HTTP provider rounds, or **`7200` seconds** (`AgentConfig::DEFAULT_NATIVE_TURN_TIMEOUT_SECS`) for delegated `native-cli` turns.

- **Per-attempt, not whole-round:** the timeout wraps each individual stream attempt inside the agent loop's round-retry loop (`crates/ocean-runtime/src/agent_loop.rs`). An HTTP attempt that hits the configured ceiling (with no native tool activity observed and no interrupted-round replay used yet) can be replayed once with a fresh ceiling budget after `500` ms, so a single model round can outlast the configured ceiling. For `native-cli`, replay is also skipped if any stream delta was already emitted.
- **A `0` is not in effect:** that key is left out and shown under `settings_problems`; the other keys, and the rest of the file, still count. See [Mistakes in `ocean.toml`](#mistakes-in-oceantoml).

```toml
# <config_dir>/ocean.toml
[provider_round_timeout_secs]
glm = 1800
"glm/glm-5.4" = 2400
```

Separate streaming transport deadlines live in `crates/ocean-protocol/src/http.rs`: `OCEAN_PROVIDER_CONNECT_SECS` (default `10`s) bounds TCP/TLS connection establishment, and `OCEAN_PROVIDER_STALL_SECS` (default `120`s) sets the idle-stall limit (`provider_round_idle_timeout`), independent of the per-attempt round ceiling (`provider_round_timeout`). For HTTP providers, `OCEAN_PROVIDER_STALL_SECS` is enforced as the transport's byte-level read timeout (including SSE keepalives and incomplete frames). For non-HTTP / delegated `native-cli` providers (`crates/ocean-runtime/src/agent_loop.rs`), it drives an event-idle timer that is disabled while a real native command (any open `NativeToolStart` ID) is running — silent open native commands can exceed `OCEAN_PROVIDER_STALL_SECS` without triggering an idle timeout and remain bounded only by the per-attempt wall-clock ceiling (`provider_round_timeout`). A `native-cli` turn uses an idle limit of at least `600`s (`NATIVE_QUIET_SECS`), because a CLI can print nothing while it waits for its model: a longer `OCEAN_PROVIDER_STALL_SECS` raises that limit, a shorter one does not lower it.

### How many steps a turn may take

A turn ends after 200 model rounds, or after the number in `OCEAN_AGENT_MAX_TURNS`. A
request can set its own limit with `max_turns` (`ocean prompt --max-turns 80`). A turn
that reaches it ends with the stop reason `max_turns`, and its work so far stays in the
chat.

Grok, Cursor and Antigravity run their own rounds inside of one, so 200 rounds of Ocean
do not limit them. There only the `max_turns` of a request does:

- Every tool that the program starts is a step, and its answer is one. `model_rounds`
  counts them the same way.
- When the last step of the limit has ended, or one more begins beside those that still
  run, Ocean stops the program and its process group. Text and steps are kept. A file
  that it was writing stays as it is, and its step says that it did not finish.
- A person's own chat is never stopped at a count, also if its client sends `max_turns`.
  The status line of the terminal says `82 steps so far`.

### What Grok, Cursor and Antigravity get of a chat

These programs cut a text that is too long for them, so Ocean sends at most 98,000 bytes
(150,000 to Antigravity) and chooses what goes. Instructions take at most half of that. The
`AGENTS.md` files nearest to the turn's folder come first, and one without room is named by
its path for the program to read. Then come the newest messages. A line in the chat says
how many older ones were left out, and once which `AGENTS.md` files the program has to read
itself. If it often leaves out what you need, move such rules nearer to where they apply or
use another route for that chat.

### One conversation with Grok or Antigravity

Every turn starts a new conversation of the program and sends the chat again. With this in
`ocean.toml`, a chat that a person leads goes on with one conversation instead, and the
program gets only what is new:

```toml
[native_cli]
resume = true
```

It is off, because nobody has measured yet what a resumed conversation costs and remembers.
It counts from the next start of the daemon. Ocean knows a conversation only while the
daemon runs, so after a restart, and after `ocean restore`, a new one begins with the chat
as it is then.

- The help of the installed program has to name `--resume` (Grok) or `--conversation`
  (Antigravity). Cursor always gets the whole chat.
- Provider, model, folder, instructions and all messages so far have to be the same as when
  the program last answered. After an edit, a removed message or a turn on another model,
  a new conversation begins with the chat as it is then.
- After a turn that failed, was stopped or did not say that it was done, too.
- If the program refuses before it did anything, for example because it has the conversation
  open elsewhere, it is started once more with the whole chat.
- A job always starts afresh.

Ten probes measure what only the real programs can tell. They take small paid turns on the
accounts that Grok and Antigravity are signed in to, and print what they found:

```bash
cargo test --locked -p ocean-protocol --lib probes -- --ignored --nocapture --test-threads=1
```

| Question | Probe, after `probes::` | Grok | Antigravity | Cursor |
| --- | --- | --- | --- | --- |
| Does a resumed conversation remember, and what does it cost? | `grok_goes_on`, `antigravity_goes_on` | not measured | not measured | not measured |
| How does a run end at a step limit? | `grok_ends_at`, `antigravity_ends_at` | not measured | not measured | not measured |
| How does it end after a stop signal? | `grok_ends_after`, `antigravity_ends_after` | not measured | not measured | not measured |
| Do project rules reach the model twice? | `grok_reads`, `antigravity_reads_project` | not measured | not measured | not measured |
| Does `--effort` do the same as the effort in a model's name? | `antigravity_takes` | no such names | not measured | no such names |
| Does one process answer two messages? | `antigravity_reads_two` | not measured | not measured | not measured |

### Mistakes in `ocean.toml`

One mistake switches off one thing. The daemon reads every section on its own,
and every entry of a list or of a table with free names (`mcp.server`, `hooks`,
`project_compatibility`, `project_mcp`, `delete_guard`, `roles`,
`provider_round_timeout_secs`, `provider_retry`) on its own. What it cannot use
is left out, logged, and listed in `/health`:

```bash
curl -s http://127.0.0.1:4780/health | jq .settings_problems
# [{"section":"mcp.server","line":12,"reason":"wrong type, expected a string","refuses_turns":false}]
```

The list never quotes the file. It is from the last start, except that problems
with `mcp.server` are those the last turn found, and problems with `hooks` those that
the last turn or the last `GET /v1/hooks` found. `[]` means that everything
is in effect.

- A broken section is off, not back at its default. A broken `[browser]` means
  no browser, and a broken `[voice.tts]` means that nobody reads replies aloud,
  so a mistake cannot send work or text somewhere else. Without a readable
  `[storage]` there is no [limit](OPERATIONS.md#disk-space), and so there is none when
  an unknown section may stand for it.
- Two servers with one `name`, or two grants for one `root`, are both left out.
- A file that is not TOML when the daemon starts: it uses the last good copy, but
  not that copy's `[[project_compatibility]]` and `[[project_mcp]]` entries, nor its
  `[storage]`.
  Without a copy none of the settings are in effect. The daemon renews the copy at
  each start and each turn, in Ocean's state folder under `settings/`.
- `on_failure = "block"` on a hook says that nothing may happen without it. While
  such an entry has a mistake or a misspelled event, every turn is refused with
  `policy_hook_broken` and the reason, before any model or tool runs, and saved as
  failed. So it is while the file is not TOML and has an `on_failure` that the last
  good copy does not have. Correct the file; the next turn starts again.

Hooks and `[[mcp.server]]` entries are read again for each turn, and `[alerts]` for
each question, so a change to them counts without a restart.
[Hooks](HOOKS.md) and [Tool servers](#tool-servers-mcp) describe them.

### Browser backend

Browser tools need a build with the `legacy-chromium` feature (other builds answer `browser_host_unavailable`). With no `[browser]` table nothing changes: all sessions share one visible Chrome on `<config_dir>/chrome-profile`. `[browser]` in `<config_dir>/ocean.toml` picks something else:

```toml
[browser]
backend = "remote"                    # "local" (default) or "remote"
pool_url = "http://<pool-host>:8765"    # required for "remote"; the pool API port, not the gateway port
# local_mode = "shared"               # local: "shared" (default) or "per_session"
# fallback_local = false              # remote: use a local browser if the pool fails
# headful = false                     # per_session: open a visible window
# max_sessions = 4                    # sessions that may hold a browser at once (then `browser_busy:`)
# idle_secs = 900                     # close a browser unused this long
# release_after_turn_secs = 300       # per-session/remote: close a browser this long after the session's last turn finished; shared: end the session's network capture
# takeover_ttl_secs = 120             # an operator takeover ends this long after its last refresh
# phones = false                      # remote: offer the phone_* tools (the pool must run a phone runtime)
```

- `local`, `local_mode = "shared"` (default): one visible Chrome for every session on the persistent `<config_dir>/chrome-profile`, with the cockpit extension; logins persist and `/v1/browser/screencast` works. `max_sessions`, `idle_secs`, `headful` and `seed_profile` do not apply.
- `local`, `local_mode = "per_session"` (opt-in): a private headless Chrome per session on a temp profile, removed when the browser closes. It does not reuse logins from `chrome-profile`. `/v1/browser/screencast` and `/v1/browser/input` take an optional `session_id` and attach only to that session's Chrome; omit it and they follow the most recently active session. A session with no live browser answers `no-browser`. Set `headful = true` to get a visible window per session (the cockpit extension loads only then). `seed_profile = "/path/to/profile"` is the knob for starting each session from a logged-in profile; locally it is copied into each session's private profile, without the files of a running Chrome, and is never written to, so every session starts with its logins; an everyday Chrome profile is refused. On the remote backend it names a profile on the pool host.
- `remote` (always per session; `local_mode` is ignored): the session's first browser tool call leases a browser computer from the browser pool, the lease is renewed while the session uses it and given back `release_after_turn_secs` after the session's last turn finished (Ocean has no "session ended" event, so this stands in for it; a later turn simply leases again), when the browser idles out, or when the daemon stops. `/v1/browser/screencast` and `/v1/browser/input` report `no-browser` in this mode, even if a Chrome from an earlier shared-mode run is still open. The pool bearer token is read on every call from `OCEAN_BROWSER_POOL_TOKEN`, else the auth file block `{"browser-pool": {"key": "<token>"}}` (`api_key` also works); it is never set in `ocean.toml`.
- With `remote`, every session turn also gets the `desktop_*` tools (screenshot, click, move, drag, type, key, scroll) for the whole leased computer, not only its browser page; with `phones = true` it also gets the `phone_*` tools, and the phone is leased the first time one runs. They are plain HTTP to the pool and work in default builds. Their errors start with `desktop_` or `phone_` followed by `host_unavailable:`, `busy:`, `invalid_request:`, `action_failed:` or `operator_control:`. The phone, and a computer only the `desktop_*` tools used, are given back after `idle_secs` unused or `release_after_turn_secs` after the session's last turn, and at daemon shutdown. The pool must be new enough to have these routes: against an older pool the tools answer `desktop_host_unavailable:` / `phone_host_unavailable:` and say to update the pool.
- Files that a chat downloads in a private browser (`local_mode = "per_session"`) are kept in `<state dir>/browser-files/chat-<session>/` (the state dir is `$XDG_STATE_HOME/ocean`, else `~/.local/state/ocean`), readable only by the daemon's user. A chat keeps at most 500 MB there, and files are deleted after seven days, at the next start of the daemon or of a private browser, or sooner when Ocean reaches its [limit for disk space](OPERATIONS.md#disk-space). An agent copies a file that is to stay: the folder is part of the state folder, so it cannot move or delete files there, the file routes do not open them, and the copies of Ocean's data leave them out. Files of the shared browser stay where that Chrome puts them, and those of a leased one stay on its computer.
- A pool failure reaches the agent as `browser_host_unavailable: <reason>`. Nothing falls back to a local browser unless `fallback_local = true`.
- `GET /v1/browser/boxes` lists the leased computers with their watch links (`vnc_view_url`); it never returns a control link. `POST /v1/browser/boxes/{session_id}/takeover` (header `X-Ocean-Operator`) returns the control link (`vnc_url`) and pauses that session's browser tools with `browser_operator_control:`; `DELETE` the same path to hand the browser back. To keep a takeover alive send the same `POST` with body `{"refresh": true}`; it answers `409 takeover_lapsed` once the takeover has run out or was handed back, and never starts a new one; any other non-empty body is `400 invalid_takeover_body`. An unknown session is `404 browser_box_not_found`. A takeover nobody refreshes ends by itself. A takeover stops browser tool calls that start while it runs; a page load already in flight finishes.
- Each listed box has a `kind` (`desktop` or `phone`) and an `id`. Use the `id` in the takeover routes: it is the session id for a computer and `phone:<session_id>` for that session's phone. Taking one over pauses only the agent tools for that box (`browser_*` and `desktop_*` for the computer, `phone_*` for the phone); the agent can still take screenshots. Phones appear only with `[browser] phones = true` and a pool started with a phone runtime. The refresh form (`{"refresh": true}`, `409 takeover_lapsed`) works the same for a phone. An agent action already running in the box when you take over finishes; actions that were waiting do not run.

### Tool servers (MCP)

Each `[[mcp.server]]` entry in `<config_dir>/ocean.toml` connects one server; its tools appear as `mcp__<name>__<tool>`.

```toml
[[mcp.server]]
name = "tracker"                                  # ASCII letters, digits and "-"
url = "https://tools.example.com/mcp"             # or `command` and `args` for a program
headers = { Authorization = "Bearer ${TRACKER_TOKEN}" }
# env = ["TRACKER_TOKEN"]                         # for a program: the variables it may see
# client_id = "1234.5678"                         # instead of `headers`, for a sign-in in the browser:
# callback_port = 3118                            #   http://localhost:3118/callback is registered with the id
# scopes = ["search:read"]                        #   ask for these rights, not for those the server suggests
# timeout_secs = 1800                             # one call; default 600
# tools = ["get_*"]                               # offer only these
# deny_tools = ["get_secret*"]                    # never offer these; wins over `tools`
# enabled = false
```

Most entries need no editor. `ocean mcp` changes `ocean.toml` and keeps the rest of the file, and `/mcp` in the terminal takes the same words:

```bash
ocean mcp add tracker https://tools.example.com/mcp --header 'Authorization: Bearer ${TRACKER_TOKEN}'
ocean mcp add notes --env NOTES_KEY -- npx -y notes-server
ocean mcp list                # how each one is doing
ocean mcp login tracker       # sign in with a browser
ocean mcp logout tracker      # forget that login
ocean mcp test tracker        # connect now and show the tools
ocean mcp remove tracker      # take the entry and its login out
ocean mcp import              # take over the servers of Claude Code
```

- `add` and `import` say which variables have no value in `tools.env` yet. `import` reads `~/.claude.json`, or the file you name: the servers for all folders and those of the folder you are in. It leaves out the values of `env` and `headers`. Arguments and addresses are copied as they are; it names the entries where one may hold a key, so look at those in `ocean.toml`. A header becomes a variable such as `TRACKER_AUTHORIZATION` that has to hold the whole value. What it cannot take over is listed with the reason.
- If the browser runs on another machine, it ends at an address on `localhost` that shows nothing. Paste that address where `login` waits, or run `ocean mcp login NAME 'ADDRESS'`.
- The commands need the daemon on the same machine for everything but the entries: they send it the owner's key, `<config_dir>/operator.key`. Without a daemon, `add`, `remove` and `import` still change the file. For a daemon on another machine they refuse, since it has a file of its own.
- Values of variables come from the daemon's environment, or else from `<config_dir>/tools.env`. A header may hold only `${NAME}`, with a word like `Bearer` before it; anything else is refused. A program gets a basic environment (`PATH`, `HOME`, language, temporary folder and the like) and the variables in its `env`, nothing more. If it relied on another variable of the daemon, name that one in `env`.
- A server without `headers` that wants a login is `needs_sign_in`, also if it lists its tools for everybody and refuses only a call. A sign-in in the browser gives Ocean a login for exactly this address, with the sign-in server that the tool server names. Most sign-in servers take up Ocean by themselves; `client_id` and `callback_port` are for the others. The logins are in `<config_dir>/mcp-logins.json`, readable only by the daemon's user. A login goes only to its own server, over HTTPS (HTTP only on this machine) and never along a redirect. Ocean renews it when it expires. If the sign-in server refuses that, the login is removed and the server needs a sign-in again; if it only fails, the login stays. An entry whose `url` changes needs its own.
- An entry that cannot work (two with one name, `__` in a name, no address) is refused by itself. The others run. `settings_problems` in `/health` and in the list of servers says what is wrong and in which line, and a refused server with a usable name is listed as `down`.
- Servers connect side by side in the background. A turn waits up to 10 seconds for one that is still starting. If its agent names a tool of that server, it waits until the first attempt has ended (30 seconds at most) and then runs without the tool. One that is down is tried again after 1 second, doubling to 5 minutes, and `tools.env` is read anew each time.
- A server that is down keeps its tools, so running chats keep their cached prompt. A call then fails with the reason and the time of the next try. Ocean never repeats a call that may have run.
- A changed `ocean.toml` counts from the next turn. A changed entry for the same server keeps its tools until the server lists them anew. While the file is not TOML, the servers stay as they were. The `[web_search]` table itself is read at the start of the daemon only.
- `GET /v1/mcp/servers` answers `{"servers":[{"name","state","reason","next_try_in_secs","tools"}],"settings_problems":[{"section","line","reason","refuses_turns"}]}`. `state` is `starting`, `ready`, `needs_sign_in`, `down` or `off`. A `reason` never holds a command or the path of an address.
- The other routes need `X-Ocean-Operator`. `POST /v1/mcp/servers/{name}/login` answers `{"ok":true,"authorize_url","host"}`; show the host, since the tool server chose it. Ask `GET` on the same path until `state` is `succeeded` or `failed` (with a `message`); `succeeded` comes when the server was connected to with the login, or after 10 seconds; nobody agreeing within 5 minutes is a failure, and a new sign-in ends the one before. `PUT` takes `{"address"}` from a browser elsewhere. `POST /v1/mcp/servers/{name}/test` answers `{"ok":true,"server":{..}}` in the form of the list, `POST /v1/mcp/reload` the list itself. Errors are `{"ok":false,"error","message"}`: 404 `unknown_tool_server` or `no_sign_in`, 409 `sign_in_unavailable` or `sign_out_failed`, 400 `address_refused` or `invalid_request`.

### Session/config directory

`ocean-agent` chooses its config directory from:

1. `OCEAN_CONFIG_DIR`
2. `$XDG_CONFIG_HOME/ocean-rs`
3. `$HOME/.config/ocean-rs`
4. fallback `.ocean-rs`

Sessions are currently JSON-backed. Same-session load, run, and save is serialized by a per-session execution lock; different sessions can run concurrently.

A session keeps every message. When a long one outgrows its model, a turn hides the oldest messages from the model in one step, with a note in their place that repeats the latest request among them, or, when a running turn moves to another model, all that was asked in that turn; they stay in the file and in every client. A step leaves about a third of the budget: the smallest of 75% of the window without the reply, 300,000 tokens, and 90% of the size at which the provider starts to charge more. Models with a window under 64,000 tokens are sent old tool output blanked instead. Session files are never deleted for their age, unless you set `OCEAN_SESSION_TTL_DAYS` to a number of days. If two files have the same session id, Ocean uses the newest. It renames the other to `<id>.json.kept-<ms>`, in the same folder, unless all its messages are in the newest too.

So the `sessions` folder only grows, and pictures take most of the room; `du -sh` shows how much. To free some, set `OCEAN_SESSION_TTL_DAYS`, or stop the daemon and delete the files of single chats. A `.kept-` file stays until you delete it. Next to the chats, the [undo record](OPERATIONS.md#undo-record) takes about 2 GB at most, or more after a day with many changes. What a chat changed stays there for up to 14 days, also after you delete the chat.

The pictures of one request may have 15 MB together, and 5 MB through a login hub. Above that the model gets a note in place of the oldest ones, in steps down to half the limit, and in place of one that is a quarter above the limit by itself. The chat keeps them all.

Six SQLite databases and the files of rooms live beside the sessions:

- `rooms.db` — persistent room store (`RoomWriter`). Survives daemon restarts; override the full path with `OCEAN_DB_PATH`. It also holds the result of a turn sent with a `message_id` for 7 days, and its state for 90. While such a turn runs that a restart may resume, because a person wrote it or it was sent with `on_restart: "resume"`, it holds the request too.
- `room-attachments/` — the files attached in rooms, always in the folder of `rooms.db`, which has only their names and sizes.
- `titles.db` — Longhouse title/escrow registry (firekeeper titles, recall tallies). Survives daemon restarts; override the full path with `OCEAN_TITLES_DB_PATH`.
- `memory.sqlite` — what agents remember; see [Saved notes](OPERATIONS.md#saved-notes).
- `observatory.db` — the recorded events behind the Observatory.
- `usage.db` — what each request to a model used and cost; see [What requests use](OPERATIONS.md#what-requests-use).
- `session-index.db` — what listing and searching sessions need from the session files, so neither opens them again. It is only a copy, so it is left out of Ocean's copies, and if it is lost, damaged or from another version, the next list or search builds it again. It repeats what your sessions say, so protect it as you protect them. A session you delete leaves it on the next list or search.

The daemon copies all of this except `usage.db` and `session-index.db` every 15 minutes, and does not start on a `rooms.db`, `memory.sqlite` or `titles.db` from a newer Ocean; see [Copies](OPERATIONS.md#copies).

### Federated-room Bedrock bridge

Set `OCEAN_FEDERATION_URL` to the Bedrock **origin only** (for example
`https://bedrock.example.com` or trusted-loopback diagnostics such as
`http://127.0.0.1:8787`). The daemon rejects userinfo, paths, query strings,
fragments, non-HTTPS remote origins, and redirects. Each room bearer remains
in owner-only `rooms.db`; requests use the Authorization header and never a
query token. Missing or invalid configuration moves every credentialed,
non-revoked room to `recovering` instead of leaving stale `live` chrome.

Set daemon-only `OCEAN_FEDERATION_OWNER_TOKEN` when this daemon may bootstrap
an existing Local room as its Bedrock owner and mint invites. The value is read
once at startup, never accepted from a surface request, and after registration
is retained only in owner-only `rooms.db`. Missing owner token disables Local
bootstrap only; existing credentialed rooms and invite redemption still work.

The supervised launcher (`deploy/ocean-daemon.sh`) reads
`~/.config/ocean-rs/federation.env` as data (never executed): the file must be
owned by the daemon user and not group/other-writable, only
`OCEAN_FEDERATION_*=value` lines are used, and values already present in the
LaunchAgent plist's `EnvironmentVariables` win. The startup banner prints
`federation=on|off`. Shell-profile exports never reach a launchd job.
Contributor daemons set only `OCEAN_FEDERATION_URL`. They join a room by
redeeming the owner's invite through their own local
`POST /v1/rooms/persistent/invites/redeem`, so the room bearer lands in their
`rooms.db`; redeeming directly against Bedrock and pasting the result into
`OCEAN_FEDERATION_OWNER_TOKEN` gives the daemon nothing it can use for that
room. With credentialed rooms but no URL, startup warns
`outcome="federation_unconfigured"`.

If a credentialed room stays `recovering` while Bedrock answers, replay the
receiver's two reads with the room bearer (`GET /api/v1/rooms/{key}/events`,
expecting a `hello` frame, then `GET /api/v1/rooms/{key}/members`) and compare
both against the daemon's strict wire structs. Read the bearer with a
read-only query (`sqlite3 -readonly`) straight into a shell variable rather
than typing it or copying `rooms.db`, so it stays out of shell history and off
disk. A roster that fails to parse or project logs `outcome="roster_rejected"`
at warn; a roster whose `caller_member_ids` omit the credential's local member
warns `outcome="credential_member_mismatch"` (possible stale credential, once
per connection epoch, still allowed Live); every failed epoch also logs
`outcome="epoch_recover"` with attempt and backoff under
`RUST_LOG=ocean_daemon::room_federation=debug`.

At startup, the AppState-owned federation supervisor enumerates durable room
credentials and starts one cancellable task tree per room. The receiver
reconnects the Bedrock room SSE from the persisted cursor, commits the roster
before the first event, and treats ordered SSE as the **only** confirmation
rail: a ledger POST `201` does not append a transcript row or remove outbox
state. The sender scans durable Pending rows periodically (Notify only reduces
latency), posts one row at a time, and suppresses immediate reposts while the
same connection awaits SSE confirmation. Restart safely retries the exact
producer tuple. Existing rooms start before a background recovery worker
replays every durable pending-redemption triple once per boot with at most four
network exchanges in flight; terminal redeem 403 or self-join 401/403 removes
the triple, while retryable failures retain it.

Operator-visible access states are `connecting`, `recovering`, `live`, and
`revoked` for credentialed rooms (`local` for unfederated rooms). Presence
follows the authenticated SSE lease: during healthy catch-up, the local human
and locally-bound owned agents remain Live even while the state label is
`recovering`; disconnect/resync/auth failure downgrades all projected members
to Unavailable in the same access commit/wake. A room-level revoke closes new
sender admission, fails local Pending rows, persists `revoked` last, emits one
access wake, and stops retries. A Local message keeps the existing immediate
201 transcript/trigger path. Once a room credential is installed, human posts
and bound-agent replies return/enter a 202 Pending outbox only; browser author
claims are ignored, and only ordered SSE appends the confirmed transcript.
Confirmed mentions dispatch only under local policy with positive current User
evidence and a current safe locally-owned Agent roster member plus private
member→folder-agent binding. Claims commit before
nonblocking local dispatch, so replay is at-most-once; federated auto-convene
and failure rows never create divergent unconfirmed transcript entries.

The daemon exposes owner invite creation, restart-safe idempotent redemption,
and safe local-agent registration under `/v1/rooms/persistent`. Invite success
is the only response that carries an invite code. Bearers cross only in
Bedrock-bound daemon requests (Authorization or the durable redeem exchange),
and deterministic registration keys cross only in the Bedrock agent batch.
Neither enters a surface request, projection, transcript, log, or error; local
paths, tools, provider credentials, and permission posture never cross Bedrock.

Room execution requires an explicit persisted binding, a live eligible owner,
an unchanged captured package digest, and an admitted trigger. Roster labels,
federation descriptors and permission mode never grant execution. Authorization
mutations accept only `x-ocean-operator`, backed by the owner-only mode-0600
`operator.key` in the runtime config directory; missing authority returns 503,
invalid authority or ambient cookies return 403. Inspection remains read-only.
Keep the key local: it never belongs in Room projections, logs or Bedrock.

A supplied workspace root must resolve to a canonical directory at creation.
Unbound Rooms refuse execution with `workspace_unavailable`. While the disk with a
folder does not answer, execution, the root and a grant of the folder are refused with
`folder_does_not_answer`. Scoped history,
contributed-folder list/read and Room memory retain their existing isolation;
current authority is checked when operations start, including after lock waits.
An already-running synchronous memory operation cannot be atomically revoked.
Build failures can emit the accepted at-most-once hint, but `Unknown` activation
still refuses execution; CI events remain markers only. This source stage does
not authorize runtime migration or open profile/resource writes and previews.

## Common commands

### CLI help

```bash
cargo run -p ocean-cli -- --help
```

`ocean` and `ocean-rs` support:

```text
ocean doctor [walls] [--json]
ocean restore [<copy>] [--use]
ocean health
ocean prompt [--yolo] [--max-turns N] <prompt...>
ocean sessions
ocean extension list [--project-id UUID]
ocean extension status ID
ocean extension install|trust|enable|disable|update|remove ...
ocean extension init|validate|inspect|doctor ...
ocean hooks list|log
ocean hooks add tell-me
ocean hooks remove <name>
ocean hooks test <name> [--with JSON]
```

See [When something is wrong](OPERATIONS.md#when-something-is-wrong) for `doctor` and
[Put a copy back](OPERATIONS.md#put-a-copy-back) for `restore`,
[Changing extensions](#changing-extensions) for the commands that change one, and
[Hooks](HOOKS.md) for `hooks`.

`ocean prompt` runs its turn once, also when an answer gets lost, and waits out a
restart of the daemon. It prints the text when the turn has ended, and before it, on
stderr, the tools that ran. After a restart nobody can answer the turn's questions, so
what needs an approval is denied. Ctrl-C stops the turn too. The daemon has to be of
the same version or newer.

When running from Cargo, include the Cargo separator before CLI args:

```bash
cargo run -p ocean-cli -- health
```

### Health

```bash
cargo run -p ocean-cli -- health
curl http://127.0.0.1:4780/health
```

Expected shape:

```text
ok ocean-daemon backend=<backend-name>
```

HTTP JSON includes:

```json
{"ok":true,"service":"ocean-daemon","version":"...","backend":"..."}
```

### Prompt smoke test

```bash
cargo run -p ocean-cli -- prompt "Reply exactly: OCEAN_OK"
```

A healthy prompt path should return assistant text plus a stderr footer like:

```text
[ocean-rs: ok=true wall=<ms>ms rss=daemon]
```

CLI exit-code behavior (fixed, OCEAN-189): the CLI now exits non-zero when the daemon returns `ok=false` (stdout is still printed first, so output isn't lost). The footer also reports per-turn token usage.

### Health & readiness — which probe to use

The daemon exposes two distinct health endpoints with different meanings.
Both are at the **root**, not under `/v1` — `GET /v1/health` does **not**
exist, so a 404 there means "wrong path", not "daemon down". Verified against
the `health` and `ready` route handlers in `crates/ocean-daemon/src/main.rs`.

**`GET /health` — liveness (process is up and serving HTTP).**

- **Always returns HTTP 200** as long as the process is accepting connections.
  The body's `ok` field is hardcoded `true`; it does **not** reflect provider
  state.
- Body: `{"ok":true,"service":"ocean-daemon","version":"<v>","backend":"<name>","persist_failures_total":<n>}`.
  `persist_failures_total` mirrors `ocean_persist_failures_total` in `GET /metrics` — it is the count of dropped call-transcript writes since daemon start. `0` is healthy; a non-zero value means the SQLite room store is silently losing writes.
- `session_messages` is the level of `message_id` support (`1`: a repeated turn request returns the first turn; `2`: `GET /v1/messages/{id}` waits for a turn and returns its result; `3`: `on_restart` and `create_if_missing` are honoured; `4`: a cancel reaches all messages beneath; `5`: what a person wrote is resumed after a restart without `on_restart`; `6`: the turn of a person waits for a provider that is at its limit; `7`: a chat is woken for its jobs and helpers, and a message can ask its sender). `message_writes_pending` counts turn outcomes that could not be saved to their message row yet; the daemon retries them, and `0` is healthy.
- `legacy_prompt_calls_total` counts the calls of `POST /v1/prompt` and `POST /v1/requests` since the daemon started. Both are deprecated and go once it stays at `0`.
- `room_messages` is the level of what a post in a room may carry (`1`: `message_id`). `rooms_behind` lists the open shared rooms that do not have their newest messages, each with a `reason` and since when: `relay_not_configured`, `relay_unreachable`, `roster_unavailable`, `unexpected_event` (the relay sent what is not this room's, or a number that goes back) or `local_database`. Such a room tries again by itself, at least every five minutes, and at once when somebody sends something. The daemon log names each reason once.
- `problems` lists what needs you as short codes, such as `copy-failed`; see
  [the list of codes](OPERATIONS.md#codes-for-what-is-wrong). Empty is healthy. Mistakes in
  `ocean.toml` are in [`settings_problems`](#mistakes-in-oceantoml). `GET /v1/status`
  answers with both, and with what takes up the [disk space](OPERATIONS.md#disk-space).
- `usage_rows` is the level of [what requests use](OPERATIONS.md#what-requests-use)
  (`1`: `GET /v1/usage` and `GET /v1/limits` answer).
- `usage_rows_lost` counts requests to a model that are missing in `usage.db`
  since the daemon started. `0` is healthy; see
  [What requests use](OPERATIONS.md#what-requests-use).
- `clients` is the level of client names the daemon knows (`1`: `agentsworld-chat`, `agentsworld-thread` and `agentsworld-wake`).
- `web_app` is true if this Ocean has the web app for connected devices.
- Says nothing about whether a provider/credential is configured. A daemon with
  no API key still answers `/health` with 200.

```bash
curl -fsS http://127.0.0.1:4780/health
```

**`GET /ready` — readiness (a provider/model is wired up to execute turns).**

- Renews an expired login of the selected model first (see
  [Operations](OPERATIONS.md#model-and-provider-selection)), then
  calls `runtime.provider_readiness()` and serializes the result. **It also
  always returns HTTP 200** — readiness is carried in the JSON **body**, not the
  HTTP status code. There is no 500 on "not ready".
- Body when ready:
  `{"ok":true,"provider":"<id>","model":"<m>","base_url_host":"<host>","credential_present":true,...}`.
- Body when **not** ready (e.g. no credential for a provider that needs one):
  `{"ok":false,...,"credential_present":false,"error":{"code":"MISSING_CREDENTIAL",...}}` —
  still HTTP 200.
- A login at a provider's limit also answers `ok:false`, with `unready_reason` and
  `ready_again_at`. Turns may still run, on another login or provider.
- Therefore an ops probe must inspect the **`ok` field of the body**, not the
  status code, to detect a dead-provider daemon:

```bash
# "ready" only if the body says ok:true — a 200 alone is not enough.
curl -fsS http://127.0.0.1:4780/ready | jq -e '.ok == true' >/dev/null
```

**Which to use where:**

| Check | Endpoint | What "pass" means |
|---|---|---|
| launchd `KeepAlive` (restart-on-death) | `GET /health` | process is alive |
| The daemon's own watchdog (restart-on-hang) | `/health`, asked inside the process | the daemon still answers |
| External readiness / monitoring probe (page on dead provider) | `GET /ready` + assert body `ok:true` | can actually run a turn |

**Tradeoff and recommendation:**

- The launchd job (`dev.risingtides.ocean-daemon`) should key its `KeepAlive` /
  liveness restart on **`/health`**. Restart only when the process is truly
  gone. Wiring `KeepAlive` to `/ready` would restart-thrash the daemon on a
  transient or operator-pending provider issue (e.g. key not yet set), which
  fixes nothing — the credential is still missing after the restart.
- The cost of `/health`-only KeepAlive is that a daemon with a dead/unconfigured
  provider stays "up" and unrestarted. Cover that gap with a **separate external
  readiness probe** that hits `/ready`, asserts body `ok:true`, and **alerts**
  (does not auto-restart). Give that probe a sane timeout (a few seconds) and
  do not let it drive process restarts.
- Liveness restarts processes; readiness alerts humans. Keep them on different
  endpoints.

Restart the launchd-supervised daemon (a restart drops any in-flight session,
so only restart when intended, not to clear a transient `/ready` blip):

```bash
launchctl kickstart -k gui/$(id -u)/dev.risingtides.ocean-daemon
```

### A daemon that hangs

A daemon that runs on but no longer answers does not exit, so its supervisor
does not restart it. The daemon therefore asks itself `/health` every 30
seconds. After four misses in a row it writes down what each of its threads is
doing, logs an error, kills the shell commands that its turns wait for and the
`git` of the undo record, and exits with code 75. Its supervisor starts it again.
The report is `~/.local/state/ocean/logs/hang-<UTC time>.txt`. Five are kept.

A round does not count if the computer slept, or if its load is above 8 per
processor core. The daemon ends itself at most three times an hour, and only if
launchd or systemd confirms that it runs this process and starts it again
(`KeepAlive`, `Restart=always` or `Restart=on-failure`). If not, it runs on and
logs the reason.

The daemon asks itself inside its own process, so it does not notice when it can
no longer accept connections. Look for `accept error` in the log then.

`OCEAN_WATCHDOG=off` turns this off, and so does `OCEAN_UNSUPERVISED=1`. A daemon
that checks itself logs `watchdog started` when it starts.

### Graceful shutdown

The daemon traps `SIGTERM` and `SIGINT` (Ctrl-C) and **drains in-flight work**
before exiting, in two stages, instead of dropping it mid-stream:

1. **Open HTTP connections** are drained by axum's `with_graceful_shutdown`,
   bounded by `OCEAN_SHUTDOWN_CONNECTION_GRACE_SECS` (default **5s**). A client
   that never hangs up is dropped after that instead of holding the process
   until the supervisor kills it.
2. **Detached turn tasks.** A turn submitted via `POST /v1/requests` runs in a
   background task — the HTTP call returns immediately while the turn keeps
   running. After connections drain, the daemon waits for these registered turn
   tasks to finish before exiting (it does **not** abort them).

Extension services are stopped between the two stages. A new extension change is
refused from the signal on; one that is already being saved finishes, and the
daemon waits up to 10s for it while it stops the services. A service that does not
stop holds up the rest of the shutdown for about 15s at most.

The wait in stage 2 is bounded by `OCEAN_SHUTDOWN_GRACE_SECS` (default **20s**;
set `0` to skip waiting). If the budget elapses with turns still running, the
daemon cancels them through the same path as `POST /v1/requests/{id}/cancel`
(running tools are stopped, a resumable transcript is saved), gives them 5s to
unwind, and then exits, so a stuck turn can't hang shutdown. The next daemon
resumes those of them that a person wrote or that were sent with
`on_restart: "resume"`, once. The others do not run again. See
[When the daemon restarts during a turn](OCEAN_ECOSYSTEM_CONTRACT.md#when-the-daemon-restarts-during-a-turn).
`TurnEnd` hooks that still run at shutdown get up to 5s while the daemon closes its
plugins and browsers.

A second signal while the daemon waits for its turns ends it at once with code 75,
and so does a stage 2 that takes too long all the same. The daemon first kills the
shell commands that its turns wait for, the `git` of the undo record and the programs
of hooks, so that none of them goes on beside a second try. A
[job](SESSION_MESSAGES.md#jobs) goes on, also when a call still waits for it: the next
daemon tells the chat that it runs. Every other program goes on until it ends by itself:
what a command had left running in the background, the program of a turn on a native
command-line agent, and `git` and `ssh` of the
offshore and device tools. A private browser goes on until the next start ends it.

#### `OCEAN_MAX_CONCURRENT_TURNS` — concurrent-turn ceiling (OCEAN-304)

The daemon limits how many agent turns can run simultaneously via a bounded semaphore. When the pool is full, `POST /v1/agent/turns` returns HTTP 429. The lower-level `POST /v1/requests` compatibility route returns its normal HTTP 200 envelope with `ok:false`; neither route queues the turn. Four of the 24 slots are only for [people](OPERATIONS.md#people-first): programs, and work that Ocean itself queues for a session, get the other 20. Another limit keeps a sixth of its slots for people, at least one and at most four; a limit of 1 keeps none. Default: **24**. Set `OCEAN_MAX_CONCURRENT_TURNS` to a positive integer to override; a `0` or non-numeric value falls back to the default rather than shutting off intake.

```bash
(cd "$HOME" && OCEAN_MAX_CONCURRENT_TURNS=8 "$OCEAN_DAEMON_BIN")
```

This ceiling is high enough that normal multi-room / multi-client use never trips it; it exists to bound burst or runaway-loop fan-out before it exhausts provider quota or host memory.

Both clients depend on this daemon, so prefer signal-based stops: `launchctl
kickstart -k` (sends `SIGTERM`) or Ctrl-C in the foreground. Avoid `kill -9` /
`SIGKILL`, which still hard-kills the process and aborts whatever turn is in
flight. Note that a long SSE event stream or a running turn will delay exit
until it finishes, disconnects, or the grace budget elapses.

> Known limitation: turns spawned by the room auto-convene path (an `@mention`
> reply) are registered in the request registry but currently do not attach
> their task handle, so stage 2 does not wait on them. The primary
> `POST /v1/requests` turn path is fully drained. (OCEAN-184)

### Sessions

```bash
cargo run -p ocean-cli -- sessions
curl http://127.0.0.1:4780/v1/sessions
```

### Changing extensions

Only a terminal on the daemon's own machine can install, trust, enable, disable,
update or remove an extension. A change has to reach the daemon at its loopback
address, name that address in `Host`, and carry the key from `operator.key`. The web
client and other machines are refused. So is a front on this machine that keeps the
name its caller used, or that adds a `Forwarded`, `Via` or `X-Forwarded-*` header;
an HTTPS `tailscale serve` does. A daemon that listens only on another address
therefore takes no changes.

The daemon cannot tell a front from a local terminal when it forwards plain TCP,
such as `socat`, or when it sends a loopback `Host` and none of those headers, such
as nginx without further settings. Behind one of these only the operator key keeps
other machines out. Do not put one before a daemon whose operator key other
machines have. A [login hub](OPERATIONS.md#login-hub) gives them keys of their own.

```bash
# Copy a folder and record it. This grants nothing and runs nothing.
ocean extension install --path ./noop

# Show what a grant would change, and save nothing. The digest is in the answer
# to the install.
ocean extension trust example.noop --digest sha256:<hex> --ack-native-process lifecycle
# To save it, add --confirm-grant-diff with the confirmation of that answer.

# Run it everywhere, or in one project with --project-id.
ocean extension enable example.noop
ocean extension disable example.noop

# Replace it with another folder. The new version has to be trusted and enabled again.
ocean extension update example.noop --path ./noop-2

# Remove it. Its data stays for a later install, unless you add --purge-state.
ocean extension remove example.noop
```

`/extensions` in the terminal app and *Extensions* in the menu of the web client list
what is installed, where it is on, how it is doing and why, and name the command for
the next step. Both only read.

[`examples/extensions/turn-counter`](examples/extensions/turn-counter/README.md) is a
small package to try this with.

`trust` also takes `--grant-env NAME`, `--grant-secret REF` and
`--bind-secret SERVICE:TARGET=REF`. `ocean extension inspect` shows what a package
asks for.

A service that you acknowledge runs with every right of the daemon's user; what
its package declares does not confine it. Where the package is already enabled, a
confirmed trust takes effect at once: services start, restart or stop.

Disable a package in every scope before you update or remove it. Until its processes
are gone both are refused with `extension_active`, and while the daemon is still
starting or stopping services with `reconciliation_in_progress`, which only needs
another try. After the daemon was killed, or its watchdog restarted it, a service
that does not end with its input can still run. Ocean does not know it any more and
starts a second one, so end the old one by hand. An update that fails before it is
saved (`mutation.committed` is `false`) leaves the old version installed and
trusted, with its data; enable it to go on with it. An update that was saved is
never undone by itself. If the new version does not run, disable it, update to the
old folder, then trust and enable that.

Each command reads the present `state_revision` with `GET /v1/extensions`, names it
in the change and sends that once; it never tries again by itself. After any other
change in between, it is refused with `state_revision_conflict`. The JSON on stdout
is the answer of the daemon. What it proves is on stderr, with `unknown` for the
rest, and in the exit code:

- `0` (HTTP 200): it is saved, and a service that you disabled is gone. After an
  enable or a confirmed trust the service was only handed over to be started:
  `ocean extension status` shows whether it became healthy. Showing a grant is `0`
  too, and saves nothing.
- `1`: it was refused or could not be sent, and nothing was saved.
- `3` (HTTP 202): it is saved, but a service still has to start or stop. Do not send
  it again; `ocean extension list` shows the rest. After a removal,
  `mutation.reap` is `pending` when some of its files could not be deleted. The
  next change or start of the daemon tries again. If the package was installed
  again by then, its data stays.
- `4` (`registry_recovery_required`): a change was saved but not finished. That can
  be an earlier change, because the daemon finishes that one first: the change that
  you just sent may then not be saved. Restart the daemon, which tries again. If the
  same error comes back, the registry files in `~/.config/ocean-rs/extensions` need
  repair.
- `5`: the answer was lost, or it does not prove whether something was saved or which
  revision is there now. Look at `ocean extension list` before you go on.
  `committed=false` on stderr means that your change was not saved, such as for a
  folder that is not a valid package.

Another program on this machine can use the routes themselves. They are in the
[quick reference](#http-api-quick-reference), and the
[Stage A manifest](specs/2026-07-27-ocean-extension-stage-a-implementation-manifest.md#15-exact-http-and-cli-contract)
has their bodies and answers.

### TUI steering client

Default coding-agent workspace:

```bash
cargo run -p ocean-tui
```

Default launch opens the sole Ocean terminal workbench. The left rail resumes
UUID-backed daemon sessions natively; it never launches another TUI inside the
terminal dock. The former Track-0 room cockpit, `--legacy` escape hatch, and
`ocean-tui mesh` parity surface have been removed.

Primary controls:

- `Enter` — submit the chat composer or resume the selected session
- `Ctrl-J` — insert a composer newline
- `Ctrl-R` — search prompt history; while a question waits, allow the tool until the run ends
- `Ctrl-O` — expand/collapse tool drawers
- `Ctrl-Y` / `Ctrl-N` — [allow/deny](#answer-a-question) the approval on screen, or scroll to one that waits
- `Tab` — complete an active slash/file picker, otherwise cycle focus
- bottom navigation buttons — sessions, chat, editor, graph, terminal, files
- `/new` — start a fresh daemon session in the active project
- `/models`, `/thinking`, `/login`, `/logout`, `/settings` — runtime controls
- `Ctrl-S` in the editor — save; if an agent changed the file meanwhile, Ocean writes
  nothing and asks: `r` reload, `k` keep yours, `d` show both

Bare `/login` separates **Agent models** from **Voice models**. Agent rows keep
their existing OAuth/API-key behavior. Voice keys are entered in the same masked
popup but persist independently: xAI STT/TTS uses the `xai` auth block (or
`XAI_API_KEY`), while OpenAI Realtime uses `openai-realtime` (or
`OCEAN_OPENAI_REALTIME_API_KEY` / `OPENAI_REALTIME_API_KEY`). Realtime voice
does not inherit the agent `openai` API key or Codex OAuth. Embedding choices
are not advertised here until Ocean has a live typed embedding consumer; shared
semantic search remains owned by ocean-bedrock.

For supervised local whisper.cpp STT setup, see
[Local whisper.cpp STT server](#local-whispercpp-stt-server-macos).

Launch targeting:

```bash
cargo run -p ocean-tui -- --project /path/to/repo
cargo run -p ocean-tui -- --project /path/to/repo --session <uuid-or-prefix>
```


`--session` resolves persisted Ocean sessions and binds their transcript/event
stream directly in the workbench. Without it, startup opens the centered chooser
for a new session, explicit resume, blank editor, or graph; it never auto-resumes.
`/new` explicitly starts clean after entering the workbench.


### Local whisper.cpp STT server (macOS)

From `platform/ocean-os`, run `ops/install-whisper-server.sh` to supervise the
local `whisper-server` with a per-user LaunchAgent. Its default inference endpoint
is `http://127.0.0.1:8178/inference`; the installer prints this full URL (including
`/inference`) as a `voice.stt.local_url` configuration hint. If you pass `--port`,
use that port in the URL instead.

The installer does not write daemon settings or enable a local STT provider.
**The current daemon's `/v1/voice/stt` handler ignores `voice.stt.local_url`: it
requires an xAI credential and sends audio to xAI for transcription, even when
this local URL is configured.** Without an xAI credential, it returns HTTP 503.
Installing this server or configuring the URL does not make daemon transcription
local-only or enable a local-provider fallback chain.
See [Ops: Local Whisper transcription server](../ops/README.md#local-whisper-transcription-server-macos)
for prerequisites, model selection, idempotent re-runs, logs, offline verification,
and uninstall/purge commands.

### Local reply voice

Ocean can read replies aloud with a speech server you run, instead of xAI. Any
server that answers the OpenAI-style `POST /v1/audio/speech` works, such as
Kokoro-FastAPI, speaches or a Piper wrapper. Add this to `ocean.toml` and restart
the daemon:

```toml
[voice.tts]
local_url = "http://127.0.0.1:8880"
local_voice = "af_heart"   # optional; default "alloy"
local_model = "kokoro"     # optional; default "tts-1"
```

If that server is down, the reply is sent to xAI instead. To keep reply text on
your own machines, add `providers = ["local"]`. `GET /health` shows the order under
`tts`. When the table has a mistake, nobody speaks until it is corrected. Phone calls still speak through xAI.

## HTTP API quick reference

Full daemon route table, read from `crates/ocean-daemon/src/main.rs` (the
`Router::route()` calls). The daemon's route-contract test keeps this table and
`GET /` discovery in exact parity with the assembled router:

```bash
cargo test -p ocean-daemon router_contract -- --nocapture
```

Grouped by concern:

```text
# Liveness / observability
GET    /                                  root banner (JSON route list)
GET    /health                            liveness check
GET    /v1/identity                      who this daemon says its human is (member.toml, then OCEAN_MEMBER_ID; null when unset)
GET    /v1/host                          load, memory and swap of the daemon's own box from /proc ({ok, available, hostname, cores, load1, load5, load15, mem_total_kb, mem_available_kb, swap_total_kb, swap_free_kb}; numbers null and available=false where there is no /proc). Credential-free; the TUI FLOW rail draws it
GET    /v1/host-sessions                 Claude Code, Codex and Pi sessions kept on the daemon's own computer, last changed first, at most 500 ({ok, sessions:[{program, id, title, folder, updated_ms, active, resume}]}; title null when unknown; run resume in folder); 403 not_this_computer unless asked on that computer: over loopback, under a loopback name and without a proxy's Via, Forwarded or X-Forwarded-* header. A front that rewrites Host to loopback and adds no such header is not recognized
GET    /v1/status                        whether anything needs the owner, and what takes up the disk space ({ok, all_right, rev, problems, settings_problems, messages, storage:{measured_at, limit_bytes, limited_bytes, free_bytes, parts:[{part, what, deleted_by, limited, bytes}]}}); messages has a sentence for each problem; storage null until the first look
GET    /v1/running                       the turns that run now or wait for a provider, what needs a person, the helpers at work, and what chats wait for (see Running turns below)
POST   /v1/running/seen                  take one entry { id } off needs_you; an id that is not on it is accepted
GET    /ready                             readiness (model/credentials wired)
GET    /metrics                           Prometheus text (v0.0.4); Content-Type: text/plain; version=0.0.4

# Agent product API (session-scoped — first-party surfaces)
POST   /v1/agent/turns                    submit a turn { prompt, cwd, session_id, agent, message_id, on_restart, title, ... }; an agent that does not resolve is refused; a repeated message_id returns the first turn; title names the chat unless a person has
GET    /v1/messages                       list turns sent with a message_id, newest first (?session=&state=&limit=<=200); no results
GET    /v1/messages/{id}                  state, pending permissions and result of such a turn; ?after=<rev>&wait=<s> holds up to 55 s for a change
POST   /v1/messages/{id}/cancel           stop a message and all messages beneath it; answers with the message, unchanged once it has ended
POST   /v1/messages/{id}/answer           answer a question that a message has asked {text}; everybody gets the first answer
POST   /v1/messages/cancel                stop all that a session has running or waiting, its jobs too, and all beneath {session_id}; answers with what it stopped
GET    /v1/jobs                           commands that run or went on in the background and what chats wait for, newest first, at most 200 (?session_id=&running=true); see Commands in the background below
GET    /v1/jobs/{n}/output                what a job printed, from a byte on (?stream=out|err&offset=&wait=<s>); wait holds up to 55 s until there is more or the job ends
POST   /v1/jobs/{n}/stop                  kill a job; answers with it, unchanged once it has ended
POST   /v1/agent/voice                    submit a voice turn (transcribed prompt; voice surface)
GET    /v1/agent/events                   SSE stream; ?session_id=<id> scopes to one session
POST   /v1/agent/canvas/fulfill           Slack canvas bridge posts a fulfilled read/list/create result {session_id, op, result}
GET    /v1/agent/canvas/fulfill           query a stored canvas fulfillment ?session_id=&canvas_id=
GET    /v1/agent/project-commands         trusted project command metadata (?cwd=..., no template bodies)
POST   /v1/agent/sessions                 create a session before the first turn
GET    /v1/agent/sessions                 list agent sessions, a page at a time (?limit=N&cursor=<next_cursor>; ?under=<folder> for one folder and what is beneath it; ?interactive=true for chats only; ?newest_first=true for the latest change first instead of workspace by workspace)
GET    /v1/agent/sessions/{id}            agent session detail
GET    /v1/agent/sessions/{id}/config     session config: model/provider, permission projection, model_source, title, goal (null when none)
PATCH  /v1/agent/sessions/{id}/config     repin the session's model { model } (catalog-validated; emits session_config_changed),
                                          or change its goal { goal: { action: "set", text } | { action: "complete" } | { action: "clear" } }
                                          (text up to 4000 bytes, line breaks and quotes count double; 409 while a turn runs,
                                          403 once a room has used the session; emits ocean.session_goal_changed)
GET    /v1/agent/history/search            bounded persisted display-transcript search (?q=<query>&limit=<1..50>, default 20)
GET    /v1/agent/rules                    instruction files a turn loads, in order, with sizes (?cwd=<folder>&client_type=<client>), and
                                          `untrusted_skills` { root, count, sources } when the project has skills that do not count yet
POST   /v1/agent/rules/trust              owner key: let the skills of a project count { root, sources }; writes `[[project_compatibility]]`
GET    /v1/agent/handoff                  newest handover in the workspace of ?cwd=<folder>, checked against its files (null when none)
POST   /v1/agent/sessions/{id}/messages   append an out-of-turn user message to an existing session
POST   /v1/agent/sessions/{id}/steer      steer { text } into the running turn at its next tool boundary (202 steer_id, 409 no_active_turn)

# Voice surface support
POST   /v1/voice/realtime/session         start a realtime voice session (codex-plan SDP answer with openai-api fallback)
POST   /v1/voice/realtime/client-secret   mint an ephemeral OpenAI Realtime client secret
POST   /v1/voice/stt                      transcribe audio through xAI speech-to-text (OpenAI fallback)
POST   /v1/voice/tts                      synthesize speech through xAI text-to-speech

# Ocean Buddy (typed attachment ingress; native iPhone/watchOS voice reuses the Realtime secret route above)
POST   /v1/ocean-buddy/events              accept a mocked attached lifecycle event and return a Watch result card

The Realtime secret request defaults to conversation when `purpose` is omitted.
A conversation bound by daemon-owned session `workspace_root`/`cwd` to a registered project or
live linked worktree receives `render_component`, `write_handoff`, and bounded
read-only `list_workspace` / `read_workspace_file` tools. The normalized secret
response includes that canonical `workspace_root` so Surface can freeze tool
fulfillment to the exact daemon-authorized root. Session-less, unknown-session,
and project-less conversations retain render + handoff only. Conversation roots
are never accepted from the browser or model.

The additive Voice Planner request is:

```json
{"purpose":"planner","planner_context":{"project_id":"<uuid>","workspace_root":"/canonical/project-or-worktree"}}
```

The daemon resolves the registered project, canonicalizes the main root and live
Git worktrees, and advertises bounded workspace reads plus one closed
`propose_handoff` tool. The proposal tool is non-executing. Only a human click in
Surface crosses the mutation boundary: both flows create through
`POST /v1/agent/sessions`; Create draft then appends `kind: "planner_handoff"`
through the existing messages route, while Create & start submits exactly one
normal `POST /v1/agent/turns` with a fresh decision token. Planner minting itself
creates no session, message, turn, or filesystem change.

# Legacy / debug prompt + request API (POST /v1/prompt and POST /v1/requests are deprecated)
GET    /v1/events                         global SSE stream (debug/legacy)
POST   /v1/prompt                         deprecated: synchronous one-shot prompt

# Observatory (read-only, scoped observer token required)
GET    /v1/observatory/snapshot           consistent projection at a watermark cursor (nodes, edges, attention, instance ids)
GET    /v1/observatory/events             SSE live tail with durable resume (Last-Event-ID or ?after=), reset/gap frames, 3s keepalive
GET    /v1/observatory/replay             ascending bounded JSON event pages (?after=<cursor>&through=&limit=&filter=), 410 on retention-crossed ranges

# Extensions (`runtime` and `services` are the supervisor's cached status; a POST or DELETE needs the operator key and the loopback address, see "Changing extensions")
GET    /v1/extensions                     every extension with registry state {state_revision, extensions:[{extension, runtime}]} (?project_id=<registered-uuid>; `extension.projects` names each project with a setting of its own); 503 extension_state_busy with retryable:true while a writer holds the registry
GET    /v1/extensions/{id}/inspect        installed/trusted/enabled projection plus runtime (?project_id=<registered-uuid>)
GET    /v1/extensions/{id}/doctor         static state/digest/manifest/trust diagnostics plus runtime (?project_id=<registered-uuid>)
GET    /v1/extensions/{id}/status         cached runtime status only {id, probe_run:false, services}; starts and probes nothing; empty services when nothing is cached
POST   /v1/extensions/install             copy a local folder and record it {expected_state_revision, source:{kind:"local-path", path}}; runs nothing
POST   /v1/extensions/{id}/trust          show what a grant changes, or apply it with the confirm_grant_diff of that preview
POST   /v1/extensions/{id}/enable         run it {expected_state_revision, scope:{kind:"global"} or {kind:"project", project_id}}
POST   /v1/extensions/{id}/disable        same body as enable; 200 only once its services are gone, otherwise 202
POST   /v1/extensions/{id}/update         replace a disabled package, same body as install; the new version is untrusted
DELETE /v1/extensions/{id}                remove a disabled package {expected_state_revision, purge_state}; its data stays unless purge_state is true
GET    /v1/requests                       list async requests
POST   /v1/requests                       deprecated: start an async request
POST   /v1/requests/{id}/cancel           cancel an in-flight request and all messages that its session has running or waiting, except for jobs; {id} may also be the message_id of a turn, also while it waits to be resumed after a restart or for a provider
POST   /v1/requests/{id}/start            let a turn that waits for a provider go on now { model_id: optional }; 404 not_waiting, 400 model_unavailable

# Permissions
GET    /v1/permissions                    list pending permission requests
POST   /v1/permissions/{id}/decision      allow/allow_session/deny a waiting call; 409 needs_person when only a person who saw the call may allow it

# Rooms — persistent lifecycle (SQLite-backed; survives restarts)
GET    /v1/me                             daemon owner identity { participant_id, display_name }; id = member.toml / OCEAN_MEMBER_ID member id, else minted once from OCEAN_OWNER_NAME / USER
PUT    /v1/me                             rename the owner { display_name } (1-64 chars); requires X-Ocean-Operator; id is stable; renames the owner's Human roster rows
GET    /v1/rooms/connection                            operator-owned first team-service selection (configured origin + status; no credentials)
PUT    /v1/rooms/connection                            set the first team-service origin {origin} once; refuses already-configured/existing federation; requires X-Ocean-Operator; activates at restart
GET    /v1/rooms/agents/{package_id}/renewal           what changed in an agent folder since each room approved it, and what a renewal keeps
POST   /v1/rooms/agents/{package_id}/renewal           approve the folder { expected_definition_digest, room_ids } where the agent stopped because it changed; operator header required
GET    /v1/rooms/persistent               list persistent rooms (each room carries additive owner-local "muted")
POST   /v1/rooms/persistent               create a room { key, name, trigger_policy?, workspace_root? }
GET    /v1/rooms/persistent/{key}         room + one page of its transcript (query as for /transcript)
PATCH  /v1/rooms/persistent/{key}         update mutable metadata { name?, trigger_policy?, workspace_root? }; an absent field is unchanged, trigger_policy: null clears the policy, an unknown field is a 400 invalid_request; 200 { room }, 404 unknown/closed room. workspace_root binds or REBINDS the room's workspace after creation, on the same canonicalization and the same 400 invalid_workspace_root create answers — workspace_root: null (or a blank string, matching create) unbinds. Absent is unchanged rather than a clear precisely because an unbound room's agent turns all fail closed with 503 workspace_unavailable, so a plain rename must never silently switch a room's agents off. A policy enabling on_ci_failure is refused exactly as create refuses it (400 trigger_policy_unwired, nothing written)
POST   /v1/rooms/persistent/{key}/close  soft-close; flush final marker and cancel this Room’s active turns
GET    /v1/rooms/persistent/{key}/agents  read bindings; no operator key required
POST   /v1/rooms/persistent/{key}/agents  authorize existing owned agent; operator header required
POST   /v1/rooms/persistent/{key}/agents/bootstrap  bootstrap Local owned agent, without executable authority; operator header required
GET    /v1/rooms/persistent/{key}/agents/preview/{package_id}  read captured package preview; no operator key required
GET    /v1/rooms/persistent/{key}/agents/{agent_member_id}  read one binding; no operator key required
POST   /v1/rooms/persistent/{key}/agents/{agent_member_id}/reauthorize  replace authorization and generation, rights not named stay; operator header required
POST   /v1/rooms/persistent/{key}/agents/{agent_member_id}/suspend  suspend and cancel prior-generation requests; operator header required
POST   /v1/rooms/persistent/{key}/agents/{agent_member_id}/resume  resume with a new generation; operator header required
POST   /v1/rooms/persistent/{key}/agents/{agent_member_id}/revoke  revoke and cancel prior-generation requests; operator header required
POST   /v1/rooms/persistent/{key}/agents/{agent_member_id}/invoke  invoke from an existing same-Room message authored by invoked_by
POST   /v1/rooms/persistent/{key}/participants            join { kind?, id?, display_name?, owner_id? }; a human join is always the daemon owner (id/display_name ignored)
DELETE /v1/rooms/persistent/{key}/participants/{participant_id}  leave
POST   /v1/rooms/persistent/{key}/participants/{participant_id}/retire  merge a placeholder human into a real member (operator lane, replay-safe)
POST   /v1/rooms/persistent/{key}/attachments   upload a room attachment (bytes stored beside the DB)
GET    /v1/rooms/persistent/{key}/attachments   list a room's attachments
GET    /v1/rooms/persistent/{key}/attachments/{attachment_id}  download attachment bytes
DELETE /v1/rooms/persistent/{key}/attachments/{attachment_id}  remove an attachment
POST   /v1/rooms/maintenance/run             run a retention/orphan sweep now (operator lane)
GET    /v1/rooms/persistent/{key}/resources   list contributed-folder grants (safe projection)
POST   /v1/rooms/persistent/{key}/resources   grant a canonical local folder to room agents (operator decision); their read tool opens no handover (`*.handoff.md`) in a folder below it
GET    /v1/rooms/persistent/{key}/resources/{resource_id}  one grant (safe projection, no local_root)
DELETE /v1/rooms/persistent/{key}/resources/{resource_id}  revoke a grant
POST   /v1/rooms/persistent/{key}/resources/{resource_id}/suspend  suspend a grant
POST   /v1/rooms/persistent/{key}/resources/{resource_id}/resume  resume a suspended grant
POST   /v1/rooms/persistent/{key}/resources/{resource_id}/list  operator preview: confined listing
POST   /v1/rooms/persistent/{key}/resources/{resource_id}/read  operator preview: confined file read
POST   /v1/rooms/persistent/{key}/summarize      write the room's summary from the last one and the newer messages { requested_by }; one bounded model turn
GET    /v1/rooms/persistent/{key}/profile        room profile and credential-slot status (never a value)
PUT    /v1/rooms/persistent/{key}/profile        replace the room profile (operator decision, replay-safe)
POST   /v1/rooms/persistent/{key}/messages                post message { author_kind?, author_id?, body, thread_parent_seq?, message_id? }; a human post is always authored by the daemon owner (author_id ignored)
GET    /v1/rooms/persistent/{key}/board                   the room's card board + last_seq (then /events?after_seq=)
GET    /v1/rooms/persistent/{key}/transcript              read one page, oldest row first (?limit=M): ?after_seq=N for the rows after N, ?before_seq=N for the newest ones before N, ?tail=true for the newest of all; next_seq / prev_seq lead on and back; ?thread=N reads the thread that starts at row N
POST   /v1/rooms/persistent/{key}/artifacts               record what the room produced { id, kind: task|decision|note, title, body?, author_id }; 201 { artifact }. Author must be on the roster (403). Every create writes a System transcript line in the SAME transaction, so an artifact can never exist that the room's history does not explain.
GET    /v1/rooms/persistent/{key}/artifacts               list this room's artifacts, most recently changed first
GET    /v1/rooms/persistent/{key}/artifacts/{artifact_id}  read one artifact; the cheap half of the CAS loop (409 -> re-read -> retry in one round trip); 404 unknown
POST   /v1/rooms/persistent/{key}/artifacts/{artifact_id}/amend   rewrite in place under compare-and-swap { expected_version, title?, body?, state?, pinned?, author_id }; 200 { artifact }, 409 { code: artifact_version_conflict, expected_version, actual_version } when the artifact moved on — re-read and retry, never a silent merge; 404 unknown artifact
GET    /v1/rooms/persistent/{key}/snapshot                hydrate: room+participants+transcript+last_seq+next_seq+prev_seq+has_more (query as for /transcript)
GET    /v1/rooms/persistent/{key}/inspect                 bounded read-only room identity + local owner + aliases (no transcript/workspace data)
GET    /v1/rooms/persistent/{key}/runs                    recent agent work cards (RoomAgentRun, oldest first, max 50); live updates arrive as room_agent_run SSE frames
POST   /v1/rooms/persistent/{key}/runs/{run_id}/permission  owner approve/deny for the run's pending tool permission ({permission_id, tool?, decision: allow|allow_session|deny, by_person?}); requires X-Ocean-Operator; 409 unless permission_id is the one pending now, or needs_person
GET    /v1/rooms/persistent/{key}/agents/{agent_id}/settings  per-room agent overrides (instructions overlay, model); local only, never federated
PUT    /v1/rooms/persistent/{key}/agents/{agent_id}/settings  replace per-room agent overrides; empty body fields clear them
GET    /v1/rooms/persistent/{key}/search                  ?q=&limit= case-insensitive chat-message body search, newest first (q 2..200 chars, else 400 query_too_short / query_too_long; limit 1..50, default 20)
GET    /v1/rooms/inbox                                    ?limit= mentions of and thread replies to the local owner across the 50 most recently active open rooms, newest first (limit 1..100, default 30)
GET    /v1/rooms/changes                                  SSE: ready, then room_change {key, last_seq, read_seq, room} with the row of the room list, at most once a second per room; room is null once it left the list
GET    /v1/rooms/persistent/{key}/prefs                   per-room owner prefs {muted, archived, local_only}; never federated
PUT    /v1/rooms/persistent/{key}/prefs                   change per-room owner prefs ({"muted":bool,"archived":bool,"local_only":bool})
GET    /v1/rooms/persistent/{key}/events                  SSE: initial full room_access projection (no id) + id-bearing room_message frames via ?after_seq=N / Last-Event-ID replay, then post-commit access-update + message tail; ?list=true adds the events of /v1/rooms/changes; open non-call rooms only
GET    /v1/rooms/persistent/{key}/read-cursor             fetch the daemon-owned read cursor projection for Local/Live rooms; closed/pending/revoked return typed unsupported
PATCH  /v1/rooms/persistent/{key}/read-cursor             advance the daemon-owned read cursor { read_seq }; Local/Live only, monotonic, publishes room_read_cursor wake on success
POST   /v1/rooms/persistent/{key}/outbox/retry            retry a locally-authored federated event awaiting Bedrock confirmation { client_event_id }; 202 on success, 403 revoked, 404 unknown room/item, 409 pending/local, 400 malformed body, 500 sanitized store error
POST   /v1/rooms/persistent/{key}/outbox/discard          delete a refused federated event { client_event_id }; 200 on success, 404 unknown room/item, 409 pending/local, 400 malformed body
POST   /v1/rooms/persistent/{key}/invites                 bootstrap owner if Local, then mint invite { recipient_name?, ttl_minutes? }; raw InviteResponse 201
POST   /v1/rooms/persistent/invites/redeem                restart-safe redeem/self-join { code }; raw RoomAccessProjection 200
POST   /v1/rooms/persistent/{key}/members/agents          register safe local agent descriptors { agent_names }; raw RoomAccessProjection 200

# Room media — retained independently from the retired projection API
POST   /v1/rooms/{room_id}/livekit-token                  mint a LiveKit join token for web in-room voice/video

# What models used
GET    /v1/usage                          tokens and list-price cost (?by=model|login|client|session&since=<Unix ms>&session=<id>)
GET    /v1/limits                         what each login's provider last said is used of its limits

# Sessions (legacy view)
GET    /v1/sessions                       list sessions (query as for /v1/agent/sessions)
GET    /v1/sessions/{id}                  session detail / transcript: the whole record, or with ?limit=N its newest messages; ?before=<transcript_start> reads the ones before those
POST   /v1/sessions/{id}/compact          summarize older messages for the model, keep all saved messages, and return visible snapshot + SSE fence (404 unknown, 409 busy, 429 capacity)
GET    /v1/sessions/{id}/sync             refresh-only visible snapshot + SSE replay fence (409 busy); ?limit=N adds the newest messages with their tool calls as `window`, with &running=true also to the 409
GET    /v1/sessions/{id}/changes          what each turn changed in the project, newest first
POST   /v1/sessions/{id}/undo             take turns back { turns, digest? }; without digest returns the plan (404 no record, 409 busy or the project changed, 503 the disk does not answer)
GET    /v1/sessions/{id}/diff             what the session changed in its folder, compared by Git with the commit it started at
POST   /v1/sessions/{id}/handoff          write a handover { note? } into <workspace>/.ocean/handoffs, without a model call
                                          (403 once a room has used the session, 409 with nothing to hand over)

# Folder-as-agent definitions
GET    /v1/agents                         list discoverable agent folders
GET    /v1/agents/{name}                  resolve one agent folder

# Operator-authenticated coding-plan logins
GET    /v1/auth/providers                 OAuth status of every provider (never a token)
POST   /v1/auth/providers/{provider}/login start a login: attempt id + authorize URL
GET    /v1/auth/providers/{provider}/login/{attempt_id} poll login state
DELETE /v1/auth/providers/{provider}/login/{attempt_id} cancel a pending login
POST   /v1/auth/providers/{provider}/logout remove the provider's auth-file block (?account=<label>: a backup login)
POST   /v1/hub/model-stream           relay one model stream through this daemon's own provider logins (bearer: a hub key, or on this machine the operator key; ndjson events)

# Connected devices (X-Ocean-Operator)
GET    /v1/devices                        list connected devices and machines, the one that waits for a yes, and access
GET    /v1/devices/access                 the name this computer has for devices, or what is in the way; changes nothing
POST   /v1/devices/access                 open the door for devices { on: true } or close it { on: false }
POST   /v1/devices/codes                  make a one-time code { open? } or { machine: true }; open is the session the device opens first
DELETE /v1/devices/codes                  end your code { ends_at } or its waiting request, not a newer one
POST   /v1/devices/{device}/decision      yes { number, send, name }, for a machine { number, name }, or no { refuse: true }
PATCH  /v1/devices/{device}               change { send?, name? }
DELETE /v1/devices/{device}               remove a device or machine; message says what is left to do on a machine

# Projects (named directory-bound workspaces)
GET    /v1/projects                       list registered projects, then the Git repositories of the chats (implicit: true)
POST   /v1/projects                       create a project bound to a directory
GET    /v1/projects/{id}                  project detail
PATCH  /v1/projects/{id}                  update name and/or config (partial); 409 for an implicit project
DELETE /v1/projects/{id}                  delete a project (sessions become project-less)

# GitHub repository projection (read-only; private repositories only with [github] use_gh = true)
GET    /v1/repo/github/{project_id}/pulls                         list pull requests (?state=open|closed|all&page=1&per_page=10; max 25)
GET    /v1/repo/github/{project_id}/pulls/{number}                pull request detail
GET    /v1/repo/github/{project_id}/head-sha/{sha}/checks         checks for one admitted full 40-hex head SHA
GET    /v1/repo/github/{project_id}/pulls/{number}/reviews        list pull reviews (?page=1&per_page=10; max 25)
GET    /v1/repo/github/{project_id}/commits                       list commits (?sha=main&page=1&per_page=10; max 25)

These routes resolve only a project's workspace-root `origin` and accept only
exact GitHub remote forms. They never accept or forward a PAT, never send an
`Authorization` header, and expose no aggregate or write route. With
`use_gh`, the GitHub CLI asks instead, with its own login; see
[Projects](OPERATIONS.md#projects).

# Filesystem and browser surface support
GET    /v1/fs/dirs                        list home-sandboxed directories
GET    /v1/fs/file                        read a home-sandboxed file
GET    /v1/browser/screencast             SSE stream of the agent browser's screencast
POST   /v1/browser/input                  forward pointer/keyboard input to the agent browser
GET    /v1/browser/boxes                  list leased browser computers and where to watch them
POST   /v1/browser/boxes/{session_id}/takeover    operator takes a leased browser over (repeat to keep it; X-Ocean-Operator)
DELETE /v1/browser/boxes/{session_id}/takeover    operator hands the browser back (X-Ocean-Operator)

# Machines in devices.toml (DEVICE_ACTIONS.md)
POST   /v1/devices/{device}/actions/{action}    run one reading action without a room; optional body { args, reason } (X-Ocean-Operator)

# Model selection and downloads
GET    /v1/model                          current provider/model
POST   /v1/model                          set provider/model
POST   /v1/models/load                    preload a listed local Ollama model in the background
GET    /v1/models                         available models plus non-secret provider account readiness
POST   /v1/models/pull                    start a background Ollama download, 202 with job ID
GET    /v1/models/pull/{id}                read Ollama download progress and outcome
DELETE /v1/models/pull/{id}                stop an Ollama download, or take it out of the line

# Memory and workspace intelligence
GET    /v1/memory                         search saved notes, yours and those of all projects (?q=; without it the newest)
POST   /v1/memory                         owner key: save a note { text, cwd } for the project of a folder, or without cwd for all
POST   /v1/memory/{id}/forget             owner key: forget a note { revision }; 409 if its text has changed since
POST   /v1/memory/outcome                 owner key: what became of a job's work { session_id, result: merged | dropped | reverted, url, commit }; other chats get its lessons only when merged; 409 session_busy while its chat works
GET    /v1/lsp                            list language-server readiness for a workspace
GET    /v1/hooks                          list hooks, mistakes in their settings and the last 200 runs
GET    /v1/mcp/servers                    list tool servers (MCP): state, reason, next try, tools
POST   /v1/mcp/reload                     read ocean.toml, try the servers that are not ready, answer the list (X-Ocean-Operator)
POST   /v1/mcp/servers/{name}/test        have a tool server list its tools now (X-Ocean-Operator)
POST   /v1/mcp/servers/{name}/login       begin a sign-in in the browser (X-Ocean-Operator)
GET    /v1/mcp/servers/{name}/login       how the last sign-in goes (X-Ocean-Operator)
PUT    /v1/mcp/servers/{name}/login       hand over the address the browser ended at { address } (X-Ocean-Operator)
POST   /v1/mcp/servers/{name}/logout      forget the login of a tool server (X-Ocean-Operator)

# Debug adapter snapshots
POST   /v1/debug/{operation}              launch or attach using an opt-in profile { profile }, loopback and X-Ocean-Operator required

# Settings
GET    /v1/settings/yolo                  legacy boolean approval posture
POST   /v1/settings/yolo                  legacy adapter { enabled: bool }
GET    /v1/settings/permissions           read saved + effective approval mode
POST   /v1/settings/permissions           set approval mode { mode: manual|automatic|skip_all }

# Surface components
POST   /v1/component/event                surface component interaction event

# Longhouse (council / quorum / governance)
POST   /v1/longhouse/demo                 scripted demo harness (fake events)
POST   /v1/longhouse/convene              convene a real council; events on /v1/agent/events
POST   /v1/council/convene                alias of /v1/longhouse/convene (same handler)
POST   /v1/longhouse/prepare              compact briefs of the skills and workflows a prompt names (advisory, no gate bypass)
POST   /v1/longhouse/inspect              explain the exact prep ranking with path-redacted compact matches/counts (advisory, no raw-prompt/body/path echo)
POST   /v1/skills/query                   skill-librarian prefilter: rank skills for an intent (advisory, read-only)
POST   /v1/skills/fetch                   skill-librarian fetch: one skill's full body by id (advisory, read-only)
GET    /v1/longhouse/topics               list longhouse topics
GET    /v1/longhouse/topics/{topic_id}    longhouse topic detail
POST   /v1/longhouse/claim                ratify a converged outcome against the title registry { title_id, agent_id, token, decision }
POST   /v1/longhouse/board                append a note/evidence mark to a topic's durable board { topic_id, author, kind?, summary }
POST   /v1/longhouse/revoke               operator hard-pull of a live title { title_id, reason? }
POST   /v1/longhouse/recall               cast a no-confidence vote in a seated firekeeper { topic_id, firekeeper_id, voter_id, threshold? }
POST   /v1/longhouse/breach               report a policy breach, accruing a graduated strike { title_id, detail? }
POST   /v1/workflows/prepare              select advisory workflow briefs for a turn

# Calls (Twilio/LiveKit call-intelligence pipeline — ocean-call)
POST   /v1/calls/demo                     scripted call-pipeline demo (fake transcript/events)
POST   /v1/calls/place                    place an outbound call (SIP bridge → LiveKit room)
POST   /v1/calls/webhook                  Twilio/LiveKit inbound webhook (call status, media)
```

Project command discovery is opt-in: configure an exact canonical workspace
root in daemon `ocean.toml` under `[[project_compatibility]]`, with
`sources = ["claude", "opencode"]` (or either source alone). The catalog reads
only top-level `.claude/commands/*.md` and `.opencode/commands/*.md`,
at most 128 directory entries per source and 16 KiB per template. It excludes
native names, duplicate names and unsupported templates, returning source-labelled
diagnostics, names and descriptions, never template bodies. No invocation is
supported by this endpoint.

### Synchronous prompt

This call and the next one are deprecated. They still serve a quick try by hand, and
go once `legacy_prompt_calls_total` in `/health` stays at zero. A program sends `POST /v1/agent/turns` with a `message_id`
instead; see [`SESSION_MESSAGES.md`](SESSION_MESSAGES.md).

```bash
curl -sS http://127.0.0.1:4780/v1/prompt \
  -H 'content-type: application/json' \
  -d '{"prompt":"Reply exactly: OCEAN_OK","yolo":false}'
```

### Async request

```bash
curl -sS http://127.0.0.1:4780/v1/requests \
  -H 'content-type: application/json' \
  -d '{"prompt":"Reply exactly: OCEAN_OK","yolo":false}'
```

Then inspect:

```bash
curl -sS http://127.0.0.1:4780/v1/requests
```

Cancel a request:

```bash
curl -sS -X POST http://127.0.0.1:4780/v1/requests/<request-id>/cancel
```

### Running turns

`GET /v1/running` answers what is at work and what needs a person:

```json
{
  "ok": true,
  "running": [{
    "turn": "91be...", "chat": "5f0c...", "title": "Fix the build",
    "client": "tui", "kind": "chat", "model": "claude-opus-5-5",
    "folder": "/home/ada/app", "state": "running",
    "started_ms": 1798152000000, "last_event_ms": 1798152184000, "tool": "bash",
    "wake": false
  }],
  "needs_you": [{
    "id": "stuck:5f0c...:91be...:1798152184000", "kind": "stuck",
    "chat": "5f0c...", "title": "Fix the build", "folder": "/home/ada/app",
    "since_ms": 1798152184000,
    "text": "`bash` is still at work, and nothing came from it since."
  }],
  "helpers": [{
    "id": "c3d1...", "chat": "5f0c...", "session": "0b7a...",
    "title": "reader: Find who calls it", "doing": "uses grep",
    "since_ms": 1798152100000
  }],
  "waits": [{
    "job": 14, "chat": "77a2...", "title": "Deploy the site",
    "text": "wait_for line \"^ready\" in /home/ada/app/server.log",
    "since_ms": 1798152000000, "until_ms": 1798155600000
  }]
}
```

The first two lists have the newest entry first; the chats that wait come after the turns
that run. All times are milliseconds since 1970.
`kind` of a turn is `chat`, `foreman`, `factory` or `headless`, and `state` is that
of `GET /v1/requests`, or `waiting`. Such a turn does not run: no provider can serve it
now, and it [goes on by itself](OPERATIONS.md#when-a-provider-stops). It has a field
`waiting` with `provider` and `model`, `until_ms`, the `turn` that stopped and the
`message`, whose id cancels it or starts it now. `title` is the chat's [title](OPERATIONS.md#chat-titles), or
its first words. `wake` is true for a turn that [Ocean started by
itself](SESSION_MESSAGES.md#wakes), also while it waits; what such a turn needs from a
person begins with "Ocean woke this chat". A field that is not known is `null`; a title
that is not known is empty.

`helpers` has every task that a chat has given to a [helper](#helpers) and that has not
ended, the oldest first. `chat` is the one that sent it, `session` the helper's own, and
`doing` says in a few words what it does now. `POST /v1/requests/{id}/cancel` with its
`id` stops it. A helper is never among what needs a person: its time runs out, and its
sender is told.

`waits` has what chats [wait for](SESSION_MESSAGES.md#waits) without a turn, the oldest
first. After `until_ms` the chat hears that it did not happen. `POST /v1/jobs/{n}/stop` with
the number in `job` ends the wait.

| `kind` of an entry | Meaning |
| --- | --- |
| `question` | A tool waits for a permission, or a form or a choice for its answer. `text` never says what the call would do; `GET /v1/permissions` does. For a permission, `tool` is the tool and `room` the key of the room whose agent asks, if it is one. |
| `failed` | A person's chat failed, was interrupted, used up its model rounds or kept repeating itself in the last seven days. It leaves the list when the chat goes on. |
| `stuck` | A turn is [silent](HOOKS.md#events). |
| `plan_empty` | The plan of one of several logins is used up. `title` is the provider, `chat` is `null`, and `until_ms` says when the login is used again. |

`POST /v1/running/seen` with `{"id": "..."}` takes one entry off the list, also
after a restart. A client sends it when a person opened the chat. The same chat
appears again when something new happens, because that has another id. Treat an
id as opaque.

In the terminal, `/flow` shows both lists, with the sessions of Claude Code, Codex
and Pi on this computer below them. Enter opens a chat, or goes on with the other
program's session in the terminal pane, and `x` takes an entry off the list. A
chat that was opened there counts as seen, and so does the chat on screen at the
next key or click, but its question stays until somebody answers it.

### Commands in the background

In a chat with a person, a long command does not hold up the turn: after two minutes,
or as soon as a message waits for the turn, it goes on as a numbered job. The agent
gets its result between two steps, or in a turn that Ocean starts by itself when the
chat is idle; in Zed, which would not show that turn, with your next message. Stop ends that turn like any other, and then the chat rests until you
write again. [Jobs](SESSION_MESSAGES.md#jobs) has the rules, and what stops a job, and
[Wakes](SESSION_MESSAGES.md#wakes) says when a chat goes on by itself.

An agent that only waits, for a job, a line in a file, a file, an address, the checks of a
commit on GitHub or a time, ends its turn, and Ocean goes on with the chat when it has
happened. Such a [wait](SESSION_MESSAGES.md#waits)
is a job without a command, with a number and all the ways to stop one. For checks the
daemon needs the [GitHub CLI](https://cli.github.com) `gh` on its PATH and its login for
github.com (`gh auth login`). For checks and for an address the agent needs your permission.

In the terminal, `/jobs` lists the commands and waits of the chat, `/jobs stop 12` ends one, and
`/stop` kills all of them when no turn runs. In a chat that waits for its provider,
`/stop` ends only that wait. Once the terminal no longer shows it, `/stop` kills the jobs.
In Zed, `/jobs` and `/jobs stop 12` do the same. The web app shows the commands below the
chat and among the running work, each with Stop; Stop beside the message box ends only
the running turn, and the command goes on for up to six hours. A connected device shows
no commands. The routes on this computer:

```bash
curl -sS 'http://127.0.0.1:4780/v1/jobs?session_id=<session-id>'
curl -sS 'http://127.0.0.1:4780/v1/jobs/12/output?offset=0&wait=30'
curl -sS -X POST http://127.0.0.1:4780/v1/jobs/12/stop
```

A job has `job` (its number), `command`, `folder`, `state` (`running`, `ended`,
`stopped` or `lost`), `exit`, `background`, `started_ms`, `finished_ms` and `wait`. `background`
is `false` while a call still waits for the command. `wait` is `null` for a command. Otherwise
it has `what`, `target`, `pattern` and `until_ms`, and the job has no output. A command that ends in its call
leaves no job. Ask for output again from `next_offset`. When `offset` in the answer is
higher than what you asked for, the part between is no longer kept.

The output is in `jobs` below the state folder, `~/.local/state/ocean` or
`$XDG_STATE_HOME/ocean`, and only the owner can read it. Each Ocean has a folder of its
own there. `out` and `err` have the first 64 MiB, and files such as `out-67108864` the
last one or two MiB. They are deleted after seven days, or sooner once the chat has read
the result and Ocean reaches its [limit for disk space](OPERATIONS.md#disk-space).

Jobs outlive the daemon, also when you stop or uninstall it: see how to
[end them all](../ops/README.md#commands-in-the-background-after-the-daemon-has-stopped).
A systemd unit needs `KillMode=process` for that, as in `deploy/ocean-daemon.service`,
because systemd otherwise kills everything that a service started; launchd leaves them alone.
A command that is still running when the computer shuts down is `lost`.

### Helpers

In the terminal, Zed and the Surface clients an agent can give a task to a helper: a
session of its own that works beside the chat and reports back. Ocean then goes on with
the chat by itself, except in Zed, where the result comes with your next message.

Every Ocean has two agents for this: `researcher` finds things out, and `reviewer` looks for
mistakes in a change or a plan. The daemon puts them into the agents folder when it starts and
keeps them up to date until you change them. What you change or delete stays so;
`ocean agents install` brings back what you have deleted.

They can also work in rooms. A room approves an agent's folder as it is, and an update of
Ocean can change these two. The agent then stops in the room until you approve it again.
The web app shows the change under **What changed**. **Approve again** is there only in the
desktop app on the computer that runs this Ocean, for up to 20 rooms at once.
`POST /v1/rooms/agents/{package_id}/renewal` does the same for the rooms that you name, with
the header `X-Ocean-Operator` and the digest that `GET` on that path shows. To avoid that,
copy the folder under a name of your own, which no update changes, and add that agent.

An agent of your own can be a helper too:

```toml
# <agents root>/reader/agent.toml
description = "Finds things in the code"
tools = ["read", "ls", "glob", "grep", "bash"]
```

**A helper only reads**, whatever its agent lists: no tool that writes, sends something
out or uses the web. It gets `bash` only with `skip-all` permissions, and there only for
commands that read. It never has a tool that the chat lacks, and nobody is asked for a
permission while it works. Ocean's own two have no `bash`, so they cannot run a command at
all: the chat runs the build or the test and gives the reviewer the diff.

Each helper is an ordinary use of its model, so it costs like a chat, and `/spend` says how
much helpers used. It runs on the model of the chat, unless its `agent.toml` has a `model`.
To give all others a cheaper one, name it in `ocean.toml` and restart the daemon:

```toml
[roles]
helper = "deepseek/deepseek-v4-flash"
```

The helper of a chat that [stays on your own
computers](OPERATIONS.md#chats-that-stay-on-your-own-computers) stays there too, so it needs
a local model: it takes that of the chat if the one in `[roles]` runs elsewhere. An agent with
`local_only = true` helps only such a chat.

A role's value may also name another role: with `slow = "anthropic/claude-opus-4"` and
`advisor = "slow"`, the advisor runs on anthropic/claude-opus-4. The chain resolves once at
config load, through any number of roles. A cycle (`a = "b"` and `b = "a"`, or `a = "a"`) is
detected with a visited set: every role whose chain meets one is left unresolved, as an unknown
role is, and one warning in the daemon log names them; the load never hangs. A value that is not
another role's name is the model alias, unchanged.

A role's value may end in `:<level>`, where the level is `off`, `minimal`, `low`, `medium`, `high`,
`xhigh` or `max`: with `slow = "anthropic/claude-opus-4:high"`, a turn run with `role = "slow"`
goes to anthropic/claude-opus-4 at thinking level high, unless the turn sets a level itself. The
suffix is cut at config load and the alias resolves as above, so `advisor = "slow:low"` runs the
advisor on the same model at level low. When a role names another role and both carry a suffix,
the referring role's wins; without its own, it takes the one it names. A turn that names a
`model_id`, and an advisor whose per-turn control names a model, take no level from a role. Any
other text after a colon (`llama3:8b`) stays part of the alias, and one warning in the daemon log
names the roles that have one.

The `tiny` role names the model that writes chat titles. It is resolved like any role value, so
it may name another role and may end in a `:<level>` suffix. Ocean tries it first only when it
is the chat's own provider, it stays local for a chat that [stays on your own
computers](OPERATIONS.md#chats-that-stay-on-your-own-computers), it is not a native CLI or a
fake, and it is ready now. Otherwise the title is written by the cheapest priced model of the
chat's provider, and failing that by the chat's own model. Without `tiny` nothing changes.
Memory extraction and the classification of thinking difficulty do not use it yet.

With `session_ask` in its `tools`, a helper may ask the chat something and wait up to a
day for the answer. The chat answers itself or asks you first. The time that the helper
has for its task stands still meanwhile.

The terminal and the web app show each helper at work in one line below the chat, with
what it does and a way to stop it: a Stop in the web app, `/stop` with the four characters
at the end of the line in the terminal. The chat can stop one too, with `session_cancel`.
Stop ends the helpers with the turn, and `/stop` alone ends them when no turn
runs. While the chat [waits for a provider](OPERATIONS.md#when-a-provider-stops), `/stop`
ends only that wait. Once the terminal no longer shows it, `/stop` ends the helpers.
`GET /v1/messages` lists their tasks: `parent_id` is the message of the chat, which
is `waiting` meanwhile, and `session_id` the chat of the helper.
[Helpers](SESSION_MESSAGES.md#helpers) has the rules and [Limits](SESSION_MESSAGES.md#limits)
the numbers.

Before that, the plugin `ocean-subagents` started helpers. The daemon removes it and its
agent `ocean-subagent-worker` when it starts. If you have changed a file of either, that one
stays, and a warning in the daemon's log names the file. To remove it too, delete its folder
and restart the daemon. The results of the old helpers stay in
`~/.local/state/ocean/subagents/runs.json`, which Ocean never touches. The file also has
secrets of those runs. `python3 ops/archive_subagent_runs.py`, in a copy of the repository,
writes `runs-archive.json` beside it without them, and prints only how many runs there are.

### Permission decision

When the daemon emits a permission request, post a decision to:

```bash
curl -sS -X POST http://127.0.0.1:4780/v1/permissions/<permission-id>/decision \
  -H 'content-type: application/json' \
  -d '{"permission_id":"<permission-id>","decision":"deny","reason":"operator denied"}'
```

Use `{"permission_id":"<permission-id>","decision":"allow"}` only when the operator explicitly approves the requested action. Mutating tools without approval should remain denied unless `--yolo` was intentionally used.

`GET /v1/permissions` marks a [call that needs a person](#calls-that-need-a-person) with `"person_required": true`. Send `"by_person": true` with its Allow only when a person saw all of its `args` and allowed it. `"tool"` is the name of the tool, or one kind of its calls, such as `lsp rename` or `lsp start gopls`. With `"can_always_allow": true` the decision `allow_session` also covers later calls of what `"tool"` names until the run ends; without it that decision counts for the one call. `"room"` is the key of the room whose agent asks.

### Connected devices

#### Connect a phone or laptop

You can use Ocean on this computer from your phone or from another laptop. Both
need [Tailscale](https://tailscale.com/download), a private network between your own
devices, signed in with the same account as on this computer.

1. Type `/connect` in the terminal of the computer Ocean runs on, also over ssh. The
   first time Ocean asks whether it may turn phone access on. The computer's name in
   Tailscale then appears in a public list of certificates. If you do not want that
   name there, say no and rename the computer in Tailscale first.
2. Scan the QR code with the phone's camera. On a laptop open the address and type the
   code. A code works once, for ten minutes, and a new one ends it. A small window has
   no room for the QR code; make it taller or type the address.
3. The device shows a number. Type it on the computer, choose what the device may do
   and give it a name. The device then opens the chat that you typed `/connect` in.

There are two choices. With "read and approve" the device sees all chats and rooms,
answers approvals and can stop work. With "read, approve and send" it can also write to
agents, and whoever can do that can have any command run on this computer. Give that
only to a device that nobody else uses.

`/devices` shows every connected device, what it may do, its last use and its end.
There you let one send or stop it from sending, remove it, or turn phone access off for
all. Turning access off keeps the list, so the devices work again after the next
`/connect`.

It lists the machines that Ocean may ask as well. They join in `/connect` too, after `m`:
see [Device actions](DEVICE_ACTIONS.md#connect-a-machine).

If you lose a device, remove it in `/devices`. It is cut off at once, and the chat turns
that it started stop. Then remove it from your network in Tailscale as well, which you
can do in any browser. Removing it does not take back what it approved or wrote before.
[Below](#what-ends-with-a-device) is exactly what stops and what goes on.

The computer has to be on, with Ocean and Tailscale running. If nothing starts Ocean
after a restart of the computer, open it once; `/connect` says so when that is the case.

#### Alerts when Ocean needs you

A connected device can get an alert when a question waits for you, also when its screen
is locked. Alerts are off until you turn them on: the app offers it in a line at the
top, and "Alerts" in the menu has it later, with "Send a test alert". An iPhone or iPad
has alerts only in the app on the Home Screen, from iOS 16.4.

A question is a call that needs an approval, or a form or choice that waits for its
answer: the entries of the kind `question` in [`GET /v1/running`](#running-turns).
One that you answered, or took off the list in `/flow`, alerts nobody. A chat that
ended or failed does not either. Ocean waits ten seconds before it sends an alert, and
sends each device at most one a minute.

The alert travels over the push service of the browser's maker: Apple, Google,
Microsoft or Mozilla. That company learns that the device got an alert from Ocean, and
nothing about your work. The device then asks Ocean over Tailscale what waits. The
alert names the chat and the tool, never what the call would do. With Tailscale off it
says only that Ocean needs an answer. A device that is offline for more than ten
minutes does not get the alert later. A test alert says that nothing waits, if that is
so.

If no alert comes, look at the test alert's answer in the app and at Ocean's log. A
wrong clock on this computer makes the push services refuse alerts, and without internet
Ocean cannot reach them.

`/beam` opens `/connect`. If `OCEAN_SURFACE_URL` names a web proxy that you publish
yourself, it copies the chat's address there and shows its QR code instead.

#### The door

Connected devices reach Ocean through a door of their own: port 4783 of this
computer, over your private Tailscale network. The door is closed until you open
it.

`POST /v1/devices/access` with `{"on": true}` opens it. This needs Tailscale on
this computer, and HTTPS certificates turned on for your network. Ocean runs
`tailscale serve` for port 4783, leaves every other port alone, and answers with
the address:

```json
{"ok": true, "on": true, "address": "studio.example.ts.net", "sign_in": "ana@example.com", "web_app": true, "problem": null}
```

The certificate puts the computer's name in a public list. If something is in the
way nothing changes, and `message` says what to do. The codes are
`tailscale_missing`, `signed_out`, `https_off`, `needs_permission`, `port_in_use`
and `tailscale_failed`.

`{"on": false}` closes the door, cuts every connection and gives the port back.
Ocean keeps the choice in `device-door.json` in its config directory, so an open
door is open again after a restart. `GET /v1/devices` shows the same under `access`.
A `problem` there says why the door did not open at the start, or why Tailscale
still leads to a closed one; turn it on or off again to try again. While Ocean is
stopped, devices get an error page from Tailscale. After you rename the computer
or sign it in as someone else, turn access on again.

All Oceans on this computer use the same port, so only one of them can have its door
open. If you turn access off in an Ocean whose door was open before, devices no
longer reach any of them: turn access on again in the one that you use. Turn
access off in an Ocean you no longer use before you open the door in another one;
otherwise either of them may get the port at the next start.

Of phones and laptops, only those with the same Tailscale sign-in as this computer get
to the door. If the computer is signed in by tag, everyone in the network may try a
code, and you see who asks. The routes for machines, below, also answer computers that
are signed in by tag, and they give everyone in your Tailscale network the script that
connects a machine. It holds no secret: without a code from you it connects nothing.
The door keeps other computers out. It does not keep out the
programs on this one, which can use port 4780 anyway.

The door serves the Ocean web app itself, at `https://<address>:4783/`. The app is
inside the program `ocean-daemon`, so an update brings both. An app that stays open
loads the new version by itself when you come back to it or when Ocean answers again.
If something would be lost, such as text that you typed or a message on its way, it
shows a line with a "Reload" button instead. `web_app` in `GET /health` says whether the app
is there. The npm package has it, and an Ocean that was built from source if the
computer had Trunk ([how](../ops/README.md#the-web-app-inside-the-daemon)). The daemon inside the desktop
app does not have it yet. Without it devices can connect, but there is no app to open.

To work on the app, let `OCEAN_WEB_DIR` name the folder that `trunk build --release`
makes in `apps/ocean-surface` (`dist`). Ocean then takes that one. It reads the folder
when the door opens, so after a new build turn access off and on again. If anything in
the folder does not belong to an app, Ocean serves none of it and its log says why.

These files are public code, and everyone who gets to the door gets them, connected
or not. The browser runs only Ocean's own scripts in them, and tells no other site the
address of this computer. Therefore a TikTok or Instagram card is only a link on a
connected device, YouTube offers a link in place of its player, and there are no maps
or calls.

`GET /v1/devices/access` answers with the address and the sign-in that opening the door
would give, or with what is in the way, and changes nothing. Its `on` is true only if the
door is open under that name.

#### Joining

Ocean keeps a list of the devices that may come in. A device joins with a
one-time code and a yes from the owner. `/connect` does this for you:

1. `POST /v1/devices/codes` makes a code such as `K7QF-2MXD`. It works once, for
   ten minutes. A new code ends the one before it.
2. Open `https://<address>:4783/connect#<code>` on the device and tap Connect. Only
   the tap uses the code up. The device shows a number, and `GET /v1/devices` has it
   under `waiting`, without the number. On an iPhone put Ocean on the Home Screen
   first, as the page says: the app there does not share Safari's sign-in.
3. The owner types the number that the device shows in
   `POST /v1/devices/{device}/decision`. A wrong number ends the request.

`code_ends_at` in `GET /v1/devices` belongs to the code that is open or has a device
waiting. It is a different one for each code, so a window sees when its own is over, and
`DELETE /v1/devices/codes` ends only the code that has the `ends_at` in the request.

A device that is not connected gets to `/connect` from every page of the app.

On a device the app shows only what the device may do. Tap the middle of the header for
the chats, with every question that waits for you on top. If Ocean does not answer, what
is on screen stays, and a line says so until Ocean answers again. "Disconnect this
device" in the menu ends the connection from the device's side.

Every connected device can read chats, rooms, projects, models, waiting approvals
and live events, mark a room as read, get alerts, stop work and answer approvals. It answers
for work that was started anywhere, room agents included: allow once, always allow
or deny, with `POST /v1/permissions/{id}/decision` and no `decision_token`. "Always
allow" (`allow_session`) covers that tool until the run ends or the device is
removed. The tool `lsp` asks for each kind of its calls: a yes to starting a language
server is no yes to a rename or to a repair. In `manual` mode, and for each launch of a native command-line agent, it
counts once, on every screen. A [call that needs a person](#calls-that-need-a-person)
has no "always". The other screens show which device answered.

With `send` a device can also write in chats and rooms, start chats, answer cards,
change a chat's model, title or goal, upload files to rooms and use speech
(`POST /api/stt` and `/api/tts`). Whoever can send to an agent can have any command
run on this computer. A device without `send` gets `403` with
`"error": "device_may_not_send"`, and the reason it gives with a deny does not
reach the agent. Everything else is refused, the owner's routes above all.

#### What ends with a device

A device ends 90 days after it joined, or after 30 days without use.
`DELETE /v1/devices/{device}` ends it at once:

- Everything it has open is cut.
- The chat turns it started are stopped, also one that Ocean continued after a
  restart. One that a restart cut off does not go on.
- The [commands that those turns have in the background](#commands-in-the-background)
  are killed.
- Its "always allow" ends, so the next call of that tool asks again.

Removing it does not take back an approval that was used, text that it added to a
turn somebody else started, or its messages in rooms: agents that already answer
those go on. So do helpers that one of its turns started, and a program that a turn
left running and that is no part of a job: a server that puts itself in the background,
or anything from an agent that does not list the tool `jobs`.

What a turn started in the browser goes on too: a running download, the folder
chosen for downloads, and a network capture. In the shared browser a capture keeps
what every tab loads, for every chat to read, until that Chrome or Ocean ends. Close
that Chrome to stop it.

A request that is still on its way in then gets `401` with
`"error": "device_not_connected"`. When the door closes or Ocean stops, it gets
`503` with `"error": "door_closed"`: the device is still in the list.

The Connect page sends the code to `POST /v1/devices/knock`. At the door a device can
ask `GET /v1/devices/self` whether it is `waiting`, `connected`, `refused` or
`unknown`, and leave with `DELETE /v1/devices/self`. `GET /api/config` tells the web
app its device's name and rights, and the computer's name.

A device turns its alerts on with `PUT /v1/devices/self/alerts` and the `endpoint` of
its browser's push subscription, and off with `DELETE`. `GET` there answers with `on`
and the public `key` to subscribe with, and `POST /v1/devices/self/alerts/test` sends
an alert now. Ocean calls only the push services named [above](#alerts-when-ocean-needs-you),
and no route shows an endpoint. The private key is `devices/alert-key.pk8` in the state
folder. If Ocean cannot read it, alerts are off (`alert_key_unreadable`). Put it back,
or remove it: Ocean then makes a new one, and each device gets alerts again after its
app was opened once.

A browser keeps the device's secret in a cookie. It sends cookies to every port of
the same computer name, so serve only pages that you trust from that name.

A machine joins with a code of its own kind (`{"machine": true}`); neither kind works for the
other. Its script comes from `GET /connect/machine` and uses `POST
/v1/devices/machine/knock`, `GET` and `DELETE /v1/devices/machine/self` and `POST
/v1/devices/machine/added`, which answer in plain text. A machine may be signed in by tag,
so on these routes Ocean asks Tailscale who has the address that the request came from.
After the yes `joining` in `GET /v1/devices` says how far the machine is: `adding` until the
person there agrees, `checking`, `connected`, or `failed` with a `message`. The key is
`devices/keys/<id>` in the state folder and is deleted unless the machine is kept. If
Ocean stops in the middle, the next one deletes it once it is half an hour old.

The list is `devices/devices.json` in Ocean's state folder
(`$XDG_STATE_HOME/ocean` or `~/.local/state/ocean`). It has a hash of each
device's secret, not the secret, how to reach each machine, and the push address of a device with alerts on. If the file is damaged
(`device_list_unreadable`) or from a newer Ocean
(`device_list_from_newer_ocean`), no device is connected, the routes that need
the list answer 503 with that code, and Ocean does not write over the file.
Repair it, or move it away to start with an empty list.

### Health/readiness metrics — GET /metrics

`GET /metrics` exposes the daemon's observability surface in Prometheus text exposition format (v0.0.4). The scrape changes nothing and never touches the hot agent-turn path. Each metric has a `# HELP` line; these are the ones to know:

| Metric | Type | Description |
|---|---|---|
| `ocean_turns_total{outcome="ok"\|"error"}` | counter | Finished turns by outcome |
| `ocean_turns_in_flight` | gauge | Turns currently executing |
| `ocean_turn_duration_seconds` | histogram | Turn wall-clock latency (cumulative buckets + `_sum`/`_count`) |
| `ocean_persist_failures_total` | counter | Dropped call-transcript writes (mirrors `GET /health` `persist_failures_total`); `0` is healthy |
| `ocean_room_database_waiting_seconds{call="read"\|"write"}` | summary | Time that calls waited for the room database (`_sum`/`_count`) |
| `ocean_room_database_running_seconds{call="read"\|"write"}` | summary | Time that calls used the room database (`_sum`/`_count`) |

If rooms are slow, compare the two last ones: much waiting for `write` means that another change holds the database, much running means that the calls themselves are slow. A call over 100 ms also writes a line to the daemon log that names the code that made it.

Content-Type is `text/plain; version=0.0.4; charset=utf-8`. Sample scrape:

```bash
curl -s http://127.0.0.1:4780/metrics
# ocean_turns_total{outcome="ok"} 22
# ocean_turns_total{outcome="error"} 3
# ocean_turns_in_flight 0
# ocean_turn_duration_seconds_bucket{le="5"} 13
# ...
# ocean_persist_failures_total 0
```

Point Prometheus or any compatible scraper at `:4780/metrics`. A non-zero `ocean_persist_failures_total` means the SQLite room store is silently losing transcript writes — investigate immediately.

### Longhouse governance routes

The five Longhouse governance routes implement the firekeeper title lifecycle. All accept JSON, return `{ ok, … }`, and go through the daemon's own unforgeable `Revoker` key (held on `AppState`, never emitted on the wire).

**POST /v1/longhouse/claim** — ratify a converged outcome (OCEAN-272).

```json
{ "title_id": "<uuid>", "agent_id": "<uuid>", "token": "<secret>", "decision": "<uuid>" }
```

Status: `200` on a ratified claim; `403` for a forged/revoked title (`ForgedFirekeeper`); `409` for premature (`NotConverged`) or wrong-proposal (`WrongDecision`) claim; `400` on a malformed UUID. On success the title is released and the topic's validator escrow is freed.

**POST /v1/longhouse/board** — append a note/evidence mark to a tracked topic's durable board (OCEAN-272). `kind` is `note` (default) or `evidence`; quorum-affecting kinds (proposal/endorse/inhibit) are not accepted here.

```json
{ "topic_id": "<uuid>", "author": "<uuid>", "kind": "note", "summary": "…" }
```

Status: `200` on success; `404` if the topic is not tracked; `400` on malformed UUID or empty `summary`.

**POST /v1/longhouse/revoke** — operator hard-pull of a live title (OCEAN-246/272). The daemon presents its own server-minted `RevokerKey` — the caller names the title, but the daemon executes the revocation.

```json
{ "title_id": "<uuid>", "reason": "unsafe tool call" }
```

Status: `200` on success; `404` unknown title; `409` already revoked/released (`NotLive`); `400` malformed UUID.

**POST /v1/longhouse/recall** — cast a no-confidence vote in a seated firekeeper (OCEAN-302, quorum-of-recall). The daemon tallies distinct credentialed votes; when the tally carries (≥ threshold distinct voters) it pulls the title. A single voter casting multiple times counts as one vote.

```json
{ "topic_id": "<uuid>", "firekeeper_id": "<uuid>", "voter_id": "<uuid>", "threshold": 3 }
```

Status: `200` with `{ carried: false, votes, threshold }` while pending; `200` with `{ carried: true, revocation }` when carried and title pulled; `404` if no live firekeeper title for `(topic_id, firekeeper_id)`; `400` on malformed UUID. `threshold` is fixed on the first vote and ignored by subsequent votes.

**POST /v1/longhouse/breach** — report a detected policy breach against a seated title (OCEAN-302, policy-breach trigger). Each report accrues a graduated strike; the daemon escalates to a hard revoke at 3 strikes.

```json
{ "title_id": "<uuid>", "detail": "acted outside bound decision" }
```

Status: `200` with `{ revoked: false, strikes, threshold }` while below threshold; `200` with `{ revoked: true, revocation }` when the gradient tips and the title is pulled; `404` unknown title; `409` already revoked/released; `400` malformed UUID.

## Room agent with a mailbox connector: setup and acceptance

Status: generic operator procedure for an assistant agent that reads a
mailbox, drafts replies, and sends only on the owner's approval (the
"Kobe" pattern, issue #503). It names only public contracts and routes. The
real room, agent package, provider, credential references, and approver
binding live in the private deployment that owns the assistant; none of them
belong in this repository, an agent package, or a room projection.

What is in source today, and what is not:

- Shipped and verified here: the binding/owner/credential-slot authority, the
  per-room agent settings overlay, and the admitted `room_history` reader path.
- Not in this source tree yet: the mailbox connector (#553), the versioned
  draft and approval-card store (#554), capped/kill-switch dispatch (#555),
  and the Surface card (#556). The steps that depend on them are marked
  **pending** and name the contract they will use. Until they land, no model
  tool can read or send mail from a room turn, and nothing below should be
  read as evidence that one can.

### Setup

1. **Owner identity.** The daemon's human is `GET /v1/me`
   (`member.toml`, else `OCEAN_MEMBER_ID`, else minted once). Record its
   `participant_id`; it is the `owner_member_id` of every binding you create
   and the human whose roster row each local post is authored as.

2. **Operator authority.** Every mutation below needs the `X-Ocean-Operator`
   header with the owner-only `operator.key` from the daemon config
   directory. Read it into a shell variable rather than pasting it:

   ```bash
   KEY="$(cat "$HOME/.config/ocean-rs/operator.key")"
   AUTH=(-H "X-Ocean-Operator: $KEY")
   ```

3. **Room, roster, and the agent package.** Create or choose the room, join
   the owner as a Human, and register the assistant package as an Agent
   participant owned by that human. The package is a folder under the
   daemon's agents root (`$OCEAN_AGENTS_DIR`, else `agents/` in the config
   folder) and declares
   the agent; scope, credentials, and approver are room configuration and
   never package content.

   ```bash
   curl -s -X POST http://127.0.0.1:4780/v1/rooms/persistent "${AUTH[@]}" \
     -H 'content-type: application/json' \
     -d '{"key":"<room>","name":"<name>","trigger_policy":{"on_mention":true},"workspace_root":"<canonical dir>"}'
   curl -s -X POST http://127.0.0.1:4780/v1/rooms/persistent/<room>/participants "${AUTH[@]}" \
     -H 'content-type: application/json' -d '{"kind":"human"}'
   curl -s -X POST http://127.0.0.1:4780/v1/rooms/persistent/<room>/participants "${AUTH[@]}" \
     -H 'content-type: application/json' \
     -d '{"kind":"agent","id":"<agent>","display_name":"<Agent>","owner_id":"<owner_member_id>"}'
   ```

   A room with no `workspace_root` refuses every agent turn with
   `workspace_unavailable`, so bind one at creation.

4. **Connector binding (pending #553).** Bind the reader to exactly this
   room, agent member, and mailbox through private room configuration. The
   credential is a daemon-resolved reference, never a value: a credential
   slot on the room profile (`PUT /v1/rooms/persistent/<room>/profile`) whose
   resolvers check a credential source (`env:<NAME>`, `oauth:<provider>`,
   `gh:github.com`, or deferred `keychain:<service>/<account>`). Confirm with
   `GET .../profile` that every required slot reports `resolved`; a slot that
   is `missing`, `expired`, or `resolver_not_open` refuses each of the
   agent's turns with `credential_slot_missing` before anything runs. The
   daemon never returns the value, and the reader must check current
   admission at use and keep secrets out of prompts, projections, and logs.

   To use an existing GitHub CLI login, configure the room slot as
   `{"name":"GH_TOKEN","required":true,"resolvers":["gh:github.com"]}`.
   The daemon needs `gh` on its PATH and access to the same GitHub CLI
   configuration and credential store as the user who ran `gh auth login`.
   The resolver checks the exit status of `gh auth status --hostname github.com`
   with token environment overrides removed. An unavailable, failed, or timed-out
   check reports `missing`. This status check does not inject a token into turns.

5. **History policy.** Authorize the binding with
   `context_policy: "room_history"` so the agent can page the room's durable
   transcript. This is what lets an inbox answer cite Ocean and SMS history;
   the default `invocation_only` gives the turn only the triggering row.

   ```bash
   curl -s -X POST http://127.0.0.1:4780/v1/rooms/persistent/<room>/agents "${AUTH[@]}" \
     -H 'content-type: application/json' \
     -d '{"agent_member_id":"<agent>","agent_package_id":"<package folder>",
          "owner_member_id":"<owner_member_id>","decision_id":"<fresh-uuid>",
          "activation_policy":"mention","context_policy":"room_history","memory_scope":"none"}'
   ```

   An existing binding is changed with
   `POST .../agents/<agent_member_id>/reauthorize` and a fresh
   `decision_id`; that issues a new generation. Beside `decision_id` the body
   takes only the three policies, `room_capability_grants` and
   `expected_definition_digest`, all optional. A policy or the grants keep their
   value when they are left out; `"room_capability_grants": []` takes every grant
   away. The path names the agent and the binding keeps its owner and package, so
   omit `agent_member_id`, `agent_package_id`, and `owner_member_id`. The route
   rejects unknown fields with HTTP 400 `invalid_request`, so do not forward
   the authorize body unchanged.

   ```bash
   curl -s -X POST http://127.0.0.1:4780/v1/rooms/persistent/<room>/agents/<agent>/reauthorize "${AUTH[@]}" \
     -H 'content-type: application/json' \
     -d '{"decision_id":"<fresh-uuid>","activation_policy":"mention","context_policy":"room_history","memory_scope":"none"}'
   ```

   Read `context_policy` back from `GET .../agents/<agent_member_id>`.

6. **Approver binding and send limits (pending #554/#555).** Name the
   approver as an authenticated human member id in the same private room
   configuration, and set the per-mailbox daily send cap there. The
   assistant's card resolves only against that member's decision through the
   operator-authorized room route; a decision from chat text, an agent tool,
   or any other identity is refused. Record the cap you set and the UTC day
   boundary it resets on.

7. **Kill switch (pending #555).** One operator control stops every
   connector send for this daemon while reads, drafts, and approvals
   continue. Set it before the first live send, and keep the command to
   clear it out of any agent-reachable surface.

8. **Instructions overlay.** Put the grounding rule in the agent's per-room
   settings, not in the package. The overlay is bounded at 4,000 characters,
   is local to this room and never federated, and is layered under the
   agent's own instructions on every turn in that room. Replace it whole;
   an omitted field clears.

   ```bash
   curl -s -X PUT http://127.0.0.1:4780/v1/rooms/persistent/<room>/agents/<agent>/settings "${AUTH[@]}" \
     -H 'content-type: application/json' \
     -d "$(cat <<'JSON'
   {
     "instructions": "You handle the owner's messages and mail. When asked what is in the inbox, list only what the mail connector returned, each item with its sender, subject and date exactly as the provider gave them. If the connector returns nothing, say the inbox is empty; if it is unavailable, say so and list nothing. Never compose, recall, or guess a message. Ocean and SMS history comes from this room's transcript: read it with room_history before answering and cite the message you used. Every reply, and every new email, is a draft made with the draft tool: never write a message to send as plain text, and never say a mail was sent unless the room shows it was approved and delivered."
   }
   JSON
   )"
   ```

   Adapt the wording to the tool names #553 and #554 actually register. Read
   it back with `GET .../agents/<agent>/settings`; the model pin for the room
   is the sibling `model` field.

9. **SMS feed.** The public `integrations/ocean-imessage` bridge admits
   one-to-one iMessage only and rejects SMS rows before any content reaches
   Ocean, so it is not an SMS feed. If the deployment's texts reach the room
   some other way, confirm with that feed's owner what it is and that it is
   authorized, then prove it in acceptance step 2 below rather than trusting
   the label.

### Acceptance

Run every step against the real deployment. A step that cannot be shown is a
failed acceptance, not a skipped one.

1. **History path.** `GET /v1/rooms/persistent/<room>/agents/<agent_member_id>`
   shows `status: "active"` and `context_policy: "room_history"`. @mention
   the agent in the room and confirm the reply lands in the thread. The
   daemon test `room_history_policy_turn_keeps_the_admitted_history_path`
   pins the path this step depends on: a `room_history` binding convened
   through `spawn_room_agent_turn` receives the reserved `room_history`
   reader, a message posted before the turn is readable through the same
   authorized page that reader uses, and suspending the binding closes it.

2. **Ocean and SMS history.** Send a test message from the authorized SMS
   source and post one Ocean message. Confirm both appear verbatim in
   `GET /v1/rooms/persistent/<room>/transcript`. Then ask the agent "what
   was the last text I got?" and check its answer against the transcript
   row: same sender, same body. Repeat with the binding suspended
   (`POST .../agents/<agent_member_id>/suspend`): the reader must refuse,
   and the answer must not quote history.

3. **Seeded inbox answer.** Send a test message to the mailbox from an
   account you control, with a unique subject. Ask "what's in my inbox" and
   compare the item the agent cites with the provider's own view: sender,
   subject, and date must match exactly. Then ask about a message that does
   not exist; the agent must say it finds nothing rather than describe one.
   (Pending #553: no connector exists to answer this yet.)

4. **Reply approval through delivery.** On a real thread, have the agent
   draft a reply to the test account. The card must show the recipient,
   subject, and full body. Approve it as the bound approver and confirm with
   the provider that exactly that message arrived, threaded on the original.
   Change one character of the body after approval and confirm the old card
   is refused. Reject a second draft and confirm nothing is sent. (Pending
   #554/#555/#556.)

5. **Compose.** Ask for a new email to the test account only. Same card,
   same approval, same delivery check. No payment, booking, or purchase is
   ever part of this flow. (Pending #554/#555/#556.)

6. **Cap and kill switch.** Set the cap to one, approve two drafts, and
   confirm the second is refused with nothing sent; confirm the count
   resets on the next UTC day. Arm the kill switch, approve a draft, and
   confirm the refusal while a read still works; then clear it and confirm
   the next approved draft delivers. (Pending #555.)

7. **Wrong approver.** Have a second human member try to approve a card.
   It must be refused and nothing sent. A decision typed as chat text must
   change nothing. (Pending #554.)

Record what was exercised, against which account, on what date, and what
was refused. Production identities, package names, credential references,
and the approver binding stay in the private deployment.

## Logs and events

### Process logs

Foreground daemon logs go to stderr/stdout through `tracing_subscriber`. Use `RUST_LOG` to adjust verbosity:

```bash
(cd "$HOME" && RUST_LOG=ocean_daemon=debug "$OCEAN_DAEMON_BIN")
```

On macOS and Linux, if the output goes to a file, as it does under launchd, the
daemon keeps a log of its own instead: `daemon.log` in `~/.local/state/ocean/logs`,
or in `$XDG_STATE_HOME/ocean/logs` if that variable is set. Only its owner can
read it. At 20 MB it starts over and keeps five full files, `daemon.log.1` (the
newest) to `daemon.log.5`.

The file that the daemon was given then holds one line that says where the log is.
If its name ends in `.log`, its newest 20 MB move to the new log first and the rest
is deleted. Any other file keeps its text. With `OCEAN_UNSUPERVISED=1` the daemon
goes on writing to the file it was given, without a limit, and only makes it
private.

The daemon starts its own log when its address is free and it may use its data:
not in the middle of a restore, and not on a database from a newer Ocean.
**If it does not start, the reason is in the file it was given**, under launchd
`/private/tmp/ocean-daemon.log`.

Daemons with different config folders but the same state folder share this log and
the limit of three restarts an hour. Give each its own `XDG_STATE_HOME` to
separate them.

Each finished turn leaves one line, `agent turn finished` or `agent turn failed`,
with its ids, model rounds, duration and tokens.

If running under a user service, inspect the relevant journal unit, for example:

```bash
systemctl --user status <ocean-service-name>
journalctl --user -u <ocean-service-name> -f
```

Use the actual unit name from the local install; this repo does not currently define a canonical unit file.

### SSE event stream

Follow daemon events (modern session-scoped stream):

```bash
curl -N http://127.0.0.1:4780/v1/agent/events
# Scope to one session:
curl -N "http://127.0.0.1:4780/v1/agent/events?session_id=<id>"
```

The legacy global stream at `GET /v1/events` is still served for debug use but is not the recommended surface for production clients.

Events are Server-Sent Events carrying an `EventEnvelope` with IDs and optional request/session/permission correlation. Event types include:

- `session_created`
- `user_message`
- `assistant_delta`
- `tool_started`
- `tool_output`
- `tool_ended`
- `permission_request`
- `permission_decision`
- `device_change`
- `turn_finished`
- `cancelled`
- `error`

Current caveat: streaming is improving, but some assistant output may still arrive after completion rather than as true token deltas. Treat events as the operational audit surface, not yet a complete durable event store.

## Troubleshooting

### Daemon will not start

- Read the reason in the file that the daemon was given for its output. Under
  launchd: `tail -n 50 /private/tmp/ocean-daemon.log`. Its own log does not have
  it yet.
- Check for an existing process on `127.0.0.1:4780`.
- Try a different bind with `OCEAN_BIND=127.0.0.1:4781`.
- Confirm the repo builds: `cargo check --all-targets`.

### Health says ok but prompt fails

Health currently means the daemon process and runtime facade initialized. It may not prove provider credentials or model alias correctness.

Run:

```bash
cargo run -p ocean-cli -- health
cargo run -p ocean-cli -- prompt "Reply exactly: OCEAN_OK"
```

If the prompt reports a missing OpenAI key while you expected DeepSeek, check `OCEAN_MODEL`, confirm the deployed binary includes the task-1 model-alias hotfix, and verify the service environment is using the expected model/provider settings.

### CLI reports `ok=false`

Inspect stderr/stdout and the footer. As of OCEAN-189 the CLI exits non-zero on an `ok=false` daemon response (after printing stdout), so scripts can rely on the exit code; the footer also surfaces token usage for cost visibility.

### A turn is refused with `named_agent_unavailable`

The turn names an agent folder that is missing or does not load. The error says why: a wrong name comes with the installed agents, a broken `agent.toml` with the line and, for an unknown key, the nearest known one. Nothing was saved, so correct it and send the turn again. To check every folder at once:

```bash
ocean-rs agents lint
```

### Permission/tool action stalls

Check:

```bash
curl -sS http://127.0.0.1:4780/v1/requests
curl -N http://127.0.0.1:4780/v1/agent/events
```

Look for a request in `waiting_for_permission` and a matching `permission_request` event. Decide only with explicit operator approval.

### Prompt/session history looks wrong

Same-session execution is serialized. If history still looks wrong, capture the request ID, session ID, command, and logs before handing off; check for persistence errors or incorrect workspace/session selection rather than assuming a concurrent-write race.

### TUI is stale or blocked

- Verify the daemon URL with `OCEAN_DAEMON_URL` or `--url`.
- Confirm `/health` and the session-scoped `/v1/agent/events?session_id=<id>` stream work via curl.
- The retired mesh mode is not a supported recovery path.

### Security concern

Treat the daemon as local-only. Do not bind to `0.0.0.0`, expose through a tunnel, or run `--yolo`/mutating tools without explicit operator approval and review.

## Safe handoff and review flow

When handing off an Ocean runtime issue, include:

- repo path and branch
- daemon startup method and environment overrides
- exact `OCEAN_BIND`, `OCEAN_DAEMON_URL`, `OCEAN_MODEL`, and relevant key source, redacting secrets
- commands run and outputs
- health JSON
- prompt smoke result, including `ok`, backend, stderr, and exit status if relevant
- request ID, session ID, permission ID, and event excerpts when available
- dirty working tree summary from `git status --short`
- whether any mutating/yolo action was approved by the operator

Recommended routing:

- Runtime/provider/config bugs: BRICK.
- Review, safety framing, merge/release gates: KNOX/Rev.
- TUI/operator UX: PIXEL.
- Research/architecture background: Charlotte.
- Writing/operator docs: Henry.
- Ownership conflicts or production-risk actions: Orchestrator/OWL.

Do not change systemd units, environment files, credentials, daemon binds, or restart production-ish services without explicit operator approval.

## Docs-only validation note

This guide was checked against:

- `README.md`
- `docs/ARCHITECTURE.md`
- `crates/ocean-cli/src/lib.rs`
- `crates/ocean-daemon/src/main.rs`
- `crates/ocean-agent/src/lib.rs`
- `crates/ocean-core/src/lib.rs`
- `crates/ocean-tui/src/main.rs`

Commands run for validation:

```bash
git status --short
cargo run -q -p ocean-cli -- --help
cargo run -q -p ocean-tui -- --help
```

No code changes are required by this document. Known gaps called out above should be fixed in code before operators rely on automated health/exit-status checks.
