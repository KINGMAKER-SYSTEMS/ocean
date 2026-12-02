# Ocean editor extension

## Purpose

VS Code and Cursor ACP client, including editor-backed file operations and local terminals.

## Ownership

- `src/handlers/` owns ACP editor I/O; the Surface parent owns shared UI direction.
- `tests/handlers.test.cjs` executes production handlers with disposable editor/provider seams.
- `src/acpPath.ts` owns bridge discovery; `tests/acpPath.test.cjs` runs the production resolver with isolated filesystem, PATH, and editor seams.

## Local Contracts

- An open-document write succeeds only after `TextDocument.save()` returns true. Save refusal must not emit a persisted-edit receipt.
- Capture existing file contents before overwriting. Only a known `FileNotFound` permits a new-file receipt; other read failures stop before writing.
- Terminal `command` and `args` retain literal argument-vector semantics. Shell interpretation requires an explicitly selected shell command.
- Decode stdout and stderr independently across UTF-8 chunk boundaries, flush each at stream end, and retain the byte-bounded capture.

## Work Guidance

- Keep runtime/provider authority in the daemon and preserve the parent's minimal editor UI.

## Verification

- `npm test` — bridge discovery and production handler regressions with editor mocks and a disposable literal-argv child.
- `npm run lint` — TypeScript checking.
- `npm run package` — actual extension bundle.

## Child devlog Index

- None.

## Terminal capture queue (#286)

- `src/handlers/terminal.ts` retains decoded output in a linked UTF-8 chunk queue
  with incremental byte accounting. Eviction drops whole chunks or advances the
  leading chunk past a complete code point; only snapshots assemble the capture.
- `tests/handlers.test.cjs` checks interleaved streams, zero/small limits,
  oversized chunks, sticky truncation, and bounded byte measurement during
  chatty output at the default 1 MiB limit.
- Validation: `npm test` (20 passed), `npm run lint`, `npm run package`.

## Monorepo ACP discovery (#284)

- Auto-detection checks monorepo release/debug builds relative to the extension
  bundle, then PATH in directory order, then the Cargo home installation.
  Explicit existing settings win; retired standalone checkouts are not searched.
- Tests cover lookup precedence, missing settings, absent PATH, retired layouts,
  and Windows executable names/path delimiters.
- Validation: `npm test` (28 passed), `npm run lint`, `npm run package`.

## Missing ocean-acp spawn failures (#283)

- `OceanConnection.connect()` (src/connection.ts) handles the child process
  `error` event (ENOENT and other spawn failures): `this.process` is cleared,
  connection state is torn down, the in-flight connect rejects with the
  build/settings hint, and a `cargo build -p ocean-acp --release` message with
  a copy action is shown. The ACP initialize handshake races the spawn failure
  so ENOENT fails fast instead of hanging until the protocol timeout. Process
  exit and error cleanup share the `teardownConnection()` helper.
- `tests/connection.test.cjs` runs the transpiled production connection with
  vscode/child-process seams and covers ENOENT rejection with the cleared
  process handle, non-ENOENT raw rejection, a healthy connect, exit teardown,
  and the resolver not-found error failing connect before any spawn.
- Validation: `npm test` (33 passed), `npm run lint`, `npm run package`.
