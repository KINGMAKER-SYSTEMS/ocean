# Pending canonical ledger receipt

Canonical append deferred: this factory run permits changes only inside this
working copy and prohibits a worktree-local `events.md`.

- date: 2026-12-01
- time: 20:22
- agent: ocean-codex
- type: fix
- area: ocean-surface/vscode-extension terminal capture (#286)
- worktree: factory/286-vs-code-extension-terminal-captu-2a295e
- change: Replace per-chunk full-buffer trimming with an incrementally byte-counted
  linked UTF-8 queue; assemble only on snapshot. Add boundary and chatty-stream
  regressions and update the owning devlog.
- validation: From apps/ocean-surface/vscode-extension, `npm test` (20 passed),
  `npm run lint` (passed), `npm run package` (passed).
