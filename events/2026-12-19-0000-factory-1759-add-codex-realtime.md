worktree: factory/1759-add-codex-app-server-realtime-cl-81023c
Date: 2026-12-19
Time: 00:00 UTC
Agent: ocean-luna
Type: implementation
Area: ocean-daemon experimental Codex realtime client
Validation: `cargo test -p ocean-daemon voice_realtime_codex`

Added a stdio JSON-RPC app-server client with a Codex version gate, executable override, typed notification payloads, error classification and focused mock-process tests.
