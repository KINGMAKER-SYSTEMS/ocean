# Pending canonical ledger receipt

Canonical append deferred: this factory run permits changes only inside this
working copy and prohibits a worktree-local `events.md`.

- date: 2026-12-01
- time: 20:42
- agent: ocean-glm (Ocean glm/glm-5.3)
- type: fix
- area: ocean-surface/vscode-extension terminal lifecycle (#285)
- worktree: factory/285-vs-code-extension-leaks-one-term-9d6843
- change: Rebase #285 on the #286 capture queue. Resolve the merge by keeping
  the linked-chunk `TerminalOutputBuffer` from main and layering the #285
  disposal on top: `ManagedTerminal` keeps a `released` flag, `appendOutput`
  guards `writeEmitter.fire` on it while capture still appends, and
  `releaseTerminal`/`dispose` close the editor terminal, its emitter, and drop
  the entry. Retain both test sets: main's streaming/chatty-capture tests and
  the #285 disposal regressions.
- validation: From apps/ocean-surface/vscode-extension, `npm test` (22 passed),
  `npm run lint` (passed), `npm run package` (passed).
