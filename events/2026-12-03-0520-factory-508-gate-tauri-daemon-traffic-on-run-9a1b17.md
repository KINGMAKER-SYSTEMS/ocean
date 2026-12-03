time: [05:20] [03-12-26] America/New_York (10:20 UTC)
agent: [codex]
worktree: [factory/508-gate-tauri-daemon-traffic-on-run-9a1b17]
type: [fix]
area: [surface] [native]

Issue #508 gates both Tauri views on endpoint resolution before mount. Native
bootstrap uses same-origin proxy config when available or reads the shell's
launch endpoint through a main-window IPC command. The Rooms fixture now supplies
its isolated URL at shell launch, after building the WASM bundle.

Validation

- `cargo fmt -p ocean-surface-ui -- --check`, `cargo fmt -p ocean-tauri -- --check`
  from the standalone shell, `git diff --check`, and
  `./scripts/test-tauri-rooms.sh --validate` passed.
- Eight endpoint regression tests passed in a disposable offline Cargo harness
  with the endpoint logic and tests from both crates. Workspace test, check,
  Clippy, and Trunk commands could not resolve uncached crates on this worker.
  `cargo fmt --all -- --check` reported existing Ocean OS formatting differences.
- Live network acceptance remains unverified. The sandbox denied both the
  loopback bind needed for the fixture and the BPF open needed for packet capture.
