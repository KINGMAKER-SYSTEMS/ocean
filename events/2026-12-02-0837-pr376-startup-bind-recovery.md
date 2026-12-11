time: [03:37 EST] [12-02-26] (2026-12-02 08:37 UTC)
agent: [Codex] [GPT-6] [PR376 recovery builder]
worktree: [codex/pr376-recovery]
type: [refactor] [handoff]: Complete startup bind-address backlog repair
area: [backend] [testing]

Read back issue259, PR376 head044571d9347ab1be91dcdade8f7f2bda2c161b97 and
source HOLD6147181036 before creating this isolated recovery branch. Root
coordinated custody following external release7338003098 and claim7339594292;
the external checkout remains untouched. No main merge for freshness occurred.

The original PR resolves OCEAN_BIND once in startup: unset, empty and whitespace
values default to127.0.0.1:4780, surrounding whitespace is trimmed, malformed
nonempty values refuse boot, and main consumes the parsed SocketAddr before
runtime/database/service construction. That production handoff is preserved.
Source inspection confirmed validation precedes AgentRuntime::from_env and the
listener uses startup_config.bind without another raw environment read/parse.

The original exact-head startup test compilation failed with eight E0277 errors
because StartupConfig lacked Debug while existing unwrap_err assertions require
it. Added Debug to that address-only structure. All sixteen environment-mutating
startup tests now use the daemon's shared process_env_guard rather than a private
mutex, and each declares TestEnvRestore after the guard so original values return
before the shared lock is released. Eleven old tests previously lacked restore
guards. Existing bind fixtures now also assert the unset default, tab/newline/
Unicode whitespace and padded IPv6; malformed, explicit IPv4, aggregated-error,
allowed-host and unrelated startup validation coverage remains.

Validation on Mac mini with jobs1 and released PR342 target cache:
- Baseline cargo test --locked -p ocean-daemon --bin ocean-daemon
  startup::tests:: -- --test-threads=1: compilation failed with eight missing-
  Debug errors, confirming the review finding.
- Same command after repair:18 passed,0 failed,1067 unrelated tests filtered.
- rustfmt --edition 2021 --check on startup.rs: passed.
- git diff --check: passed.
Logs:/tmp/ocean376-recovery/baseline.log and final.log.
Auth files, config and XDG were absolute disposable paths; HOME was preserved.
Existing ocean-agent dead-code and ocean-oauth private-interface warnings remain
outside this repair. No broad daemon suite, live daemon boot, service mutation,
deployment or live acceptance is claimed.

Devlog pass added the stable once-resolved bind contract and narrow test command
to the owning daemon guide. Parent ownership and child indexes are unchanged.
Existing events and legacy events.md remain untouched; this new immutable entry
follows explicit user instructions over stale root ledger clauses.

Root receives exclusive release custody after this local commit. Fresh exact-head
independent review, detached verification, required builds and existing approval
holds remain. This builder performed no push, PR mutation, canonical merge or
deployment.
