# ocean-protocol — Provider Wire Protocol

## Purpose

This crate owns the multi-provider LLM wire protocol layer for Anthropic, OpenAI, Gemini, and OpenAI-compatible providers.

## Ownership

- **Scope:** `crates/ocean-protocol/`
- **Parent contracts:** `../../AGENTS.md` and `../AGENTS.md`
- **Primary responsibilities:** provider request/response translation, streaming protocol handling, provider-specific wire compatibility

## Local Contracts

- `providers/hub.rs` owns the credential-free hub relay wire DTOs and the
  `ocean-hub` client. The client sends its hub key only as bearer auth,
  keeps the destination separate from the upstream API and base URL,
  parses bounded NDJSON events without following redirects, and treats EOF
  before `Done`/`Error` as a dropped stream. When the provider behind the hub
  refuses a request, the hub answers 502 with a `HubRefusal`: the `Failure` it
  read, and how many requests it sent if it gave up repeating them.
  `failure::classify` and the client read that body, so a refusal means the same
  on both sides. The provider's text and status never cross. A refusal inside a
  reply is the same `HubRefusal`, in the `error_message` of the `error` event. One
  with a `message` is the hub's own. `api` and `base_url` in the request are for hubs
  that do not yet resolve the model themselves.
  `max_attempts` in the request can lower the hub's own number of attempts. Verify with
  `cargo test -p ocean-protocol hub`.

- `call_tool.rs` defines `call_tool`, through which a model runs a tool that its
  request does not list, and reads its calls. `codex.rs` sends it, and no other
  tool, with `"strict": false`: OpenAI otherwise makes the schema strict, and a
  strict `arguments` without listed properties can only be `{}`. Gemini gets
  `arguments` as a string. Saved rows keep the name `call_tool`; whoever shows or
  examines them uses `with_targets`. Verify with
  `cargo test --locked -p ocean-protocol --lib call_tool`.

- `session_goal.rs` defines the frame of the session goal block that
  ocean-agent puts in user messages, and finds it for code that shortens or
  measures old messages. `providers/native_prompt.rs` (Antigravity, Grok and
  Cursor) uses it when only a removed message states the current goal, which
  takes a message sent into a running turn: its note about the removed messages
  then ends with that block. A block that does not fit beside the newest request
  is left out, and no message is dropped to make room for it. Verify
  `cargo test --locked -p ocean-protocol --lib goal`.

- `pictures.rs` keeps a request to a Claude model, on any route, within its picture
  limits: a side of at most 3,000 pixels once the request holds more than 20 pictures,
  those of earlier turns included, and 8,000 otherwise. `stream_simple` replaces a larger
  one with a note in the request alone, because Claude refuses the whole request and
  every later one of that chat. Verify with `cargo test -p ocean-protocol --lib pictures`.

- `failure.rs` is the one table of what a provider failure means.
  `Error::failure()` reads the error behind an exhausted request retry and
  returns a `FailureClass`, the stated reset and `wait_helps`. It looks at the
  documented codes in the JSON body (`error.code`, `error.type`,
  `error.details.error_code`, `error.metadata.error_type`, MiniMax
  `base_resp.status_code`, Google `QuotaFailure`), matched exactly, then at the
  HTTP status. A final refusal wins over a rate limit named before it. A named
  rate limit or overload counts only for a 429 or 5xx, because waiting does not
  repair a request refused with another 4xx. Text markers apply to a 429 that
  names no known code, and the login markers to any 400 or 403. The words of any
  other 403 decide nothing here, since it can quote the prompt; only
  `readiness.rs` reads them. A code for refused content (`Declined`) is final
  with any status.
  Request retry, `is_retryable_availability`, `RetryReason`,
  the agent's account pool and reroute reason, and the runtime's round retry
  read this table: add a new provider code here, with a row in its test, and
  nowhere else. A spent quota or balance and a model outside the plan are not
  retried on the same account. `wait_helps` is true for a rate limit, an
  overload and a failed connection. It is false for Z.AI 1313, a
  fair-use restriction, which still gets the short request retries of a rate
  limit, and for a server that sent `x-should-retry: false`. The stated wait is
  the one in the headers of the last refusal, else the one in the body:
  `resets_in_seconds`, `resets_at`, OpenAI's "try again in" beside
  `rate_limit_exceeded`, or Google's `RetryInfo`. The last two are only about
  the next request, so they count for a rate limit or overload and never for a
  spent quota. `is_local_unavailable` stays a separate check ahead of the table.
  Log lines carry `FailureClass::as_str()`; error display text does not change.
  A reply that a provider declines in the middle is an `InvalidResponse` or an `error`
  event whose text `declined` or `stream_failure` wrote. Those words give it its class,
  and the session keeps nothing of such a reply.
  Verify with `cargo test --locked -p ocean-protocol --lib failure`.

- `readiness.rs` classifies only observed real-turn failures and completed
  success through the optional `StreamOptions` observer; it never probes or
  owns provider persistence. It reads the failure table, also behind a login
  hub: a rejected login, a spent quota or balance, a model outside the plan, and
  a rate limit that outlasted the request retry. A Gemini per-model quota and a
  model outside the plan are about that model only. For a 400, 403 or 404 that
  the table calls a bad request it looks for the words of a login, balance or
  plan refusal. It passes on the reset that the provider stated, or none; the
  observer decides how long to rest (`ocean-providers/src/health.rs`). Refused
  content is never recorded: it says nothing about the account, and its body can
  quote the prompt. A native CLI has no credential here, so the observer gets an empty
  one with what the CLI said about its login, its balance or the quota of one model.
  `observe` is public for a reply that does not come from
  `stream_simple`.

- `meter.rs` hands one `ocean_core::usage::ModelRequest` to the sink of
  `StreamOptions::meter` for each call of `stream_simple`: at the end of the reply,
  at a failure, or when the caller drops it, also before the answer. The request
  retry of `retry.rs` counts as tries of the same row. Usage that nobody reported
  is `None`, never zero, and only the closing figure counts. A row holds no text of
  a request and no key: a code or request id of the provider is kept only when it
  is one short word without the key. A sink must not wait. Verify with
  `cargo test --locked -p ocean-protocol --test meter`.
- `limits.rs` puts the limit headers of an answer into its row, as names and numbers
  only, and says what they mean when somebody asks. A window needs its share and its
  reset from the same answer; anything missing or odd is no reading. The names of the
  headers have their source at the top of the file. Verify with
  `cargo test --locked -p ocean-protocol --lib limits`.

- `tool_args.rs` finalizes streamed tool-call argument text for the
  OpenAI-compatible (`providers/openai.rs`, which serves Ollama, llama.cpp and
  mesh routes), Anthropic and Codex providers. It accepts only a JSON object, repairs only a
  trailing comma that follows a value (outside strings, string contents kept
  verbatim), and otherwise returns the `INVALID_TOOL_ARGUMENTS_KEY` marker,
  never `{}`. The marker and `invalid_tool_arguments_message` carry only the
  error category, line, column and input length, never argument text. The
  runtime refuses marked calls before the permission gate (`ocean-runtime`
  `agent_loop.rs`, Phase 1). Provider logs name the tool and input size only,
  never raw argument text. Google receives structured arguments and needs no
  finalizing. Verify with `cargo test -p ocean-protocol tool_args`,
  `... malformed_args_fail_closed`, `... malformed_tool_arguments_fail_closed` and
  `cargo test -p ocean-runtime --test agent_loop_e2e arguments`.

- `providers/native_cli.rs` implements Unix-only Grok Build, Cursor, and Antigravity headless delegation (`native-cli`). Authorization and absolute turn cwd must be supplied by Agent. Grok always launches with `--permission-mode bypassPermissions --sandbox enabled` (never `--always-approve`); `native_cli_sandbox()` reports that profile. Grok input uses a private temporary prompt file; Cursor input uses stdin. Cancellation/drop kills the owned process group. No error quotes what the program said; its words are only in the record of the run. Native activity is observational, never Ocean tool-call content. Grok parsing is verified against a real `streaming-json` capture (grok 1.0.97: `text`/`thought`/`tool_call`/`tool_call_update`/`usage`/`end`/`error`; fixture `tests/fixtures/grok_streaming_json.jsonl`, live Ocean turns verified 2026-12-02), and the user guides that Grok 1.0.116 and 2.0.21 write to `~/.grok/docs/user-guide/14-headless-mode.md` describe the same events. The prompt file must not end in `.json` (grok parses those as ACP blocks). Cursor's `stream-json` is read as the same guide of 2.0.21 documents it, which took over from the Cursor CLI: each message comes in chunks and then whole, so a text that repeats the chunks since the last whole message is skipped. Its stdin behavior hasn't been checked live because it isn't signed in; when its `result` summary has other words than the streamed text, the summary becomes the final text. Ocean sends the whole chat again unless `StreamOptions::native_conversation` is set. Verify with `cargo test -p ocean-protocol native_cli`.

- A Grok turn passes the level as `--effort`, only for a model that has levels in
  the table: the CLI refuses one that a model does not list. Its closing event
  counts as finished for `end_turn`, as cut off for `max_tokens` and as out of steps for
  `max_turn_requests`. Any other reason fails the turn, also one Ocean does not know,
  which is what Grok's guide asks of callers.
- A native CLI starts through `ocean_spawn::folder::start_in`: the disk with the folder
  of the turn can stop answering before any start.
- A native CLI never gets an option that its installed help does not name
  (`ocean_providers::native_cli_abilities`). `--effort` and `--stream-partial-output`
  are left out; without any other the program does not start, since a missing
  `--sandbox` must never mean a run without one. While the help is not read yet, the
  options go out as they always did. A new option that Ocean can do without belongs
  in the arguments only when the help is known and names it, like the `--effort` of
  Antigravity. `agy` also lists a model once for each effort (`gemini-4-neon-high`), so
  Ocean swaps that name and sends the same level as the option. A listed name without
  an effort gets no option. Verify with
  `cargo test --locked -p ocean-protocol --lib what_is_sent`.
- A native parser skips an event it does not know and logs its cleaned name once.
  A run that prints something else than events, ends without a result, or exits
  with an error Ocean cannot explain lists those names and what the CLI's
  `--version` prints (`unexplained`): that is what a CLI newer than Ocean looks
  like. Put a harmless new event on the known list of its parser.
- A native CLI reports the usage of its whole run, many rounds at once, which
  says nothing about how full the context is. The runtime and the agent read the
  context from `AssistantMessage::context_tokens`, which is zero for such a turn.
- `native_run.rs` is the record of one run, saved as `AssistantMessage::native_run`:
  version, effort, how it ended, the last 200 steps with the one argument that says what
  each is about, and up to 2,000 characters of what a failed program said. `native_cli.rs`
  writes it into `StreamOptions::native_run` while the program works, because a run that
  is stopped has no answer to hold it. Arguments and error text go through
  `ocean_core::redact` whole, before they are cut, since half a key is not found. The path
  of a file loses only known shapes of keys: a folder can be named by a hash, and without
  the path nobody knows which file was changed.
  No provider ever gets the record: `tell_model` puts the files that were changed and
  the commands that ran into the text of the answer, at most 40 lines and 8,000 bytes,
  and takes the record out. Every place that builds a request from saved rows has to
  call it. Exit code and error text are for people. A record that this version cannot
  read is dropped, never the chat. Verify with
  `cargo test --locked -p ocean-protocol --lib native_run`.
- A native run has a limit only where `StreamOptions::native_cli_steps` sets one. A step
  is a tool that starts, and the answer is one more (`NativeRun::steps_taken`). The record
  counts, no parser does. A run that has used its steps is stopped with its whole process
  group: once that many tools have ended, or when one more starts beside those that still
  run, which stay `unfinished`. Its text and steps are kept, the answer is a `Done`, and
  the record ends with `max_turns`. Grok also gets the limit as `--max-turns`, if its help
  names that, and its own `max_turn_requests` ends the same way.
- `NativeRunEnd` never calls a run `finished` unless the program said so. One that exits
  with 0 after an answer, but without its closing event, is `no_closing_event`; if a tool
  came after the last text, that text was no answer and the run failed. An answer at the
  model's output limit is `cut_off`. Verify with
  `cargo test --locked -p ocean-protocol --lib step_limit`.
- `providers/native_conversation.rs` lets Grok (`--resume`) and Antigravity
  (`--conversation`) go on with one conversation, when the caller gives a
  `NativeConversationSlot` and the installed help names the option. The slot holds the
  program's name for the conversation, and a hash of the route, the folder, the
  instructions and every message as `lean` sent it, the last answer included. Only a chat
  that begins with exactly that sends its new messages alone, so nothing that is gone from
  the chat can be in a conversation that goes on. That holds only while the slot is in no
  file: a chat that `ocean restore` puts back would bring its old name and hash along, and
  the program has gone on since. A run takes the slot before it starts,
  and only one that ends `finished` fills it again: never keep a conversation beside an
  older answer, because it may know more than the chat had there. A program that fails
  for no known reason before `Parser::has_worked`, or names another conversation, is
  stopped and started once more with the whole chat; any other failed run is never started
  again. An event that Ocean does not know counts as work. The name becomes an argument,
  so only letters, digits, `-` and `_` are taken. Verify with
  `cargo test --locked -p ocean-protocol --lib native_cli::tests::conversation`.
- `native_cli/tests/probes.rs` asks the real programs on paid accounts. The owner starts
  it, never an agent; the [operator guide](../../docs/OCEAN_RUNTIME_OPERATOR_GUIDE.md) has
  the command and the table for the results.
- `AssistantMessageEvent::NativeRun` says that a CLI is about to start. It is no step
  and no client sees it; the runtime never asks for such a round again.

- Antigravity delegation uses only the unmodified `agy` executable, found on
  `PATH` or in `$HOME/.local/bin`. Credential stores, token-based Google requests,
  and OAuth flows are outside this contract. Run in the turn cwd with
  `--add-dir <cwd> --input-format stream-json --output-format stream-json --disable-slash-commands --dangerously-skip-permissions`
  and optional `--model <id>` for non-`auto` models. Remove `GEMINI_API_KEY`,
  `GOOGLE_API_KEY`, and `OCEAN_GOOGLE_API_KEY` from the child environment.
  Pipe one newline-terminated `{"event":"user","message":{"role":"user","content":"<prompt>"}}`
  and close stdin. Parse step events until the terminal result, then give the
  process up to five seconds to exit before process-group cleanup.
  Short standalone quota and sign-in notices yield `antigravity quota exhausted`
  (with `; resets in <interval>` when reported) and
  `antigravity CLI is not signed in`. A failed result or exit yields the same two
  errors when the CLI's reason (`error` in the result, or stderr) says so, and a
  generic one otherwise. The error never quotes the reason. The protocol fixture
  is derived from documented shapes.

- `providers/native_prompt.rs` is the only prompt builder for Antigravity, Grok
  and Cursor: `build(provider, context)` returns the whole conversation as one JSON
  document, and how many messages it shortened or left out. Limits count the UTF-8 bytes of that document. Antigravity: 150,000
  (`agy` replaces the tail of a user message with `<truncated N bytes>` near 200,000
  characters). Grok: 98,000 (measured: 98,310 bytes arrived whole, 100,442 were cut in
  the middle). Cursor: 98,000, borrowed from Grok and not measured. Messages are
  reduced to role, text, tool calls (id, name, arguments) and tool results (id, text,
  `is_error`) before they are measured; thinking, signatures, usage, route metadata,
  stop reasons and timestamps are left out, and an image becomes `[image not shown]`.
  Over the limit, older tool results over 8,000 bytes are shortened to their first
  2,000 characters, oldest first; then the oldest messages are dropped, each call
  together with its results, and one user-role note says how many went. The system
  text, the instruction and everything from the newest user message on are never cut,
  and a call whose result follows that message stays. If those alone are over the
  limit, Antigravity returns an error, and Grok and Cursor send them whole, where the
  CLI itself may cut them. The record of the run holds both counts and whether it was
  too long, and `NativeRun::left_out` says so in one line for people. The runtime sends
  that line as `AgentEvent::Notice` when the program starts, and does not trim such a
  request itself, or the counts would be wrong. The log has sizes and counts only, never
  message text. The system text is the caller's: `native_cli_prompt_limit` tells it how
  much there is room for. Verify with
  `cargo test --locked -p ocean-protocol --lib native_`.

- Native stdout lines (including heartbeat/init metadata) emit `NativeProgress`
  with the latest usage snapshot even before a terminal error. Grok interim
  usage is summed per round; terminal summaries replace it. No usage is inferred
  when a CLI does not report it. Verify with `cargo test --locked -p ocean-protocol --lib native_cli`.

- Positive OCEAN_PROVIDER_CONNECT_SECS and OCEAN_PROVIDER_STALL_SECS override the streaming transport deadlines. Keep the historical defaults when unset or invalid.
- xAI Chat Completions streams function calls through the shared collector.
  It uses top-level `reasoning_effort` and `max_completion_tokens`. Verify
  with `cargo test --locked -p ocean-protocol --lib xai_`.
- What a model can do and how much it holds comes from `ocean-providers`:
  `Model::from_selection` puts a route on the wire of its provider, and every
  constructor copies the thinking levels, picture support and prompt caching of
  `model_facts`. An encoder never keeps its own list of these facts. Where the wire
  itself differs between models of a family (the Claude models with a thinking
  budget, Kimi K3's tool declarations), it lists the older ones and treats an id it
  does not know as a newer model.
- `model_list.rs` asks for the rest: `listed_model` returns what the route's own
  server says about its model, and `Model::apply` puts it over what was assumed. A
  local server is asked through `local_context`. A provider is asked only about a
  model without a row in the table, only where its list is free to read (the
  Claude API with an API key, Gemini, DeepSeek, Kimi and OpenAI-compatible
  gateways), and only on the address and with the key of the route itself: no
  redirect is followed, and nothing is asked through a login hub or with a Claude
  Code login. A turn waits at most three seconds. The answer holds for an hour, or
  a minute when the model was not in it; an older answer outlives a failed
  request. Verify with `cargo test --locked -p ocean-protocol --lib model_list`.
- `is_local_route` of `ocean-providers` is the one test for a model on the
  operator's own machines. It decides the first-token wait, the context probe, the
  reading of printed tool calls and the runtime's calibrated trim. The machine-wide
  line below asks for loopback instead, because lock files order only the processes
  of one host.
- `providers::thinking_level` picks the level to request from the ones that the
  model has, and each encoder only writes it down. `apply_reasoning` in
  `providers/openai.rs` does it for the Chat Completions backends: DeepSeek, GLM
  and MiniMax have a switch for Off, the others the effort `none`. To DeepSeek,
  `xhigh` means `high`. Z.AI answers 200 to unknown fields, so a wrong shape shows
  no error there. Verify with
  `cargo test --locked -p ocean-protocol --lib every_offered_effort`: on every
  provider, each level the picker offers must build a different request.
- A model whose prompt cache is `Keyed` gets the Ocean session id: OpenAI, xAI and
  Kimi in `prompt_cache_key`, the Kimi Code plan in `metadata.user_id`. It routes
  the requests of a chat to the server that holds its cached prompt. Other
  gateways may refuse the field and do not get it.
- DeepSeek, MiniMax and Kimi K3 want the reasoning of every earlier reply back
  in `reasoning_content` (`takes_back_reasoning`). They put it into the context,
  so leaving it out changes the prompt prefix at a new user message and loses
  the prompt cache. A row counts when the same family wrote it, whatever the
  model, so a switch between two DeepSeek models does not rewrite the history.
  Reasoning from another provider is never sent.
- A DeepSeek row without stored reasoning sends the field empty: DeepSeek answered
  400 to a running turn in which only some tool calls carried it. With thinking
  off, no row carries the field.
  Two requests in a row must share the same message prefix, also across a new
  user message, or the prompt cache is lost. The one exception is a switch
  between thinking on and off: it changes every assistant row, so the cache for
  the chat can be lost once per switch. Verify with
  `cargo test --locked -p ocean-protocol --lib deepseek`.
- GLM Chat Completions replay uses nonempty string content for text messages,
  omits private reasoning and visible assistant text alongside tool calls, and
  preserves image parts on vision routes. Add a user continuation if trimming
  removed every user message. Z.AI's
  [thinking guide](https://docs.z.ai/guides/capabilities/thinking-mode) asks for
  the reasoning back. That adds much input to a long chat, so compare finished
  tasks, tokens and time with and without it before `takes_back_reasoning`
  includes GLM.
- A runtime note (`Message::runtime_note`) is advice from the runtime to the
  model inside a turn, saved as a user message with a fixed wrapper.
  `Message::is_runtime_note` is the one test for it; whatever reads saved rows
  must not show or count a note as something a person sent. On a server that the
  operator chose (`ollama`, `llama-cpp`, `mesh` and `openai-compatible` at any
  address) `convert_messages` adds it to the tool result before it, because the
  chat templates of some open models refuse a user message there. They also refuse
  two in a row, which a turn without a reply leaves in the chat, so there those go as one.
  Verify with `cargo test --locked -p ocean-protocol --lib -- runtime_note in_a_row`.
- Ollama and llama.cpp reuse OpenAI Chat Completions streaming and can send keyless requests. These routes never inherit the OpenAI API key.
- All provider streams share one client per process (`http::streaming_client`,
  `local_client` in `openai.rs`, and the hub's own), so a round finds the
  connection of the round before. Never build a client for a request: that can
  read the system's certificates each time, a tenth of a second on a Mac. A
  collector that stops at the last event gives the rest of the response to
  `http::read_to_end`, because a connection serves another request only after its
  response was read to the end. An idle connection closes after four seconds,
  before common model servers close theirs. Verify with
  `cargo test --locked -p ocean-protocol --test kept_connection`.
- Ollama reads MiMo V2 tool arguments only as `<parameter=...>` tags and drops
  the JSON form without an error, so `build_body` names the format in the system
  message for `ollama` and `mesh` models named `mimo-v2*` when tools are sent.
- `stream_simple` is the one exit of every model request, and `src/local_only.rs`
  refuses there what `StreamOptions::local_only` keeps on the owner's computers. Send
  no request with the words of a chat around it. No client here follows a redirect
  (`http.rs`), which could take those words or a login elsewhere.
- `mesh` routes (models on another machine's endpoint) are keyless the same way and hold a process-wide one-permit gate per `(base_url, model)` for the whole stream, so one daemon sends a peer model one request at a time; waiting honors turn cancellation. `local_context` probes mesh endpoints the Ollama way. Verify with `cargo test -p ocean-protocol --lib -- mesh keyless`.
- `ollama`, `llama-cpp` and loopback `openai-compatible` routes also wait in one machine-wide first-come-first-served line per `(base_url, model)`: ticket and slot lock files in `OCEAN_LOCAL_GATE_DIR` (default `ocean-model-gate` under the temp dir), count from `OCEAN_LOCAL_PARALLEL` (default 1). `OCEAN_LOCAL_GATE_WAIT_SECS` bounds a wait, also at a mesh peer (default 300, `0` for no limit): past it the turn errors with `LOCAL_UNAVAILABLE` (a cancelled wait stays `Cancelled`) so provider fallback to `OCEAN_LOCAL_FALLBACK` can act. A dead waiter's ticket is skipped, a gate-dir error shorter than 5s keeps the waiter in line, and Unix only. Cloud providers and mesh are not host-gated. Verify with `cargo test -p ocean-protocol --lib -- gate slot ticket waiting_turn` and `--test local_contention --test local_contention_processes`.
- An idle Ollama model is loaded before `backend_serving` reads its window:
  Ollama picks the window only then, and the request that follows would wait for
  the same load. Without it the first answer after a pause was fitted to the
  16,384-token default. The load is Ollama's documented preload, an
  `/api/generate` request that names only the model; it waits in the same line as
  the requests to that server. A model in Ollama's cloud has nothing to load and
  is served with its own whole window. Discovery and a route with a configured
  window load nothing, and `WindowLookup::Ask` is for a caller that must not wait.
- When neither Ollama endpoint reports a context for an Ollama, mesh or local
  `openai-compatible` route (an MLX or vLLM server answers both with 404), or
  a llama.cpp router has not loaded the model (`/props` is an error then),
  `local_context` reads the route's `{base_url}/models` entry for exactly the
  wire id through `ListedModel::read`. Discovery reads the same URL with the same
  key through the same function, so the picker and the turn agree. Without it such
  a route fell to the 16,384-token mesh default while the picker showed the
  listed context. An `/api/ps` that gets no answer at all (an offline peer)
  ends the probe, so the listing never adds a timeout to such a turn. An
  explicit `OCEAN_LOCAL_CONTEXT_WINDOWS` entry still wins. The same probe reads
  whether the model takes images (`vision` in `/api/show`, `modalities.vision`
  in `/props`); no answer means text only. Verify with
  `cargo test --locked -p ocean-protocol --lib local_context`.
- `local_context` probes native routes and shares canonical Ollama names, context parsing and
  llama.cpp no-autoload request construction with daemon discovery.
  Direct JSON tests cover listing precedence, token bounds, llama.cpp settings,
  Ollama runner validation and context precedence, and model name normalization.
  Requests are bounded and follow no redirects.
  Ollama fixed context comes from `serving_context_length` or a valid
  `num_ctx` parameter bounded by the native limit. The served quantization
  helper prefers model metadata over details and strips the trailing `-MTP`
  decoding qualifier.
- Google function declarations copy supported Gemini Schema fields recursively
  through properties, items, and anyOf. Zero-argument declarations omit
  parameters. Google tool calls retain the opaque part-level thought signature
  from the streamed response and replay it on the same function call part. A
  signature on a preceding part attaches to the first unsigned call in that
  candidate; thought text decodes as Thinking rather than visible Text.
  Unsigned calls omit the field. Verify with `cargo test --locked -p ocean-protocol --lib providers::google::tests`.
- Gemini takes a `thinkingLevel` and refuses one that Google's thinking guide does
  not list for the model. It cannot stop thinking, so Off sends the lowest level.
- Gemini HTTP 429 responses with a structured daily quota violation (a
  `quotaId` that starts with `Generate` and contains `PerDay`) return the
  original provider error for pre-stream handling.
  This decision applies to the current request and model.
- Keep provider-specific behavior isolated behind protocol abstractions.
- Do not leak provider quirks into shared `ocean-core` types unless the shared contract intentionally changes.
- Treat streaming event shape changes as compatibility-sensitive.
- SSE transport read failures remain `Error::Http` for availability/retry
  classification on all four collectors. A clean EOF before the required
  terminal frame is `Error::StreamDropped`. UTF-8/parser errors remain
  `InvalidResponse`. Local-socket coverage lives in `tests/sse_errors.rs`.
- Chat Completions promotes assembled structured tool calls to `ToolUse` for
  explicit `stop` or legacy `function_call` finishes only. Missing/unknown
  reasons, length caps and content filtering are not promoted. The local
  `openai_tool_calls_stop.sse` fixture exercises this through the HTTP collector.
- A finish reason that says the provider itself broke the reply off
  (`broken_off`: `network_error`, `insufficient_system_resource`, `aborted`) is
  `Error::StreamDropped`, so the round is repeated like after a lost connection.
  A full context window (`model_context_window_exceeded`, at Z.AI and Anthropic)
  is `StopReason::Length`. A Claude `refusal` ends the turn as an error event
  with Anthropic's explanation and drops the partial reply, which Anthropic asks
  callers not to keep.
- OpenAI-compatible and Codex collectors share DSML salvage from
  `src/providers/openai.rs`. Recognize single and doubled Unicode/ASCII bar
  markers; preserve known-leaker gating, structured-call deduplication,
  surrounding prose, truncation recovery and string/JSON argument semantics.
  Empty or structurally broken blocks remain visible text, never tool calls.
- A call that arrives without an id gets one from `new_tool_call_id`, whichever
  collector read it. A result finds its call by id, so an id must be unique in
  the whole conversation and not only in its reply.
- `src/providers/text_tool_calls.rs` reads tool calls a local model wrote as
  plain text (`<tool_call>`, `<function=NAME>`, `[TOOL_CALLS]`), only on local
  routes, only when tools were offered, the round finished normally and there
  were no structured calls. A broken wrapper stays text; broken arguments carry
  the invalid-arguments marker. Verify with
  `cargo test --locked -p ocean-protocol --lib text_tool_calls`.
- GPT-5 and later models with an OpenAI API key use `openai-responses` with the
  shared Responses request/stream collector. Chat Completions refuses them tools
  while they reason. Bearer API-key requests omit Codex
  originator, beta, version, session and account headers. The API-key route
  replays encrypted reasoning only from its recorded API/provider; foreign thinking
  remains absent. Local HTTP/SSE fixtures verify endpoint, tools and completion.
- ChatGPT-plan OAuth uses the public `openai-responses` route at
  `https://api.openai.com/v1/responses` with bearer auth, `store:false`, and
  streaming completion. It must not inherit Codex originator/version/session/
  account headers or API-key credentials. Refresh uses the issuer's
  form-encoded public-client grant with the issued client id and
  `resource=https://api.openai.com/v1`.
- Codex OAuth requests using the `codex_cli_rs` originator must carry a current
  `version` header. GPT-6.3 Astra requires 0.177.3; it is absent from the
  0.169.0 catalog. Keep this aligned with the current open-source Codex CLI.
- A Responses request sends the system prompt as its first `input` item, a
  developer message, as the Codex CLI does. Since GPT-6.2 top-level
  `instructions` are placed after the conversation and billed uncached every
  round. The text of an earlier reply carries a `phase`: `final_answer` where it
  ended a turn, else `commentary`.
- Haiku 4.5 and Sonnet 4.6 take a thinking budget and a temperature. Every other
  Claude model is adaptive: `thinking.type=adaptive` with `output_config.effort`,
  and a 400 for `budget_tokens` or a sampling parameter. Off and Minimal
  normalize to low on models that always think. Haiku 5.5, Sonnet 5 and Opus
  4.8/4.7 send Off as disabled thinking. Opus 5 accepts `disabled` but then writes
  tool calls into visible text, so Off is low effort there. Sonnet 5.5 Off uses
  `between_tools` at low effort. Opus 4.8/4.7 do not think unless asked: with no
  level chosen they get no `thinking` field.
- Adaptive requests send `display: "summarized"`. These models stream empty
  thinking text otherwise, so no client could render reasoning. `between_tools`
  takes no other field, so it never carries `display`.
- An explicit `ThinkingLevel::Off` reaches every encoder. `None` means the caller
  made no choice and sends the provider default.
- Claude models since Fable 5.1 bind each thinking block to the conversation that
  produced it (system prompt, tool set, earlier messages). When a request
  replays a block whose prefix changed, Fable 5.2, Opus 5.6 and Sonnet 5.6 reject
  it; Fable 5.1, Opus 5.5, Sonnet 5.5 and Haiku 5.5 either do or let the block
  through ([prefix checks](https://platform.claude.com/docs/en/build-with-claude/preserved-thinking/prefix-checks)).
  Ocean still changes that prefix: `trim_to_context_window` drops the oldest
  messages, and the system prompt is rebuilt every turn, so memories, re-read
  project instructions, the client profile and room context move it too.
  Nothing is sent for this until a replay is rejected: where the block is let
  through, the model keeps the reasoning, and the binding beta alone already
  makes the subscription route drop such blocks (observed live, 2026-10-06), so
  neither it nor the control is a free observer. On the specific 400
  (`names_binding_mismatch`:
  "bound to a different conversation" or the control's name) the adapter
  retries that one request once, side-effect free since the rejection comes
  before any output: an adaptive body gains
  `thinking.block_binding.prefix_mismatch_behavior: drop_block` and the
  `thinking-binding-controls-2026-08-01` beta (composed into the one
  `anthropic-beta` value with the OAuth beta by `beta_header`/`authorize`),
  and a `between_tools` body, which can carry no control, has its thinking
  blocks stripped instead. The credential is remembered for the process, so
  later requests ask for the drop up front. Any block the API reports in
  `message_start.input_transformations` is logged at warn with path and
  reason. The lasting fix is an append-only harness (freeze the system prompt
  and tools, replay nothing after a compaction), which is runtime work.
- Usage is what the provider reported, mapped onto one shape. Anthropic
  `message_delta` usage is cumulative for the message: replace the running
  counts, never add, and never let a report that omits the input side erase
  what `message_start` said. Every Anthropic usage count tolerates `null`; a
  `message_delta` frame that fails to parse loses the turn's `stop_reason`. A
  Responses round reports usage on `response.completed` and on a length-capped
  `response.incomplete` alike. Gemini output includes thinking tokens, and
  Antigravity's, which counts them beside its output, gets them added, so
  `Usage.reasoning` is a subset of `output` on every provider.
- `Usage.total_tokens` is the provider-authoritative token footprint; never
  reconstruct it by adding cache breakdowns. Anthropic `input` excludes its
  separately reported cache-read and cache-write tokens, so both cache buckets
  are included in its total. Gemini's effective `promptTokenCount` and
  `totalTokenCount` already include cached content; `cachedContentTokenCount`
  is a subset, not an additional count. OpenAI/Codex cached input details are
  likewise breakdowns of provider input/total. Chat Completions and Responses
  report tokens written to the cache as `cache_write_tokens` beside them.
- Anthropic extended-thinking requests must keep `budget_tokens` at least 1024
  and strictly below `max_tokens`; preserve explicit output caps by clamping the
  thinking budget rather than raising the cap.
- Anthropic assistant thinking history is replayable only with a non-empty
  provider signature. Drop unsigned cross-provider reasoning at wire encoding;
  never convert it into visible text or reject the shared persisted schema.
- Anthropic replay must omit empty text blocks, including empty tool-result text; an empty tool result omits optional `content`. The one rolling cache breakpoint sits on the last cacheable block of the newest message, also when a session has only one message. A one-shot request (one message, no `session_id`) gets none, since nothing reads it back. It skips thinking/redacted-thinking blocks and walks back to an earlier message when the newest has nothing else. With the last tool and the last system block that makes at most three of the four markers Anthropic allows; do not add a second message marker, since the look-back from the newest one finds the previous request's entry. Verify with `cargo test --locked -p ocean-protocol --lib anthropic`.
- Codex OAuth turns with a bound Ocean session must use that stable session id
  for both `prompt_cache_key` and the HTTP `session_id`; a fresh UUID is only
  valid for ad-hoc provider calls with no session.
- Codex (Responses API, `store: false`) must round-trip `reasoning` output
  items: always request `include: ["reasoning.encrypted_content"]`, capture each
  item verbatim (minus `status`) behind the `codex-item:` marker in
  `thinking_signature`, and replay it in stream order immediately before its
  paired item. A trailing reasoning item with no follower is dropped (the API
  400s otherwise), and other providers must never forward marker-signed
  thinking. Dropping these items is the documented trigger for gpt-5.x
  degeneration into malformed tool calls (harmony `to=functions.*` leakage,
  token salad in argument strings).
- `Context::tool_choice` is sent on the Responses routes, and on Chat Completions
  when it is `none`. The Claude and Gemini bodies never carry it: Claude drops the
  cached messages when it changes, and for Gemini `NONE` is a request without
  tools. The runtime decides which routes get `none`. Verify with
  `cargo test --locked -p ocean-protocol --lib tool_choice`.
- Dynamic tool declarations are ordered request-only Kimi K3 epochs. Only a model
  of the K3 series (`is_kimi_k3`) on `openai-completions`/`kimi` at Moonshot's
  official endpoint may encode nonempty groups, as content-less `role: system`
  messages at validated transcript indices; unsupported routes, duplicate tools,
  unsorted groups, and the 16-tool/512-KiB overflow fail closed. Historical epochs
  remain separate. Final synthesis retains them for history validity while
  emitting `tool_choice: "none"`. The K3 series omits the fixed temperature and
  uses `max_completion_tokens`.
- `retry.rs` owns the request loop, and `Attempt::from_send` is the one reader
  of a response for every HTTP provider. A wait that the server states
  (`retry-after-ms`, then `retry-after` in seconds or as a date, then the body)
  is obeyed in full, also above `max_delay`, while the stated waits of one loop
  add up to at most `MAX_STATED_WAIT` (60 seconds). One that would pass that ends
  the loop at once. `Error::RetryExhausted::retry_after` carries the last stated
  wait to the round retry, the account pool and the readiness record. Zero states
  no wait, and `x-should-retry: false` ends the loop as `retry::NEVER`. Verify
  with `cargo test --locked -p ocean-protocol --lib retry` and
  `cargo test --locked -p ocean-protocol --test sse_errors`.
- `login_line.rs` is the line at a login and model that was rate limited a moment ago.
  Each attempt of the request loop waits there, people's (`Asker::for_person`) first,
  for at most 60 seconds. One request goes when the limit ends, each one that gets
  through lets two more go, and the line ends as soon as everybody in it may go. A line
  that could outlive its limit would slow a busy login down for good. `stream_simple`
  names the login, so a request without a key stands in no line, nor does one with
  `StreamOptions::skips_line`, whose caller has another way to go. The last refusal of
  a request counts for the programs behind it and never for a person. Its tests run on
  paused time; keep them so. Verify with `cargo test --locked -p ocean-protocol --lib login_line`.
- Retries are operator-visible, not log-only. `with_retry_observed` notifies an
  optional `StreamOptions::retry_observer` before each wait; providers
  must pass `options.retry_observer` through so a reconnect can reach a surface
  instead of leaving clients on a silent spinner. The reported `reason`
  is a fixed `RetryReason` vocabulary classified from the error type — never
  provider body text, which is attacker-influenced, unbounded, and fans out to
  every connected client.
  The retry warning in the log carries that `reason`, `Error::failure_kind`
  (`connect timeout`, `connect`, `timeout`, `body`, `decode`, `status`, `stream
  dropped`, ...) and `Error::http_status`, so an operator can tell an
  unreachable endpoint from a stalled one or a 5xx; still never the error text.
  Request retries cover the send phase; a stall or a stream cut mid-reply is
  retried by the runtime's round retry, which logs the same fields.
- An HTTP error's text includes its request URL, and a URL can carry a
  credential (the Google provider sends its key as `key=`). `Error::Http`
  holds an `HttpError` whose field is private, so it is built only through
  `Error::from(reqwest::Error)`, which keeps the scheme, host and path and
  drops the query, fragment and user info. It derefs to the `reqwest::Error`
  and keeps its cause chain as the error source.
  Providers use `StreamOptions::retry_config` when supplied and otherwise retain
  the process-wide `OCEAN_RETRY_*` policy.
- Every SSE collector reads an error sent inside an HTTP-200 stream with
  `failure::in_stream_error`. In Chat Completions it can sit on the chunk or on
  its choice (`choices[].error`, OpenRouter). MiniMax states a failure in
  `base_resp` instead, which `in_stream_base_resp` turns into the refusal its
  documented code stands for. A numeric code from 400 to 599, a code in the
  failure table, or `server_error`, `api_error` or `timeout_error` becomes a
  typed `Error::ProviderError` with the status of the same refusal before the
  stream and the body `{"error": ...}`, so the table reads both alike. Without a
  numeric code, refused content and the names in `REFUSED_REQUEST_CODES`
  (`failure.rs`: a bad request, prompt or image, a model that does not exist)
  win over a broad name beside them and are final, like any unknown error: a
  terminal message event from Anthropic, Chat Completions and Gemini, and
  `InvalidResponse` from Codex. Only a Codex `response.failed` with an unknown or
  missing code counts as a 500; add a new OpenAI code that refuses the request to
  the list. A Gemini `promptFeedback.blockReason` is a terminal message event
  too. An `error` field that states nothing (`null`, `""`, `{}`, only such
  values) is no error, except beside the Chat Completions `finish_reason`
  `error`. The runtime's round retry and provider failover use the typed class.
  Emitted output forbids failover and allows one replay on HTTP routes. Verify
  with
  `cargo test --locked -p ocean-protocol --test sse_errors` and
  `cargo test --locked -p ocean-runtime --test round_retry`.
- `OCEAN_PROMPT_CAPTURE_DIR` is an opt-in local diagnostics path: capture the
  complete serialized JSON body only (never request headers or endpoint URLs),
  warn-and-continue on capture failures, and retain owner-only permissions
  because request bodies contain private instructions, transcript, and tool data.



## Work Guidance

- Add focused tests or fixtures when changing provider serialization/deserialization.
- Prefer explicit errors for unsupported provider features.
- This crate depends on `ocean-providers` for model facts, names and routes, and
  re-exports `ThinkingLevel`, `ThinkingLevels` and `PromptCache` from there.
  `ocean-providers` must not depend on this crate.

## Verification

- `cargo test --locked -p ocean-protocol --test streaming_timeouts_env` covers
  process-environment overrides, default fallback, and whitespace trimming for
  `StreamingTimeouts::from_env` in an isolated test binary.

- `cargo test -p ocean-protocol types::` covers retry configuration fallback, the Kimi K3 hub routes and the context reading of native CLI turns.

- `cargo test -p ocean-protocol error::` covers HTTP status lookup through nested retry errors and failures without a status.

- `cargo test -p ocean-protocol --test sse_errors --locked`

- `cargo test -p ocean-protocol api_responses --locked`

- `cargo test -p ocean-protocol --lib providers::codex` covers Codex session ID reuse and UUID fallback.
- `cargo test -p ocean-protocol dsml_salvage --locked`
- `cargo test -p ocean-protocol merge_ --locked`
- `cargo test -p ocean-protocol`
- `cargo check --workspace`

## Child devlog Index

No child boundaries defined within `ocean-protocol/` at this time.
