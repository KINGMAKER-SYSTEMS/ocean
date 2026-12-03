time: [05:36 am EST] [12-02-26] (2026-12-02T10:36Z)
agent: [Codex] [implementation]
worktree: [codex/issue390-request-generation]
type: [bug report] [handoff]
area: [backend] [testing] [review]

Issue390 was created and read back with factory:skip after independent source review6149054170 found a regression in merged PR388 (56fc00549886704f33e726ba6f8784e844acba4d). The new legacy orphan guard could finalize a newer registration sharing the old caller-supplied request UUID. This isolated worktree starts at freshly fetched canonical main691c65496e2b1cd2515d5e022167e595139c4218; other checkouts and active owners were preserved.

Every RequestControl now has a private fresh registration UUID. Legacy prompt/request handlers capture it atomically at registration. Orphan cleanup, normal completion/terminal event emission, and async handle attachment compare it under the registry write lock before changing state. An old guard or result cannot terminalize a replacement or detach its handle. The legacy guard is disarmed after checked result recording even when that result belongs to a superseded registration. Existing cancellation precedence, exact-once finalizer hooks and Room/agent adapter signatures remain intact; this is not a general rewrite of inherited nonlegacy duplicate-ID behavior. No public payload or dependency changes.

Validation on the Mac mini, CARGO_BUILD_JOBS=1, serialized against other factory compilers:
- Before the fix, the actual A-register, B-replace, drop-A-guard fixture failed with B Errored instead of Running (0 passed, 1 failed). Log: /tmp/ocean390-recovery/baseline.log.
- Final locked ocean-daemon binary test filters: legacy_prompt_terminal 7 passed; terminal_guard 8 passed; finish_ 4 passed; finalizer_ 3 passed; request_control:: 2 passed; register_running_request 2 passed; request_handle 2 passed. Filters overlap and are not a sum of unique tests.
- New regressions preserve replacement state/session/message/live handle, suppress obsolete finalizer hooks, fence stale attachment, and retain current-registration normal/cancelled completion and exact-once emission. Existing panic/drop/pre-poll abort/disarm tests pass.
- File rustfmt check (skip_children=true) and git diff --check passed. Logs: /tmp/ocean390-recovery/final-*.log. An intermediate compile exposed shared Room wrapper callers; their existing wrapper was retained and all final checks above passed afterward.
- Absolute synthetic auth/config paths were used, HOME preserved, no provider or live daemon calls. Existing oauth visibility warnings remain.

Owning devlog updated in ocean-daemon/AGENTS.md. Parent ownership and child indexes are unchanged. Existing event files and legacy events.md were not edited.

Related read-only audit receipts: PR386 exact9fcfc0d source ACK6149053728 found no introduced SSE shutdown defect; reported default/legacy socket and targeted tests remain owner evidence. PR387 exact43118073 review6149053958 is a documentation-only recovery observation, not a runtime fix; it changed frozen legacy events.md. PR388 exact56fc0054 source HOLD6149054170 led to this verified repair. PR386/388 only supplied .factory history receipts, a separate procedural gap. Prior PR385 source ACK6147433931 found no introduced hook-timeout defect; its five reported passes were not independently rerun, and unbounded outputs/descendant cleanup remain outside that review's scope.

Local implementation handoff only: independent final-head review, required checks and explicit approval remain release gates. No push, PR creation, merge, deployment or live verification is claimed. Root receives exclusive release custody of the final event-bearing head.
