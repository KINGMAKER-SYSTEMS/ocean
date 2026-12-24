const assert = require('node:assert/strict');
const { test } = require('node:test');
const { EventEmitter } = require('node:events');
const { readFileSync } = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const ts = require('typescript');

// Execute the production handlers with a minimal editor/provider seam.
function loadHandler(name, vscode, overrides = {}) {
  const filename = path.join(__dirname, '../src/handlers', `${name}.ts`);
  const output = ts.transpileModule(readFileSync(filename, 'utf8'), {
    compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022 },
    fileName: filename,
  }).outputText;
  const module = { exports: {} };
  const requireMock = (id) => {
    if (id === 'vscode') return vscode;
    if (id === '../logger') return { log() {}, logError() {} };
    return overrides[id] ?? require(id);
  };
  vm.runInThisContext(`(function(require, module, exports) {${output}\n})`, { filename })(requireMock, module, module.exports);
  return module.exports;
}

class FileSystemError extends Error {
  constructor(code) { super(code); this.code = code; }
}
function editor(options = {}) {
  const calls = { writes: [], edits: [], shown: [], terminalText: [], terminals: [], emitters: 0, disposedEmitters: 0, firesAfterDispose: [] };
  const doc = {
    uri: { fsPath: '/file.txt' }, getText: () => 'original',
    lineCount: 1, lineAt: () => ({ text: 'original' }),
    save: async () => options.saved ?? true,
  };
  const vscode = {
    FileSystemError,
    Uri: { file: (fsPath) => ({ fsPath }) },
    Range: class { constructor(...args) { this.args = args; } },
    WorkspaceEdit: class { replace(...args) { calls.edits.push(args); } },
    EventEmitter: class {
      constructor() { calls.emitters += 1; this.disposed = false; }
      event() {}
      fire(text) {
        if (this.disposed) calls.firesAfterDispose.push(text);
        calls.terminalText.push(text);
      }
      dispose() { this.disposed = true; calls.disposedEmitters += 1; }
    },
    workspace: {
      textDocuments: options.open ? [doc] : [],
      applyEdit: async () => true,
      openTextDocument: async () => doc,
      fs: {
        readFile: async () => { if (options.readError) throw options.readError; return Buffer.from('original'); },
        writeFile: async (...args) => calls.writes.push(args),
      },
    },
    window: {
      showTextDocument: async (...args) => calls.shown.push(args),
      createTerminal({ name }) {
        const record = { name, disposed: false, emitters: 0, dispose() { record.disposed = true; } };
        calls.terminals.push(record);
        return record;
      },
    },
  };
  return { vscode, calls };
}

test('open-document save refusal never emits a persisted edit', async () => {
  const { vscode, calls } = editor({ open: true, saved: false });
  const applied = [];
  const { FileSystemHandler } = loadHandler('filesystem', vscode);
  await assert.rejects(new FileSystemHandler((edit) => applied.push(edit)).writeTextFile({ path: '/file.txt', content: 'replacement' }), /could not save/);
  assert.equal(calls.edits.length, 1);
  assert.deepEqual(applied, []);
  assert.deepEqual(calls.shown, []);
});

test('successful open-document save retains the original text', async () => {
  const { vscode } = editor({ open: true });
  const applied = [];
  const { FileSystemHandler } = loadHandler('filesystem', vscode);
  await new FileSystemHandler((edit) => applied.push(edit)).writeTextFile({ path: '/file.txt', content: 'replacement' });
  assert.deepEqual(applied, [{ path: '/file.txt', oldText: 'original', newText: 'replacement', created: false, saved: true }]);
});

for (const code of ['NoPermissions', 'Unavailable', 'Unknown']) {
  test(`existing-file ${code} read failure prevents overwrite`, async () => {
    const readError = new FileSystemError(code);
    const { vscode, calls } = editor({ readError });
    const applied = [];
    const { FileSystemHandler } = loadHandler('filesystem', vscode);
    await assert.rejects(new FileSystemHandler((edit) => applied.push(edit)).writeTextFile({ path: '/file.txt', content: 'replacement' }), (error) => error === readError);
    assert.deepEqual(calls.writes, []);
    assert.deepEqual(applied, []);
  });
}

test('known missing file can still be created', async () => {
  const { vscode, calls } = editor({ readError: new FileSystemError('FileNotFound') });
  const applied = [];
  const { FileSystemHandler } = loadHandler('filesystem', vscode);
  await new FileSystemHandler((edit) => applied.push(edit)).writeTextFile({ path: '/file.txt', content: 'new' });
  assert.equal(calls.writes.length, 1);
  assert.deepEqual(applied, [{ path: '/file.txt', oldText: null, newText: 'new', created: true, saved: true }]);
});

test('existing closed file captures original bytes before overwrite', async () => {
  const { vscode, calls } = editor();
  const applied = [];
  const { FileSystemHandler } = loadHandler('filesystem', vscode);
  await new FileSystemHandler((edit) => applied.push(edit)).writeTextFile({ path: '/file.txt', content: 'replacement' });
  assert.equal(calls.writes.length, 1);
  assert.equal(applied[0].oldText, 'original');
  assert.equal(applied[0].created, false);
});

test('terminal passes spaces, shell metacharacters and empty argv literally', async () => {
  const { vscode } = editor();
  const { TerminalHandler } = loadHandler('terminal', vscode);
  const handler = new TerminalHandler();
  const args = ['two words', '; echo unintended', '$HOME', '"quotes"', ''];
  const { terminalId } = await handler.createTerminal({ command: process.execPath, args: ['-e', 'process.stdout.write(JSON.stringify(process.argv.slice(1)))', ...args] });
  try {
    const exit = await handler.waitForTerminalExit({ terminalId });
    assert.equal(exit.exitCode, 0);
    assert.deepEqual(JSON.parse((await handler.terminalOutput({ terminalId })).output), args);
  } finally { handler.dispose(); }
});

function mockTerminal(outputByteLimit) {
  const { vscode, calls } = editor();
  const child = new EventEmitter();
  child.stdout = new EventEmitter();
  child.stderr = new EventEmitter();
  child.kill = () => true;
  const { TerminalHandler } = loadHandler('terminal', vscode, { 'node:child_process': { spawn: () => child } });
  const handler = new TerminalHandler();
  return { child, handler, calls, ready: handler.createTerminal({ command: 'fixture', outputByteLimit }) };
}

test('stdout and stderr preserve independently split UTF-8 in capture and display', async () => {
  const { child, handler, calls, ready } = mockTerminal();
  const { terminalId } = await ready;
  const first = Buffer.from('é');
  const second = Buffer.from('漢');
  child.stdout.emit('data', first.subarray(0, 1));
  child.stderr.emit('data', second.subarray(0, 2));
  child.stdout.emit('data', first.subarray(1));
  child.stderr.emit('data', second.subarray(2));
  child.stdout.emit('end'); child.stderr.emit('end'); child.emit('close', 0, null);
  assert.equal((await handler.terminalOutput({ terminalId })).output, 'é漢');
  assert.equal(calls.terminalText.join(''), 'é漢');
});

test('stream end flushes incomplete UTF-8 and byte truncation keeps whole characters', async () => {
  const { child, handler, ready } = mockTerminal(5);
  const { terminalId } = await ready;
  child.stdout.emit('data', Buffer.from('abcé漢'));
  child.stdout.emit('end'); child.stderr.emit('end'); child.emit('close', 0, null);
  const output = await handler.terminalOutput({ terminalId });
  assert.equal(output.output, 'é漢');
  assert.equal(output.truncated, true);
  assert.equal(Buffer.byteLength(output.output), 5);
});

test('truncated final code point is flushed once at stream end', async () => {
  const { child, handler, ready } = mockTerminal();
  const { terminalId } = await ready;
  child.stdout.emit('data', Buffer.from([0xc3]));
  assert.equal((await handler.terminalOutput({ terminalId })).output, '');
  child.stdout.emit('end'); child.stderr.emit('end'); child.emit('close', 0, null);
  assert.equal((await handler.terminalOutput({ terminalId })).output, '\ufffd');
});

for (const limit of [0, 1, 2, 3, 4, 5, 9, 32]) {
  test(`streaming capture keeps the whole-code-point suffix at byte limit ${limit}`, async () => {
    const { child, handler, calls, ready } = mockTerminal(limit);
    const { terminalId } = await ready;
    let expected = '';
    let truncated = false;
    const chunks = ['abc', 'é漢', '😀', '', 'x', '漢😀é'.repeat(20), 'z', '12', 'é', 'final'];
    for (let i = 0; i < chunks.length; i++) {
      const text = chunks[i];
      expected += text;
      const points = Array.from(expected);
      while (Buffer.byteLength(points.join('')) > limit) {
        points.shift();
        truncated = true;
      }
      expected = points.join('');
      child[i % 2 ? 'stderr' : 'stdout'].emit('data', Buffer.from(text));
      const snapshot = handler.snapshot(terminalId);
      assert.equal(snapshot.output, expected);
      assert.equal(snapshot.truncated, truncated);
      assert.deepEqual(await handler.terminalOutput({ terminalId }), snapshot);
    }
    child.stdout.emit('end'); child.stderr.emit('end'); child.emit('close', 0, null);
    assert.equal(handler.snapshot(terminalId).output, expected);
    assert.equal(calls.terminalText.join(''), chunks.join(''));
    handler.dispose();
  });
}

test('chatty capture does not measure the retained buffer on each chunk', async () => {
  const limit = 1024 * 1024;
  const { child, handler, ready } = mockTerminal(limit);
  const { terminalId } = await ready;
  child.stdout.emit('data', Buffer.alloc(limit, 'a'));
  const byteLength = Buffer.byteLength;
  let measuredBytes = 0;
  Buffer.byteLength = function (value, ...args) {
    measuredBytes += value.length;
    return byteLength.call(this, value, ...args);
  };
  try {
    for (let i = 0; i < 4096; i++) child.stdout.emit('data', Buffer.from('x'));
  } finally {
    Buffer.byteLength = byteLength;
  }
  assert.ok(measuredBytes <= 4096 * 4, `scanned ${measuredBytes} bytes for 4096 incoming bytes`);
  assert.equal(handler.snapshot(terminalId).output, 'a'.repeat(limit - 4096) + 'x'.repeat(4096));
  assert.equal(handler.snapshot(terminalId).truncated, true);
  handler.dispose();
});

test('releaseTerminal disposes the editor terminal and emitter', async () => {
  const { child, handler, calls, ready } = mockTerminal();
  const { terminalId } = await ready;
  child.stdout.emit('data', Buffer.from('before release'));
  await handler.releaseTerminal({ terminalId });
  assert.equal(calls.terminals.length, 1);
  assert.equal(calls.terminals[0].name, 'Ocean: fixture');
  assert.equal(calls.terminals[0].disposed, true);
  assert.equal(calls.emitters, 1);
  assert.equal(calls.disposedEmitters, 1);
  // The child is killed and the map entry dropped.
  child.stdout.emit('data', Buffer.from('after release'));
  await assert.rejects(handler.terminalOutput({ terminalId }), /Terminal not found/);
  // Post-release bytes never fire the disposed emitter.
  assert.deepEqual(calls.firesAfterDispose, []);
});

test('dispose disposes every managed editor terminal and emitter', async () => {
  const { handler, calls } = mockTerminal();
  const second = await handler.createTerminal({ command: 'second' });
  assert.equal(calls.terminals.length, 2);
  assert.equal(calls.emitters, 2);
  handler.dispose();
  assert.equal(calls.terminals.filter((entry) => entry.disposed).length, 2);
  assert.equal(calls.disposedEmitters, 2);
  await assert.rejects(handler.terminalOutput({ terminalId: second.terminalId }), /Terminal not found/);
});

function permissions(mode, answer = () => undefined) {
  const calls = { shown: [], picks: [] };
  let provider;
  const vscode = {
    Uri: { from: (parts) => parts },
    workspace: {
      getConfiguration: () => ({ get: () => mode }),
      registerTextDocumentContentProvider: (_scheme, value) => {
        provider = value;
        return { dispose() { provider = undefined; } };
      },
    },
    window: {
      showTextDocument: async () => { calls.shown.push(provider.provideTextDocumentContent()); },
      showQuickPick: async (items) => { calls.picks.push(items.map((item) => item.optionId)); return answer(items); },
    },
  };
  const { PermissionHandler } = loadHandler('permissions', vscode);
  return { handler: new PermissionHandler(), calls };
}

const landPr = {
  toolCall: { toolCallId: 'question', title: 'land_pr: why\nnumber: 7' },
  options: [
    { optionId: 'allow', name: 'Allow', kind: 'allow_once' },
    { optionId: 'deny', name: 'Reject', kind: 'reject_once' },
  ],
};

test('allowAll leaves a call that needs a person to a person who sees all of it', async () => {
  const ordinary = permissions('allowAll');
  assert.deepEqual(await ordinary.handler.requestPermission(landPr), { outcome: { outcome: 'selected', optionId: 'allow' } });
  assert.deepEqual(ordinary.calls, { shown: [], picks: [] });

  const marked = { ...landPr, _meta: { ocean: { person_required: true } } };
  const ignored = permissions('allowAll');
  assert.deepEqual(await ignored.handler.requestPermission(marked), { outcome: { outcome: 'cancelled' } });
  assert.deepEqual(ignored.calls, { shown: ['land_pr: why\nnumber: 7'], picks: [['deny', 'allow']] });

  const allowed = permissions('ask', (items) => items.find((item) => item.optionId === 'allow'));
  assert.deepEqual(await allowed.handler.requestPermission(marked), { outcome: { outcome: 'selected', optionId: 'allow' } });
});
