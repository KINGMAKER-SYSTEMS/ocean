# ocean-tui — Terminal Steering Cockpit

## Purpose

This crate owns the full-screen terminal steering cockpit (`ocean` binary) for interacting with the Ocean daemon.

## Ownership

- **Scope:** `crates/ocean-tui/`
- **Parent contracts:** `../../AGENTS.md` and `../AGENTS.md`
- **Primary responsibilities:** TUI layout, terminal interaction, daemon client UX, release `ocean` binary behavior

## Local Contracts

- `build.rs` embeds the full `OCEAN_BUILD_REVISION` (falling back to local
  `git rev-parse HEAD`, then `unknown`) and optional `OCEAN_RELEASE_VERSION`.
  `ocean --version` reports the release or `dev` plus the short revision.
  Tagged GitHub release builds embed the npm package version by default.
- `main.rs` hands a known command, such as `ocean doctor`, to `ocean_cli::run`;
  without one the terminal opens. New commands belong in `ocean-cli`.
- `shell/installed_update.rs` checks the local installation at startup and
  hourly, off the input loop. Native installs compare the revision-named
  artifact and its installation timestamp. npm installs compare the local
  package version with the embedded release. A matching daemon revision can
  supply the native release label. Daemon changes alone leave the notice empty.

- Project slash commands are daemon catalog metadata, fetched on initial daemon health/recovery and
  workspace changes with workspace/generation fencing. `chat::{slash_matches,
  run_slash}` preserve native precedence and emit explicit root/name/arguments
  intent; the app submits it without reading or expanding templates locally.
  Imported commands currently require an idle composer (no delayed expansion
  of queued commands); ordinary prompt queueing is unchanged. A workspace
  change clears entries immediately. Definite pre-execution command rejection
  clears obsolete stop/uncertainty barriers while preserving a pending model
  save; a busy rejection retains its unsettled barrier. A supporting daemon is required.
  Verify: `cargo test --locked -p ocean-tui project_compat_command`.

- Every TUI behavior change must compile and test on its feature branch; the
  production-install provenance rule is never a reason to defer a build.
  Before finishing, run `cargo check -p ocean-tui`, focused tests, and
  `cargo build -p ocean-tui --release`.
- The operator command is `~/.local/bin/ocean` (not the obsolete
  `~/.cargo/bin/ocean-tui`). After a reviewed change lands on `origin/main`,
  install it with `ops/install-ocean-tui.sh`. The installer publishes an
  immutable revision-named artifact and atomically flips the symlink; never
  overwrite a running Mach-O in place. Verify code signing and perform a real
  multi-second PTY launch—`--help` exits before terminal setup and proves
  nothing.
- Keep TUI behavior aligned with daemon API contracts; clients do not own sessions.
- The global `/v1/events` stream resumes with `Last-Event-ID` and reconciles
  `GET /v1/permissions` after reconnecting or receiving a subscriber-lag notice.
  Apply the snapshot and subsequent frames in stream order. App accepts
  permission requests only when their session id matches a bound session,
  before tracking them or forwarding them to Chat. Decisions are keyed by
  daemon request id.
  Replay keeps one card per permission and preserves request-specific tokens.
  Decisions made before the submit token is bound wait for the matching
  request ID from the acknowledgement or scoped turn start. Reconciliation
  and terminal events discard decisions for permissions that have settled.
  `device_change` belongs to no session: every open chat shows it as one notice.
- Model and advisor pickers prefer additive `/v1/models.routes` plus `current.route`; legacy catalogs remain compatible and explicit disconnected entries stay unselectable. Qualified selection ids retain auth identity in session creation, PATCH, config GET, revisioned events and fenced snapshots. Bare catalog aliases normalize to their qualified default route when the daemon advertises qualified choices; legacy catalogs keep bare request ids. Alias-aware authority comparisons retain older acknowledgements without equating different auth routes. Footer presentation uses daemon catalog labels; unknown custom ids remain unchanged. Do not compare a qualified pending pin against a provider-less wire id or discard provider authority during config decoding.
- `/models` starts with ready featured and standard picker entries. Missing
  or unknown tiers count as standard. Known local load state takes precedence
  over tier, so loaded models appear and cold models wait for show-all.
  Press `a` to include all picker entries and remaining routes by exact ID,
  then `a` again to return. An empty picker stays empty by default. Only
  absent pickers fall back to routes or legacy models. Keep unavailable rows
  disabled, preserve the highlighted ID or add row across refreshes, and
  rebuild mouse targets from the visible rows. The advisor uses the original
  picker independently of this toggle.
- `/models` uses optional daemon picker metadata for local load state, cold
  model size, and context capacity. Within the Local group, loaded entries
  lead and known contexts below 32K go last, with labels ordering each tier.
  Legacy entries can omit the metadata. The footer names the context window and
  the API's price of the highlighted model, from the daemon's `facts` or, for a
  gateway's model, from `local`.
  In the picker, `l` preloads a cold
  Ollama route through the authenticated local daemon, including Ollama mesh
  peers with known load state. The footer asks before potentially evicting
  models reported loaded on the same endpoint. Accepted loads refresh the
  catalog every three seconds for up to three minutes. Verify with
  `cargo test --locked -p ocean-tui models_picker_`.
- The Local group's add row opens a download form. It defaults to the first
  daemon-verified Ollama peer (or this machine) and `max` context. The picker
  polls the daemon-owned job every two seconds and refreshes the catalog on
  completion. Test the form, status transitions, and refresh with
  `cargo test --locked -p ocean-tui models_picker_add`.
- `/thinking max` carries the additive shared effort value and renders max in
  the footer. Keyboard cycling includes max after xhigh; provider encoders
  normalize values for older wire vocabularies. Setting a level acknowledges it
  in the status row.
- Slash command names are case-insensitive. The palette claims Tab only while
  a command matches the query; with no match Tab cycles focus as usual.
- `/login <provider> [label]` keeps an omitted label on the provider's primary
  credential and stores a valid optional label as a backup account. Reject
  invalid requests before starting the browser flow.
- While a turn runs, Enter steers it through `POST /v1/agent/sessions/{id}/steer`
  (passing the known active turn ID in `expected_turn_id`, and falling back to
  the follow-up queue before an active turn ID is known so a late request cannot
  land in a successor turn's inbox) and Alt+Enter or Tab queues a
  follow-up. An accepted steer adds a pending `↳ steering: <text>` line keyed
  by the daemon's `steer_id`. `AgentTurnEvent::SteeringDelivered` clears the
  pending state of the matching `steer_id` (reconciling deliveries that arrive
  before `SteerFinished` within the same session binding and ignoring unknown
  ids). Only authoritative turn settlement (checking the accepted or observed
  active turn ID, including finish-before-ACK without disturbing a newer active
  observed turn) settles remaining pending
  steers, and turn-generation correlation prevents a late `SteerFinished` from
  marking pending against a successor turn. When steering is
  unavailable (older daemon, no open turn, full inbox, transport failure) the
  text joins the follow-up queue, or runs at once if the turn already ended. A
  refused or oversized steer goes back to the composer. Results for a session
  or binding generation the view no longer holds are dropped. Verify with
  `cargo test --locked -p ocean-tui steer`.
- `/connect` (`shell/app/connect.rs`) lets a phone or laptop use Ocean, or after `m` lets
  Ocean ask a machine (`For::Machine`), and `/devices`
  (`shell/app/devices.rs`) lists and removes them. The daemon decides and its sentences
  are shown as they are. Both ask in a card (`shell/app/card.rs`), and a key answers a
  card only if the whole card is on the screen and the keyboard rested for a second since
  it came up, so that held keys, pasted text and typing for the chat say nothing. Keep
  new questions behind `Attention::counts`. The daemon never tells the number that a device shows; do
  not ask for it. A card with a code looks every two seconds whether the code is still
  its own, and Esc ends that code only. A daemon whose `/health` has no `web_app` is
  too old, not one without the app. Verify with
  `cargo test --locked -p ocean-tui -- connect devices` and
  `cargo test --locked -p ocean-tui --test connect_terminal`, which runs the program in
  a terminal of three sizes.
- `/logout` (`shell/app/logout.rs`) lists the logins in the daemon's own file, asks once
  in such a card and says whether the provider confirmed. A login of Codex, of Claude Code
  or of the environment is named but not offered, because the daemon cannot end it.
  Verify with `cargo test --locked -p ocean-tui -- logout`.
- Requests that need the owner's key go through `DaemonClient::owner`
  (`shell/client/owner.rs`): only to this computer, past proxies and redirects.
  Turns and `/compact` go through `post_for_person` there, which adds the key as
  proof of a person where it can and works without one.
- Text Ocean writes into the transcript itself (`/help`, `/beam`, an
  unknown-command hint, a send-failure notice) is `Turn::Notice`. It renders
  like assistant text but is not a model reply: `/copy` skips it and streamed
  deltas never append to it. A notice pushed while a reply streams splits that
  reply into two blocks; `/copy` joins blocks only across such a notice, never
  blocks that are merely adjacent, which a resumed transcript has per round.
- `/web` and `/desk` hand the bound session to sibling surfaces owned by the
  `ocean-surface` repo: the web PWA consumes `?session=<id>` at boot (proxy
  default `http://127.0.0.1:8790`, override via `OCEAN_SURFACE_URL`) and the
  Tauri desktop app consumes the `ocean://session/<id>` deep link. Both URL
  shapes are a cross-repo contract — change them only with ocean-surface.
- `/rewind` (`shell/app/rewind.rs`) lists the turns that changed files, shows the
  daemon's plan for one and sends that plan's digest back. The daemon decides
  everything; the overlay only shows its words. A refusal drops the plan, because
  the project may have changed. An answer carries the id of its request, and one that
  the open overlay does not wait for is not shown in it. Verify with
  `cargo test --locked -p ocean-tui rewind`.
- `/beam` opens `/connect`. Only with `OCEAN_SURFACE_URL`, the address of a web proxy
  that other devices reach, does it copy the same `?session=<id>` URL there and render
  it as an inverted Unicode half-block QR in the transcript (dark modules on a light
  field for dark terminals).
- `/cd <path>` is the runtime half of `--project` / `OCEAN_PROJECT`: it routes
  through the same `set_active_project` re-root the session rail already uses,
  so the turn cwd, file tree, graph, and `@` picker all follow. Relative paths
  resolve against the CURRENT root (not the process cwd — after one `/cd` those
  differ), and the path is canonicalized and proven to be a directory before
  anything moves, so a typo cannot leave the workbench rooted somewhere
  unreadable. A project switch refuses while an editor buffer is modified, so
  rerooting cannot silently discard unsaved work. The session rail deliberately
  stays on the launch project, and
  the PTY is left alone because it may hold a live shell. A shell that ends
  leaves the terminal pane, and the last one closes it.
- The `shell/` workbench is the sole TUI. Do not reintroduce `--legacy`, nested TUI session resume, Track-0 room tabs, the mesh parity subcommand, or room-scoped `AgentTurnRequest` fields.
- Do not introduce agent/session logic into the TUI; session state lives in the daemon via `ocean-agent`.
- The resume picker, the session rail and `--continue` find sessions through
  one function, `discover_for_resume` (`shell/sessions.rs`). It asks the daemon,
  which lists them without opening a session file; never walk the store while a
  daemon answers. Only when none does are the files on this machine read. Either
  way it offers the sessions that ran in the project root or beneath it, newest
  first, else those of every other workspace with `fell_back_global: true`.
  Unless `include_all` is set they are chats, and the others are counted by kind
  (`HiddenCounts`). Whose chat a record is comes from the shared
  `ocean_core::classify_session`, and the `[FLAG]` tags stripped from titles read
  from files and from resumed history come from `ocean_core::clients::is_flag`;
  keep no list of client names or flags here. `typed_text` finds what a person
  typed in a saved message, for titles and history alike; the notes that Ocean
  puts before it, the `[workspace: ...]` line included, are defined in
  `ocean_agent_sdk::turn_notes`.
- In those files, a user row that is a runtime note (`is_runtime_note`, the rule
  of `ocean_protocol::Message::is_runtime_note`) never becomes a title, a counted
  message or a history row. A message that carries
  `ocean_core::CONTINUATION_MARKER` or `ocean_core::wake::MARKER` was not typed and does
  not count as one. A wake is a `Turn::Woken`, live from the extension event
  `ocean_core::wake::EVENT` and later from the marker, and the task with which a helper
  begins is a `Turn::Task`. Nobody started a wake, so for a call in it that needs a
  permission each terminal that shows the chat calls somebody (`shell/app/alerts.rs`).
- A chat that is opened, found again after a gap or read back page by page is
  rebuilt by one function, `Story::of_session` (`shell/components/chat/story.rs`),
  from the `window` of the daemon's answer, and looks like the live chat did: each
  call and its result are one closed card, an edit has its change, and a line of
  `ocean_agent_sdk::notices` is a `Turn::Aside`, live and later. Give a new kind of
  turn a place in both. `shell/app/open_chat.rs` asks for the window and holds back
  prompts until it is there. In a running chat the rows come first and the events
  after them; a call that began before the newest saved result is not added again.
  Only without an answer from the daemon is the text of the session file shown
  (`load_transcript`), until the stream connects. The first line counts the messages
  that are not loaded; PageUp and the wheel load them at the top.
  Verify with `cargo test --locked -p ocean-tui -- story open_chat` and
  `cargo test --locked -p ocean-tui --test open_chat_terminal`, which runs the program
  in a terminal (`tests/terminal`).
- `--session` (`resolve`) matches an id or its prefix against the names of the
  session files and reads only the files that match.
- Those files are the daemon's own store: `sessions_dir()` is the daemon config
  dir (`OCEAN_CONFIG_DIR` → `XDG_CONFIG_HOME/ocean-rs` → HOME, Windows
  `USERPROFILE` → `./.ocean-rs`, via `ocean_providers::config_dir_from`) plus
  `sessions`. Never join `$HOME/.config/ocean-rs` directly — with a config-dir
  override set the TUI would report "session not found" or list another
  profile's sessions, and with no `HOME` it fell back to a relative path.
- `ocean --continue` / `-c` (conflicting with `--session` / `OCEAN_SESSION`)
  resumes the first session of that list via `resume_initial_session`, or falls
  back to the normal startup chooser (`launch_open = true`) with an ephemeral
  bottom-row notice (`"no previous interactive session found"`) set after the
  splash via `App::set_notice`.
- `/resume` opens the resume picker (`Action::OpenResume`); `/sessions` focuses
  the session rail, which lists its sessions when it is shown and on `r`. In the
  picker, typing filters rows by title, cwd, or an id
  prefix (`matches_resume_query`); Backspace widens the list, and Esc
  clears a non-empty query before it closes the picker. `Ctrl+a` toggles
  `include_all` (`^a all` / `^a interactive`); `Ctrl+r` refreshes.
  Unmodified letters type into the filter, including `a` and `r`. A
  completion whose workspace or `include_all` does not match the open
  picker is discarded. Rows are sanitized `title`, `short_cwd`, and age,
  title first. The overlay title adds `all` and/or `recent` when show-all
  or a global fallback is active, and an empty fallback does not claim that
  the sessions are missing from this workspace. The default view also appends the
  hidden counts (`13 foreman threads, 2,187 factory runs hidden`).
  Show-all orders rows chats, foreman, factory (by `owner/repo`), headless via
  `ocean_core::classify_session` (`group_sessions`) and tags each row
  (`[factory owner/repo]`). Display only. A non-empty session list
  with no filter hits shows `no matching sessions`.
- No test in this crate mutates `OCEAN_CONFIG_DIR`, `XDG_CONFIG_HOME`, `HOME`
  or `USERPROFILE` in the process environment — not even behind a mutex.
  `HOME` has unlocked ambient readers (`app::tests::cd_expands_a_leading_tilde_against_home`,
  `daemon_boot`, `offshore`) that a set/restore on another thread races under
  the default multi-threaded runner; a module-local lock cannot exclude them.
  Config-dir precedence is proved by injecting values instead:
  `shell/sessions.rs` uses `sessions_dir_from` / `config_dir_from`, the
  `_in(base, …)` store readers, and `short_cwd` (which takes an injected
  `home: Option<&Path>` and never reads process `HOME`), and `shell/history.rs`
  passes overrides to `history_path_with` and builds `PromptHistory` with an
  explicit path. Keep
  it that way — add a `*_with`/`*_from` seam rather than a `set_var`. HOME
  fixtures must be native absolute paths (`std::env::temp_dir()`), because on
  Windows the shared resolver rejects a rooted-but-not-absolute HOME in
  favour of `USERPROFILE`, and pin `USERPROFILE` explicitly.
- Preserve the Kairav Mittal / `aclfe/inertia` attribution and audited donor revision in `src/shell/spatial.rs`; the project-graph implementation reuses its 3D camera/projection mathematics under the elected MIT terms.
- `/providers` uses the picker’s short headings. GLM uses the `glm` block,
  Kimi uses `kimi-coding`, and Moonshot uses `kimi`. The Kimi row
  configures the K3 coding-plan key (`KIMI_CODING_API_KEY` /
  `OCEAN_KIMI_CODING_KEY`), while `kimi` configures raw metered Moonshot API
  keys. Never save a coding-plan key into the raw Moonshot block.

## Hard Rules (violations have broken the build before — 2026-07-08)

1. **Shared event enums are additive.** NEVER remove, rename, or replace a
   shared wire variant (`AgentEvent`, `AgentTurnEvent`) without an explicit
   protocol migration. Local `Action` variants may be deleted only as part of
   an owner-approved feature removal after workspace-wide reference search and
   tests; ordinary feature work remains additive. A variant you don't recognize
   has call sites you haven't read — `rg <Variant>` across the workspace first.
2. **Compile before you finish.** `cargo check -p ocean-tui` must pass before
   you end your turn. If you touched a shared enum, run
   `cargo check --workspace --tests` — exhaustive matches fan out into
   ocean-daemon, ocean-acp, and the SDK, including test-only matchers.
3. **Concurrent lanes are real.** Multiple agents edit this crate at once.
   Re-read a file immediately before editing it; keep each edit surgical; stage
   only the files you changed. Never `git add -A`.
4. **Do not bury product behavior.** A TUI feature is not shipped from a stash,
   worktree, local commit, or unmerged branch. Preserve unfamiliar behavior
   until repository-wide history/reference review proves removal is intended;
   do not replace expected interaction with an error/no-op merely because it is
   simpler. After review and merge, update the canonical checkout, run the TUI
   installer, and smoke the command the operator actually invokes.
5. **Rendering is terminal-safe or it smears.** Any text that reaches a ratatui
   `Span` from tool output, file content, or provider errors goes through
   `sanitize_line` (chat.rs) — raw tabs/control chars desync the terminal from
   ratatui's cell math and leave permanent bleed. Long lines clamp
   (`clamp_line`) or wrap explicitly; never assume one logical line = one row.
6. **The Elm loop is the only mutation channel.** Components emit `Action`s;
   `App::dispatch` and component `update`s consume them. No state mutation
   outside that path, no components reaching into `App` internals.

## Work Guidance

- The render loop repaints only on real change. Input paints immediately;
  actions repaint unless `App::action_repaints` proves they change nothing on
  screen (unchanged or stale Git status, FLOW polls, Observatory events without
  the graph). The tick
  (`App::on_tick`) repaints for PTY output, editor settling, notice expiry, a
  changed Files listing (`Tree::rescan` reports change), or FLOW rail text the
  clock moved (`clock_moved` compares listed rows and elapsed labels once a
  second). Never gate repaints on a busy turn or a live shell: both repainted
  identical frames at 30 Hz for hours (24-40% of a core). Text that changes
  with the clock alone repaints on a phase-locked grid: 10 fps while dictation
  owns the composer, every 30 s for minute-granularity ages.
- Branch status in the footer is polled off-thread at startup and on the
  file-tree refresh cadence. Keep one poll in flight across project switches,
  discard results from prior workspace generations, and run Git with
  `--no-optional-locks` to avoid contending with agent index writes.
- Sessions, Files, the session-component tray, and Terminal use the shared
  untitled panel frame: keep the slate bed, hairline, inset, footer, focus,
  selection, and content geometry, but do not render redundant pane-name labels.
- Chrome contract (2026-07-11, owner-directed): the TITLE row is identity only
  — `workspace › surface`, no branding, no controls. The BOTTOM row is the
  control + info bar: six nav buttons on the LEFT (mouse-first, closest to the
  prompt — `≡` sessions, `◒` chat (the owner's ocean mark, U+25D2), `✎` editor,
  `⟠` graph, `⊟` terminal,
  `◨` files; toggle semantics via `App::press`, hit rects filled by
  `draw_status` using DISPLAY width, never `chars().count()`), then the status
  segments from `shell/status.rs`: model · branch · health · error · recording ·
  activity · processed tokens/rate. Layout order and survival are SEPARATE: on
  overflow, segments drop by rank (processed tokens/rate, then activity, then
  branch; health/error/recording outlive extras; the model never drops). Do not
  resurrect key legends, counters, or branding. While a native CLI works the activity is
  its number of steps (`components/chat/native_steps.rs`), because no limit stops it in a
  person's chat; a chat that was opened in the middle of a run names the tool instead.
- Mouse text selection is pane-scoped (2026-07-11, owner-directed): Down arms
  only inside a content pane (sessions/tree/center/terminal — never title,
  status, breadcrumb, or splitters); the drag head clamps into that pane; the
  reverse-video highlight and the copied text share one bounded-span geometry
  (`bounded_span`, app.rs) so highlight == copy and a selection never crosses
  into a sibling lane.
- Metrics are truthful or absent: the last-turn processed token footprint,
  tok/s, and context occupancy render only from
  daemon-reported values for the LAST finished turn (both clear on
  `TurnStarted`; context also clears on stream gaps or adoption after a missing
  start). Context occupancy uses the provider-reported final request (or the
  last completed request of a turn or continuation that failed or ran out of
  rounds, which the daemon labels `provider_reported_last_completed_round`),
  never cumulative multi-round usage; unknown values remain absent. The model
  row falls back to the startup `/v1/models` fetch only before a session is bound.
  A bound session's model is daemon-owned config: `/model` and the picker must
  both dispatch `Action::SetModel` and persist through
  `PATCH /v1/agent/sessions/{id}/config`; the picker must never mutate only its
  local footer projection. A model chosen before the first message must ride the
  optional model field of `POST /v1/agent/sessions` and be persisted atomically
  with creation before `SessionBound`; never recreate a create→PATCH lost-ACK
  window. Binding reloads
  `GET .../config`, and generation guards reject late load/save responses across
  session switches. A bound-session change (or a choice made during an already
  running first-session mint) is a queue barrier; an idle unbound choice has no
  save task and must leave the first prompt free to create/pin the session. If
  that in-flight first-session mint definitely fails, abandon its unbound model
  generation before restoring the root so no impossible future PATCH can strand
  the FIFO.
  Serialize already-admitted saves so an older PATCH cannot commit last, abort stale reads, wait through
  active-operation conflicts, keep follow-ups paused, and release one only after
  the latest requested model is durably pinned. Session config GET/PATCH,
  `SessionConfigChanged`, and synchronized snapshots carry the persisted monotonic
  `config_revision`; reject older authority so a delayed HTTP response cannot
  overwrite a newer surface's event. A matching revisioned event may retire a
  pending pin independently only while the task for that exact latest local
  selection generation still owns it; an older A event must not retire a newer
  A intent while an admitted B save is in flight. If the
  save acknowledgement fails first, retain the pin through bounded config-GET
  reconciliation so a later matching event can still prove it. A differing event
  updates observed authority but must not abort that reconciliation; a final
  mismatch/error or superseded finalization becomes a terminal pause rather than
  silently running on old authority. That save
  may release only the exact typed queue barrier its selection created. Keep
  that model generation layered beneath a later interrupt/terminal/uncertainty
  owner so stop cannot destroy it; if a definitely-unsent root fails while the
  model pin remains pending, put that root ahead of every follow-up and let the
  pin release it first. Preserve a newly typed draft behind any definitely-unsent
  restored root. A later failed/cancelled terminal pause wins, including when it
  arrives before HTTP acknowledgement and a later outcome-unknown probe or Esc;
  uncertainty/interrupt ownership must not downgrade that terminal barrier. A
  later outcome-unknown acknowledgement must also preserve an armed interrupt;
  an idle probe cannot automatically resume work after the operator requested
  stop. A model selection made
  after failure is an explicit recovery action and may release its newer barrier. Probe/sync
  completion releases only an uncertainty-owned or ordinary FIFO, never a model,
  terminal, or interrupt barrier. A scoped `SessionConfigChanged` updates model
  metadata without transcript sync; generic
  `ocean.session_changed` remains a transcript invalidation.
- `/goal` (`/goal <text>`, `/goal done`, `/goal clear`, bare to show) reads and
  writes the daemon's stored goal and keeps no local copy. One request runs at a
  time; a busy session is reported, not retried, and an answer for a session
  that is no longer open is dropped. A typed goal goes into the prompt history,
  so ↑ brings back one the daemon refused. Verify
  `cargo test --locked -p ocean-tui goal`.
- `/extensions` shows the installed extensions in the panel of `/context`. Its words
  and commands come from `ocean_core::extensions`; the web client shows the same.
  ↑ and ↓ select one, and Enter copies its command. The panel sends one GET and
  never a change. Tool servers are another thing and do not belong in it.
- `/context`, `/diff`, `/spend`, `/rules`, `/status` and `/lsp` open one read-only panel
  (`src/shell/inspect.rs`) on what the daemon answers; none of it is computed or
  kept here. A new command of this kind is a `Topic` and an `Answer`, not another
  overlay. A failed request is shown in the panel, and the answer to a closed
  panel is dropped. `/rules` and `/memory` can change something. In `/rules`, `y` trusts the
  project whose skills it counts, with the owner's key. A number that the provider
  did not count carries `~`. Long
  lines wrap, because a cut patch would be misread. Verify
  `cargo test --locked -p ocean-tui inspect`.
- `/status` (`inspect/status.rs`) shows the daemon's sentence for each problem and what
  takes up the disk. The bottom row only counts the problems, from the `/health` that is
  asked every 15 seconds anyway (`DaemonHealth::needs_owner`, `HealthSource::Upkeep`), and
  says nothing when there is none.
- `/memory [words]` is a page of the same panel (`inspect/memory.rs`). Each letter goes
  into the search, and the daemon answers it; the last list stays until then, and Enter
  waits for it. Only after ↑ or ↓ does `x` mean the chosen note. `shell/app/memory.rs`
  asks before it forgets one, in a card behind `Attention::counts`, and saves what
  `/memory add [--personal] <note>` says. A note that says nearly the same is shown
  instead. Verify `cargo test --locked -p ocean-tui memory` and `inspect`.
- `/spend` (`src/shell/inspect/spend.rs`) answers twice: the sums at once, and the
  limits when the daemon has asked the programs that know them. "Today" begins at
  midnight here, so this client says when. What helpers used is the client `ocean-helper`
  in the answer by client. What is not known is shown as `no price`
  or `unknown`, never as zero. Verify `cargo test --locked -p ocean-tui spend`.
- `/mcp [command]` runs `ocean_cli::typed_mcp`, so it does what `ocean mcp` does,
  and shows its text in the same panel. A command goes on when the panel is
  closed, and its last line is also a notice. Add a command there, not here.
- `/handoff [what is next]` has the daemon write a handover of the open session.
  In a chat without a session it puts a first message into the composer that
  continues from the workspace's newest handover, and does not send it. Verify
  `cargo test --locked -p ocean-tui hand`.
- `/jobs` is a topic of the read-only panel (`inspect.rs`). It also shows what the chat
  waits for, and until when. `/jobs stop <n>` and `/stop`
  where no turn runs and none waits for a provider send `Action::StopJobs`. Esc never stops a job: it can come a
  moment after the turn has ended.
  `cargo test --locked -p ocean-tui --bin ocean-tui jobs`.
- `helpers.rs` draws the helpers of the open chat between the transcript and the
  composer, one line each, from `helpers` in `GET /v1/running`. `/stop <name>` with the
  four characters at the end of a line sends `Action::StopHelper`.
  `cargo test --locked -p ocean-tui --bin ocean-tui helper`.
- Every command in `slash.rs` works. Do not list one before it does.
- The upper right rail is a mutable Work Surface slot, not a Files-owned pane.
  Its typed representations currently include explicit `Files`, session-scoped
  `Usage`, and daemon-wide `Flow`; domain projections keep their real schemas
  rather than flattening into one generic graph model. Incoming events may select
  a representation only while the rail is hidden and auto-reveal remains allowed;
  they never replace a visible operator selection. Explicit Files navigation
  restores `FileTreeComponent`.
- The `USAGE` representation records a bounded history of only daemon-reported
  context measurements from correlated finished turns: the final request, or
  the last completed request when the daemon labels the reading
  `provider_reported_last_completed_round`, captioned
  `last completed request` instead of `final request`. It never
  substitutes cumulative input tokens or local estimates, follows model reroutes,
  clears on session switch, and labels retained history partial after an SSE gap.
  A todo may reveal an honestly empty Usage surface while awaiting the first
  measured turn; absence must not be backfilled with invented data.
- The `FLOW` rail (`components/flow.rs`) lists, by title, what `GET /v1/running`
  answers: what needs a person, then what runs, and below them the sessions of
  Claude Code, Codex and Pi from `GET /v1/host-sessions`. A chat that needs
  somebody is listed there and not again among the running ones. Nothing is
  derived here: which turn is silent or failed is the daemon's to say. The
  selected row wraps to its whole text, the others are cut to two lines, and it
  stays selected while the list changes. Text from the daemon goes through
  `sanitize_line`.
  - Enter, or a click on the selected row, opens the chat in its folder
    (`Action::OpenChat`), or runs the other program's resume command in a new
    shell in the terminal pane (`Action::ResumeProgram`). That shell lies in
    front of an open one, which is back when it ends; never close or type into a
    shell that somebody has open. `x` takes an entry off the list, `g` shows the
    graph and `f` the files. `/flow` shows the rail.
  - Opening a chat, from anywhere, marks its `failed` and `stuck` entries as seen
    (`show_session`), and so does a key or a click while the chat is on screen
    (`on_input`). Those entries of the chat on screen never open a hidden rail,
    but a terminal that nobody touches leaves them to other screens. A `question` stays until it is answered, because it would
    be gone from every other screen too. Opening also asks for the permissions
    that wait, through the global event stream, so that the card appears and no
    newer event is undone.
  - `shell/running.rs` asks every 5 s, other programs and AgentsWorld every 30 s.
    A hidden rail asks only for `/v1/running`. Other programs are asked for only
    from a daemon on this computer, because their commands run here. An older
    daemon answers 404: the rail says so in one place, with no notice, and keeps
    its other parts.
  - The same list says whether the chat on screen waits for a provider
    (`shell/app/provider_wait.rs`), beside the event `ocean.turn_waiting`, which only
    comes sooner. The line stands above the composer. Esc on an empty composer and
    `/stop` cancel the wait, `/now` ends it, and choosing a model goes on with that one.
  - A hidden rail opens by itself when the first turn starts to run or something
    new needs a person, unless the operator closed it. It never replaces a rail
    that is shown, and what already waited when the terminal started does not
    open it.
  - Below the list a `HOST` card shows load against cores, memory and swap of the
    daemon's box from `GET /v1/host` (red when load exceeds cores or under a
    tenth of memory is available). There is none when the daemon cannot say
    anything about its box, as on a Mac. An optional `FACTORY` line shows
    AgentsWorld working / CI / queued / needs-you counts from
    `GET <AGENTSWORLD_URL or http://127.0.0.1:4795>/api/v1/live`, hidden whenever
    that read fails (`flow_panel.rs`). The cards give way to the list on a short
    rail.
- The `WORKFLOW` graph in the center (`Action::OpenWorkflowGraph`) is the
  read-only Observatory projection, beside the rail and not part of it. It
  consumes the boot-bound summary token, baselines from
  `/v1/observatory/snapshot`, resumes `/v1/observatory/events` from that cursor,
  and rebaselines on auth/reset/gap/instance or cursor discontinuity; it never
  derives execution truth from chat cards or owns orchestration. The renderer
  keeps all authoritative nodes in state, uses immutable execution-id placement
  and bounds only the painted subset with an honest hidden count.
- The lower right rail is a separate session-component tray, never part of
  `FileTreeComponent`. Its context meter uses a btop-inspired terminal grammar:
  a quiet empty bed, per-cell truecolor deep-aqua→cyan→amber→coral ramp, and a
  `░`/`▒`/`▓` frontier for sub-cell dithering (`.`/`:`/`=`/`#` fallback through
  `g()`); numeric warning thresholds remain truthful and separate from texture.
  Its todo adapter applies only successful correlated tool finishes and keeps
  confirmed items pinned while the same session remains bound. The runtime's
  in-memory todo tool uses that same session scope, so the display never outlives
  executable todo state. Explicit todo clear, session switch/new session, daemon
  restart, or SSE-gap invalidation removes the pin. Auto-reveal the Work Surface
  only when this tray transitions hidden→visible; once mounted, unrelated actions
  and Terminal render ticks must respect an operator's explicit rail close. It
  never parses human-formatted todo output into invented durable state. Todo
  `text` remains authoritative; an optional agent-supplied `title` (at most 36
  terminal cells) is display-only and is preferred in the compact tray. Empty or
  short layouts return the full rail to its selected representation; tray
  selection and mouse routing remain pane-bounded.
- Consecutive tool bursts (`shell/components/chat.rs`) collapse under one
  non-wrapping parent summary with truthful running/done/failed counts. Keep the
  parent label neutral and color only each status segment; tool-local failures
  use explicit `failed` copy plus warning-orange, while persistent red is
  reserved for turn/session-level failure. Hidden Thinking turns do not split a
  burst; visible prose/cards/errors do. Opening a parent reveals the existing
  independently expandable per-call drawers; keyboard focus reveals a nested
  drawer's parent, and `Ctrl+O` remains the global open-all override. Mouse
  routing uses the exact wrapped + scrolled geometry and preserves
  drag-to-select precedence.
- A running call shows how long it has been running and, under its closed drawer or
  group, the last line that it printed; its open drawer shows the end of the live
  output. `LiveCall` in `shell/components/chat.rs` holds that only until the result
  replaces it. `ChatComponent::clock_moved` repaints once a second while a clock
  is on screen.
- Transcript Markdown in `shell/markdown.rs` caches styled lines and metadata
  per assistant or notice entry. A complete blank line outside a backtick
  fence settles the prefix. Unchanged entries reuse the render through EOF.
  Chat still wraps to the viewport width and projects link and image positions
  during drawing. History replacement and transcript clearing reset the cache.
- Assistant Markdown links to existing workspace-local `.md`, `.markdown`, and
  `.mdx` files open in the native editor on a clean mouse click. Resolve and
  canonicalize against the active workspace, reject symlink/`..` escapes and
  non-doc/external/missing targets, derive hit cells from Ratatui's exact wrapped
  + scrolled render, and preserve drag-to-select precedence.
- Chat composer (`shell/components/chat.rs`): `cursor` is a UTF-8 byte offset
  (`None` = end). Every input replacement/insert/delete/kill/completion path
  must preserve that invariant. Readline keys are cursor-relative; `Ctrl+Y`
  remains permission-first, `Ctrl+L` clears only an idle transcript, and
  `Up`/`Down` remain history/picker navigation. Composer sizing, caret paint,
  and scroll use Unicode cell width and follow the cursor row, never the final
  input row. Enter during an active turn appends a FIFO follow-up prompt. A
  completed authoritative `TurnFinished` releases the next queued submission;
  failed or cancelled admitted turns pause the FIFO instead of retrying it;
  definite pre-execution send rejection restores the root composer prompt
  without inventing a terminal barrier. While a terminal barrier remains,
  non-empty prompts join the paused FIFO and an idle
  empty Enter explicitly releases one prompt; empty Enter must not release a
  model-save, interrupt, or uncertainty barrier. `/stop` and `/abort` clear
  the visible local FIFO before cancelling but must not delete an independently
  pending model generation. If a stop loses the race to clean completion, or a
  fenced recovery snapshot proves the operation already idle, clear an empty
  Interrupt owner or convert retained work to a terminal pause that empty Enter
  can release.
  While a turn is active, `Esc` posts
  cancellation for the exact request id from `TurnStarted` or the accepted
  acknowledgement; if neither has arrived yet, the stop intent stays armed
  across first-session binding and replay-reset id invalidation, and fires once
  the id becomes authoritative. Keep `busy` set until
  `TurnFinished`; cancelled turns render a quiet interrupted marker, never a
  failed-turn notice. `Ctrl+Enter` or `Esc` with composer text arms an
  interrupt-and-send: App retains the replacement prompt until the active turn
  settles via a terminal event, finish-before-ACK acceptance, definite send
  rejection, or an authoritative idle sync. It then submits through
  `begin_interrupt_send_submission`, recording the interrupted/sent marker
  without draining the visible FIFO. First-session binding re-fences pre-ACK
  intent; plain interrupt, `/new`, session switches, and nonterminal cancel
  failures discard the replacement. Overlays and dictation retain first claim
  on `Esc`. While busy, the chat panel footer (above the composer) shows a
  plain `ctrl+enter interrupt & send · esc stop` key hint beside steer/queue
  (`esc` reads `interrupt & send` when the composer holds a draft; narrow
  panes fall back to the interrupt shortcuts alone, never clipping a label;
  the hint is hidden while an overlay or dictation owns the keys);
  idle and scrolled-idle footers stay blank and the bottom status bar is
  untouched. Before any of these the footer says when a waiting approval is not
  wholly on screen (`approval: 12 more lines above`).
  Verify: `cargo test --locked -p ocean-tui shell::app`.
  Detached scrollback keeps
  its viewport anchored when live content grows. Rows are counted in `usize`, and
  only the lines in the window go to Ratatui, whose offset has 16 bits. `/compact` is an idle, bound-session action over the daemon-owned
  atomic compaction route. Replace chat only from the response's bounded public
  `SessionSyncSnapshot`, then restart the scoped SSE stream strictly after its
  `SessionEventFence`; never bridge compact with an independent raw-session GET.
  Binding, stream, operation, activity-probe, and local submission generations
  must reject A→B→A, finish-before-ack, and queued stale completions. Resuming a
  session probes the same `/sync` surface: an active-operation conflict
  latches the composer until authoritative `TurnFinished` or a fenced snapshot;
  an idle fenced snapshot replaces history. A busy turn-submit 409 is a typed UX
  state, never raw HTTP: remove only the tagged rejected optimistic user row,
  preserve its prompt once, and keep Enter latched. Generic pre-execution failures
  also remove only their tagged optimistic row; 408/5xx/connected transport or
  decode uncertainty never restores or rolls back the prompt. Submitted images
  remain submission-scoped until admission is known: restore them only for a
  definite pre-execution rejection, and never for accepted or unknown outcomes.
  Activity probes
  must not install across a newer submission or any compact-owned synchronization
  marker. A per-session unresolved-sync marker survives rebinding, blocks prompts,
  and forces refresh when that session returns. Treat typed replay gaps
  and scoped `ocean.session_changed` extensions as invalidations: clear derived
  projections, abort/increment the old stream generation, and recover only via
  `GET /v1/sessions/{id}/sync`. Compact's own lease-scoped invalidation may
  arrive before its HTTP response: invalidate the old stream immediately but
  defer `/sync` without replacing the compact operation generation, then run
  refresh-only sync after the response. Reject the entire snapshot if its
  identity, fence, visible-role/metadata shape, 512-row cap, or 1 MiB text cap
  is invalid.
- Composer dictation is local capture over daemon-owned STT. `Option+Space`
  (Crossterm `ALT+Space`, with macOS non-breaking-space fallback) toggles
  recording on and off while chat is focused; ordinary Space remains ordinary
  typing in every terminal. Esc cancels an active capture or transcription.
  The Kitty keyboard disambiguation protocol remains enabled where supported so
  modifier chords arrive distinctly.
  macOS capture is a bounded mono WAV path in `shell/dictation.rs` (default
  300s / 5m, configurable via `OCEAN_DICTATION_MAX_SECS`, preserving captured
  audio when the cap is hit and rejecting too-short/empty/near-silent captures
  with `"didn't catch that"`); other
  platforms fail visibly without audio build dependencies. The live RMS history
  replaces the prompt box with a btop-style meter while recording (`Starting |
  Recording`) and the status bar shows a compact `REC M:SS` timer and level bar
  (switching to amber with a countdown within 10s of the capture cap in both
  the composer meter and status bar), while the draft/cursor remain untouched.
  Once capture stops and `/v1/voice/stt` is running (`Transcribing`), the
  composer immediately returns so the operator can keep typing while the chat
  footer shows `transcribing… · esc cancels` (ASCII fallback via `g()`) and
  `Esc` cancels transcription while preserving the draft. When `/v1/voice/stt`
  returns a non-empty transcript, it strips control characters, collapses
  whitespace to single spaces, and inserts once at the current cursor via
  `Action::DictationInsert` (UTF-8 safe, with neighbor spacing) rather than
  word-by-word animation. `OCEAN_VOICE_SEND` chooses whether that insert also
  submits through the same path as Enter, so a running turn is steered:
  unset or unknown is `hold` (hold-to-talk sends, a toggle transcript stays
  in the composer), `always`/`on`/`1`/`true` always sends, and
  `never`/`off`/`0`/`false` never sends. An open composer overlay (history
  search, the slash palette, or the `@` picker) holds the transcript in the
  composer. Esc, quit, late results, and dropped handles cancel safely.
- Bare `/login` categorizes credentials as Agent models and Voice models.
  Voice rows use masked inline API-key entry and dedicated auth blocks: `xai`
  for daemon-owned STT/TTS and `openai-realtime` for Realtime client-secret
  minting. Saving either must preserve agent OAuth/API-key blocks and must not
  change the selected agent model. Do not advertise Embedding models until a
  live typed embedding capability and consumer exist; shared semantic search is
  currently owned by ocean-bedrock.
- `/login chatgpt` and the ChatGPT row use the separate public Responses
  OAuth provider; `/login codex` remains the existing Codex OAuth flow. Keep
  their credentials and provider headings distinct even for identical model labels.
- `/permissions` is a daemon-backed three-state picker, not a client-side
  approval bypass: manual prompts for every known tool, automatic prompts only
  for runtime-classified unsafe tools, and skip-all suppresses prompts. Render
  the daemon's effective mode and any `OCEAN_YOLO` override truthfully. After
  the daemon confirms effective skip-all, authorize only the request ids already
  pending at that moment and release their pending/later same-turn prompts
  through the normal token-bound decision POST. Clear that authorization at
  request completion; a stale global display must never approve a new turn, and
  no mode releases a call that needs a person (`person_required`).
- Approval cards (`shell/components/approval.rs`) show `ocean_core::permission_card`:
  what the call does, every field, an edit as a diff, then the answers. Rows are
  cut to the panel's width so that each keeps its bar. `Ctrl+Y`, `Ctrl+R` (only
  with `can_always_allow`) and `Ctrl+N` act only on a card that the last frame
  showed: the first one on screen, marked `❯` when several wait. With none in view
  the press scrolls to one. A frame that hides or covers the transcript forgets the
  cards. A call is allowed only one second after all of its rows have been on
  screen: a yes brings unread rows into view, and a press inside that second starts
  it again, because terminals send a held key as a run of presses. `Ctrl+N` opens a
  line for a sentence to the agent (`components/denial.rs`); its text never reaches
  the composer. `press_approval` and `denial_key` are the only code that sends
  `by_person`. The folder in the title is the one of the turn that asks
  (`turn_folders`), known only when this terminal started it.
  A settled card shows `ocean_core::permission_answer`, which names the connected
  device that answered.
  Verify: `cargo test --locked -p ocean-tui -- approval allowed ctrl_ a_no_ a_card`
  and `cargo test --locked -p ocean-tui --test approval_terminal`, which runs the
  program in a terminal.
- `shell/app/alerts.rs` calls somebody for a new question: a bell and, where
  `TERM_PROGRAM` is known to show OSC 9, a desktop alert. It speaks once per
  question, only for a turn that this terminal started and only while the terminal
  reported that its window is not in front. `ocean_cli::call_for_permission` reads
  `[alerts]` and stays quiet when a hook that runs `ocean notify` hears of the same
  question on this computer; keep that the only place that decides who speaks. The
  text is the title of the chat, never the call.
  Verify: `cargo test --locked -p ocean-tui alerts` and
  `cargo test --locked -p ocean-cli --test tell_me`.
- Prefer clear status/error presentation over hidden failures (see
  `ModelRerouted` — resilience must never silently lie to the operator).
- Keep the launch cwd as the active surface root; resuming a session must not overwrite it with a stored session root.
- Side-rail widths are operator-resizable but must clamp against the body width, the minimum center workspace, and only the currently visible opposite rail; a hidden rail's stored width consumes no layout budget.
- Sessions and Files share `shell/rail.rs` for row selection, focus/blur styling,
  bounded mouse geometry, scroll clamping, and empty states. Preserve one-cell
  accent bars, Unicode-cell fitting, visible hierarchy guides, selected-only
  row actions, and extension identity at narrow widths; do not fork the visual
  grammar between rails.
- Editor viewport behavior is content-aware: every text file first opens as a
  read-only peek with a bounded file-summary header; `Enter` commits that tab to
  normal editing and `Esc` closes it without mutation. Markdown peeks render the
  terminal-safe preview, and `Ctrl-P` flips a committed Markdown tab between that
  live unsaved-buffer projection and raw source without rewriting source, cursor,
  dirty, or source-scroll state. Preview uses the existing Ocean Markdown renderer
  for text and a conservative Kitty-protocol overlay only for resolved local images;
  it owns independent wrapped-row keyboard/mouse scroll and keeps raw paste/edit
  disabled. Other prose extensions soft-wrap vertically, source code scrolls
  horizontally, mouse-wheel scrolling stays independent until the next keyboard
  edit/navigation, and rendered text/cursor geometry share terminal sanitization
  plus Unicode cell widths.
- The editor never writes over a file that somebody else changed
  (`shell/editor/on_disk.rs`). A tab remembers size, time and hash of its file. Saving
  writes a new file beside it, looks once more and renames; where the folder refuses that,
  or the file has another owner, a second name, or an access list or other labels that the
  new one cannot get, it writes in place. If the file is not the known one, it writes nothing and the tab asks (`shell/components/editor/question.rs`), by the
  rules of the cards above, so that typing on answers nothing. A failure stays above the
  text and the tab stays unsaved. The tab on the screen looks at its file once a second
  and reloads it, unless it has changes of its own.
  Verify with `cargo test --locked -p ocean-tui -- on_disk question` and
  `cargo test --locked -p ocean-tui --test editor_terminal`.
- Inline image rendering is local-only and PNG-native at the terminal boundary: descriptor-confine regular-file sources to the active Markdown/workspace base on Unix and fail closed on platforms without exact descriptor identity, accept only complete CRC- and decoder-validated byte/dimension-bounded local PNGs, snapshot them read-only into a private per-process 64-entry/64-MiB cache removed on exit, bound negative resolution attempts, and never decode data URIs, invoke converters, or fetch remote/embedded resources. Reserve stable logical rows, place only fully visible beds from the currently painted center, clear out-of-band Kitty pixels across scrolling/resize/overlay/viewer transitions, and preserve ratatui's real cursor around every placement. Unknown terminals, multiplexers, other formats, and remote/escaping paths keep a text fallback.
- Coordinate API/event changes with `ocean-daemon` and `ocean-core`.
- The model registry lives in `ocean-providers` (`known_models` + resolver
  arms + `Model` constructors in `ocean-protocol` + the claude-code mapping in
  `ocean-agent`). Adding a model touches all four, and the
  `known_models_are_all_routable` / `id_equals_resolved_model` tests enforce
  the invariants — run `cargo test -p ocean-providers` after registry edits.
- Daemon lifeline (`shell/daemon_boot.rs`): the shell runs a health monitor
  (3s probes offline, 15s healthy) and may auto-start `ocean-daemon` only
  after a typed non-timeout connection failure, never a probe/request timeout,
  HTTP error, or invalid response. Health failures still degrade status. Start via
  `launchctl kickstart` (no `-k`) when the LaunchAgent supervises it, direct
  spawn (cwd=$HOME, reaped child) only when unsupervised. A live restart is
  separate: `restart_daemon_prod` leaves a current daemon alone, runs
  `launchctl kickstart -k` with `current_uid()` when launchd supervises, and
  otherwise SIGTERMs the single port-4780 listener before `direct_spawn`.
  Unknown supervision, an installer plist window, multiple listeners, or a
  missing `lsof` do not spawn. `launchctl_kickstart` stays without `-k`.
  Eligibility gates
  run BEFORE any process probe: default `127.0.0.1:4780` only,
  `OCEAN_TUI_AUTOSTART=0` disables, `OCEAN_DAEMON_BIN` overrides discovery.
  Discovery uses native PATH splitting and the Windows `.exe` suffix, and
  refuses directories as executable candidates. On Windows, neutral cwd/log
  placement uses an absolute `USERPROFILE` or the native temporary directory;
  Unix HOME behavior and launchd ownership checks remain unchanged.
  Blocking work stays in `spawn_blocking`; never on an async worker.
- `/restart` reopens this chat on the installed `ocean` and daemon. A running
  turn is refused with `turn running, /stop first or wait` and does not quit,
  clear the OSC 7577 record, or cancel the turn. The daemon is restarted only
  when `daemon_is_current` is false: `restart_daemon_prod` uses `launchctl
  kickstart -k`, while autostart stays `launchctl kickstart` with no `-k`.
  The launcher is `resolve_ocean_binary` (first `ocean` file on `PATH`, else
  `~/.local/bin/ocean`) with no `current_exe` and no canonicalize, and the new
  process cwd is the workspace root. `exec` runs only after the terminal guard
  drops, inherits `OSC7577_TOKEN`, and does not call `resume.clear()`. If
  `exec` returns, the TUI is initialized again and runs once more; a second
  restart does not exec. Re-init failure, and non-unix, return an error whose
  message includes the space-joined resume command.
- Error copy (`shell/errfmt.rs`): daemon/provider error text reaching the user
  goes through the context-appropriate humanizer (no raw reqwest blobs);
  credential-shaped errors carry `/login` recovery hints; `is_connect_shaped`
  picks the "couldn't reach the daemon" vs "turn could not start" transcript
  prefix. A request timeout or generic post-connect transport failure is
  outcome-unknown only while the TUI lacks acknowledgement. An authoritative
  failed `TurnFinished` is definitive, must never claim an unknown outcome, and
  must state that any completed tool checkpoints remain saved.
- Each submission has a `message_id` of its own, and `ocean_cli::once::send_by` sends
  the same request again until the daemon answers, each time with what
  `post_for_person` has put into it: the owner's key, for a daemon on this computer. When an answer comes so late that the
  turn has ended, `TurnEndedUnheard` reads the session again, because no stream may
  tell, unless the next message is already on its way. A daemon below level 5 of
  `session_messages` would not resume the turn after a restart, so it gets the request
  without the id and only once. For it, turn submission uses a dedicated HTTP client with a
  30-minute deadman timeout
  and opens a fresh connection for each POST; do not reuse idle
  keep-alive sockets whose server-side close can race the next acknowledgement.
  Provider rounds own their runtime timeout. Restore the prompt only after
  definitely-unsent tries or a rejection. HTTP 408 is a known executed
  runtime failure in Ocean and must decode its normal response. On
  `TurnOutcomeUnknown`, never restore or replay the prompt because tools may
  have run; keep input latched and reconcile through the generation-scoped
  fenced session activity probe until `TurnFinished` or an idle snapshot is
  authoritative.
- Turn lifecycle: `busy` is cleared only by an authoritative `TurnFinished`, a
  `TurnSendFailed`, a `TurnAccepted` whose finish had already arrived, a
  history load (session resume or switch, or a fenced idle snapshot), or an
  explicit new session — never by
  generic SSE reconnect statuses, never by `TurnOutcomeUnknown` (it latches
  `busy` until the activity probe settles), and never by `/clear`. During an
  active turn `/clear` empties the view but keeps the rows the turn still acts
  through, queued follow-ups and an undecided approval card, and leaves `busy`,
  the queue and any pause owner alone, so `/stop`, Esc and `Ctrl+Y`/`Ctrl+N`
  still reach the running turn. A promoted follow-up always has a user row.
  Failed turns render `Turn::ErrorNotice`, not advisor cards.
- `/new` during an active turn is an intent, not an immediate session reset:
  retain the old binding and event stream, discard queued follow-ups, cancel
  the exact daemon request when its ID is known, and unbind only after its
  matching terminal event or a matching fenced idle session sync. A cancel
  response alone is not settlement. Keep new submissions blocked while
  settlement is pending, and reject a different session bind until it settles;
  generation and session identity guard late events. Reject both a different
  session bind and an explicit resume while settlement is pending. If an
  adopted active turn has no request ID delivered to the TUI, keep the old
  binding and reconcile until the daemon reports idle rather than guessing
  which request to cancel. Bound cancel and sync HTTP requests to 10 seconds;
  retry failed cancellation at most three times and sync with bounded backoff.
  Leave `/new` pending with an explicit retry affordance if authoritative idle
  state remains unavailable.
- Render-protocol components project into terminal-native chat cards. Component
  IDs are unique across inline and pinned slots when `replace` is set; unmount,
  history load, and new-session reset must not leak pinned state. Treat every
  component prop as agent-controlled terminal text: sanitize controls, measure
  Unicode display cells, and clamp to the card viewport before creating spans.
- Confirm cards answer through the daemon. Unmodified `Y`/`N` (Shift allowed;
  Ctrl stays on the permission/yank path, Alt is not an answer) marks the
  newest unresolved confirm, inline or pinned, in flight and emits
  `Action::ComponentAnswer` (`ComponentAnswer::Confirm`); App posts `/v1/component/event`. The card settles
  as Confirmed or Declined only on `ComponentAnswerResult` `Ok` for the same
  mount (a re-rendered confirm gets a new mount sequence). A duplicate `Y`/`N`
  during the POST is ignored. A failed post or no bound session surfaces
  `confirm: …` and leaves the card answerable. With an idle, empty composer
  (no dictation), unmodified `←`/`→` toggle focus between `[Y]` (default, reset
  on re-render) and `[N]` on that confirm, and `Enter` submits the focused
  choice through the same in-flight path; the focused button renders reversed
  inline and pinned. Once answered or while in flight these keys keep their
  normal meaning. Verify: `cargo test --locked -p ocean-tui confirm_`.
- Choice cards share that answerable mount tracking. A pending `choice`
  projects as a bounded numbered list: keys `1`-`9` on the first nine options,
  a blank key from the tenth, and an `o other` row when `allow_other` is set.
  `multi` prefixes option rows (not `other`) with `[ ]` or `[x]` from the card
  cursor. A non-empty description follows the label after ` — `. The newest
  unresolved choice, inline or pinned, highlights `cursor.row` in reverse
  video; re-render, unmount, and session reset drop that cursor. With no
  dictation meter, no in-flight POST, and an empty composer (a non-empty draft
  stays with the composer except on the `allow_other` row), plain Up/Down move
  that highlight, plain `o` jumps to the free-text row, unmodified or Shift
  `1`-`9` select that option (single-select submits it; `multi` toggles it),
  unmodified or Shift Space toggles the highlighted option when `multi`, and
  plain Enter submits the toggled ids or, when none are toggled, the
  highlighted option. On the free-text row, unmodified Enter with
  non-whitespace composer text submits it trimmed as `other`, keeping toggled
  ids when `multi`. App posts `choice_response`
  `{ "selected": ["<id>", ...], "other"?: "<text>" }` to `/v1/component/event`,
  omitting `other` when absent. A failed post restores that free-text draft
  when the composer is empty and leaves the card answerable. The card settles
  only once the daemon accepts the answer, collapsing to a green `→ <label>`
  line: selected ids mapped to labels, falling back to the id, plus other
  text, joined by `, `. Verify: `cargo test --locked -p ocean-tui choice_`.

- Normal launch (2026-07-13, owner-directed) opens a centered OCEAN chooser
  over a clean chat-only workspace: `+ new in <cwd>`, `resume session`, blank
  `editor` (which reveals files), or `open graph`. A letter or a paste closes it and
  goes into the message box. Startup never auto-resumes;
  explicit `--session` remains direct opt-in. Resume is a nested picker
  (interactive sessions by default, `Ctrl+a` for every client, type-to-filter
  on title, cwd, and id prefix, global
  fallback when this workspace has none) with keyboard/mouse
  parity, selection-relative scrolling, terminal-safe title/cwd/age rows, and
  off-thread session discovery through `Action`. `/resume` opens it.
- Herdr lifecycle projection (`shell/herdr.rs`) is a fail-soft client adapter,
  not session/runtime authority. It activates only in a Herdr pane, derives
  `idle`/`working`/`blocked` from already-accepted Elm actions, ignores
  permission traffic for other sessions, and emits no prompt/tool/token
  content. State reports never block the event loop; shutdown release waits at
  most 300 ms before relinquishing its official `herdr:ocean` authority. Bound
  session ids are reported via `pane report-agent-session` so a Herdr server
  restart can resume with `ocean --session <id>` once Herdr accepts `ocean` as
  an official agent source. The distributable launcher is owned by the standalone
  [`Risingtides-dev/ocean-herdr`](https://github.com/Risingtides-dev/ocean-herdr)
  repository.
- Program Resume Protocol / OSC 7577 (`shell/resume.rs`) reports Ocean's active
  resume command (`ocean` or `ocean --session <uuid>`, plus `--url <url>` when
  non-default) and active workspace `cwd`, signed with `OSC7577_TOKEN`
  (SHA-256 over `<body_without_mac>:<token>`), whenever the TUI starts, binds
  or switches sessions, runs `/new`, or changes directories via `/cd`. Emit
  `clear=1` only on an explicit operator quit (`Ctrl-Q` or `/quit`), never on
  SIGHUP, SIGTERM, terminal EOF, or panic. Strip `OSC7577_TOKEN` from child
  processes spawned by the TUI (`pty.rs`, `daemon_boot.rs`, `herdr.rs`,
  `git.rs`), never expose the token in logs/debug output, and keep unit tests
  disabled under `#[cfg(test)]` so `cargo test` never overwrites an operator's
  live pane record. A clean exit (`App::run` returns `Ok`) with a session bound
  prints one `Resume this chat: …` line on the primary screen after the
  alternate screen is restored. `format_resume_line` joins `build_argv`, so
  the line matches the OSC command (`--url` only when the daemon URL is not
  `http://127.0.0.1:4780`). No bound session, an error return, or a panic
  prints nothing. Verify: `cargo test -p ocean-tui shell::resume` and
  `cargo test -p ocean-tui osc_7577`.

## Verification

- `/restart` re-exec of the installed ocean binary and daemon:
  `cargo test --locked -p ocean-tui --bin ocean-tui shell::restart`.
- Run `cargo test -p ocean-tui errfmt` for transport patterns, JSON messages, URL hosts and error copy.
- Splash banner palette and width: `cargo test -p ocean-tui splash::tests`.
- Panel display-cell padding and footer rendering: `cargo test -p ocean-tui panel::`.
- Status bar token formatting and display-cell clipping: `cargo test -p ocean-tui status`.
- Session rail message filtering, title clipping, worktree labels and ages: `cargo test -p ocean-tui sessions`.
- Markdown block helpers and rendering: `cargo test -p ocean-tui shell::markdown`.
- Chat display-cell width, line sanitization, and dictation glyph regressions:
  `cargo test -p ocean-tui chat::`.
- Dictation capture, non-blocking transcription, one-step cursor insertion, and
  `OCEAN_VOICE_SEND` auto-send:
  `cargo test -p ocean-tui -- transcri voice_send`.
- Shell app helper regressions (pane geometry, truncation,
  attachment MIME, and model ranking and preload names): `cargo test --locked -p ocean-tui app_helpers_`.
- Room URL path-segment guards and encoding: `cargo test --locked -p ocean-tui --bin ocean-tui shell::client::tests::room_url_`.
- Component event POST client helper and confirm payload contract: `cargo test -p ocean-tui component_event`.
- Confirm choice dispatch posts `/v1/component/event` and reports the daemon result: `cargo test --locked -p ocean-tui confirm_dispatch`.
- Confirm Y/N answers, in-flight dedupe and settle-on-accept: `cargo test --locked -p ocean-tui confirm_answer`.
- Choice card projection, keyboard answers, settled `→` summary, and newest-card focus: `cargo test --locked -p ocean-tui choice_`.
- SSE readers in `shell/client.rs` frame on raw bytes and decode only complete
  frames, preserving UTF-8 characters split across network chunks.
- Daemon health/autostart policy: `cargo test --locked -p ocean-tui --bin ocean-tui shell::daemon_boot::tests`.
- Git status polling: `cargo test --locked -p ocean-tui --bin ocean-tui git_status`.
- Editor tab peek transition and git gutter loading: `cargo test -p ocean-tui commit_peek` and `cargo test -p ocean-tui load_git`.
- File tree selection, directory toggling, activation, and rescan: `cargo test --locked -p ocean-tui shell::tree::tests`.
- @-mention file index scan (gitignore, hidden files and directories excluded): `cargo test --locked -p ocean-tui mentions::`.
- Kanban board: `/board` takes the daemon's folded board (`DaemonClient::open_room_board`) and folds the live tail into it from `last_seq`; it never reads the room's transcript. The `room_access` frames of the tail bring the messages that a shared room refused; `R` sends the oldest again and `D` discards it. Replay, clock choice (`board_event`), selection clamping, and move actions: `cargo test --locked -p ocean-tui --bin ocean-tui shell::components::board::tests`; the requests it makes: `cargo test --locked -p ocean-tui --bin ocean-tui a_board_opens`.
- FLOW rail, its polls and what Enter opens: `cargo test --locked -p ocean-tui flow`.
- Workflow node activity across all execution phases: `cargo test -p ocean-tui workflow_node_is_active`.
- Repaint pacing (idle, busy, live shell, dictation, FLOW rail, polls): `cargo test --locked -p ocean-tui --bin ocean-tui repaint`.
- `cargo build -p ocean-tui --release`
- `cargo test -p ocean-tui`
- `cargo check --workspace` (`--tests` too when shared enums changed)

## Child devlog Index

No child boundaries defined within `ocean-tui/` at this time.
