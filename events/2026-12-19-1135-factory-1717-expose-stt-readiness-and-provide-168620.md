# `/health` exposes STT readiness (#1717)

worktree: factory/1717-expose-stt-readiness-and-provide-168620
date: 2026-12-19
time: 11:35 UTC
agent: ocean-glm (Ocean glm/glm-5.4)
type: feature
area: Ocean OS / ocean-daemon

The `async fn health` handler now resolves the startup STT readiness helper
(made `pub(crate)` in `startup.rs`) per request — the same credential
resolution `/v1/voice/stt` uses (env first, then the Ocean auth file) — and
adds an additive `stt` object to the `HealthEnvelope`:
`{"provider": "deepgram"|"xai"|"none", "ready": bool, "reason"?: string}`.
`reason` serializes only when `ready` is false and names the missing
credential for the TUI's "voice unavailable: <reason>" line. A new
`stt_wire_provider` maps the build-specific lane names the boot summary logs
(`deepgram-streaming`/`xai-batch`) to the coarse provider family the issue
pins. Existing `HealthResponse` fields are unchanged; the field is skipped
by clients that deserialize the flattened payload without it.

Validation: `cargo test --locked -p ocean-daemon --bin ocean-daemon health --
--test-threads=1` — new
`health_surfaces_stt_readiness_from_auth_file_key` (xAI key only in an auth
file → `provider: "xai"`, `ready: true`, body still parses as
`HealthResponse`) and `health_reports_stt_unavailable_with_reason_when_no_key`
(no key → `provider: "none"`, `ready: false`, non-empty `reason`) pass, and
the pre-existing `/health` route test `gc_failures_surfaced_in_health_and_metrics`
still passes. `cargo test --locked -p ocean-daemon --bin ocean-daemon stt --
--test-threads=1` passes all STT tests including the new
`stt_wire_provider_maps_lanes_to_provider_families`,
`stt_readiness_bounded_matches_stt_readiness_lanes`, and the existing
`startup` readiness tests. `cargo check --locked -p ocean-daemon --features
deepgram-stt` and `cargo fmt -p ocean-daemon -- --check` clean.

Review follow-ups (Codex, pre-push): `ready` now means dictation readiness —
the xAI credential `/v1/voice/stt` requires — resolved independently of the
streaming lane: a Deepgram-only deployment reports the configured
`deepgram` provider with `ready: false` and a reason naming the missing xAI
credential (`stt_readiness_deepgram_alone_is_not_dictation_ready` pins it),
so the TUI never gets a false-positive dictation preflight. Health no longer
leaks blocking reads either: `stt_readiness_bounded` holds a single-flight
permit that moves INTO the `spawn_blocking` task and is released only when
the auth-file read finishes, so a stalled credential filesystem degrades
one probe to not-ready with an explicit reason while later probes report
"already in progress" instead of piling timed-out reads onto Tokio's shared
blocking pool (`stt_readiness_bounded_single_flights_the_credential_read`
pins it). Both new `/health` tests restore `OCEAN_MODEL` alongside their
other captured vars (`permission_test_state` sets it).
