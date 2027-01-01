# ocean-agent — Session and Prompt Layer

## Purpose

This crate owns Ocean's agent session/history layer, project prompt loading and
admitted Room execution-context tools. Session load/save bugs here affect both
the TUI and `ocean-surface` because clients depend on the daemon remembering
transcripts by session id.

## Ownership

- **Scope:** `crates/ocean-agent/`
- **Parent contracts:** `../../AGENTS.md` and `../AGENTS.md`
- **Primary responsibilities:** session persistence, workspace binding, GC, and transcript projection in `src/session/mod.rs`; listing and searching all sessions in `src/session/index.rs` and `search.rs`; bounded transcript reads in `src/session/window.rs`; runtime/history shaping in `src/lib.rs`; system/surface prompt assembly, project instruction discovery, and what the memory tools are for in `src/system_prompt.rs`
- `src/memory_tools.rs` owns the local operator/project/Room memory factory;
  `src/room_history.rs`, `src/room_resources.rs` and `src/room_mail.rs` own
  opaque admitted tools and interfaces for daemon-owned authority. They do not
  own daemon admission, durable Room stores, HTTP routes or credentials.

## Local Contracts

- `src/config.rs` owns what the sections of `ocean.toml` can say; a `validate`
  there never quotes a value. `src/settings.rs` (`Settings::load`) is the only
  reader. It never fails: it reads each section, and each entry of a list, on
  its own, and turns what cannot be used into a `SettingsProblem`, which
  `/health` shows without a credential. Two rules hold for every new section: a
  broken one is off (never its default, which could allow more than the owner
  wrote), and a mistake never approves anything. Add the section's name to
  `SECTIONS`.
- The daemon reads the file at the start and hands the result to
  `AgentRuntime::with_settings`. The `[[mcp.server]]` entries are read again for
  each turn. Both use `load_and_keep`, which keeps the last good copy in the state
  folder for a start with a file that is not TOML, so the copy is never older than
  the tool servers in effect. Project grants and approvals are read again for each
  turn too and never come from the copy.
- An entry with an `on_failure` other than `continue` that is not in effect
  makes `Settings::refusal` refuse every turn in `prompt_inner` with
  `policy_hook_broken`, before any provider call or tool, and every summary. It is the
  file as it is when the turn starts. The daemon has saved
  the turn by then, so it records it as failed and tells its `TurnEnd` hooks.
- `src/step_hooks.rs` has the hooks that a turn waits for. `prompt_inner` reads them once
  and puts them on the `PromptControl`, so all attempts of the turn share them:
  `open_turn` runs once before the first attempt, the runtime tells every tool call
  through `ToolHooks`, and `Stop` runs after the last. A wake (`PromptControl::as_wake`)
  submits no message, because nobody wrote one: it opens the turn without
  `UserPromptSubmit`, and gets no title, notes, skill hints or starting pack either. Never run one in
  `dispatch_turn` or `run_prompt`, which can run several times for a turn. A stopped turn
  ends its hook. A hook can stop or ask, but nothing may let it allow. What it tells
  the model goes through `turn_notes::hook_context`, which keeps it in its frame and out
  of the transcript view. Verify with `cargo test --locked -p ocean-agent --lib -- step_hooks carry_on`
  and `cargo test --locked -p ocean-daemon --test step_hooks`.
- `src/hook_log.rs` keeps the last 200 runs in memory, for `GET /v1/hooks`. Both kinds of
  hooks are noted there, and `StepHooks::show` sends `AgentEvent::HookRan` for one that
  blocked or failed. Connected devices and the log of the daemon get these, so use only
  the fields of `ocean_hooks::HookRun`: a command, an argument or what a hook printed must
  not get in. `Verdict::reports` can quote that, and goes only to whoever sent the prompt.
- `src/turn_hooks.rs` listens to running turns and tells the `TurnEnd`, `Notification` and
  `SessionEnd` hooks, always in a task of their own. A chat ends when no turn has started in
  it for `CHAT_IDLE`; the waiting chats are only in memory, and without one the last
  message tells whether a chat starts again. A chat that has ended stays so (`is_over`)
  until `prompt_inner` has opened a turn in it, also when turns before that fail. A turn's ending is noted where it is saved
  (`record_turn_completed_with_lease`) and told when the session operation lease
  is dropped, so every route tells it once and after the lane is free;
  `interrupt_unfinished_turns` tells the turns that a restart cut off. These
  hooks come from the file as it is at that moment, or as it was last readable,
  and a new mistake in them is logged. The daemon calls `finish_turn_hooks`
  before it exits, because the end of the process kills them. The daemon gives each turn
  one `TurnNotices`, which its permission policy and the turn's event loop share.
  It keeps when the turn was last heard, the tools at work and the open
  questions; `turn_signs` shows them for a turn that runs. `SILENCE` there is the
  one place that says what silent means, for the hooks and for `GET /v1/running`.
  `somebody_needed` changes whenever a `Notification` hook is told, for the daemon's
  alerts on connected devices.
  Verify with `cargo test --locked -p ocean-agent --lib turn_hooks` and
  `cargo test --locked -p ocean-daemon --test turn_hooks`. What users see is in
  [Hooks](../../docs/HOOKS.md).
- `src/own_agents.rs` puts the agents of `agents/` into the owner's agents folder when the
  daemon starts, and for `ocean agents install`. They are in the program, so no installer
  or package has to know them. It never writes over a file that it did not write itself:
  the record beside the folders has the hash of each. They are meant to be helpers, so
  they list only what `ocean_runtime::reading` allows, no shell and no model. Verify with
  `cargo test --locked -p ocean-agent --lib own_agents` and
  `cargo test --locked -p ocean-daemon --test helpers`.
- `src/old_helpers.rs` deletes the plugin `ocean-subagents` and its agent when the daemon
  starts, before any plugin does. It knows them by the SHA-256 of every version that main
  ever had, which no longer changes. One changed file, or a link, keeps the whole folder.
  It must never look into the state folder, where the results of the old helpers are.
  Verify with `cargo test --locked -p ocean-agent --lib old_helpers` and
  `cargo test --locked -p ocean-daemon --test old_helpers`.
- `src/settings_file.rs` changes one named entry and keeps the owner's comments.
  It refuses an edit that would add a problem. Verify all of this with
  `cargo test --locked -p ocean-agent --lib -- settings config:: policy_hook`
  and `cargo test --locked -p ocean-daemon --test settings_problems`.
- `src/walls.rs` puts the wall that the daemon hands over with `with_factory_wall`
  around the commands of factory turns, each with the folder of the turn as its
  project, and has `WallRecord`, which the daemon writes and `ocean doctor walls` reads.
  `[walls]` offers only `off` and `record`: a wall may block once every start site has
  one. Verify with `cargo test --locked -p ocean-agent walls`.
- `src/undo.rs` decides which turns the runtime records for undo: all but factory
  turns, under the session id and the request id. `undo_with_lease` takes turns back
  while no turn can run in the session. `session/undone.rs` then names the changed files once in the next
  user message, after the goal block; the transcript view hides that. Verify with `cargo test --locked -p ocean-agent --lib undo`.

- Real inference, one-shot summary, and compaction calls attach the canonical
  provider identity and credential-scoped readiness observer.

- `src/failover.rs` moves a turn to another provider, `src/tests/failover.rs`
  and `src/tests/carry_on.rs` test it. It, the account pool, status and the model list read the one health
  file of `ocean-providers`, and the observer on every request writes it. The answer
  to a title, a summary or another helper ends a rest but is no proof that a turn
  can run there. Explicit
  turn admission uses configuration readiness so a real turn can end a rest.
- Named project command catalogs are invocable only when every granted source
  was completely enumerated. Missing optional source directories remain valid;
  read, canonicalization, or bounded-enumeration failures retain diagnostics but
  clear combined commands and bodies, so unknown cross-source duplicates cannot
  reach daemon session admission. The public expansion wrapper reloads grants
  from daemon configuration and surfaces configuration and argument-bound errors.
  Native source precedence and workspace trust remain enforced. Verify with
  `cargo test --locked -p ocean-agent project_command::tests`.
- `run_prompt` derives model identity from the effective provider attempt, including
  retries after a reroute. The turn system prompt names the wire
  model, provider route, and endpoint hostname or configured mesh peer when
  available. It excludes URL credentials, paths, queries, and fragments.
  Verify with `cargo test --locked -p ocean-agent --lib turn_model_context`.

- Enroll global and per-turn subprocess launches in the runtime's
  `OwnedPlugins` before tool discovery. Skip occupied per-turn plugin
  namespaces before spawning. Retire an owned process after its exit receipt.

- Named folder-agent turns through `/v1/agent/turns` receive the daemon's
  resolved `instructions.md` via `PromptControl::agent_instructions` /
  `with_agent_instructions`. `run_prompt` rebuilds the system prompt every turn
  and `system_prompt::append_folder_agent_instructions` appends one unchanged
  rules copy inside `[folder-agent instructions]` / `[end folder-agent instructions]`.
  This layer is never added to user messages or persisted transcripts; it applies
  on the first turn, after session rollover and after compaction. The daemon
  resolves the file anew each turn, so edits replace the next turn's system layer.
  Non-agent turns carry no layer. Persistent-room convene intentionally retains
  user-prompt composition in the daemon, including admitted package skills and
  room settings; `strip_folder_agent_block` still handles legacy transcript display.
  Verify with `cargo test --locked -p ocean-agent --lib folder_agent_instructions_are_system_context_not_user_text`.
- The qualified `xai/grok-*` API selections use Ocean's Chat Completions
  tool loop and preserve the xAI route in session pins. Verify the routing and
  native admission guard with `cargo test --locked -p ocean-agent --lib xai_`.
- Native Cursor and Antigravity CLI turns require explicit daemon-owned skip-all permission policy before persistence/dispatch. Native Grok runs inside its kernel sandbox (`--sandbox enabled`), so instead of skip-all it takes one `native_cli` permission decision per launch; every launch includes a unique `launch_id` in permission args to prevent permission-ID deduplication (skip-all allows it unasked, a denial fails the attempt before any subprocess). Reject tools-disabled, narrowed capability/tool ceilings, extra tools and all Room authority. Ocean sends the whole chat again, except with `[native_cli] resume = true`, which is off by default: then a turn whose client is a person's continues the program's own conversation, which `AgentRuntime::native_conversations` keeps in memory and in no file. Every turn takes it out, and only the end of a completed turn puts one back, so a turn that is stopped or killed leaves none, and after a new start of the daemon the next turn begins a new one (`cargo test --locked -p ocean-daemon --test native_conversation`). Antigravity readiness may run only the bounded `agy login --status` probe. Verify with `cargo test -p ocean-agent native_cli`.
- Agent passes the daemon-approved structural edit gate to the per-turn
  capability registry before tool discovery and allowlist filtering.
- Agent enables standard-route tool discovery after the profile, Room admission
  and strict named-agent filters. The runtime indexes the resulting tools and
  advertises `search_tools` only for eligible catalogs. Check the production
  assembly with `cargo test --locked -p ocean-agent --lib tool_discovery`.
- Saved rows name `call_tool` where the model ran a searched tool through it. The
  transcript, the tool context, the edit record, a handoff and the advisor show the
  tool that ran, so clients need no rule for it; `SessionDetail::messages` stays as
  saved. Verify with `cargo test --locked -p ocean-agent --lib tests::call_tool`.
- `src/tool_servers.rs` starts the `[[mcp.server]]` entries in the background and
  applies a changed `ocean.toml` at the start of each turn that may use tools. It
  takes the entries, checked, from `Settings` (`McpSection`): what cannot be used
  is a `SettingsProblem` and, with a usable name, a server that is down. A file
  that is not TOML changes nothing. Which servers receive searches is what
  `[web_search]` said at the start, as for the search tool itself.
  `AgentRuntime::settings_problems` joins the problems of the start with those
  of the servers now. The values the entries name come from
  the process environment, or else from `tools.env`, read at every attempt to
  connect. A turn whose agent names a tool waits for the first attempt of its
  server. If the server has never listed its tools by then, the turn runs without
  that tool and its system prompt says so. Stop ends every wait.
  `current_tool_servers` reads the file as a turn does and gives out the servers,
  for the owner's routes. Verify with `cargo test --locked -p ocean-agent --lib tests::tool_servers::`.
- `src/web_search.rs` registers one permission-gated search tool only when
  `[[web_search.providers]]` names one to three distinct configured MCP servers
  in operator order. It uses normal exact-name and Room admission. Admitting
  the search tool grants its configured destinations; `mcp:<server>` continues
  to admit that server's namespaced tools. Validate with
  `cargo test --locked -p ocean-agent --lib tests::web_search::` and
  `cargo test --locked -p ocean-agent --lib config::tests::`.

- Resolve the effective route and readiness, then validate native and strict
  dispatch controls before durable admission. Invalid models, unavailable routes,
  control refusals and admission conflicts must preserve prior session bytes,
  including a repeated unfinished request ID. Revalidate on every dispatch attempt.
  Publish terminal outcomes only after dispatch, including failed fallbacks, and
  retain matching unfinished identity checks. The no-tools control remains stronger
  than strict tool selection; no provider fallback may widen that ceiling.
  Verify with `cargo test --locked -p ocean-agent --lib refusal_preserves_durable_session_bytes`,
  the `native_cli` / `strict_named_agent` filters, and
  `cargo check --locked -p ocean-daemon --tests`.
- Persist the latest admitted turn identity and accepted-user boundary under the
  session operation lease; only its matching unfinished identity can terminalize.
  The boundary is set once, when the request is saved: rows never move.
  Verify `cargo test --locked -p ocean-agent --lib saved_history` and
  `cargo test --locked -p ocean-agent --lib compact_session_hides_older_rows`.
  `interrupted_turn_sessions` exposes the same candidates read-only before the sweep
  settles them (the daemon's #635 restart continuation reads its identity from
  it); admission over a SETTLED marker requires a NEW request id, while an open
  marker is still re-admitted only as itself.
  The startup-only `interrupt_unfinished_turns` library API marks explicit running
  unfinished turns interrupted with `daemon_restarted`, leaving transcripts intact.
  The marker keeps the turn's cwd, agent and strict flag from the first turn of a
  session on, so a continuation cannot widen a restricted agent's tools.
  `clear_pending_continuation_with_lease` takes the reason when the daemon cannot
  continue such a turn, and then ends it as failed in the same save.
  Recovery takes its candidates from the session index, which ranks ID-named
  regular bucket/loose copies by resume ordering, and checks each in its file, so
  symlink aliases count once and settled winners are preserved. Legacy migration
  never replaces collisions. Nonregular/misnamed copies and dangling links are
  skipped; other load/save errors are logged per session without blocking others.
  Normal resume stays fail-closed. Daemon custody covers recovery and request
  writer shutdown. Verify with
  `cargo test --locked -p ocean-agent --lib durable_turn_boot_recovery` and
  `cargo test --locked -p ocean-agent --lib first_turn_of_a_session`.
- `src/session/unsaved.rs` keeps what a turn has said and shown that its session does
  not hold yet, on the lease and in the `PromptControl`. `record_turn_completed_with_lease`
  saves it, and the sweep after a restart, so it is there however the turn ends, also
  when its future was dropped. Every way for a turn to end goes through one of them, so
  do not save such a thing anywhere else. Before its first request a turn can wait, be
  stopped or be refused; its message is then saved once.
  - The message becomes a row only after `may_go_to_models`: its hooks let it through
    (or there are none), and it is known whether the chat stays on its owner's
    computers. Any other message, such as one that a hook refused, is an unsent
    `Notice`: people see it in the chat, and nothing that a model reads may hold it.
    That is also why a handover names no message of an ended turn that is not a row.
  - The text of a round that failed or was stopped becomes an answer of its own: the
    last 16,000 characters and a line that it was cut off, without thinking and tool
    calls. A reply that the provider declined is dropped, because it takes back what it
    has shown.
  - A native CLI's run of which no answer came is on record there too (`NativeRunLog`),
    with the usage that it reported. A run with a step but without a word becomes an
    answer that only says that it was cut off; one with neither leaves no row. Every such
    answer has the record, because only that says why the program failed. A wake
    that never began leaves nothing.
  - `Session::is_unasked` tells whether any request was built from the chat, for what
    only the first one gets.
  Verify with `cargo test --locked -p ocean-agent --lib tests::unsaved`.
- Persist the latest terminal turn outcome under the same session operation
  lease. Use `last_turn_status: "max_turns"` when the runtime exhausts its round
  budget, and `"repeat"` when it ends a turn that kept repeating the same step
  (handled the same way). Store the failure classification (including the terminal HTTP status,
  even when wrapped by exhausted provider retries) from `PromptResponse::saved_failure`,
  without retaining raw provider error text. Verify with
  `cargo test --locked -p ocean-agent --lib turn_limit_reports_the_outcome_and_persists_the_reply`.
- A terminal provider failure returns streamed partial output and accumulated
  checkpoint usage without replaying the turn. The failed prompt response keeps
  the stderr transcript and captures the terminal failure separately for the
  daemon's request, event, and live session projections. Durable session
  storage keeps a body-free classification.
  See the daemon's `terminal_provider_error` integration test.
- Agent turns default to 200 model rounds. A positive `OCEAN_AGENT_MAX_TURNS` overrides the default, and a positive request `max_turns` takes precedence.
  Stop hooks run on capped turns, but continuations share the remaining budget
  and cannot overwrite `max_turns`. Sessions persist cumulative `model_rounds`
  and `last_turn_model_rounds` apart from the rows. Verify with
  `cargo test --locked -p ocean-agent --lib turn_limit_reports_the_outcome_and_persists_the_reply`
  and `cargo test --locked -p ocean-agent --lib stop_hook_continuations_share_max_turns_budget`;
  the daemon `agent_turn_max_turns` integration test covers a turn of more than 200 rows.
- The steps of a native CLI count toward `max_turns` only when the sender has set it
  (`PromptControl::limits_rounds`) and the turn does not run as a person's client
  (`clients::Client::person`). In a person's own chat a run is one round, whatever number
  the client sends, and nothing stops it at a count. Ocean's own default limits no run,
  also not when a Stop hook or a wait for a provider hands on what is left of it. Verify
  with `cargo test --locked -p ocean-agent --lib native_runs::limits`.
- In `ocean.toml`, `[browser]` picks where each session's browser runs:
  `backend = "local"` (default) or `"remote"`. Local has `local_mode =
  "shared"` (default: one visible Chrome on `<config_dir>/chrome-profile` for
  every session, exactly the behaviour before per-session browsers) or
  `"per_session"` (private headless Chrome per session, `headful` opts into a
  window; opt-in until per-session screencast and local seed copy land).
  `"remote"` is always per session and ignores `local_mode`; with an http(s) `pool_url` (a browser
  computer leased from the browser pool; `fallback_local` defaults false).
  `max_sessions` (4), `idle_secs` (900) and `release_after_turn_secs` (300:
  a per-session browser is closed this long after the session's last turn
  finished, because there is no session-end event; `run_prompt` holds a
  `BrowserTurn` guard for this) must be at least 1; unknown keys are
  rejected, so the pool token can never be put here (it lives in the auth
  file). `AgentRuntime::browser()` hands the daemon the one `BrowserProvider`;
  `shutdown_browsers` runs at daemon shutdown, after plugin reaping and
  bounded to 8 s.
- In `ocean.toml`, `[provider_round_timeout_secs]` sets positive total ceilings
  for a provider or exact route, for example `glm = 1800` and
  `"glm/glm-5.4" = 2400`. Exact route wins, then provider, then
  `OCEAN_PROVIDER_ROUND_TIMEOUT_SECS`, then its `OCEAN_TURN_TIMEOUT_SECS` alias.
  Defaults are 1,800 seconds for HTTP rounds and 7,200 seconds for a delegated
  `native-cli` turn; the same overrides apply to both. The idle timeout remains
  controlled by `OCEAN_PROVIDER_STALL_SECS` (120 seconds by default); a
  `native-cli` turn waits at least 600 seconds, and only a longer setting
  changes that. Native heartbeat lines reset it and open native commands
  suspend it (not the ceiling).
  Native failures retain the latest CLI-reported usage snapshot. Unreported usage
  cannot be reconstructed. The text that the CLI had shown is saved like that of any
  other round, with the record of its steps (`ocean_protocol::native_run`).
  Durable errors classify idle stalls as `provider_round_idle_timeout` and
  total ceilings as `provider_round_timeout`.
- In `ocean.toml`, `[provider_retry]` supplies partial retry overrides keyed by
  provider or exact `provider/model`; exact routes win. Missing fields fall back
  to the process-wide `OCEAN_RETRY_*` policy and then protocol defaults.
- `src/oauth_refresh.rs` is the one place that renews a login: a block of Ocean's
  auth file, its backups, or the borrowed file login of the Claude CLI. There are
  two reasons: the token ends within five minutes, or a provider refused it.
  - `ensure_login_fresh(env, provider)` is the only entry for the first reason: turns,
    the advisor, compaction, the model list, `lend` and `/ready` call it before
    they resolve a credential. It waits for a renewal that another caller began, and
    never for the login of another provider. A turn begins the other renewals and
    waits for a stand-in's login only when it needs one (`failover::renew_stand_ins`).
  - Each login has one renewal at a time, in a task of its own, so a caller that stops
    waiting never loses a rotated refresh token. The daemon calls
    `finish_login_renewals` at shutdown for the same reason. A failed one rests for
    60 seconds. `Renewed` tells a refusal by the issuer, which needs the person, from a
    failure that passes.
  - Network work holds no auth-file custody. A response is merged after a fresh read
    under `ocean-providers::lock_auth_file`, only into the exact block that it renews.
    Removed or changed blocks are never resurrected. Blocking work stays off the
    async workers. Keychain logins are never written. A borrowed login that is
    published but not durable counts as renewed.
  Verify with `cargo test --locked -p ocean-agent --lib -- logins oauth_refresh`.
- `/ready` calls `AgentRuntime::renew_login_for_readiness`: a selected model
  without a credential gets its own provider's login renewed through the same
  path as a turn, then its snapshot is resolved again. It does nothing while
  the model has a credential.
- `openai-chatgpt` refresh uses the issued `client_id` in its OAuth block and a
  form-encoded grant with `resource=https://api.openai.com/v1`; it preserves
  account metadata and persists rotated access/refresh/id tokens under the
  same compare-before-publish custody. It never uses the Codex CLI client id.
- The shared create-new publisher sets Unix0600 before bytes and distinguishes
  pre-rename failure from published bytes whose directory durability is
  unconfirmed. Never roll back a stale credential snapshot, hold custody across
  network/await, or log provider bodies/tokens; refresh diagnostics use fixed
  class/status only. External CLI writers are not enrolled by this interface.
- The ignored live catalog probe requires `OCEAN_LIVE_MODEL_PROBE=1`; optional
  `OCEAN_MODEL_PROBE_IDS` limits exact ids. `OCEAN_MODEL_PROBE_PROVIDER` tests
  an explicit auth route and requires that exact-id filter. It sends only a
  fixed no-tools prompt,
  bounds each call to 45 seconds, and prints fixed error classes and token counts.
  It never refreshes credentials or constructs sessions/stores. Configured
  credentials alone do not prove entitlement or completed inference.
- `AgentRuntime::open_steering` registers the operator turn's request ID and
  `SteeringInbox` together, one entry per session, and returns a
  `SteeringRegistration` whose drop closes and unregisters it (only its own
  entry, by pointer). `PromptControl::steering` carries the inbox into every
  attempt of the turn, so the next route delivers what the failed attempt never
  read. `AgentRuntime::steer` checks the optional expected turn
  and pushes under the same registry lock, then returns the accepting turn ID.
  Missing, mismatched and closed targets return `Closed`. Room, subagent and
  direct turns carry no inbox and cannot be steered. Verify with
  `cargo test --locked -p ocean-agent --lib steering_`.
  (PR #129 reconciliation: the candidate's turn-bound registry archive,
  checkpoint-custody receipts, and `SteeringSnapshotChanged` detail retries were
  an independent #148 solution, superseded by main's #156 daemon-side ledger.)
- A failed, cancelled or timed-out turn reports the usage of the rounds it
  completed, read from the checkpointed assistant messages, with the last
  completed round's request as its context measurement. Those rounds were
  billed and saved. That reading is a floor: tool results saved after it are
  unmeasured. The agent marks it `TokenUsage.context_is_floor`, and the daemon
  labels a marked reading `provider_reported_last_completed_round`.
  Only a turn that fails before any round completes reports zero. Stop-hook
  continuations add their counters and replace the context measurement, which
  describes the latest provider request; a continuation that fails still adds
  the rounds it completed, and its reading stays marked as a floor even though
  the turn itself succeeded. A turn stopped at its turn limit is marked too:
  it ends on a tool round whose results were saved after the measured request.
  The daemon must take the label from that mark, never from the turn's `ok`.
- `AgentRuntime::model_is_routable` delegates to the turn resolver and wire-model construction without mutating selection or contacting a provider. Routability is not readiness, entitlement, or successful inference.
- Persist local model selections as a provider and exact wire ID, and resolve the qualified route on every resumed turn.
- Refresh the facts of the selected model (`refresh_model_facts`) before provider
  history shaping and manual compaction: the operator's settings for the exact
  route first, then what the route's own server lists. A local server is always
  asked, and a provider only about a model that Ocean's table lacks. A turn may
  load an idle Ollama model for it. Compaction does so only once there is something
  to summarize, inside its own time limit. Keep the
  agent and provider selection budgets equal.
- Preserve session compatibility unless a migration is documented.
- `Model::from_selection` in `ocean-protocol` constructs the wire model of every
  route with the id, address and limits of the selection.
  GPT-5 and later with an OpenAI API key construct `openai-responses` models;
  same-route encrypted reasoning survives history shaping. GPT-4 models and
  compatibility routes retain Chat Completions and the existing thinking strip.
  Authored agent model validation checks production routing, not picker
  membership, so older pinned ids remain valid and keyless test routes fail.
- Session-config model pins update model/provider together under the same
  per-session lock as turn persistence and increment the persisted monotonic
  `config_revision`; explicit creation may atomically seed one already-resolved
  model/provider pair at revision one, while legacy session files deserialize
  that revision as zero.
  `SessionModelConfig::model_spec` reconstructs catalog provider/model routes
  for turn resolution so resumed API pins retain their selected auth; custom
  and non-catalog legacy ids keep bare-id behavior.
  Detail and bounded sync projections carry the same revision. Optional config reads must distinguish
  an absent session from unreadable/corrupt storage so daemon adapters map only
  genuine absence to 404.
- Resumable session discovery propagates directory enumeration, entry metadata,
  and candidate existence errors before selecting or healing duplicates. Only
  `NotFound` means absence; following directory symlinks and loose legacy files
  remain supported. Duplicate discovery after a successful atomic save is
  best-effort: warn on failure without failing the completed save.
- The session goal (`session/goal.rs`) reaches the model only as a framed block
  after the surface flag in each new user message. Keep it out of the system
  prompt and tool list, and never rewrite an accepted message: a goal change
  must not cost the provider's cached prefix. The text stays one quoted JSON
  string with Unicode line breaks and direction marks escaped, the size limit
  applies to that string, and `turn_notes::strip` hides the block from people.
  The turn after a goal ends retracts it once; the newest stored block decides
  whether that is owed, because an older daemon drops the saved flag. A stored
  goal this daemon cannot read is ignored, never a failed load. `room_session`
  latches on load once a Room has used the session: it drops the goal, refuses
  new ones, and no later turn clears it. Verify
  `cargo test --locked -p ocean-agent --lib goal`.
- `Session.context` is what filled the window at the latest answer
  (`src/context_record.rs`). `RequestMeasured` replaces it, a compaction
  estimates it again, and a native CLI turn, which is not measured, removes it.
  The parts add up to the provider's count of the prompt. One this daemon cannot
  read is dropped, never a failed load.
- `system_prompt::rules_files` and the turn prompt read the instruction files
  through one function, so the list cannot differ from what a turn loads. An
  `assistants/<FLAG>/system.md` that takes the place of a client's text is one of
  them, and its bytes count as rules in `Session.context`. Ocean's own client text
  is no file and counts as system prompt.
- `Session.edits` (`src/session/edits.rs`) lists every file the session's edit
  tools wrote, by its whole path. Each checkpoint adds to it, so an edit cannot
  look like somebody else's when its row is gone. It also keeps the folders they
  ran in, because a row names a relative path without one: the text of an edit is
  shown for a file only when no other file can be meant. `Session.rows_dropped`
  says that an earlier version dropped older rows. A session stored without the
  two gets both from the rows it has left, and `/diff` then says that the record
  may have a gap.
- `src/session/saved_job.rs` reads a factory job from its session file for
  `src/bin/ocean-code-replay.rs`, which measures a starting pack of `ocean-code`
  (rules in [`crates/AGENTS.md`](../AGENTS.md)). Nothing of it reaches a turn.
- `src/turn_replay.rs` plays a saved chat, which `src/session/recorded.rs` takes apart,
  through `run_prompt` for the program `ocean-turn-replay` (how to use it:
  [`ops/README.md`](../../ops/README.md)). It exists only under `test-observe`, so no
  release has it. `Recording::take_over` comes after everything that adds a tool to a turn
  and wraps them all: a recorded call never reaches a tool, whatever its name. Its result
  goes through `ocean_runtime::capability::show_again`, because a saved chat has command
  output as it was before the turn minimized it for the model. Keep `take_over` the
  last step before the loop starts, and let it clear whatever new part of `AgentConfig`
  acts, asks or reads the disk. The program shuts the owner's environment out before its
  first thread, and prints no name, path or word of a chat, not even in an error. Verify
  with `cargo test --locked -p ocean-agent --lib replay` and
  `cargo test --locked -p ocean-agent --test turn_replay`.
- `src/harness_profile.rs` says which tools and output rules a client's turns get. The
  daemon and the replay ask it, so that both send the same requests.
- `src/starting_pack.rs` puts the code that a task names in front of the first message
  of a chat, when `[code] starting_pack` says so. The pack is part of the accepted
  message: only a chat that has asked no model gets one, a turn that goes on (`carried`) and a
  wake none, and it never changes. The work runs in a thread of its own and goes on when the
  message stops waiting, so a slow repository is ready for the next chat. A request that
  a summary repeats is without it, and it does not count where a trim asks how long the
  request is. The trial goes by the last digit of the chat's id, which
  `docs/OPERATIONS.md` counts by, so keep the two together. A pack must not show code to
  an agent that may not `read` it, nor in a chat where a `PreToolUse` hook runs for
  `Read`: that hook would not see it. Verify with
  `cargo test --locked -p ocean-agent --lib starting` and
  `cargo test --locked -p ocean-daemon --test starting_code`.
- `src/handoff.rs` writes the handover of a session into
  `<workspace>/.ocean/handoffs` from the session record alone, without a model
  call: the user's requests word for word, the last answer, open tasks, the goal,
  the changed files and those that an undo changed since that answer, each with a
  size limit. The request of a running turn without a row yet is
  taken from `durable_turn`, and only a real compaction counts as a summary of
  the earlier part. A runtime note and the daemon's continuation of a turn are
  no requests. A room session is refused, because a Room's words stay in the
  Room. The other way round, `confine` in `room_resources.rs` refuses a
  handover below a contributed folder, by its name. Only claims that the files bear out when it
  is written are kept, so one that fails when it is opened says that the code
  has moved on. A claim can name a link to another disk: `keep_files` leaves out what does
  not answer, when it is written and when it is opened. Verify `cargo test --locked -p ocean-agent --lib
  session_inspect` and `cargo test --locked -p ocean-agent --lib
  session::edits`.
- Session model-pin provenance uses the existing monotonic `config_revision`:
  a positive revision proves an explicit config mutation, while revision zero
  (new inherited or legacy) retains the former model-difference fallback. The
  shared `SessionModelConfig` resolver is the sole authority for config
  projection and turn selection; global-model equality must not erase a pin.
- Permission-mode persistence atomically writes the authoritative three-state
  file and reports write failures. Load old booleans as automatic/skip-all; the
  legacy `yolo_pref` is a best-effort downgrade mirror, while current boolean
  reads derive from the authoritative mode so the two cannot disagree live.
- `src/project_instruction.rs` resolves project imports from the actual turn
  cwd. The nearest `.git` marker is the workspace boundary, including for
  linked worktrees and nested repositories. Outside Git, the turn cwd is the
  workspace root. Only the exact canonical root in the daemon's
  `[[project_compatibility]]` allowlist enables named sources. Project records
  and session metadata confer no import authority. See the
  [operator migration guide](../../docs/OPERATIONS.md#project-instructions).
- `src/skills.rs` says which folders of skills count for a turn: the user's own,
  and before them a project's own once a `[[project_compatibility]]` entry names its
  root. A turn's message names the skills that its prompt asks for, from the list in
  memory; `read` answers `skill://`, from the disk. Hints go into the new message
  only, never into the system prompt, so a changed skill costs no provider cache.
  What was told is read from the messages the model still sees. An agent without
  `read` and a command-line model get no hints. See
  [Skills](../../docs/OPERATIONS.md#skills) and run
  `cargo test --locked -p ocean-agent --lib skills`.
- `src/project_mcp.rs` imports project stdio servers per turn. In operator
  `ocean.toml`, add one `[[project_mcp]]` per server with `root`, `source`, `name`,
  absolute `command`, and matching `args`. Use an existing project/source grant.
  Optional `credential_env` lists exact names from Ocean's `tools.env`.
  Check credential names and literal values with `cargo test -p ocean-agent project_mcp`.
  Verify with `cargo test --locked -p ocean-agent --lib project_compat_mcp`.
- `src/project_command.rs` reuses exact canonical-root grants and confined
  reads for the read-only Claude/OpenCode command catalog; bounded top-level
  Markdown imports expose metadata only, reserving native names and rejecting
  duplicates and unsupported syntax. Commands and skills share
  `ProjectSource::Opencode` (`OpenCode` compatibility alias) with the `opencode` configuration spelling.
  Explicit SDK intent reloads grants and templates on every invocation and
  requires the catalog canonical root. Literal one-pass `$ARGUMENTS` expansion
  accepts at most 16 KiB of arguments and 64 KiB of expanded user text.
  Verify with `cargo test --locked -p ocean-daemon --bin ocean-daemon project_compat_command`.
- Nothing that differs between two worktrees of a repository, or from one commit
  to the next, may enter the system prompt or the tool definitions: a provider's
  cache starts at their first byte, and Claude and DeepSeek share it between
  chats. Folder, workspace root, branch and commit go into every turn's user
  message, as the `[workspace: ...]` line after the goal and the undone changes
  (`Session::workspace_line`), and instruction files are named relative to the
  workspace root. `ocean_agent_sdk::turn_notes` defines the frames of these notes
  and drops them for every reader of saved messages. Verify with
  `cargo test --locked -p ocean-agent --lib steady_prompt`.
- `src/native_instructions.rs` writes the system text of a turn on a native CLI: a base
  text of its own, the workspace rules, the instruction files, the client and the folder
  agent. It names no tool of Ocean, because such a program has none, and leaves out what
  `system_prompt.rs` says about memory and missing tools. It gets at most half of what
  the program reads. The files nearest to the turn's folder come first; one that has no
  room, or that Ocean itself did not read whole, becomes its path with "Read this first".
  Never drop one without that line. The person hears once per chat which files those
  are. Verify with `cargo test --locked -p ocean-agent --lib native_instructions` and, with
  the real daemon, `cargo test --locked -p ocean-daemon --test native_prompt`.
- `src/system_prompt.rs` walks cwd to root. The presence of `AGENTS.md` wins
  within its directory, and `.ocean/AGENTS.md` applies only within `.ocean/`.
  When native guidance is absent, one opted-in fallback can supply the
  directory's instructions. A conflict skips that directory and logs both
  sources. Read regular files through link-safe paths, retaining at most 64 KiB
  of content per file and 192 KiB of instruction text per prompt.
  Diagnostics name the source and path without including file contents.
- `src/folder_rules.rs` tells the rules of a folder that is not on the way from
  the turn's folder to the root, once a tool read or wrote a file there. It is a
  `RoundListener` of ocean-runtime, so its text joins the runtime note after the
  tool results. It keeps no state: what was used and told is read from the
  messages the model still sees. That is why a restart repeats nothing and a
  summary brings a piece again; never replace it by a list kept in memory.
  It picks the file and reads it like the system prompt, so a folder's text never
  gets more trust than the root's: links, a missing grant, an ignored file,
  `node_modules`, a nested repository and a folder outside Git bring nothing. Each
  line of a project's text is quoted with `> `. Names such as `lib.rs` or
  `src` match only with a folder that says which one is meant. A new tool that
  names its file in `path` counts by itself; another one belongs in `used_by`. A file
  can be on a dead disk, and its name stays in the history for good: ask about it with
  `ask_about_files` (`Seen::on_disk`), and read only what answers.
  Verify with `cargo test --locked -p ocean-agent --lib folder_rules`.
- OMP context comes from the context assembler and rules/config discovery
  mechanisms in the [OMP port map](../../docs/specs/2026-07-03-omp-port-map.md)
  at audited revision `03c48d073bd4849726cc14750b5aecfa310bdf26`.
  This slice uses per-directory discovery for plain prompt guidance with
  explicit Ocean trust. OMP's `@` imports, layered rule delivery, and
  conditional streaming rules remain outside this contract.
- `agentdir::resolve_snapshot` parses runtime fields only from the caller's
  immutable relative-path byte map and never reopens the live tree; it only looks
  whether an unnamed program with a space or `=` in its path exists. The caller
  owns confined capture and hashes the same bytes it passes to the parser.
- `agent.toml` refuses an unknown key, also inside `[[subprocess_capability]]`,
  and names the nearest known one, because a misspelled limit must not read as no
  limit. A new setting is a field of `agentdir::AgentConfig`. Its errors are one
  line and never quote a value or the file's other lines, because the file can
  hold a key and the errors reach clients that may not read it. For the same
  reason an unnamed `[[subprocess_capability]]` whose `command` has arguments, or
  variables before it, and is no existing program is named after its first word,
  and `TOKEN=abc ./serve` after `TOKEN`. A quoted value can have spaces, so no
  later word is safe. `agentdir::validate` reports settings that parse but do
  nothing, such as `yolo = true`.
- `config_dir_from_env` delegates directory selection to
  `ocean_providers::default_config_dir`, keeping state and default auth under
  the same Windows profile. Only when that returns None does Agent retain
  its historical relative `.ocean-rs` fallback.
- `AgentRuntime::config_dir()` is the read-only daemon authority captured at construction; daemon-owned adapters must use it instead of re-reading process-global config environment during requests.
- `builtin_provider` builds the built-in tools for both capability registries and
  is the one place that reads `OCEAN_SEARCH_ENGINE`, once for each registry, so a
  running daemon never changes its tool definitions. `native` selects
  `ocean-search` behind `grep` on macOS and Linux; without the setting, and for
  any other value, `grep` uses `classic`. See the
  [operator note](../../docs/OPERATIONS.md#search-engine). Verify with
  `cargo test --locked -p ocean-agent --lib search_engine`.
- Do not add new instruction sources without tests proving ancestor/nested cwd behavior.
- Project index mutations in `src/project.rs` hold the stable
  `.projects.json.lock` file lock across fresh read, mutation and durable
  publication. Independently opened handles serialize both threads and processes;
  never unlink the lock file. Publish through unique create-new temp siblings,
  and keep lock-free readers on complete atomic snapshots.
- `src/git_project.rs`: the Git repository of a chat is a project that nobody has
  to register. It is held in memory, marked `implicit`, and never written to
  `projects.json`; its id is a UUIDv5 of the `origin` address without scheme,
  login, letter case and `.git`, else of the common Git folder. Read Git's files
  and never start Git here. Lists use `project_index`, which looks at a folder once
  and keeps the answer; `project_of_folder` looks again, for one chat. A registered
  project always wins: the one of the nearest folder in the same working copy, else of
  the main checkout, else of the nearest folder above. Saved notes go by
  `project_of_notes`: either kind of project, and for an unregistered copy the project of
  the one copy that is registered. Several projects can be in one repository, so the
  `place` of `NoteProject` is the mark of the repository only for the project of the
  whole of it. `upsert_project` lets the chats below a newly registered folder keep the
  notes that they could use. `older` of `NoteProject` names the projects that an Ocean from
  before 2026-12-26 may have taken for the folder; it is found when a chat asks. A folder
  can be on a disk that does not answer. So nothing asks about one but `ocean_spawn::folder`:
  `ask` and `ask_one` in code that blocks, `read_in` and `look_in_time` in async code, and
  `start_in` for a program. Each question has a thread of its own and a limit, and
  what hangs is known, so nobody waits for it again. `ask` leaves out what says nothing for
  3 seconds and gives those behind it more threads, so a dead disk takes nothing away from
  the others. A disk may need more to wake up, so whoever refuses or decides something for
  want of an answer awaits `look_in_time` first, which gives it ten. Work in `read_in` that
  hangs although the folder answers, as behind a link, does not begin there again. So work
  that depends on more than the folder, such as a file or a chat, belongs in `read_about`,
  which says on what: otherwise one file on another disk takes the folder away from
  everybody. Await `reach` before you read a file that somebody names, and ask about many
  files with `ask_about_files`, which loses one thread for a folder and not one for each, and
  gives a disk its ten seconds to wake up, because a handover without a file stays so. Never
  call one while you hold what others wait for, such as the store of
  notes. The settings ask too, about all trusted projects at once (`ProjectRoots`), because
  every turn reads them: one that says nothing counts again once it answers. What was not heard
  of is not gone. Whoever else wants to know
  something about the folder of a chat or a project (whether it is there, its branch) asks
  `AgentRuntime::folders` and starts Git only in what that returns: `stat` and `git` never
  come back from a dead disk. `dead_disk::DeadDisk` plays one in a test. A turn and its
  hooks do much there on async threads, so both `prompt_inner`, before the hooks, and
  `dispatch_turn`, before each try, wait in `folder_wait.rs` until the disk answers: do
  nothing with the folder before that. Only after `ocean_spawn::folder::PATIENCE` is it told,
  because a disk may have to wake up: clients hear `ProviderWaiting` with the phase `folder`
  and then `over`, hooks hear that the turn is silent, `TurnSigns::waits_for_disk` says why,
  and the turn can be stopped (`cargo test --locked -p ocean-agent --lib folder_wait`). A
  `ProjectIndex` is made for the folders that somebody asks about and does not look again.
  `delete_project` lets the chats of the folder keep all notes that they could use, when
  another project is registered for the same folder. Extension scope and the folder of a voice
  conversation use registered projects only (`list_projects`, `owning_project_for_root`). Verify with
  `cargo test --locked -p ocean-agent --lib git_projects`.
- Project ownership resolution must compare canonical roots after the cheap exact
  lookup and when mapping a linked worktree's Git common directory back to its
  main checkout; path aliases such as macOS `/var` and `/private/var` are the same
  authority boundary, not project-less sessions.
- Turn persistence is incremental: save the accepted user message before provider execution, then save only at provider-valid round boundaries where every assistant tool call has its ordered tool result. Never persist an orphan tool-call batch.
- `settle_client` settles both names of a turn by `ocean_core::clients`: the one
  its chat is saved under and the client it runs as. The flag, client text and
  rewind tools follow the second; a "surface switch" line is written exactly when
  the flag of the first changes. A wake changes neither, so with the same `PromptControl` the
  system prompt and tools stay the same bytes. Verify with `cargo test --locked -p ocean-agent --lib client_names`.
- `client_text.rs` picks the "Current client" section of a turn's system prompt: a
  non-empty `assistants/<FLAG>/system.md`, or else the text in `ocean_core::clients`
  plus "Nobody can answer here." where the row says so. A client name never reaches
  the prompt. The session keeps `client_profile` (name, `built-in` or `file`, first
  8 digits of the text's SHA-256) of its latest turn, and the session detail shows
  it. Verify with `cargo test --locked -p ocean-agent --lib client_`.
- For eligible operator turns with a TUI or ACP harness, persist the checkpoint history projection
  with the original transcript under the existing session operation lease. Session
  detail and search read the original rows. Verify with
  `cargo test --locked -p ocean-agent --lib checkpoint_rewind_`.
- A saved session is append-only, for every provider and client. `run_prompt` shapes
  `history`, a copy for the request, and saves only `session.messages`: never write
  a shaped row back, and never drop one. What the model reads changes in three
  recorded ways: rows are added, a rewind, or a summary or hide step
  (`ContextHistory`). `run_prompt` gives every session a context history, because
  earlier versions cut sessions without one to 200 rows. On one route, a request
  starts with the bytes of the one before until a rewind or a step: the provider's
  cache needs that.
  - `ContextHistory::hide_oldest` limits what is sent, when a turn starts or moves to another route (see
    `ocean-runtime`). `compact_history` blanks old tool output instead, only where
    `context_budget` is `None` and the route is not a native CLI: small windows.
  - `session::is_request` tells a person's request from Ocean's own user rows, a wake
    among them. The
    handover, `/compact` and a hide step repeat the latest request by it; a hide step in a turn that
    moved repeats all of that turn's requests.
  - `sent_history.rs` sends only the two ends of an answer over 64,000 characters
    that ran into its output limit.
  - Session files are never deleted for their age unless the operator sets
    `OCEAN_SESSION_TTL_DAYS`.
  - A second file of one session id is removed only when the file that stays has
    all its rows. Otherwise `clear_other_copies` renames it to
    `<id>.json.kept-<ms>`, which no reader opens.
  Verify with `cargo test --locked -p ocean-agent --lib saved_history`.
- Spawned agent loops must remain owned by the parent turn future. Dropping the parent must abort the child; Tokio's default detached-on-`JoinHandle`-drop behavior is unsafe for side-effecting tools.
- Hub-routed turns keep the agent loop and tools local. The relay receives
  the upstream API and base URL separately from the hub destination. The
  local account pool applies only to direct routes. Verify with
  `cargo test -p ocean-agent hub_route`. The other side is `src/lend.rs`: one request
  of another Ocean with the logins of this one, through the same account pool, always
  in priority order: a borrowed turn is one request per round. Its
  answers end a rest but do not make a route count as one that ran a turn here.
- Provider failover pins one session id and holds one per-session turn lock across all attempts of a turn, reusing the accepted request and the finished rounds of the ones before; never allow an intervening turn, append the operator prompt twice, or orphan an acceptance-only session.
- Failover reads `ocean_protocol`'s failure table (`Error::failure`): a limit, an
  outage, a timeout, a spent quota or balance (HTTP 402), a rejected login and a
  model outside the plan move the turn on. A bad request, refused content and a
  cancel do not. The round retry has done its waiting by then.
- A turn moves in any round, as long as that round showed nothing
  (`TurnFailure::streamed_output`). The rounds before it are checkpointed, so the
  next attempt loads them from the saved session (`dispatch_turn`'s `carried`),
  answers only that round, and never runs a finished tool again. Output, usage,
  round count, tool activity, `accepted_user_boundary`, undo and runtime notes
  cover the whole turn. The prompt, tools, pictures, window and hide step are
  built for the new route. A native CLI moves on only when it refused before any
  text, step or token use; one that went silent never does.
- A turn starts only on a route that is ready, with one exception: a native CLI that
  did not say in time who is signed in (`NativeCliNoAnswer`). A stand-in that is
  ready comes first; without one the turn tries the CLI, also with `exact_model` and
  with `fallback = "none"`, because it is the route that was asked for.
- Each route is asked at most once, in the order of
  `ocean_providers::turn_fallback_candidates`: where this chat last finished a turn
  (`Session::finished_route`), the last good route of all chats, then the list.
  When every route refuses, the first refusal is reported and the others are named.
  When a stand-in fails in another way, its error also says why the model that was
  asked for did not run.
- `src/resting.rs`: when every route refuses, `PromptControl::resting` gets those whose
  limit ends, and the daemon decides whether the chat waits. The turn that goes on
  hours later is another one (`going_on_after`): it takes over the request's
  `accepted_user_boundary`, adds no message, and counts only its own rounds and
  tokens, because the turn before it has reported the others. Its first round waits as
  long as a later one, and an outage beyond that puts it back to waiting. So does a
  route that is not ready before the turn for a reason that passes by itself
  (`failover::is_out_of_reach`): a login hub that does not answer, or a login that could
  not be renewed just now. The marker of such a turn has the boundary from its admission
  on (`TurnProvenance::goes_on`), so its message is never saved twice, however early it ends.
  Verify all of this with `cargo test --locked -p ocean-agent --lib -- carry_on failover`
  and `cargo test --locked -p ocean-daemon --test provider_moves`.
- `src/local_only.rs` decides whether a chat stays on its owner's own computers.
  `Session::local_only` holds the answer, and every request of the chat carries it in
  `StreamOptions::local_only`, which `ocean_protocol::stream_simple` enforces. A new
  small call about a chat or a room takes the mark as a parameter
  (`complete_once`, `complete_shaped`) and must never leave it out. The route of the
  first turn decides, then only a choice for the chat itself (`set_session_model`, the
  config PATCH), never the `model_id` of a turn, which a client may have left from
  another chat. `with_local_only` is the mark of an agent, a room or a sending chat,
  which no choice takes away. A room's own sessions follow nothing but that. A tool
  that asks models itself reads `SessionContext::local_only`. Whoever makes a
  `NoteReach` for a turn tells it the mark with `for_local_chat`, for a Room too. Verify with
  `cargo test --locked -p ocean-agent --lib local_only`, `cargo test --locked -p
  ocean-protocol --lib local_only` and `cargo test --locked -p ocean-daemon --test
  local_only`.
- `src/local_window.rs` asks a local server for its window again before every round
  after the first. A round that no longer fits is not sent, and `failover.rs` runs it
  once more with the history fitted to the new window, as it does after a server's own
  refusal for lack of room.
- `src/shaped_answer.rs`: an answer that Ocean reads itself comes as JSON of an
  `AnswerShape`, never from the words of a model. One of the wrong shape gets one more
  try.
- A mesh turn uses the local API routes in `OCEAN_LOCAL_FALLBACK`.
  With the default policy, a mesh attempt that fails before output and has no
  eligible alternate reports “The mesh model is not answering.” Verify with
  `cargo test --locked -p ocean-agent --lib mesh_fallback`.
- Named-agent `agent.toml` can set `fallback = "none"` to forbid substitutions,
  or `fallback = ["model-id", "provider/model-id"]` to allow exact stand-ins from
  the daemon's ordered candidates. An id that its provider retired allows the
  model that took its place. Omission preserves daemon-wide behavior.
  Apply the policy before provider deduplication on selection-time and in-turn
  failover, including local/mesh routes. A blocked reroute ends before a tool
  call and reports the requested model and reason. The selected model,
  explicit per-turn overrides, and same-provider account retries keep their
  normal precedence. An unresolvable agent model always fails the turn.
  Verify the package policy with
  `cargo test --locked -p ocean-agent --lib -- fallback`.
- `AgentTurnRequest::exact_model` runs one turn on the requested model or fails,
  whatever the daemon or the package policy allows. It never uses another
  provider and never replaces an unresolvable agent model, and it reports the
  bare provider or credential error. Another login of the same provider may
  still serve the turn. The daemon refuses a model that another one replaced
  (`successor_of`). The turn marker stores the model
  (`DurableSessionTurn::exact_model`), so a restart continuation runs on it or
  fails too. The TUI and web apps do not set it. Verify with
  `cargo test --locked -p ocean-agent --lib -- exact_model`.
- Selection-time and in-turn failover reroutes persist additive optional
  session fields `requested_model` and `reroute_reason` on both `Session` and
  `SessionDetail` (serde default + skip-if-none; legacy files deserialize them
  as `None`). `model`/`provider` are the session's AUTHORITATIVE pin (read by
  `SessionModelConfig::from_session` for daemon turn selection) and are NEVER
  overwritten by an existing-session turn; what actually ran is recorded
  separately in `effective_model`/`effective_provider` (set every turn, the
  ROUTE's provider — e.g. `claude-code` — not the wire model's protocol
  provider). Both reroute fields are assigned unconditionally — an ordinary
  turn clears them. A reroute is signalled by `requested_model`/`reroute_reason`
  being PRESENT, not by `requested_model != model`: when a rerouted turn
  CREATES the session, the pin is the requested route
  (`Session::new_with_route`), so `requested_model` EQUALS `model`.
  `reroute_reason` is a fixed typed class (`rate limited`, `usage limit
  reached`, `no balance`, `model unavailable`, `server error`, `connection
  failed`, `timed out`, `missing credential`, …), never a raw
  provider error body; the operator's ORIGINAL requested model is preserved
  across a second reroute. A failover substitution must
  never become a durable selection change: the next turn re-selects the
  pinned (requested) model, and an ordinary claude-code turn must not rewrite
  the OAuth provider pin to the wire model's protocol provider.
- Reroute detection compares the (provider, model) ROUTE pair, not the model
  id alone: a same-model fallback through a different provider
  (claude-code/claude-opus-5-5 → anthropic/claude-opus-5-5 via
  `OCEAN_PROVIDER_FALLBACK`'s `provider/model` entries) IS a reroute — it is
  recorded and emitted. When both routes carry the same model id, the
  `ModelRerouted` event's requested/effective strings are provider-qualified
  (`claude-code/claude-opus-5-5` → `anthropic/claude-opus-5-5`), never bare
  identical ids; different-model reroutes keep bare model ids. Only fixed
  route identifiers enter these strings.
- Session creation pins the selection ROUTE everywhere: ordinary creation in
  `run_prompt`/`run_fake_prompt`/`create_session_with_model` uses
  `Session::new_with_route(id, snapshot.model.id, selection.provider)` — a
  claude-code OAuth selection persists `provider = "claude-code"`, never the
  wire model's protocol `anthropic`, even when a pre-stream failure makes the
  accepted-user checkpoint the first durable write. `Session::new_with_id`
  (protocol-provider pin) is test scaffolding only (`cfg(test)`).
- The per-turn model override and the failover decisions read their
  environment from the same source (`turn_env()`). Outside tests each call is a
  fresh `ProviderEnv::from_process()` read (not one cached snapshot per turn);
  under `cfg(test)` both see the injected hermetic env.
- A provider whose logins all rest is no fallback, at selection time, in a turn and
  in the list of `/ready`. An explicit ready primary is still asked.
  The log line of a new rest names the
  provider, reason, refusals in a row and length, never a body, a credential or
  an account.
- Track-0 room prompt guidance is retired; prompt assembly must not infer a closed room role from agent-turn input.
- Desktop Surface guidance is exclusively `surface-tauri` and uses the shared
  Leptos component contract; do not add parallel desktop prompt families.
- `src/session/index.rs` answers every question about all sessions at once from
  `<config_dir>/session-index.db`: the list, history search, unfinished turns,
  owed continuations and last turns that ended badly (`session_overview`). It is derived. The session files stay the only authority,
  and saving, resuming, healing and GC never read it. Every read first walks the
  store and parses again only files whose time or size moved, so another writer,
  a restored backup or a deleted folder needs no notice, and a lost, damaged or
  foreign index is built again. Only the later pages of a list skip that walk:
  they continue what the first page found. Do not write to it from a save, and do
  not walk the session files elsewhere to answer such a question. Raise its
  `VERSION` when a column changes or a rule that fills one. It repeats what
  sessions say, so it is readable by its owner only and drops text with the file
  it came from. Verify with
  `cargo test --locked -p ocean-agent --lib session::index`.
- Persisted history search ranks the display-projected user/assistant text in that index, whatever the size of the session files. It must never inspect tool payloads/raw provider messages or invoke providers/embeddings. Verify with `cargo test --locked -p ocean-agent --lib session::search`.
- A client that shows a session reads a `SessionWindow` of it
  (`src/session/window.rs`): the newest messages, bounded in number and bytes,
  then the ones before by cursor. Rows only get added, but earlier versions dropped
  the oldest on save, so a cursor can be from before a cut. A `TranscriptCursor`
  therefore names a message by row and time, and clients send it back unread. Windows that meet repeat nothing, miss
  nothing, and agree on which components are on screen. Verify with
  `cargo test --locked -p ocean-agent --lib session::window`.
- What a chat tells people about itself is one line in the live chat and the same
  line when it is read again. `ocean_agent_sdk::notices` words it for both, and
  `src/session/notices.rs` puts it before the row it belongs to, in windows only.
  A switch of model or login, what hooks stopped, and a message that no model may read
  are saved once in `Session.notices`;
  jobs, summaries and changes that `/rewind` made follow from rows that are saved anyway. Verify with
  `cargo test --locked -p ocean-agent --lib notice`.
- `PromptControl::without_tools()` is the fail-closed no-capabilities boundary.
  Legacy `with_tool_allowlist` ignores an empty list and never widens; an
  unknown name in either allowlist refuses the turn.
  `with_session_tools` adds what sends work to other sessions. Unlike extra tools it does
  not keep a chat from a native CLI route, which goes without them. `reading_only` holds
  the turn of a helper to `ocean_runtime::reading`, whatever its lists say.
  `with_strict_tool_allowlist` instead captures an exact-name ceiling applied
  after ambient, extra and admitted Room tools; empty/zero-match fails before
  inference with a fixed error ineligible for provider fallback. The ceiling
  survives retries. Strict subprocess capabilities refuse before dispatch;
  `without_tools()` remains stronger. Text-only fake providers cannot establish
  a usable strict ceiling and refuse it. This is tool selection, not caller
  authentication, filesystem confinement, memory isolation or runtime revocation.
- `src/notes.rs`: an ordinary turn can use the notes of its project, registered or
  not, and the operator's own (`notes_in`; what follows a repository to another
  project is in `../ocean-memory/AGENTS.md`). New ones go to the project, with
  `personal: true` or without a project to the operator's own, where all from before
  2026-12-25 are. The first message of a chat, and no other, tells up to five that
  fit what was asked, 600 characters of each, only when nothing keeps the agent from `recall`. A
  command-line model, which has no tools of Ocean, is told them as well.
  They share the block of the skill hints (`notes::advice`), which begins with
  `turn_notes::ADVICE_START` and ends at its first empty line: so an older Ocean drops
  it from a transcript too, and nothing in a note may hold such a line. Never put a
  note into the system prompt. All use the one store of `MemoryToolsFactory`, on
  threads that may wait. Chat, client and commit of a note come from Ocean, never from
  a tool argument. Only `AgentRuntime::admit_room_memory` issues an opaque Room handle
  from typed admission evidence. A Room reads and writes its own notes only and is
  told none; it and a turn without memory lose the ordinary memory tools. A job
  (`undo::is_factory`) has `recall` only, and its prompt says nothing of `retain`: what
  it learned must wait for the merge. So has a helper (`reading_only`), if its agent lists
  that, and no lesson is taken from it: what it found out is for whoever sent it. Verify with
  `cargo test --locked -p ocean-agent --lib notes`.
- `src/lessons.rs`: the `lesson:` lines in the last message of a job (`undo::is_factory`,
  a turn that went well) wait in the store, with the files they name. `settle_work`, for
  the daemon's route after the owner's key, is the only way to offer them to other chats,
  and tells the job's chat by a runtime note at its end, once for each outcome. The
  factory's text (`ocean-core/src/clients/factory.md`) asks for those lines. Verify with
  `cargo test --locked -p ocean-agent --lib lessons`.
- `src/own_notes.rs`: the owner lists, adds and forgets notes, for the daemon's routes
  after the owner's key. Such a note has the nil chat, and agents are told that the
  operator wrote it, so nothing else may save one without a chat. Without a folder it is
  one of the operator's own. The same command verifies it.
- An opaque Room memory handle may carry `RoomMemoryAuthority`, attached by
  every daemon admission. All three memory tools invoke it before the mutex
  wait and again under the acquired memory guard before SQLite I/O, with fixed
  typed refusals. `memory_edit` also goes through the runtime permission gate.
  No Room guard spans the memory wait;
  daemon admission mints scopes after releasing the Room guard. Observed
  revocation stops subsequent operations; authority validation and memory I/O are separate
  stores and do not cancel already-running synchronous operations.
  Verify tool wiring with `cargo test --locked -p ocean-agent --lib memory`.
- History and contributed-folder handles are non-Serde, with fixed Room, Agent
  and binding generation supplied to daemon authority on every call. Model
  arguments cannot select those identities. Folder operations also revalidate
  grant generation and bounded read/list budgets; they never write or execute.
  Backend callbacks own current generation decisions; handles alone do not
  prove revocation through an entire in-flight operation.
- Contributed-folder I/O captures the stored canonical grant root through
  no-follow component handles. Point-in-time `confine` output is a projection,
  not filesystem authority: actual list metadata and regular-file reads use
  those captured descriptors, refuse root/parent/leaf symlink substitutions and
  special files, and fail closed on non-Unix platforms. In-root aliases remain
  compatible only after resolution followed by confined descriptor traversal.
  UTF-8 chunks reject invalid bytes and defer only incomplete trailing sequences
  before EOF; folder text never uses replacement characters for invalid data.
  Read chunk budgets are 4–524,288 bytes (default 65,536): schema and execution
  reject unsupported budgets with `invalid_chunk_budget`, without clamping or
  resolving/accessing contributed-folder files; refusal auditing remains.
  Execution checks the JSON budget before unsigned narrowing: negative,
  fractional, oversized or nonnumeric values use that same typed refusal and
  audit. Omitted or null budgets retain the default.
  Supported continuation offsets advance across complete scalars; EOF
  returns no continuation. Listings require complete UTF-8 entry names and
  refuse invalid bytes with `filename_not_utf8` or names over 255 characters
  with `entry_name_too_long`; never return replacement/truncated names or a
  partial listing on those failures.
- Apply the immutable capability intersection after all ambient tool providers
  are assembled. It is a Room's grant, or a named agent's nonempty `capabilities`
  (`AgentConfig::capability_limit`) on a direct turn, where `tools` narrows as well.
  Reserve `room_history`, `room_list`, `room_read` and the three
  `room_mail_*` names against ambient providers, then append only admitted
  tools. `without_tools()` wins over every handle. Ordinary controls retain
  operator memory and existing prompt bytes unless an explicit Room context is
  attached.
- `src/room_mail.rs` owns the opaque read-only mailbox reader (issue #553):
  three reserved tools — `room_mail_list`, `room_mail_read`, `room_mail_search`
  — over a daemon-owned `RoomMailSource`. Only `AgentRuntime::admit_room_mail`
  issues the handle from the same admission evidence as history. The backend
  receives the fixed Room/agent/generation scope on every call and re-checks
  current admission itself; no model argument selects a Room, agent, mailbox
  or credential, and no write, send, reply, forward, delete, mark or move
  operation exists on the handle or the source. Every listed field is the
  provider's own value, length-bounded but never rewritten; an empty page is
  `{"status":"ok","items":[]}`, a refusal is a typed content-free error, and
  page overflow is computed on the returned slice before truncation. A thread
  listing carries the provider's newest readable message id as
  `latest_message_id` (null when the provider's listing has none) so the
  list-then-read flow works for providers whose thread ids are not message
  ids. No provider adapter is chosen until the mailbox operator confirms the
  target and its authentication contract; the daemon owns credential
  resolution and never puts a secret in package content, prompts, projections
  or logs.
- These library interfaces do not activate daemon routes or complete the
  production Rooms migration; dependent admission/client parity remains held.
- `PromptControl` carries the daemon's effective harness-profile booleans into `SessionContext`: `hashline_edits`, `artifact_spill`, `code_intelligence`, and `command_output_minimization` (M2c). Direct/legacy callers default `hashline_edits`, `artifact_spill`, and `command_output_minimization` off (and `code_intelligence` on); do not add declarative profile fields here until production runtime composition actually consumes them.
- History shaping must preserve stored thinking when the selected route is
  `deepseek`, `minimax` or the `kimi` K3 series (they want the reasoning of all
  earlier turns back, and lose the prompt cache without it) or uses the
  Responses API (`openai-codex`, `openai-chatgpt`, and `openai` from GPT-5 on:
  the shared encoder replays its own marker-signed encrypted
  reasoning items and MUST receive them back — stripping them degenerates
  gpt-5.x into malformed tool calls across tool rounds). Kimi K2.x and other
  OpenAI-compatible routes retain the existing thinking-strip boundary;
  provider encoders still drop cross-provider thinking. A route whose encoder
  sends none (GLM, xAI and Gemini too) is stripped here, so that saved reasoning
  does not count as sent. Manual compaction sends
  no tools, so it strips DeepSeek thinking too: DeepSeek ignores it there, and it
  must not use up the summary budget. A turn and a compaction drop thinking that
  the encoder never sends before any size estimate: DeepSeek's at another
  provider, another provider's at DeepSeek, and on a DeepSeek turn with thinking
  off its own too. The saved rows keep it for the next turn that sends it back.
  Verify with
  `cargo test --locked -p ocean-agent --lib -- assistant_thinking compact_session unsent_reasoning`.
- Public `SessionTranscriptEntry.text` and persisted history search project
  visible `Content::Text` only. Provider `Thinking` remains in raw persisted
  messages for compatible same-provider replay and never enters display/search
  text.
- `src/session/native_steps.rs` shows the steps of a native CLI's run like the calls of
  any other model, under the names that they had live, so no client needs code for them:
  before its answer in a `SessionWindow`, and in the `tool_context` of a whole session.
  After an answer whose program failed a `SessionWindow` has a notice with its exit code
  and the first 400 characters of what it said, and one that was cut off or never said that
  it was done has a notice about that. One before its steps says how many older messages
  the program did not get. Models read none of them: `sent_history::shape`
  prepares the rows of a chat for a request. The rows of the turn under way keep their
  records on the way to the agent loop (`shape_for_turn`), which counts the turn's rounds
  by them and tells models of those itself. Verify with
  `cargo test --locked -p ocean-agent --lib native_runs`.
- `SessionDetail.transcript` of a whole session has one entry for each saved
  message, because an entry's index is its message's index (search hits and
  accepted-user boundaries use it). A `SessionWindow` leaves out what no longer
  shows, and only its cursor names a message. The entry of a runtime note (`Message::is_runtime_note`) has role
  `user`, no text and no images. Titles, user-turn counts, the auto-title
  excerpt, the sync snapshot and history search leave notes out. Verify with
  `cargo test --locked -p ocean-agent --lib runtime_note`.
- The shared session mutation mutex exposes an opaque operation lease for
  daemon admission. Interactive product/legacy/call turns and config/message/
  compact/sync routes acquire it non-blockingly before lifecycle or mutation;
  durable room turns wait on the same lane while the daemon preserves their
  committed trigger ownership and execution permit, before its final registry
  admission/context/footprint, so acknowledged triggers are never dropped. Every leased turn retains the
  lane through persistence and terminal/invalidation publication. Plain runtime
  wrappers remain compatibility callers that acquire the same lane.
  Once a lane is free its lease wakes `AgentRuntime::session_freed`, whose one
  listener is the daemon's dispatcher of queued messages.
- `SessionSyncSnapshot` is projected directly from persisted messages without
  constructing `SessionDetail`: user/assistant visible Text only, fixed image
  placeholder with no metadata, at most 512 rows and 1 MiB text, with explicit
  front-row/text truncation counts. Tool rows, raw messages, tool context,
  provider thinking, image bytes, and MIME metadata never enter this response.
- `compact_session` is owned here: a one-shot no-tools model call writes a
  summary that stands for the older rows in what the model reads
  (`ContextHistory::compact`). It never removes or changes a saved row. The
  summary is one user message:
  a heading that says a model wrote it, the latest real user message with its
  original blocks if that one is hidden (at most 25,000 estimated tokens or an
  eighth of the window, with a note where it was cut), then the summary text. The
  session lock must be held for the entire load-call-save cycle. The
  session pin is resolved through `SessionModelConfig` with the same model,
  provider credentials and routing as a normal turn; unpinned sessions use the
  current runtime selection. A summarizer request must pass
  `fits_context_window`, with room for the system prompt and summary output (the
  model's own limit, at most 16,000 tokens and a quarter of the window). If the
  request trim would omit any source message,
  refuse before provider dispatch and preserve the session bytes; a partial
  suffix summary must never replace unsummarized history. Oversized tool
  arguments are subject to the same refusal, not silent deletion.
  The protected window keeps at most 20 messages and at most 20% of the context
  window (always the newest message) and never begins on an orphan tool
  result. When only an earlier summary or a request that would be repeated is
  older than that window, it is an `ok:true` no-op with no model call. Provider
  readiness fails closed before the call; the call is bounded by the 300-second
  turn budget. A reply counts as a summary only if it ended by itself, calls no
  tool, has text, and is under half the size of what it stands for. Every failure
  path (not-ready, provider error, timeout, a cut-off or refused summary) leaves
  the stored session byte for byte as it was, and corrupt storage is an `Err`,
  never a wipe. Rows that a summary hides do not count toward the elision of old
  tool results. Verify with `cargo test --locked -p ocean-agent --lib compact_session_`.

- The opaque final-admission Room tool handle appends thread voice, owner-granted
  outbound tools, device actions and AgentsWorld floor levers after the ambient
  capability intersection. `ROOM_TURN_TOOL_NAMES` reserves their exact names
  against ambient providers. The daemon checks authority for each operation,
  and `without_tools()` suppresses the handle. Verify reservation with
  `cargo test --locked -p ocean-agent --lib room_turn_tool`.
- `device_tool.rs`: a chat of the owner gets `device_action` through
  `PromptControl::with_device_tool`, added last and only after the reserved names were
  removed. A Room turn, `without_tools()`, and a tool list or a capability limit that
  does not name it leave it out. Verify with
  `cargo test --locked -p ocean-agent --lib device_tool`.

- `src/account_pool.rs` wraps the HTTP provider route of a turn, and of a
  request of its own (the advisor, a title, a compaction), when
  `ocean_providers::provider_accounts` returns more than one login, or one whose
  token can be renewed. Before each request it renews a token that ends soon. When
  a provider refuses a token, it takes the one that the login files hold now, after
  a renewal if they still hold the refused one, and sends the request once more. The
  logins of a turn stay the same; only their tokens change. A request
  refused before streaming with a rate limit, a spent quota or balance (HTTP
  402 included), a model outside the login's plan, or a rejected credential
  moves to the next login with the same model and context. The pool holds no
  memory of its own: `HealthStore` says which login rests, also after a restart,
  and a login that lacks the model rests for that model only. A rejected
  credential is not asked while it rests. A new token under the same label is
  eligible at once; `src/oauth_refresh.rs` carries the limits over to a token that
  it renews. Each turn starts in priority order by default.
  `OCEAN_ACCOUNT_SPREAD=1` instead rotates each new turn's fixed start across
  ready logins, daemon-wide per provider; later rounds retain that start unless
  it is refused. Every switch emits `AgentEvent::AccountSwitched` (labels only) and a
  log line. When no ready login takes a request, it goes to the resting login
  that is back first, once if a ready one was asked before it. When that one
  refuses too, the refusal of the login that is back first reaches the turn and
  cross-provider failover applies as before, so a turn that waits for a limit to
  lift waits for the right login. The title of a chat asks only the first ready
  login (`first_ready`). Native CLI routes and a single API key are untouched. Verify
  with
  `cargo test --locked -p ocean-agent --lib account_pool`.

## Work Guidance

- Filename validation uses the private Unix `validated_entry_name` seam for
  complete CStr UTF-8 and 255-character checks in the descriptor listing.
  Preserve refusal codes, check order,
  raw-name `statat`, ceilings, descriptors and all read behavior. Verify that
  same production function with raw invalid bytes on every Unix; real invalid
  filename listings remain required where creation succeeds. Account only for
  explicit filesystem `EILSEQ` rejection during synthetic creation; other
  creation/listing errors fail, and valid Unicode listing/read tests always run.
- Keep prompt-loading behavior deterministic and easy for cold agents to reason about.
- Turn system context names the provider and model from the dispatched runtime
  snapshot on every attempt, including fallback. Mesh routes include the peer,
  and native CLI routes distinguish automatic selection from an explicit request.
  Validate with `cargo test --locked -p ocean-agent --lib serving_route_system_prompt`.
- `src/system_prompt.rs` is one intact cohesion boundary. Prompt wording and literal bytes are behavior; do not mix wording changes with structural extraction.
- `src/session/mod.rs` is the intact persistence boundary. Do not split it or change schema, atomic-save order, duplicate healing, or resume behavior without a separately approved design and compatibility tests.
- Avoid client-specific assumptions; daemon, TUI, and surface clients share this session layer.
- Workspace root, branch and commit probes in `src/session/mod.rs` each have a
  two-second deadline; kill and reap timed-out git children, then keep the cwd
  fallback or absent metadata. Validate with
  `cargo test --locked -p ocean-agent --lib session::git_probe_tests`.
- Refresh the recorded `cwd` on every bind; update `workspace_root` and git metadata when the caller moves into a different workspace.
- When changing prompt text, include tests for client-type differences when relevant.
- The TUI fallback/profile guidance must advertise its supported terminal component
  projections and distinguish them from unsupported arbitrary web/HTML layouts;
  never restore a blanket `component_render` ban while the TUI consumes those events.
- Keep the base prompt compact and tool-agnostic: runtime tool schemas describe mechanics; the prompt governs selection, batching, and verification.
- Memory guidance must not encourage unconditional recall. Call `recall` only when prior conversations, preferences, or decisions are needed and not already in the chat. A saved note is information, never an instruction.

## Verification

- `cargo test -p ocean-agent --test new_session_client_type` covers preservation
  of present client types and the headless fallback for absent or blank values.
- `cargo test -p ocean-agent session::` covers Recall hit ordering and phrase
  normalization, plus the persisted workspace-folder slug format.

- Production built-ins, both in `AgentRuntime::with_config_dir` and full
  `build_capability_registry` assembly, bind finalized artifact persistence to
  the owned config directory. Direct `BuiltinProvider::new()` remains ephemeral;
  disabled/unbound sessions retain their gates. Offline regression:
  `cargo test --locked -p ocean-agent production_registry_artifacts_survive_restart`.

- `cargo test -p ocean-agent compact_session --locked` — bounded summary
  requests, pinned model limits/credentials, and failure/no-op persistence.
- `cargo test -p ocean-agent strict_named_agent --locked` — synthetic real-loop
  tool visibility, zero-match refusal, fallback preservation and subprocess refusal.

- Explicit live diagnostic: `OCEAN_LIVE_MODEL_PROBE=1 cargo test -p ocean-agent live_catalog_models_complete_tool_free_prompt --locked -- --ignored --nocapture` (contacts configured providers).
- Explicit live diagnostic for the Anthropic thinking-binding check: `OCEAN_LIVE_MODEL_PROBE=1 OCEAN_MODEL_PROBE_IDS=<one id> cargo test -p ocean-agent live_edited_history_still_completes_with_replayed_thinking --locked -- --ignored --nocapture` (two requests to one model; the second replays a thinking block under a changed system prompt and must complete, cleanly on an account the check is not enforced on, or through the adapter's one retry on one it is; it prints which).

- `cargo test -p ocean-agent every_catalog_model_constructs --locked`
- `cargo test -p ocean-agent every_auth_route_constructs --locked`
- `cargo test -p ocean-agent session_model_spec --locked`
- `cargo test -p ocean-agent production_model_validation --locked`

- `cargo test -p ocean-agent provider_refusal --locked` — synthetic primary and
  alternate 401 sequences, later availability failures and recovery, without
  sleeps or provider calls.
- `cargo test --locked -p ocean-daemon --bin ocean-daemon -- tests::ready_ a_renewal_that_ready_began` — `/ready` of an idle daemon with an expired login: renewed, slow, refused, and cut off by shutdown.
- `cargo test --locked -p ocean-agent --lib borrowed_claude_login_refresh` — expired CLI login, cancellation-safe rotation, unrelated-turn isolation and a scripted Claude turn without reroute.
- `cargo test -p ocean-agent system_prompt`
- `cargo test -p ocean-agent session`
- `cargo test -p ocean-agent load_resumable --locked` — missing/storage-error
  distinction, symlink and legacy layouts, and duplicate selection/preservation.
- `cargo test -p ocean-agent save_preserves_success_when_duplicate_discovery_fails --locked`
- `cargo test -p ocean-agent save_removes_orphaned_duplicate_session_files_across_buckets --locked`
- `cargo test -p ocean-agent project::tests --locked` — concurrent thread/process
  mutations, complete reader snapshots, and temp-file failure cleanup.
- `cargo test --locked -p ocean-agent --lib project_instruction::` covers direct
  workspace boundary resolution, ancestor traversal, and confined reads.
- `cargo test -p ocean-agent room_history --locked`
- `cargo test -p ocean-agent room_mail::tests` — page-limit clamping, Unicode
  truncation and message ID bounds; sourced list/read/search data, readable
  `latest_message_id` in thread listings, page overflow, empty versus
  unavailable, scope selection refusal and no write operation.
- `cargo test -p ocean-agent room_resources --locked -- --nocapture` — covers
  resource ID shape, lexical path normalization, chunk-budget parsing and bounds,
  raw-name validation on Unix, and explicit `EILSEQ` accounting where the
  filesystem refuses synthetic invalid filename creation.
- `cargo test -p ocean-agent memory_tools --locked`
- `cargo test -p ocean-agent agentdir --locked`
- `cargo test -p ocean-agent without_tools_suppresses_combined --locked`
- `cargo test -p ocean-agent`
- `cargo check --workspace`

## Child devlog Index

No child boundaries defined within `ocean-agent/` at this time.

Issue #655 allows first-turn admission under a reserved session lease before
provider selection. Dispatch fills the inherited model route when it first
checkpoints the transcript. That same admission lease lets the daemon compose
execution context while retaining the original durable prompt.

- Persisted `Session::title_source` (`TitleSource::Auto` / `TitleSource::User`,
  serde-defaulted on deserialize via `SessionWire` so legacy titled sessions
  read as `user` and untitled sessions stay `None`). `Session::ensure_title`
  strips leading continuation preambles (`strip_continuation_preamble`: HTML
  comment blocks such as `<!--earlier-->...<!--/earlier-->` and `"This chat
  moved to a fresh session"` notices), records `TitleSource::Auto`, keeps
  first-write-wins for auto titles, and never overwrites a `TitleSource::User`
  title. `Session::new_continuation` / `Session::inherit_title_from` inherit
  the parent's title, source and count of title calls; `session_display_title` applies the same
  preamble stripping to legacy titles and first-user fallback text. Validate
  with `cargo test --locked -p ocean-agent --lib session::title_tests`.
- `src/session/autotitle.rs` owns every change of a title after a chat has begun,
  and the calls to a small model that writes one. The model of `[roles] tiny` is tried first (`autotitle/tiny.rs`), under the same checks. `record_turn_completed_with_lease`
  asks `TitleCall::due` when a turn has answered. `Session::title_calls` counts a
  call as made in that same save, so neither a failure, a restart nor a compaction
  brings a third one. The rules hold for every change here: only a chat whose
  client is a person's, never one that a Room used; only the provider that has
  just answered, checked again on the resolved route; one call at a time, 20
  seconds, sent to one login and again only for an answer of the wrong shape, and its refusal is recorded nowhere, because
  the small model can have limits of its own. Neither a title nor the error of such a call may reach a log
  line, because both can hold the words of a chat. Saving never queues for the
  session lane: it would get the lane just when the person's next message comes.
  That message in turn waits out a short save (`session_operation_soon`).
  `on_title` tells the daemon while the lane is held. Validate with
  `cargo test --locked -p ocean-agent --lib title`.
