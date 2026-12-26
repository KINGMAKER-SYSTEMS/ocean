# ocean-runtime — Agent Loop and Tools

## Purpose

This crate owns the Ocean agent loop and permission-gated tool execution runtime.

## Ownership

- **Scope:** `crates/ocean-runtime/`
- **Parent contracts:** `../../AGENTS.md` and `../AGENTS.md`
- **Primary responsibilities:** agent turn execution, tool dispatch, permission boundaries, runtime event production

## Local Contracts

- Native CLI activity events forward to tool lifecycle events without dispatching native calls again. A launch counts as a start for the round retry, which never runs a CLI again; `ocean-agent` lets the turn move on only when the CLI refused before a real step; cancellation/error/timeout closes outstanding native activities. Native execution authority remains Agent-owned explicit skip-all delegation, not a per-tool permission bridge.

- `AgentRun.model_rounds` counts completed provider rounds, including reserved
  synthesis, rather than transcript rows. An answer counts for
  `AgentConfig::rounds_of`: one, or each step of a native CLI's run in a turn that limits
  them (`StreamOptions::native_cli_steps`). Such a run gets what the turn has left, and
  one that ends with `NativeRunEnd::MaxTurns` ends the turn like any other step limit.
  Whoever counts the rounds of saved rows has to ask `rounds_of`. Verify with
  `cargo test --locked -p ocean-runtime --lib rounds_of_a_turn_count`.
- A turn whose provider stopped goes on in a new run on another route.
  `AgentConfig::rounds_done` tells that run how many rounds the saved history already
  has: they count toward the limit and the total, notes they caused are not given
  again, steering is delivered at once, an open checkpoint can still be rewound and
  the repeat guard goes on counting. A route that lists what a search found
  (`Discovery::Listed`) also lists what this turn found or ran on the earlier route,
  the newest first when there is not room for all. All of it is read from the saved
  rows. Verify with
  `cargo test --locked -p ocean-runtime --test agent_loop_e2e a_turn_that_goes_on`.
- Report budget exhaustion as `max_turns` and stream and checkpoint an assistant step-limit note. Retain any reply from the reserved synthesis round. Preserve the recent user instruction in tight tool loops on every provider when it fits the trimming margin (a session goal block and looked-up code in it do not count, as long as the whole message fits a quarter of the window), reserving its room by trimming again so the request stays inside the budget: a local model's small window otherwise trims the turn's own prompt first. The newest `[workspace: ...]` line stays in every request, too: when the message that holds it is dropped (a steered turn, a long request), the line alone goes to the front of the request copy, because the system prompt names no folder (`--test agent_loop_e2e workspace_line`). On a local route (`ollama`, `llama-cpp`, `mesh`) the trim is calibrated against the server's own count: each round records real prompt tokens per estimated token (`total_tokens` less `output`), and the next trim scales the window and reply reserve by the highest trusted ratio of the run (never below 1, capped at 3; a lighter sample never loosens it, since trimmed dense output would come back) and reserves the tool schemas. When the trimmed request is still over budget there (the newest round's own results exceed it), the request copy's tool-result text is cut to the largest per-part byte cap that fits. The cut keeps each part's head and tail, so a continuation footer stays, and notes the cut in the middle; it never makes a part longer. The size counts what a local route sends: no thinking, and an image at about what it costs instead of its base64 length (1,500 to 4,096 tokens by file size when the model takes images; 64 for the note that replaces it when it does not). Calibration samples are counted the same way. On every route the history trim, `fits_context_window` (the check of `/compact`) and `ContextHistory::hide_oldest` count a message with one rule, `estimate_for`, which has the same image cost, so one screenshot does not push out the history before it. When cutting cannot make the request fit, the request is sent unchanged. The transcript keeps every result whole. This is needed because a local server front-truncates an over-window request and drops the instruction first. Other providers are not calibrated and are sent such a batch whole.
- `AgentConfig::tool_hooks` (`src/tool_hooks.rs`) hears of each call of a real tool twice.
  `before` comes just ahead of the permission check, on the tool that runs and not on
  `call_tool`, and sees what a person would be shown. It can refuse the call or have a
  person asked through `check_explicit`, with the words of `permission_for`, and never
  allow it. `after` comes once the end of
  every tool of the segment is out and its writes are recorded, so a stop during it loses no
  result; the undo record of the call is still open then. A new tool that runs commands or
  changes files needs its name and its fields in `claude_code_inputs`, or a hook for `Bash`
  or `Edit` misses it. The repeat guard counts neither the time that hooks take nor what
  they say (`turn_notes::is_hook_context`). After a move to another provider it reads the
  time of the earlier rounds from their rows, and that has the hooks in it. Verify with `cargo test --locked -p ocean-runtime --test tool_hooks`
  and `cargo test --locked -p ocean-runtime --lib tool_hooks`.
- Bound tool execution after permission resolves. A deadline produces an ordinary tool error so the session can continue. Bash, component waits and offshore dispatch preserve their own timeouts plus cleanup grace.
- Provider request retries and runtime round retries emit
  `AgentEvent::ProviderRetrying` with their respective scopes.
  The round's failed and retrying log lines add a fixed `kind` (`idle stall`,
  `total ceiling`, `timeout`, `connect timeout`, `status`, `stream dropped`,
  ...) and the HTTP status; the error message stays, cut to 512 characters
  with everything outside printable ASCII and every backslash escaped, as a
  provider's text is
  attacker-influenced.
- Provider rounds use a byte-level HTTP idle timeout (an event-level idle timer
  for injected and native providers) and a 1,800-second total ceiling per
  attempt by default. Native CLI rounds instead default to 7,200 seconds;
  stdout progress resets idle and open native commands suspend idle. The native idle limit is
  `NATIVE_QUIET_SECS` (600 seconds) because a CLI can be silent for a whole
  model request; a longer `OCEAN_PROVIDER_STALL_SECS` raises it and a shorter one
  does not lower it. Other providers use the stall setting as it is (120
  seconds by default). `NativeUsage` carries cumulative
  snapshots internally, independent of completed transcript checkpoints.
- `round_retry.rs` is the one rule for sending a failed round again. It reads
  `Error::failure()`, and a new attempt starts from the same provider context
  with every completed Ocean tool round.
  Behind a hub it reads the class that the hub reports, before or inside a
  reply, and a reply that breaks off breaks off here too, so both sides agree.
  Never: after native tool activity, after any delta on a `native-cli` route, or
  for a spent quota or balance, a rejected login, a model outside the plan,
  refused content or a busy local model, not even in the last round.
  Once per round: after an idle stall, the total ceiling or a dropped stream, and
  after a rate limit or overload in an attempt that had shown output. Whitespace
  deltas are not visible output.
  A rate limit, overload or failed connection before any output is sent again
  after 500 ms and 1 second, unless a request loop has already given up on it. A
  connection that closes before any answer is a failed connection
  (`is_request()`), not a dropped stream.
  When the turn has a finished round or goes on after a wait (`AgentConfig::goes_on`),
  and `wait_helps`, three more attempts follow
  after 30, 60 and 60 seconds, each of one request (`max_attempts: 1`), also when
  an earlier attempt of the round was cut off. Native routes do not wait this
  long. A longer stated wait takes the place of any of these. One round waits at
  most 300 seconds in all, or 60 when no round is finished, so that a first round
  still reaches failover soon.
  Any other failure is repeated only in the last round, twice.
  Agent discards abandoned deltas from aggregated output on a round retry, while
  the live retry event marks the boundary for streaming consumers. Verify with
  `cargo test --locked -p ocean-runtime --lib round_retry` and
  `cargo test --locked -p ocean-runtime --test round_retry`.
- `AgentConfig::thinking_level` is optional. `None` leaves the provider default
  in force; `Some(ThinkingLevel::Off)` is an instruction and must reach
  `StreamOptions::reasoning`, because several models think by default and each
  encoder has a distinct off shape. Never fold Off into "unset".
- Spilled artifact IDs include a random per-store namespace plus the provider-wide counter (or local sequence for standalone stores). Store-local creation order remains independent of the provider counter. Ephemeral fresh stores must reject stale and legacy IDs rather than resolve them to new output; durable stores recover only the exact original session bytes; regression coverage lives in `artifacts::tests` and `tests/artifact_spill_wiring.rs`.
- Artifact bodies retain one exact `Vec<u8>`; `Artifact::text()` is a borrowed
  optional UTF-8 view. `put` and text pins delegate to byte insertion, charging
  body lengths once. Recovery uses the unchanged `OCEANART1` frame for text and
  binary; resolvers return valid UTF-8 as text and other bodies as exact bytes.
  Direct tests in `artifacts::tests` cover ID boundaries, empty and binary
  record round trips, and rejection of malformed frames (#1206).
  `read` retains bounded reversible byte paging and refuses binary line reads.
  Regressions: `cargo test --locked -p ocean-runtime --test artifact_spill_wiring`,
  and `--lib` filters `artifacts::tests`, `tools::artifact_resource::tests`,
  `tools::read::tests`, `capability::session_store_tests`, `output_economy::tests`;
  text-pin compatibility: `--test m2a_characterization --test m2b_command_minimization`
  (m2a pins the #520 byte envelope for a bash with no artifact store).
- `AgentToolResult.files` holds files a tool returned beside its content.
  `SpillingTool` puts their bytes into the session's artifact store and adds one
  line per file with its `artifact://` address; without a store, or when the file
  was pushed out again, the line says that it was not kept. `src/tool_files.rs`
  owns this and reduces the foreign file name to a label. Tests: `--lib
  tool_files` and `--test artifact_spill_wiring files_beside`.
- `AgentConfig::artifacts` is the store for tools added after the registry
  (project MCP, plugins, extra and Room tools), which no `SpillingTool` wraps.
  The loop puts their files there, and the whole of any text over the 32 KiB
  transcript cap; the marker then names `artifact://<id>` and the `byte_offset`
  of the cut. Without a store, over its quota, or when the producer showed only
  a part, the marker stays as it was. Do not wrap these tools in `SpillingTool`:
  it shows whole lines only, and their results are often one line of JSON.
  Tests: `--lib agent_loop::tests::a_cut_result`.
- A cut print of one source file of more than 400 lines (`read`, or a `bash` call
  that only runs `cat`, `head`, `tail`, `nl` or `sed`) ends with the file's outline,
  as a text of its own, once per chat and file version. `SpillingTool` adds it,
  because it sees what `BashTool` cut and cuts the rest itself; do not add a second
  place. `src/source_outline.rs` holds the limits, `tools/bash/printed.rs` finds the
  file, and the session's `ArtifactStore` remembers which outlines it gave. Tests:
  `--test source_outlines`, `--lib source_outline` and `--lib tools::bash::printed`.
- `read` shows the text of a PDF or notebook and the entries of a zip file; the path
  of a zip file plus `/` and a name reads one entry. `src/documents.rs` hands the open
  file to a child, the daemon's program in the role `--read-document`
  (`documents/reader.rs`), which has no environment, cannot open files or connections
  or start programs, and ends at 512 MB or 10 seconds. Everything that takes such a
  file apart (`documents/formats.rs`) runs there and nowhere else. A program that does
  not call `documents::run_if_reader` at its start opens no PDF or zip files. The
  shown text never becomes a hashline snapshot. Tests: `--lib documents` and
  `cargo test --locked -p ocean-daemon --test documents`.
- Browser tool schemas are frozen and always registered. On a local or
  small-context route `ocean-agent` leaves out the tools whose provider sets
  `omit_when_unavailable` and reports `Unavailable`; other routes send them all.
- Permission gates are mandatory; do not add execution paths that bypass them.
  `PermissionPolicy::should_check` owns the approval-mode boundary: manual may
  broaden checks to all known tools, automatic follows each tool's conservative
  classification, and only explicit skip-all may suppress checks. The loop asks
  `AgentTool::permission_for` for each call; without an override that is the name of
  the tool if `requires_permission`. The answer is both what the policy and the person
  are asked about and what a yes for the rest of the run covers, so a tool whose calls
  can do different things, such as `lsp`, says which one it is. A tool that wraps
  another one must forward both. Verify with
  `cargo test --locked -p ocean-lsp --test servers a_yes_to_a_start`.
- `src/tools/save.rs` is the only way in which a tool writes files of a project:
  `edit`, `write`, `hashline_edit`, `ast_edit_apply` and the changes of `lsp`. A new
  tool that writes them uses it too. `Found::at` follows links once and reads the file,
  and `save_all` saves the new text of all files of the call, or of none, while each
  file is still as it was found. Rules:
  - The new text waits in a file beside the target, whose name begins with
    `.ocean-save-`. On Unix the two change places in one step, inside a folder that was
    opened without following a link. So the old file can still be compared after the
    rename, and it goes back when somebody else was faster, when the path leads
    somewhere else by then, or when a later file of the call fails.
  - A file is put back only while it still holds what the save wrote. When somebody has
    changed it since, their text stays and the answer says so.
  - The new file must be able to stand in for the old one: owner, group, rights,
    attributes. Where it cannot, or where the folder takes no new file, the target is
    written in place, with a copy of the old text in the temporary folder. Never fail
    for a right that writing the file itself does not need.
  - `save_all_and_move` also gives one file another name (`save/moving.rs`), last, by a
    rename that replaces nothing. When it fails, all texts go back. Both names are
    reported to `ToolProgress::wrote`; without the old one an undo would lose the file.
  - A dropped call waits for renames that have begun, and nothing is written after it.
    Files that were put back are not reported to `ToolProgress::wrote`.
  - A file that a crash left goes after ten minutes: with the next save in its folder,
    the next copy for the undo record, or the second `UndoStore::recover`. Its age is
    in its name, because after the exchange it is the old file with its old times. Lists
    of files leave these names out (`is_unfinished`).
  - Windows exchanges nothing: the file beside replaces the target in one step, the
    old one stays under a second name until all files are saved, and the new one has the
    rights that its folder gives.
  - Its warnings (hard links, generated files, a syntax error in a file that had none)
    say nothing that stands in the file.
  Validate with `cargo test --locked -p ocean-runtime --lib tools::save` and
  `cargo test --locked -p ocean-runtime --test saves`, which kills a process that saves.
- `write` does not replace a file that changed after the chat last saw it. The snapshot
  store knows that, so `read` records in every profile and tags only in the hashline
  one. `edit` updates the snapshot only when the chat knew the text before it. `read`
  drops the snapshot of a file whose text it cannot record, or `write` would refuse for
  ever. Relative names in the store start in the turn's folder
  (`SnapshotStore::resolve_in`).
- `edit` needs the exact text, except for line ends and the spaces before them when only
  one place fits then: `read` shows neither. Two places that overlap are two. The file keeps its line ends. When it
  changes while the edit is made, the edit is tried once more on the new text. A failed
  match adds advice after the first sentence and applies nothing: the closest current
  lines in the `read` format (at most 40 lines or 4,000 bytes), or the line numbers of
  an ambiguous match. The same input must give the same text, because the repeat guard
  compares results.
  Tests: `cargo test --locked -p ocean-runtime --test tools_smoke edit` and
  `--lib tools::edit`.
- `src/tool_hints.rs` builds advisory feedback only. Its `closest_names` is the
  shared "did you mean" lookup; `ocean-agent` uses it for `agent.toml` keys.
  Phase 1 of the agent loop refuses a call missing a `required` property of the tool's own schema before
  any preview or permission check; nothing is filled in. An unknown tool name
  keeps the plain `unknown tool: <name>` result (no rename, no execution, no
  permission check) and may add one advisory line naming up to three close
  offered tools (one edit away for names under four characters). Because the
  check reads each tool's own schema, a schema's `required` list must match
  what `execute` really needs; MCP and plugin schemas are enforced as
  advertised (top-level `required` only). `--test required_args_guard` runs every
  built-in without each of its required keys. Regressions: `--lib tool_hints`,
  `--lib tools::component` and `--test agent_loop_e2e unknown_tool_hint
  missing_required component_render`.
- `src/repeat_guard.rs` watches for tool rounds identical to the previous one
  (same calls, arguments and results; the output of a timed-out bash command
  does not count as a difference, nor do the process group and log of a
  background process). After 3 in a row the model gets one
  runtime note, and another only after the count has dropped below 3; after 6
  the turn switches (sticky) to the final synthesis round and the reply ends
  with a loop-specific sentence. After it trips the turn gets the
  step limit's budget (that round plus `MAX_EXTRA_SYNTHESIS_ROUNDS`). A round
  whose tools ran at least `WAITING_ROUND` (10 s) with at least one successful
  result is waiting on real work and resets the count; a slow round where every
  call failed still counts, and a fast poll (under 10 s) counts as a repeat by
  design. The machine `stop_reason` is `repeat` (a real step limit stays
  `max_turns`); every consumer handles the two alike. No call is skipped or
  rewritten. Regressions: `--lib repeat_guard` and `--test agent_loop_e2e
  repeated_identical slow_identical forced_synthesis`.
- The system prompt and the tool list are the same in every round of a turn, the
  last one included: a change to either costs the provider's cache of the whole
  request. Only a tool search changes the list. Advice that comes up in the
  middle of a turn goes to the model as a runtime note (`Message::runtime_note`).
  The loop adds the notes that are due as one message at the top of a round,
  after steering, only when the newest row is a tool result, checkpoints it at
  once, and leaves `round_message_end` where it was. No code may take a note for
  what the operator wrote, and the trim keeps the newest tool results before it.
  `src/step_warnings.rs` tells the model twice how many rounds with tools are
  left: at 10 (or a quarter of `max_turns` if that is less) and at 3. Turns of
  fewer than 12 rounds get no warning. The final synthesis round opens with
  `WRAP_UP_NOTE`, once per turn and in place of any other note. Regressions:
  `--lib step_warnings runtime_note`, `--test agent_loop_e2e warn notes_due
  last_round synthesis`, `--test steering runtime_note` and
  `--test trim_invariants`.
- `src/round_listener.rs` asks `AgentConfig::listeners` for more advice before each
  round after a tool result, except the last: all at once, two seconds each, and
  their answers join the same runtime note. A listener is given what the model
  still sees, earlier notes included, and should work out from that what it has
  said, because a turn can go on in another process.
  It is also the one way to hear which files a round wrote. A tool that writes a file
  calls `ToolProgress::wrote` right after it, in `execute_reporting`, and every
  listener and the undo record have heard of it when that returns: a call that fails
  or is stopped afterwards loses nothing. What a round read stands in the history. A
  wrapper around a tool must pass `progress` on. Verify with
  `cargo test --locked -p ocean-runtime --test round_listener`.
- `src/tools/citation.rs` owns the shared source link type for tool output.
  It bounds HTTP(S) URLs, preserves document anchors, and removes URL
  credentials, query parameters and credential-bearing fragments.
- IDE07 offers `ast_grep` for bound, code-intelligence-enabled turns with an
  absolute cwd. `ast_edit` and `ast_edit_apply` also require the daemon's
  explicit-preview client gate. Queries select Tree-sitter `@target` byte
  ranges in one workspace-relative source file.
  Previews contain distinct literal replacements and SHA-256 versions.
  Hidden, ignored, linked and generated files are excluded. Each preview is
  turn-local, pins the canonical target and can request one exact operator
  decision. Validate with `cargo test --locked -p ocean-runtime --lib tools::ast_edit::tests`
  and `cargo test --locked -p ocean-runtime --test agent_loop_e2e ast_edit_uses_the_current_turn_and_exact_operator_approval`.
- Grep, glob and ls blocking walks share an async-owner drop guard and a 30-second wall-clock budget. Check cancellation/deadline for every filesystem entry; glob must also check non-matching entries, not just yielded matches. Within a file, `Classic` grep checks before every line, and `Native` before every 64 KiB, or every line where one is longer, and at every match. `Native` lists the folder first and checks every 128 entries there. In-flight OS calls remain non-interruptible.
- Grep, glob and ls own their bounded record windows in
  `src/tools/result_window.rs`. Ranges are 1-based, half-open records (not
  physical lines); next offsets repeat the tool with the same query, while
  byte paging through `read artifact://<id>` recovers the exact original
  traversal without rerunning it. A pattern can match millions of lines, so
  render no record that is neither shown nor captured; it is only counted.
  Preview rows are bounded separately from capture (grep recovery keeps
  unclipped rows). Only complete captures within
  the artifact quota receive a full-output link. Walk failures and exhausted
  sorting/capture quotas report incomplete output; grep's original ignored,
  binary and oversized-file exclusions still define its search scope.
  Validate shared paging and capture with `cargo test -p ocean-runtime result_window`.
  Validate callers with `cargo test --locked -p ocean-runtime --lib tools::grep`,
  `--lib tools::glob_tool`, `--lib tools::ls` and
  `--test artifact_spill_wiring filesystem_record_windows`.
- `BuiltinProvider::with_search_engine` chooses what searches for `grep`:
  `Classic` in `src/tools/grep.rs`, the default, or `Native` in
  `src/tools/native_search.rs`, on `ocean-search`. Result windows and time limit
  are the same for both. `Native` must be no less strict than `Classic` about
  which files it may read. All sessions share the daemon, so one search holds at
  most 250,000 lines and 32 MiB of found text in memory, and a search that hangs
  holds up no other. Only `Native` has the options `glob`, `context`,
  `ignore_case` and `output`, shows paths inside the session folder relative to
  it, and counts the files it skipped. A match with its context is one record. A
  record takes at most half a page, or a large one would hide the matches after
  it; recovery keeps it whole. Tests in `grep.rs` freeze both tool definitions.
  This crate does not read `OCEAN_SEARCH_ENGINE`; `ocean-agent` does. Validate
  with `cargo test --locked -p ocean-runtime --lib tools::native_search`.
- Glob preserves process-cwd relative calls and bound dot/repeated-separator patterns. Normalize matching paths without canonicalizing symlinks, resolving parent components or rewriting wildcard syntax; retain relative outputs and literal-prefix dot spelling.
  The lexical output contract for [issue #358](https://github.com/KINGMAKER-SYSTEMS/ocean/issues/358)
  intentionally omits interior `.` components after the first wildcard: with
  `src/lib.rs`, `*/./*.rs` returns `src/lib.rs` (or `<cwd>/src/lib.rs` when
  bound), not legacy `src/./lib.rs`. Dots in the literal prefix remain:
  `src/./*.rs` retains `src/./lib.rs`. For unbound relative wildcard calls,
  leading `./` is omitted (`./*/./*.rs` returns `src/lib.rs`). Repeated
  separators remain folded.
  Exact legacy after-wildcard spelling is not required; this is not complete
  `glob::glob` compatibility. This spelling decision does not resolve `..`
  lexically or canonicalize symlinks, expand parent-component matching support,
  or weaken per-entry cancellation. Regression:
  `cargo test --locked -p ocean-runtime --lib tools::glob_tool::tests`.
- Web fetch transport uses an explicit policy selected by the permission-gated
  caller, never by tool arguments. Legacy runtime calls preserve Reqwest's ten
  redirects and local/proxy access. The separate public-document policy checks
  initial and redirect URLs, rejects non-public literal addresses and mixed or
  empty DNS answers, and uses the checked resolver results directly with proxies
  disabled. `PublicResolver<SystemResolver>` validates the connector's actual
  answer: empty, mixed or private-only answers fail, and the connector receives
  exactly the checked addresses. Public documents permit five redirects and
  refuse the sixth before connecting; only credential-free HTTP(S) public URLs
  pass, proxies and automatic Referer forwarding are off. Legacy
  retains its existing Referer behavior. The Room fetch restriction allows private IPv4 and
  remains daemon-owned and unchanged. Do not wire extraction callers until the
  new destination policy has received independent review. `client_builder`
  applies the destination policy and `fetch_bounded` checks the initial URL
  when required before delegating GET and capture to `fetch_with_client`.
  `fetch_public_document` is the public entry with production limits and returns
  `BoundedFetch`; project its requested and final URLs through `SourceCitation`.
  The `bounded_fetch` compatibility adapter preserves the original requested
  URL string in `FetchedBody`.
- Web fetch keeps at most 2 MiB of decoded body, distinguishing complete,
  over-cap and interrupted captures (including unknown-length exact fits).
  Its producer-bounded result reports the UTF-8 rendered excerpt's half-open
  byte range and captured-prefix rendered total separately from captured body
  bytes/status. Bound artifact-enabled sessions retain only complete exact body
  bytes from that GET, including empty/exact-cap captures, through the session's
  existing durable store. Structured recovery uses `status: artifact` and `id`;
  unavailable recovery includes its reason. Advertise a URI only after successful
  publication; raw byte offsets through registered `read` never index rendered text.
  Missing/unavailable storage and partial captures report unavailable recovery;
  evicted URIs fail readback. Never spill the excerpt as the full body.
  Registered loopback checks cover binary readback across restart, raw offsets,
  disabled/unbound/unavailable stores, relative redirects, the ten/eleven-hop
  boundary, original URL headers and exact paged readback after listener closure.
  Validate with `cargo test --locked -p ocean-runtime --lib tools::web_fetch::tests`
  and `cargo test --locked -p ocean-runtime --test artifact_spill_wiring web_fetch_ -- --test-threads=1`.
- Built-in filesystem/process tools must resolve relative paths and shell commands against the turn's `SessionContext.cwd`, not the daemon process cwd.
  Verify absolute, relative and unnormalized path handling with `cargo test -p ocean-runtime tools::path`.
- Bash drains stdout and stderr independently, retaining exact bytes up to
  the artifact entry quota (or the legacy cap when unbound); login-PATH
  probes keep their own cap. Bounded results describe each stream's byte
  range, known total, continuation and recovery independently of exit status.
  Of a long text stream they show the first 3,000 and last 7,000 bytes, whatever
  the exit code is; binary and incomplete streams show the first 10,000. A timeout stays an error: the sentence
  `command timed out after Nms`, then what was captured, bounded here because
  nothing shortens an error later, and `[timed out after Nms]`, because the
  terminal client shows only the end of a long result. At the limit every process
  gets SIGKILL at once, parents before children, except pipe filters such as
  `tail`, which print once their input ends and have up to 500 ms for it. A filter
  is a program with a known name, no child, and no other input than a pipe:
  `tail -f log` at the start of a pipeline would never end. It stays one until the call
  ends, because GNU awk opens another input after the pipe. Never send a signal
  that can be handled: a shell with a trap would go on with its next command. The
  session leader is reaped last. Halt kills at once.
  A command ends with its shell, not with its output: a background process keeps
  the pipes open, and so does the subshell of `cd DIR && server > log &`. When
  they are still open one second after the shell has ended, also if the limit
  ends in that second, the call returns the output so far. Its trailer then names
  the process groups to stop, and a private log in the temporary folder. The
  daemon goes on reading the pipes into that log, which starts over after 8 MiB:
  a process stops at a full pipe, and gets an error when it prints after the
  daemon has ended. Without a log the process is stopped, and the trailer says so.
  A paused shell has not ended, although `waitid` on macOS also answers for it.
  Windows still waits for the pipes.
  The exit code of a pipeline is that of its last stage. When an earlier stage
  failed, the trailer has them all: `[exit 0; pipeline stages exited 101 0]`.
  The result stays a success, and 141 is no failure: `head` causes that SIGPIPE
  when it has read enough. On Unix, the shell of a command with a `|` starts with
  an `EXIT` trap that writes `PIPESTATUS` to a temporary file. It must not change
  what the command does, prints or returns: never turn on `pipefail`, which makes
  `| head` fail and skips the rest of `a | b && c`, never replace a trap of the
  login files, and set none before bash 5.2, where a trap can turn the exit code
  of a shell that itself failed into 0, so that a `set -euo pipefail` script goes
  on. macOS ships bash 3.2, so stages are only reported there with a newer bash
  first in the daemon's `PATH`. A syntax error in the first line, `ps` and
  `set -v` show the added text. The trap only sees a pipeline that is the last
  command, and none in parentheses or in a function. A command with its own
  `EXIT` trap or a final `exec` reports nothing, nor does one that calls `exit`
  when there is a `~/.bash_logout`, which bash runs before the trap.
  Only complete streams with successful store publication receive artifact
  links; never spill or minimize a bounded preview. Small complete UTF-8
  results retain the existing provider-only minimization envelope. Validate
  with `cargo test --locked -p ocean-runtime --test tools_smoke bash`,
  `--lib tools::bash::tests`, `--lib output_economy`,
  `--test artifact_spill_wiring bash` and `--test m2b_command_minimization`.
- `src/reading.rs` is the one place that says what a helper may do, which is to read:
  `TOOLS` has its tools, `only` holds a turn to them and to the shell commands that
  `tools/bash/readers.rs` accepts, and `RULE` tells the models. A tool that writes, sends
  something out or changes a machine may join it only by a decision of the owner. Every new
  tool of Ocean needs one: it belongs into `TOOLS` or into the list of
  `ocean-agent/src/tests/helper_tools.rs`, which fails until then. Verify
  with `cargo test --locked -p ocean-runtime --lib reading` and
  `cargo test --locked -p ocean-agent --lib helper_tools`.
- `src/jobs.rs` and `src/jobs/` let a command outlive its call. `BashTool::with_jobs`
  gives a tool a `JobHost`, which only the daemon has; without one nothing changes,
  and `m2a_characterization.rs` and `m2b_command_minimization.rs` pin that. What people
  are told is in [`SESSION_MESSAGES.md`](../../docs/SESSION_MESSAGES.md#jobs). Rules:
  - The runner (`runner.rs`) is the daemon's program in the role `--run-job`, in a Unix
    session of its own (`ocean_spawn::start_apart`). It starts the command with
    `Group::start`, so a stop reaches what `Group::kill` reaches, and it needs nothing
    from the daemon after its start. Nobody else signals the command or the runner:
    stop a job through the pipe in its folder, never by a process id. The runner does
    not reap the shell, because its id is that of the session it kills by.
  - The limit of a call is for its command. What the shell leaves behind has `LONGEST`.
  - Without a row, a folder or a runner the command runs without a job: `create` and
    `start` say so, and only their errors are for the model.
  - `folder.rs` is the only place that knows the files of a job. The daemon locks
    `alive` before the runner starts and hands the open file on, so there is no moment
    in which a running job looks dead. A free lock without `exit` means lost.
  - The writer never waits and never fails: on a full disk it only counts.
  - A command that ends in its call gives exactly the result that it gives without a
    job (`tests/jobs.rs` compares them). It goes on for a waiting message
    (`SteeringInbox::message_arrived`), after `DEFAULT_TIMEOUT_MS` without a limit of
    its own, for `background: true`, and when only something its shell started is left.
    `timeout_ms` of exactly 120000 counts as none, because some models fill it in.
  - `AgentToolResult::goes_on` tells the loop. When the model did not ask for it, the
    loop starts nothing else of that step: the next command may need this one. The undo
    record of the call ends there, and `Recorder::still_running` keeps other chats from
    taking what the job writes for theirs.
  - The loop asks `JobHost::news` between two rounds and adds the answer as a runtime
    note, before steering. The daemon adds the results of helpers there, and a turn
    without jobs (`are_there`) gets those alone. The text of a job names a turn that
    starts by itself as one way in which the result comes, and tells the model not to
    wait. It must not promise that turn: chats in Zed, and those that were stopped or
    woken too often in a row, get the result with the next message.
  - `wait.rs` reads the arguments of `wait_for` and looks once whether it has happened. It
    reads as `read` does and opens nothing but plain files, because a pipe would hold it.
    A file can be written anew in its place, with any length, so a look compares a hash of
    what came before its offset. A wait ends the turn only as the one call of its step;
    otherwise the model first reads what became of the others.
    `wait/page.rs` asks an address with `fetch_as_tool`, so it has every limit of `web_fetch`;
    a login in the address is refused. `tool_hooks.rs` tells hooks that such a wait reads.
    `JobHost::wait_for` has the rest. `tools/bash/sleeps.rs` knows a command that begins
    with a sleep; it becomes something else only when that sleep alone is longer than the
    call would wait, or sleeping gets slower and uses up wakes. The definition of the tool
    is in every request, so keep it short.
  - Tests start their own program as the runner (`the_runner`), and stop every job in a
    `Drop`, so that nothing is left when they fail.
- `src/progress.rs` shows what a tool prints while it runs. The loop calls
  `AgentTool::execute_reporting`, and a tool gives its bytes to `ToolProgress`,
  with one handle per stream. `run_one` sends them as `AgentEvent::ToolOutput`:
  the first piece after 50 ms, then one every 250 ms, each at most 8 KiB. When more
  arrives, the newest text stays behind a note on what was skipped. A NUL byte ends
  the pieces of a call. Collect here and not later, because the channel of the turn
  has no limit. A piece never comes after the result, and a result must have
  everything, because pieces can be missed. Bash reports from both drains, but not
  what a background process prints after the call. A wrapper around a tool must
  forward `execute_reporting`. Verify with `--lib progress` and
  `--test live_output`.
- `src/tools/delete_guard.rs` keeps bash commands from deleting protected
  folders. It sits below the permission check, so it applies in every approval
  mode and nothing may switch it off per turn. `delete_guard::install` sets one
  guard for the process and every `BashTool` reads it; with none installed, as
  in library tests, bash behaves as before. Rules:
  - `delete_guard/rules.rs` is the pure decision: it reads metadata and the
    system's list of mounted disks, changes nothing, and never sees command
    text. Its table is documented in `../../docs/OPERATIONS.md`, "Delete
    guard"; change both together.
  - `delete_guard/program.rs` runs inside a command. It must refuse when it is
    unsure, and must never store command text. As root in another user's guard
    folder, which `sudo` causes, it must not create a file there. Links to it
    must work like the program, so find the guard folder through `own_program`.
    It must not start the same wrapper again and again. On macOS rsync starts
    `rsync --server` for a local destination, without naming the sources; it
    counts as checked only below a command checked for the same destination.
  - `delete_guard/host.rs` owns the guard folder, the environment of each call,
    and the self-test. When the guard does not work, bash refuses
    every command. Each new way to start a shell must apply `Launch`. Commands
    get the folder's fixed path, `delete-guard/bin`, because build tools save
    it; only a second daemon with the same state folder uses its own. The
    generated shell file should change scripts as little as possible: it keeps
    existing functions, passes a failure on to the caller's ERR trap, stays out
    of `bash -x` traces, and leaves `find` and `rsync` to the search path.
  - `delete_guard/record.rs` finds the refusals of a command in the record, by its call
    or, when it cleaned its environment, by its process group. A job keeps both in its
    folder (`guard`, `group`), so that any daemon can add them to its result.
  - A refusal is a tool error, unless the command goes on as a job: `goes_on` must
    reach the loop. It is not `AgentEvent::PermissionDenied`, which the
    daemon would turn into a second tool call for clients.
  - Tests that run a delete live in `crates/ocean-daemon/tests/delete_guard.rs`
    with a new temporary `HOME`. Ask `decide` about `/`, the parents of a home
    folder, the real home and mounted disks; never name them in a command.
  Validate with `cargo test --locked -p ocean-runtime --lib tools::` and
  `cargo test --locked -p ocean-daemon --test delete_guard`.
- `src/undo.rs` and `src/undo/` record what each tool call changes in a project,
  and take turns back. The module doc describes the store;
  `../../docs/OPERATIONS.md`, "Undo record", what people are told. Rules:
  - Recording only reads the project, except that it removes what a save of Ocean left
    behind. `Git::project` reads its settings and never writes
    its index. Everything else is `Git::own`, which works on Ocean's repository
    with neither the project's nor the user's settings. Neither may run a hook,
    a filter or a file monitor.
  - A copy names everything that it leaves out. `judge` in `record.rs` never says
    that a call created or deleted a file that only one of its two copies could
    see: taking that back would destroy the file. Left-out files that people care
    about (`Marks`) are also named when a command writes them.
  - `judge` never claims for one chat what a call of another chat may have
    changed, even one without a record. The recorder is a `RoundListener`: it hears
    which files the edit tools write, also for the calls that run in another project
    folder. A new tool that names every file it writes belongs in `EDIT_TOOLS`. A call
    waits for the edits that overlap it before it judges. A file that edits of two
    chats named is shared, but commands do not make another chat's edit shared.
  - Only a tool whose `AgentTool::writes_files` is true is recorded, or a call for which
    `writes_files_for` is, when the arguments decide it, as for `lsp`. A wrapper must
    forward both. Everything that
    changes meanwhile counts as its work, so a tool that waits, works on another
    machine or keeps its data outside the project must say false. Plugins say it with `writes_files`.
  - Recording never makes a tool fail, and holds it back for `WAIT` at most. The
    reason goes to `UndoStore::not_recorded`.
  - `clean` and `shorten` never drop what the last day changed, and only one of them
    works on a store at a time. Call `pack` once, after the last `shorten`.
    What `shorten` returns must be what packing frees: count no index of Git in it.
  - Several daemons can share one store, and any of them can stop at any time.
    Replace an index only by a finished one, and end each open call. `recover`
    removes the locks that a killed Git left.
  - Start Git with `Group::start`, and give no result back before
    `stay_if_the_process_ends`: a daemon that is forced to end kills it, and the
    step that waits for the record must not come after that.
  - `plan.rs` decides and writes nothing into the project. `take_back.rs` makes the
    plan again and carries it out only when the digest is the same and every file
    is still what the plan was made for. It puts all new files into a folder in the
    project first and renames them from there; `recover` removes that folder when a
    stopped process left it. A plan that may lose somebody's work
    names the file in `left_alone` instead.
  - Only `files.rs` writes into a project, and never through a link: it opens each
    folder below the top without following one, and looks at each file once more
    right before it is replaced.
  - An undo is recorded as a call of its own turn, with the tool name `UNDO`.
  - The plan and the list of changes are types of `ocean-agent-sdk`
    (`src/undo.rs`), because the clients show them as they are.
  - The store opens only on Unix and with a known home. A damaged repository in it
    concerns only the chats of its own project.
  - Tests use a temporary home with temporary projects, never a real one.
    Validate with `cargo test --locked -p ocean-runtime --lib undo`.
- `src/private_files.rs` says whether a path leads into a folder that holds
  credentials, for the daemon's file routes and for the undo record;
  `ocean_core::private_files` names these folders and files. The daemon passes its own folders to
  both (`filesystem::own_folders`: config and state). Its tests are the daemon's
  `filesystem` tests.
- A tool that works in a folder of this computer names it in `AgentTool::places`, and after
  it every file or folder that a call names, whatever its argument is called; a wrapper
  forwards that. `run_one` asks their disks before the call (`ocean_spawn::folder::reach`),
  so a call on one that does not answer ends with a word on it instead of keeping a thread.
  A command of `bash` can name anything and is only stopped at its time limit.
- On Unix, `BashTool` starts every command with `ocean_spawn::Group::start` in a fresh Unix session (`setsid`), without a controlling terminal, and Halt/timeout must kill the complete ordinary descendant tree before dropping the direct child handle. Find the tree by its session: a process keeps that when it makes a process group, as `timeout` and `set -m` do, and when its parent has ended. Look again until nothing is left: a process can start another one until it has ended, and macOS does not kill a group in one step. On macOS ask for the short process record only: the system refuses the long one for a set-user-id program such as `top`, which would then go on. Disarm the cleanup only after the leader is reaped, because its id is the session's; what it left in the background may then go on. Reap it once the pipes have closed or, for a background process that keeps them open, when the call returns, without an await in between: a halt stops either everything or nothing. Start commands only with `Group::start`, which also puts them on the list for `ocean_spawn::kill_running_commands`. A daemon that ends without dropping its turns calls that first. A runner is not on that list, on purpose: a job outlives a daemon that is forced to end. From then on no command starts and no call of the tool returns (`stay_if_the_process_ends` in `execute_reporting`, which the loop calls), because the turn would go on with its next step, so the process has to end. No lock that other commands need may be held while one starts: a start hangs in a folder on a disk that does not answer. Deliberately re-sessioned descendants and non-Unix tree termination are outside this contract.
- `BrowserProvider` has two local modes (legacy-chromium feature only). Shared mode (`BrowserProviderConfig.shared_profile = Some(dir)`, what `BrowserProvider::new` builds and what the daemon uses by default): every session's tools are bound to one fixed pool key, so all sessions drive ONE visible Chrome on that persistent profile (attach-first `BrowserHandle::launch`, extension forwarded); it is never idle-closed and `close_session`/`shutdown_all` leave it running. A person uses it too: tools without a permission go through `BrowserToolCtx::page_to_read`, which refuses a tab that Ocean never used, and `browser_capture_network` and `browser_downloads`, which names the person's own files too, ask for permission there. Shared mode is ignored when `remote` is set. Per-session mode (`shared_profile = None`, opt-in; daemon screencast follows that session's profile): tools are bound to `SessionContext.session_id` (a fresh key when absent) and a `BrowserPool` holds one slot per session, launched lazily on that session's first browser tool call through `BrowserHandle::launch_isolated` on a private temp profile. Browsers are headless unless `BrowserProviderConfig.headful` is set (the extension is forwarded only then). At most `max_sessions` (default 4) sessions hold a browser; one more gets an error starting `browser_busy:`. A browser unused for `idle_secs` (default 900) is closed on the next acquire or `reap_idle`; `close_session` and `shutdown_all` end Chrome and delete the profile; `BrowserHandle::close` returns to every caller only when both are gone, and a closed handle stays closed. Per-session startup (`LazyBrowser::get`) remains mutex-single-flight: one caller probes/launches while peers in that session wait and other sessions launch independently. Bound lock wait, liveness, and launch separately; a liveness timeout preserves the cached handle, while a failed, timed-out or cancelled first launch must cache nothing partial and free the slot. Default builds compile no Chromium backend: the 19 `browser_*` tools keep identical schemas and return `browser_host_unavailable`, and the lifecycle methods are no-ops; never let a default build launch or probe a browser.
- Remote browser backend (`tools/browser/remote.rs`, plain HTTP, compiled in every build): with `BrowserProviderConfig.remote` set, a session's first browser tool call leases a browser computer from the pool (`POST /sessions`, always `headful: true` so the VNC view shows it), connects to its `cdp_ws_url` with `BrowserHandle::connect`, and closing the session, idle reap or `shutdown_all` gives the lease back (`DELETE /sessions/{id}`). A background pass every 20s reaps idle browsers, renews leases ending within 90s, releases a lease with no browser behind it, and closes a browser whose lease the pool took back (renew `404`) so the next call leases again. A held lease is renewed and reused; a pool `409` is adopted through renew. Every pool failure reaches the tool as `browser_host_unavailable: <reason>` (no token, unreachable, timed out, or the pool's status, code and message); the pool address and token never appear in it. There is no local fallback unless `fallback_local` is true. The bearer token comes from a `PoolTokenSource` closure on every call and is never stored. Default builds have no CDP client, so their tools never lease.
- Operator takeover of a leased browser is a short lease held in `RemoteBrowserPool`: `BrowserProvider::take_over(session, refresh_only)` starts or refreshes it for `takeover_ttl` (default 120s) and `release_takeover` ends it; with `refresh_only` it only extends a takeover that is still running and returns `TakeoverRefused::Lapsed` otherwise, so a late heartbeat never pauses an agent that already resumed. The guarantee is exactly this: `LazyBrowser::get` returns `BROWSER_OPERATOR_CONTROL` (prefix `browser_operator_control:`) for a call that starts during a takeover, and it checks again after it has the browser, so a call that was waiting for a launch or a peer call does not act either. An action already running in the browser when the takeover begins finishes; nothing interrupts it, and a multi-step tool is not re-checked between its steps. Idle reap skips the session and lease renewal continues. A lapsed takeover is dropped lazily by the next tool call or `boxes()`; never add a state where a session stays paused without a deadline.
- Ocean has no "session ended" event, so per-session browsers are released by turn end: `BrowserProvider::turn_started` / `turn_finished` (called by `ocean-agent` around every turn) mark the session's slot, and the upkeep pass closes a browser (and gives back its lease) whose session finished its last turn `release_after_turn_secs` (default 300) ago without starting another. A running turn is never cut short by this; `idle_secs` still applies on top. The shared browser ignores both, except that a network capture ends that long after the last turn of the chat that began it (`captures.rs`).
- `BrowserLease`, `BrowserBox` and `Takeover` have hand-written `Debug` that prints no URL: the pool's URLs are capabilities. `BrowserBox` carries the watch link only; the control link leaves the crate through `Takeover` alone. Pool error text shown to the agent is cut to 200 characters with URLs replaced (`pool_message`). `release_all` runs concurrently under one 5 s limit.
- Device tools (`tools/device.rs`, pool client in `tools/browser/remote/devices.rs`, plain HTTP, every build, no CDP): `DeviceProvider` (capability id `device`) exists only for the remote backend and offers tools only to a turn with a session id. `desktop_*` (screenshot, click, move, drag, type, key, scroll) act on the session's desktop box, the same lease the browser tools use, through `POST /sessions/{id}/desktop`; `phone_*` (offered when `[browser] phones = true`) lease a phone on first use (`POST /sessions` with `kind: "phone"`) and act through `POST /sessions/{id}/phone`. The pool owns the action allow-list: tools pass arguments through (nulls dropped) and must not validate more strictly. Errors start with `<kind>_operator_control:`, `<kind>_host_unavailable:`, `<kind>_busy:` (429, desktop included), `<kind>_invalid_request:` or `<kind>_action_failed:`; pool text goes through `pool_message` (cut short, URLs and `host:port` addresses replaced). Takeover is per box: `take_over_box(kind, session, refresh_only)` has the same refresh-only rule as `take_over` (`TakeoverRefused::Lapsed`), the desktop box shares the browser's lock, and only tools that change the box refuse. `device_action` checks the takeover before leasing, again once the box is in hand, and again after a re-lease; keep all three. The daemon sends each box one action at a time (`box_queue`, a per-box async lock taken before leasing): the pool also runs one action per box but knows nothing about takeovers, so an action waiting inside the pool would still run after the operator took the box. Waiting here instead, with the takeover checked when the turn comes, closes that. Remaining window, by design: the one action already running in the box when the takeover starts finishes (at most the pool's action timeout), the same as a browser navigation in flight; and a second daemon using the same pool session id would not share the queue (one daemon owns a session). Compatibility with an older pool is checked, not assumed: a phone lease must say `kind: "phone"` (an old pool answers with the desktop box), and a `404 not_found "no such endpoint"` is "this pool has no action routes" (`<kind>_host_unavailable:`), never "lease gone". A real "lease gone" re-leases once and keeps a running takeover. `BrowserBox` for a phone carries the watch link only, like a desktop. Release: `maintain_devices(idle, after_turn, has_browser)` (every 20s once a device tool has run) gives back a phone, or a desktop box with no browser attached, after `idle_secs` unused or `release_after_turn_secs` after the session's last turn (`BrowserProvider::turn_started` / `turn_finished` forward to `device_turn_started` / `device_turn_finished` in both build modes), never during a takeover, and renews leases ending within 90s; the browser backend's own upkeep leaves a box alone while `desktop_in_use`. `release_all` gives desktops and phones back together inside the one 5s bound. `cargo test -p ocean-runtime --lib device` covers both files.
- Tool-using turns must reserve a final synthesis path: do not let repeated tool
  calls consume the entire turn budget without a user-visible assistant reply.
  Deferred diagnostic notes remain in the transcript after the tool results.
  Use the preceding round boundary for synthesis and turn-limit reporting.
  The final synthesis round lists its tools like any other, but the permission
  phase refuses every call in it, and one more round follows for the summary.
  Codex, OpenAI Responses and Kimi K3 also get `tool_choice: none` there. Add a
  route only when its provider documents that this keeps the cache: on Claude a
  changed value drops the cached messages, GLM knows only `auto`, and Gemini
  reads it as a request without tools. On a Chat Completions route whose model
  may write more than `MAX_SUMMARY_TOKENS` (32,768), that is the round's output
  limit, unless the caller set a smaller one. A smaller number in the model
  catalog is the room kept free for a reply, so it is never sent as a limit.
  Behind a hub, the API that the hub calls decides both.
  A clean failure in the final synthesis round may retry within the limits of
  `round_retry.rs`; it must never replay tools, retry cancellation or a final
  refusal, or broaden ordinary-round retry policy.
- Assistant text present in a provider's terminal message must be emitted as
  `TextDelta` when the provider did not stream text chunks, so SSE clients always
  render the final reply.
- Emit `TurnCheckpoint` only at provider-valid round boundaries. Its delta must
  preserve transcript order and, for tool rounds, include the assistant tool-call
  message followed by every corresponding ordered `ToolResult`; never checkpoint
  an incomplete batch.
- `RequestMeasured` says what an answered request was made of and what the
  provider counted (`src/request_measure.rs`). It is internal like
  `TurnCheckpoint` and comes before the one that holds the answer, so the
  session layer saves both together. A native CLI builds its own request, so
  its rounds are not measured. Verify
  `cargo test --locked -p ocean-runtime --lib measure`.
- The `checkpoint` and `rewind` context tools require singleton batches and the
  ordinary permission policy. A checkpoint ID belongs to one run and expires
  on rewind or run end. A completed rewind accompanies its ordered tool round
  in `TurnCheckpoint`. Provider projection retains intervening user messages
  and the report. Session rows, pending steering, permission decisions, and
  completed filesystem and tool effects retain their existing authority.
- A compaction summary (`ContextHistory::compact`) is all the model has of the
  rows it stands for. When the request trim would drop it, it comes back like the
  turn's instruction, as long as it fits a quarter of the window.
- `ContextHistory::hide_oldest` (`context_checkpoint/budget.rs`) limits what a long
  session sends. A turn that starts, or goes on with another model, over
  `context_budget` hides the oldest rows in
  one recorded step, down to a third of the budget, and the message in their place
  repeats the latest request among them and any summary, also the one that an
  earlier version put in the place of rows it deleted. Inside a turn it repeats every
  hidden request of that turn, from the message that opened it (which holds the
  workspace line) on, and keeps the newest round. The size is the provider's
  own count from the newest row that was added after the last step; without one it
  is estimated. A turn whose request the trim would cut takes a step too, because
  the trim goes by the estimate alone. A step that would free less than a third of the budget is not taken,
  so steps stay rare. A checkpoint lasts one run, so none is open then. The request
  trim stays as the last limit inside a long turn.
- Mid-turn steering (`AgentConfig::steering`, `SteeringInbox`): at the top of
  every round after the first, the loop moves waiting messages into the
  transcript as user messages after the previous round's tool results, emits
  `SteeringDelivered` for each, and checkpoints them at once. Never before the
  first round: the model has not seen the request yet. Every place the loop would end (model stopped without tools, or a
  terminating tool) calls `close_if_idle`; waiting messages win and the loop
  runs another round, otherwise the inbox closes in the same lock, so an
  accepted message is delivered or handed back by `close`, never lost. Error
  and cancel returns leave the inbox open for the owner (the daemon) to close;
  the turn limit closes it with the undelivered ones logged.
  (PR #129 reconciliation: the desktop candidate's #148 variant — bounded
  per-turn identity receipts, `acknowledge_saved`/`save_and_acknowledge`
  custody, `SteerRefusal::Conflict`/`WrongTurn` — was an independent solution
  of #148 and is superseded by main's #156 daemon-side steer-outcome ledger;
  do not reintroduce or blend the two designs.)
- Runtime events must remain compatible with `ocean-core` event contracts and daemon SSE streaming.
- `within_picture_side` (`pictures.rs`) scales a PNG or JPEG over 3,000 pixels a side down in its own format. The agent runs it once on each attached picture before it saves the message, so the picture stays visible to Claude in a chat with more than 20 (`ocean-protocol/src/pictures.rs`). A full-page `browser_screenshot` is at most 2,560 pixels tall for the same reason; desktop and phone boxes have small screens and keep their exact size, since taps are read off it.
- `ToolExecutionEnd` intentionally sends full live content/details while only the transcript copy is capped (32 KiB text / 256 KiB image); a cut text can be read on in the artifact store (`AgentConfig::artifacts`). The per-turn event sink remains unbounded; changes to this ownership seam require the finite queue/RSS characterization test and daemon replay review.
- Keep provider concerns outside runtime unless mediated through the protocol/provider layers.
- A tool-call batch runs through the concurrency scheduler (`agent_loop.rs`): consecutive `Concurrency::Shared` (read-only) tools run in one concurrent segment; a `Concurrency::Exclusive` tool (the default) is a full barrier. A new tool defaults to `Exclusive` — only override `concurrency()` to `Shared` when the tool is genuinely side-effect-free. The loop asks `concurrency_for(args)`, so that a tool can decide per call; a wrapper must forward it. A `Shared` call is not recorded for undo. Bash answers `Shared` when every command in the call is a reader. `tools/bash/readers.rs` is the only list of those, and `tools/bash/script.rs` splits the shell source. A writer that is taken for a reader damages work beside it, so whatever is not fully understood runs alone; add a line to both tables of tests with each new reader (`--lib tools::bash::readers`, `--test parallel_tools`). Live `ToolExecutionEnd` + side-effect events must emit in completion order as each segment member finishes; persisted `ToolResult`s must remain in original batch order for provider pairing.
- Blocking await boundaries in the agent loop (provider stream read, tool execution, retry backoff) must race the cancel token pre-yield via a biased `tokio::select!` on `cancelled(config)`. At a tool cancellation boundary, checkpoint the entire assistant tool-call batch with ordered real or conservative results, including not-yet-started barrier calls; completed side effects must never disappear into replayable history. However a cancel surfaces, the run ends as `AgentError::Cancelled`: `AgentError::from` tells the provider's own `Error::Cancelled` apart from a failure, so never wrap a provider error in `AgentError::Provider` directly, and a permission denied because of the cancel is one too. The daemon resumes or reports a turn by this.
- Every provider round in a bound agent session must copy `AgentConfig::session_id` into `StreamOptions::session_id`; providers use that stable identity for cross-round prompt caching and request correlation.
- Standard model routes can use bounded `search_tools` when Agent enables
  discovery, the permitted catalog has 9–4,096 definitions, no real tool is named
  `search_tools` or `call_tool`, and the turn has a budget of at least three
  rounds. `tool_discovery` decides for the turn (`Discovery`).
  The request lists `search_tools`, `call_tool` and the permitted `read`, `bash`,
  `edit`, `write`, `glob`, `grep`, `jobs`, `wait_for`, `session_send` and `session_ask` (`essential_tool`), and nothing is ever added: the list and the
  system prompt come before the conversation in what a provider caches.
  - A search ranks deferred tools by name, description, and top-level argument
    keys, from the run's schema snapshot, and returns up to eight matches with
    their whole definitions (`called_tools.rs`). It stays under 24 KiB: a match that
    does not fit gets `loaded:false` and `excluded_reason:"result_budget"`. Only the
    best match may be longer (up to 128 KiB), or no search could give it.
  - Nothing is remembered beside the conversation. Each round reads from the
    messages it sends which definitions the model can see. A tool counts while the
    newest definition there equals the current one, in this turn or a later one, and
    a visible one comes back as `already_loaded` without its definition. Never keep
    a second record of loaded tools.
  - Phase 1 turns a `call_tool` call into its target, after the last-round refusal
    and the check for unreadable arguments. The visible definitions, the required
    arguments, approval, events, live output, hooks and the undo record all see the
    target. Only the saved call and its `ToolResult.tool_name` keep `call_tool`:
    Gemini pairs them by name. A direct call by the name of a visible tool runs too.
    Read saved messages through `ocean_protocol::call_tool::with_targets`.
  - A context window under `MIN_CALL_TOOL_WINDOW` (64K tokens) lists what a search
    found in the next round instead (`Discovery::Listed`): a few tool results there
    push the definitions out of the request, or have them cut. The two OpenAI routes
    do the same at any size until a live call has shown that arguments arrive whole
    there and `CALL_TOOL_ON_OPENAI` is turned on. There is no `call_tool` then, and
    a call to it is answered with what to do instead. Activation appends
    definitions in selection order and persists through clean round retries, and
    each search shares the schema budgets below. When the list is full, a new match
    replaces the loaded tools that were called or found longest ago (of one search,
    the weakest match first), never another match of the same search; the result
    names them in `unloaded`. A match that scores under half of the best one only
    takes a free place. Kimi K3 never drops one: its list is rebuilt from the
    transcript, where loaded tools stay declared.
  - A search requires one more tool-use round before final synthesis; a later one
    gets an error that says so. The search hint in the system prompt is there for
    the whole turn, or not at all in a turn of one or two rounds.
  - When `query` is missing or blank, search the newest user message instead,
    with the tools it names first; the result says so in `note` and never copies
    the message. Only already permitted tools can match.
- Turns on a model of the `kimi` K3 series use bounded dynamic tool discovery:
  expose only the synthetic permission-free `search_tools` globally and return at
  most eight deterministic matches per search. Durable search results persist
  names only;
  every run starts by reconstructing up to sixteen loaded definitions / 512 KiB
  from session transcript truth and then pins activations for that run. Retain
  each search epoch as a separate declaration after its result and before later
  calls. Pair search results with their own assistant batch. If compaction
  removed the search result, recover a tool from a surviving
  call paired with a successful result and declare it before its first
  surviving call (or at transcript end when none survives). `search_tools`
  is reserved on this route and collisions fail closed.
  A real call must have been offered in that exact provider round before ordinary
  permission, cancellation, and execution handling may dispatch it; same-batch
  search results never grant execution authority. Final synthesis keeps
  `search_tools` and all historical declarations, sets `tool_choice` to `none`,
  and refuses every call.
  Budget-rejected matches are never silently dropped from a `search_tools`
  result: each carries `loaded:false` plus a machine-readable `excluded_reason`
  (`tool_limit` at sixteen loaded tools, `schema_too_large` past the 128-KiB
  per-schema cap, `byte_budget` past the 512-KiB declaration total), and the
  result reports a top-level `excluded_count`. Durable `loaded:false` entries
  are display truth only — reconstruction never loads them and they emit no
  declaration on resume.
- The reproducible history-cost kernel is `examples/history_cost_bench.rs`: run it in release mode from a clean revision with the fixed 10/100/1,000-message × 1/5/20-round matrix. Treat it as trim/serialization/clone scaling evidence, not end-to-end turn latency.
- Hashline-enabled sessions expose both `edit` and `hashline_edit`; every profile retains `write`. Artifact spill is enabled by the daemon for TUI/ACP/CLI/web and disabled for voice; direct callers default off. Code intelligence (the `lsp` tool) is enabled for TUI/ACP/CLI/web and disabled for voice, whose spoken replies cannot carry definitions/references/diagnostics; direct callers default ON so legacy behavior is unchanged. These are the only effective profile gates currently copied into `SessionContext`. Controlled GPT-5.6 Terra benchmarks showed that hiding `edit` changed model exploration behavior and doubled wall time even when the model still selected `hashline_edit`.
- Snapshot, artifact and no-op-guard stores share a session LRU in
  `capability.rs`, targeting 128 sessions and 256 MiB of retained payload.
  Every acquisition (including a hit) rechecks shared-store growth and evicts
  least-recently-used idle bundles. Any outstanding store handle pins all three
  stores, preserving identity across concurrent turns and registry spill wiring;
  bounds are soft during active use and reclaimed on the next acquisition after
  release. Evicted sessions start with fresh snapshots and no-op guards; artifact-enabled production sessions recover finalized artifacts from their owned config root.
  Snapshots additionally enforce a 64 MiB retained-text ceiling per store.
- `TodoTool` state is session-scoped in memory for bound sessions so the
  Files-sidebar todo pin and executable tool remain consistent across turns.
  Separate sessions are isolated; unbound/ad-hoc runs receive fresh state; a
  daemon restart remains the durability boundary. The session cache has a soft
  bound of 1,024 recently-used entries: eviction only reclaims **empty** idle
  tools — non-empty sessions are never silently dropped, preventing the TUI
  tray from displaying a projection with no corresponding daemon tool. Todo
  items keep authoritative `text` plus an optional agent-supplied `title` of at
  most 36 terminal cells; list output retains the text, while compact clients
  may render the title.


## Work Guidance

- Prefer small, auditable tool-execution changes.
- Include tests for permission-sensitive behavior.
- Coordinate event shape changes with `ocean-daemon`, `ocean-core`, and `ocean-tui`.
- When command-output minimization is enabled, `BashTool` also accepts `argv`: any program, by its name or by a path from the turn's folder. Output that no filter of `ocean-minimizer` knows goes through its `general` rules, except for what a call only reads (`tools::bash::only_reads`), because there similar rows are the content. `capability::show_again` does the same to the saved result of an earlier turn, for the replay in `ocean-agent`; what `bash` has cut already is known by its text (`tools::bash::is_cut`). Simple single-command `command` strings (strictly tokenized by `tools::bash::tokenize_simple_command`, failing closed on any shell metacharacter, control character, unclosed quote, empty command, or leading `VAR=val` env assignment) also feed `ocean-minimizer` classification for provider-only projection without altering `bash -lc` execution, live events, checkpoints, or saved transcript history. Resolve direct `argv` names through login-shell `PATH` starting at the turn cwd (`tools/bash/login_path.rs`); fail closed on lookup errors. The delete guard's folder always comes first. The `PATH` is kept for ten minutes per home, folder and state of the profile files; a program that is not there makes a login shell say it again. Startup output is not lookup evidence: the login shell must give the same NUL-framed answer twice, through two independent dispatches. Use that verified `PATH` for the direct child so executable shebang helpers resolve under the same environment. Relative PATH entries resolve against the shell's post-startup cwd for executable selection and are made absolute for direct-child shebang lookup, since the child runs from the turn cwd; an empty PATH resolves to that profile cwd. If relative PATH semantics cannot be encoded faithfully (such as a colon in the profile cwd), resolution fails closed. The lookup uses up part of the caller's `timeout_ms`, whose full `u64` range must not panic. The login shell runs in a Unix session of its own, as commands do, and must be killed with its ordinary descendants on timeout or future cancellation.

## Verification

- Run `cargo test -p ocean-runtime context_checkpoint::` for repeated compaction, tool-result boundaries, checkpoints and rewinds.

- `tests/search_parity.rs` runs `grep` with both engines on the same folders and
  lists every accepted difference. Random folders and patterns look for others;
  `PROPTEST_CASES=60000` makes them look longer. A change to either engine that
  alters a recorded result updates its case. Run
  `cargo test --locked -p ocean-runtime --test search_parity`, with a temporary
  folder that is outside every git repository. The ignored
  `real_folder` test replays a private list of searches and gives a cause for
  every line that only one engine finds; keep that list out of the repository.
  To measure speed, use a release build and repeat a search in the list: the
  first run fills the file cache.

- Run `cargo test -p ocean-runtime error::tests` for HTTP status propagation and the max-turn and timeout messages.

- Run `cargo test -p ocean-runtime resource_uri` for scheme parsing, kind lookup,
  token validation errors, per-kind path limits, and exact byte recovery for
  valid UTF-8, invalid UTF-8, and empty resources. A turn brings further
  resolvers in `SessionContext::resources`; `read` runs them on the blocking pool.

- Issue #518: disk reads stream the opened file to EOF with bounded preview and
  capture memory, so 1-based line windows can advance beyond the old byte
  prefix. Bounded windows report their actual half-open line range and clipped
  lines report their exact shown character/byte prefix. Only an EOF-complete,
  quota-fitting, unchanged exact capture may publish a full-output artifact;
  binary and newline bytes remain recoverable through artifact byte paging.
  Validate with `cargo test --locked -p ocean-runtime --lib tools::read::tests`
  and `cargo test --locked -p ocean-runtime --test hashline_wiring`.

- Issue #624: `tests/artifact_spill_wiring.rs` characterizes registered UTF-8
  text spills (NUL, Euro sign, CRLF and trailing newline), not arbitrary-byte
  insertion. Before and after registry recreation, it checks exact continuation
  reconstruction, reversible ranges split inside the Euro sign, clamped oversized
  requests, the encoded 32-KiB response bound and no re-spill. Run
  `cargo test --locked -p ocean-runtime --test artifact_spill_wiring` and
  `cargo test --locked -p ocean-runtime --lib tools::read::tests`.

- Issue #517 / PR #560: recovery preserves durable creation counters and resumes
  the store sequence from their maximum, keeping oldest-first eviction stable
  across repeated restarts after retention pressure. Regression:
  `artifacts::tests::recovery_preserves_creation_order_after_eviction_and_repeated_restarts`.
  Recovery restores decoded text and byte accounting;
  expired bodies are reduced to at most 64 empty expiration markers per session
  (older markers become missing), without blocking retained entries. Encoded
  artifact pages, including legacy oversized line windows, fit below the 32-KiB
  transcript boundary with an exact byte continuation. Small line windows keep
  their existing normalization. Validate with
  `cargo test --locked -p ocean-runtime --test artifact_spill_wiring`,
  `cargo test --locked -p ocean-runtime --lib artifacts::tests`, and
  `cargo test --locked -p ocean-runtime --lib tools::read::tests`.

- `cargo test --locked -p ocean-runtime --test agent_loop_e2e` and
  `cargo test --locked -p ocean-runtime --lib agent_loop::tests` cover discovery,
  offered-set enforcement, retry, request context cost, schema upgrades and Kimi
  declarations. `cargo test --locked -p ocean-runtime --test call_tool` covers the
  constant tool list and calls through `call_tool`.
- `cargo test -p ocean-runtime --test round_retry --locked` covers long active
  streams, idle stalls, mid-body socket drops, errors sent inside a stream, and
  waits for a limit or an outage to pass, with checkpointed tool results carried
  across a retry.

- `cargo test -p ocean-runtime runtime_event_queue_retains_full_tool_payload_until_drained`
- `cargo test -p ocean-runtime bash_halt_ -- --test-threads=1`
- `cargo test -p ocean-runtime --features legacy-chromium --test browser_isolation` — two headless sessions do not see each other's tabs, the default config is headless, and `close_session` removes the temp profile and its Chrome.
- `cargo test -p ocean-runtime --features legacy-chromium lazy_browser_ -- --test-threads=1`
- `cargo test -p ocean-runtime --features legacy-chromium --lib tools::browser` and `cargo test -p ocean-runtime --lib tools::browser` (per-session pool and both-mode tool contract)
- `cargo test -p ocean-browser --features legacy-chromium` — how a browser starts and ends, with a fake Chrome (`ocean-browser/tests/lifecycle.rs`); add `--test whole_page -- --ignored` for frames, shadow roots and long pages in a real Chrome, and `--test files_and_responses -- --ignored` for downloads and network capture
- `xvfb-run -a cargo test -p ocean-runtime --features legacy-chromium --lib contract_cases -- --ignored` — one table of tool calls that the shared, the private and the leased browser answer alike, with real, visible Chromes; a tool that acts on a page takes an optional `tab` and gets a row there
- `cargo test -p ocean-runtime`
- `cargo run --release -p ocean-runtime --example history_cost_bench -- --warmup 5 --samples 30 --output <path>`
- `cargo check --workspace`

- Durable artifact acquisition opportunistically sweeps other sessions' expired
  finalized files (including sessions never reopened), at most hourly per provider.
  The metadata-only sweep removes empty directories non-recursively, skips links
  and unknown files, and isolates per-session I/O failures. Collected URIs report
  missing; the opening session's recovery retains its bounded expiration markers.
  Regression: `cargo test --locked -p ocean-runtime --lib artifact_acquisition_collects_abandoned_sessions_and_throttles_sweeps`
  and `cargo test --locked -p ocean-runtime --lib artifacts::tests`.

## Child devlog Index

No child boundaries defined within `ocean-runtime/` at this time.

## PR completion note

- Artifact capture unit coverage (#1933) directly verifies total-byte and zero-entry budget refusals leave the store empty, and that fitting non-UTF-8 captures retain exact bytes and publish unpinned for later eviction. Validate with `cargo test --locked -p ocean-runtime --lib artifacts::tests`.

- Issue #1911: `ReadTool::for_cwd_with_snapshots` directly records a file snapshot and emits its hashline tag, while `with_resources` directly clears a prior artifact binding and retains the explicit registry. Validation: `cargo test --locked -p ocean-runtime --lib tools::read::tests`.
- Web-fetch helper unit tests (#1473) pin accepted and malformed arXiv IDs and single-pass HTML entity decoding. Verify with `cargo test -p ocean-runtime web_fetch`.
- Tool-limit fallback previews back up to a UTF-8 character boundary before truncation; regression: `tool_limit_fallback_preview_truncates_on_a_char_boundary`.
- EditTool guards are pinned by tempfile tests in `tests/tools_smoke.rs`: an absent match and an ambiguous repeated match reject with their exact diagnostic, identical old/new (with and without `replace_all=true`) answers that there is nothing to change, and all of them leave file bytes unchanged; `replace_all=true` replaces every occurrence and reports the correct count.
- Web-fetch cap regression (`oversized_body_is_capped_not_buffered_whole`) checks the exact 16-KiB prefix and excludes an over-cap sentinel with an excerpt budget above the cap. A synchronized incomplete response must finish within a two-second outer deadline, before the five-second fetch timeout; fixture futures are canceled together on failure. Validation: `cargo test -p ocean-runtime tools::web_fetch::tests` (3 passed); continuing reads after the cap was temporarily injected and correctly rejected. Agent: ocean-codex (Ocean openai-codex/gpt-6.1-sol), issue #233. Canonical ledger append deferred under the factory's working-copy-only restriction; this note retains the receipt for worktree `factory/233-make-the-web-fetch-cap-test-prov-03339c`.
- Hashline patches preflight every section before writing files or refreshing shared snapshots. A private preflight snapshot fork advances with staged content and retains original-read and intermediate tags for the entire patch, even beyond session version/path/byte eviction limits. Its transient memory scales with staged patch content; only the shared session store enforces normal retention limits after committed writes. Tag recognition and recovery both consult that private history: an unrecoverable staged tag reports drift without publishing it to shared snapshots. Late stale-tag, range, read and no-op-guard failures discard that history and leave all file bytes and shared snapshots unchanged. All files of the patch are then saved together, or none (`tools/save.rs`). Regression command: `cargo test -p ocean-runtime --test hashline_wiring`.

- Issue #269: grep/glob stop cooperatively when the async owner is dropped or times out; walks have an independent 30-second budget. Glob uses checked directory traversal because `glob::Paths::next()` can hide an entire non-matching walk. Regression coverage includes drop, async deadline, exhausted budget, and compatibility with recursive, hidden, directory-only, literal and symlink glob matches. Agent: ocean-codex (Ocean openai-codex/gpt-6.1-sol). Validation: `cargo test -p ocean-runtime -- --skip tools::offshore::git::tests::resolve_dest_pins_the_cwd_contract` — 247 passed; the full crate command still hits the previously recorded unrelated offshore path assertion. Canonical ledger receipt retained in root task scratch under the factory working-copy-only restriction.

- Issue #266: unified snapshot/artifact/no-op state under count- and byte-aware idle-session LRU eviction; added a 64 MiB snapshot text ceiling and retained-payload accounting. Regressions cover count/byte pressure on hits, recency, all-store release and fresh recreation, every handle type pinning siblings, nonblocking acquisition during active locks, snapshot version/path eviction, dedup/provenance, UTF-8 and oversize handling. Agent: ocean-codex (Ocean openai-codex/gpt-6.1-sol). Validation: `cargo test -p ocean-hashline -p ocean-runtime -- --skip tools::offshore::git::tests::resolve_dest_pins_the_cwd_contract` — 313 passed, one existing unrelated offshore path assertion excluded. The unfiltered command reproduces that known assertion failure. Canonical ledger receipt retained in root task scratch under the factory working-copy-only restriction.

- PR #355 review fix: preflight no longer evicts recovery inputs after four staged versions. Seven-section original/intermediate-tag regression and isolated fork/bounded-session coverage pass. Agent: ocean-codex (Ocean openai-codex/gpt-6.1-sol). Validation: `cargo test -p ocean-runtime --test hashline_wiring --locked` and `cargo test -p ocean-hashline --locked`. Canonical ledger receipt deferred to root task scratch under factory working-copy-only restrictions.

- Issue #345 / PR #346 (correction to the #269 and #266 notes above): the offshore path assertion those notes excluded is repaired. `resolve_dest_pins_the_cwd_contract` in `src/tools/offshore/git.rs` expected `/work/repo` although joining `.` returns the equivalent spelling `/work/repo/.`; only the expected spelling changed. Production path resolution, session binding, permission and execution behavior are unchanged, so the `--skip tools::offshore::git::tests::resolve_dest_pins_the_cwd_contract` filter is no longer needed and the earlier "still hits" / "reproduces" statements describe those historical runs, not the current tree. Agent: ocean-glm (Ocean glm/glm-5.4) on the PR #346 review repair (2026-12-03). Validation: `cargo test --locked -p ocean-runtime --lib tools::offshore::` — 29 passed; unfiltered `cargo test --locked -p ocean-runtime` — 166 lib tests plus every integration binary passed with no failures.

- Issue #1809: `src/types.rs` unit tests now pin the `ToolExecutionResult::plain` contract directly — `has_provider_projection()` false, `provider_content()` and `recovery_artifact_id()` `None`, `result()` borrowing the exact raw `AgentToolResult` and `into_result()` returning it unchanged — and `tool_def(&dyn AgentTool)` copying the tool's name, description and JSON-Schema parameters verbatim through a minimal `EchoTool` fixture. No projection is constructed (it would need an artifact lease); no production code changed. Agent: glm-rt (claude sonnet). Validation: rustfmt clean on ocean-runtime; `cargo test --locked -p ocean-runtime --lib types::tests` — 10 passed, 0 failed; package-scoped `cargo clippy --locked -p ocean-runtime --tests` reports no diagnostics in `types.rs` (remaining warnings are pre-existing in other files).
