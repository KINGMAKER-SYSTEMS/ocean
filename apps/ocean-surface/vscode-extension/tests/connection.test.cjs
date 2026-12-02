const assert = require('node:assert/strict');
const { test } = require('node:test');
const { readFileSync } = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const ts = require('typescript');
const { EventEmitter } = require('node:events');

// Execute the production connection with minimal vscode/child-process seams.
function loadConnection({ resolveAcpPath, spawnError, initialize }) {
  const filename = path.join(__dirname, '../src/connection.ts');
  const output = ts.transpileModule(readFileSync(filename, 'utf8'), {
    compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022 },
    fileName: filename,
  }).outputText;
  const module = { exports: {} };
  const shown = [];
  const commands = [];
  const spawns = [];
  const vscode = {
    window: {
      showErrorMessage: async (message, ...items) => {
        shown.push(message);
        return items[0];
      },
    },
    env: { clipboard: { writeText: async () => {} } },
    commands: { executeCommand: async (command, ...args) => commands.push([command, ...args]) },
    workspace: {
      getConfiguration: () => ({
        get: (_key, fallback) => fallback,
      }),
    },
  };
  const child_process = {
    spawn: (binary, args, options) => {
      const child = new EventEmitter();
      spawns.push({ binary, args, options, child });
      child.stdout = new EventEmitter();
      child.stdin = new EventEmitter();
      child.stderr = new EventEmitter();
      child.kill = () => {};
      if (spawnError) {
        process.nextTick(() => child.emit('error', spawnError));
      }
      return child;
    },
  };
  const sdk = {
    PROTOCOL_VERSION: '0.21',
    ndJsonStream: () => ({ readable: {}, writable: {} }),
    ClientSideConnection: class {
      async initialize() {
        return initialize();
      }
    },
  };
  const requireMock = (id) => {
    if (id === 'vscode') return vscode;
    if (id === 'node:child_process') return child_process;
    if (id === 'node:stream') return { Readable: { toWeb: () => ({}) }, Writable: { toWeb: () => ({}) } };
    if (id === '@agentclientprotocol/sdk') return sdk;
    if (id === './acpPath') return { resolveOceanAcpPath: () => resolveAcpPath() };
    if (id === './logger') return { log() {}, logError() {}, logTraffic() {} };
    if (id === './editorContext') return { workspaceRoot: () => '/ocean' };
    if (id === '../package.json') return { version: '0.0.0-test' };
    if (id === './acpClient') return { OceanAcpClient: class {} };
    if (id === './handlers/filesystem') return { FileSystemHandler: class {} };
    if (id === './handlers/terminal') return { TerminalHandler: class { dispose() {} } };
    if (id === './handlers/permissions') return { PermissionHandler: class {} };
    return require(id);
  };
  vm.runInThisContext(`(function(require, module, exports) {${output}\n})`, { filename })(requireMock, module, module.exports);
  return { OceanConnection: module.exports.OceanConnection, shown, commands, spawns };
}

const resolved = () => '/resolved/ocean-acp';
const enoent = Object.assign(new Error('spawn ocean-acp ENOENT'), { code: 'ENOENT' });
const never = () => new Promise(() => {});

function makeConnection(OceanConnection) {
  return new OceanConnection(() => {}, () => {});
}

test('ENOENT spawn rejects connect, clears the process, and shows the build hint', async () => {
  const { OceanConnection, shown, spawns } = loadConnection({ resolveAcpPath: resolved, spawnError: enoent, initialize: never });
  const conn = makeConnection(OceanConnection);
  conn.ensureDaemonHealthy = async () => {};
  await assert.rejects(conn.connect(), /Failed to start ocean-acp.*platform\/ocean-os.*ENOENT/);
  assert.equal(spawns.length, 1);
  assert.equal(conn.process, null);
  assert.equal(conn.connected, false);
  assert.equal(shown.length, 1);
  assert.match(shown[0], /cargo build -p ocean-acp --release/);
  assert.match(shown[0], /ocean\.acp\.path/);
});

test('non-ENOENT spawn errors still reject connect with the raw error and clear the process', async () => {
  const failure = Object.assign(new Error('EACCES permission denied'), { code: 'EACCES' });
  const { OceanConnection, shown } = loadConnection({ resolveAcpPath: resolved, spawnError: failure, initialize: never });
  const conn = makeConnection(OceanConnection);
  conn.ensureDaemonHealthy = async () => {};
  await assert.rejects(conn.connect(), (error) => error === failure);
  assert.equal(conn.process, null);
  assert.equal(shown.length, 1);
});

test('a healthy spawn still connects and reports the agent', async () => {
  const { OceanConnection, shown, spawns } = loadConnection({
    resolveAcpPath: resolved,
    initialize: async () => ({ agentInfo: { name: 'Ocean', version: '9.9.9' } }),
  });
  const conn = makeConnection(OceanConnection);
  conn.ensureDaemonHealthy = async () => {};
  await conn.connect();
  assert.equal(spawns.length, 1);
  assert.match(spawns[0].binary, /ocean-acp/);
  assert.equal(shown.length, 0);
  assert.equal(conn.connected, true);
  assert.ok(conn.process);
});

test('exit after a healthy connect tears down connection state', async () => {
  const { OceanConnection } = loadConnection({
    resolveAcpPath: resolved,
    initialize: async () => ({ agentInfo: { name: 'Ocean' } }),
  });
  const conn = makeConnection(OceanConnection);
  conn.ensureDaemonHealthy = async () => {};
  await conn.connect();
  assert.equal(conn.connected, true);
  conn.process.emit('exit', 1, null);
  assert.equal(conn.connected, false);
  assert.equal(conn.sessionId, null);
  assert.equal(conn.process, null);
});

test('a resolver not-found error fails connect before any spawn', async () => {
  const { OceanConnection, spawns } = loadConnection({
    resolveAcpPath: () => {
      throw new Error('ocean-acp binary not found. Build it: `cargo build -p ocean-acp --release` in platform/ocean-os, then set ocean.acp.path in settings.');
    },
    initialize: never,
  });
  const conn = makeConnection(OceanConnection);
  conn.ensureDaemonHealthy = async () => {};
  await assert.rejects(conn.connect(), /binary not found/);
  assert.equal(spawns.length, 0);
});


test('retired child errors and exits cannot tear down a replacement connection', async () => {
  const { OceanConnection, spawns, shown, commands } = loadConnection({
    resolveAcpPath: resolved,
    initialize: async () => ({ agentInfo: { name: 'Ocean' } }),
  });
  const conn = makeConnection(OceanConnection);
  conn.ensureDaemonHealthy = async () => {};
  await conn.connect();
  const retired = spawns[0].child;
  conn.disconnect();
  await conn.connect();
  const replacement = spawns[1].child;
  const connection = conn.connection;
  conn.sessionId = 'replacement-session';
  const commandCount = commands.length;
  retired.emit('error', enoent);
  retired.emit('exit', 1, null);
  assert.equal(conn.process, replacement);
  assert.equal(conn.connection, connection);
  assert.equal(conn.sessionId, 'replacement-session');
  assert.equal(commands.length, commandCount, 'retired events emit no disconnected context');
  assert.equal(shown.length, 0, 'retired errors show no new connect failure');
});


test('current child error after initialization clears its connection without another connect rejection', async () => {
  const { OceanConnection, spawns, shown } = loadConnection({
    resolveAcpPath: resolved,
    initialize: async () => ({ agentInfo: { name: 'Ocean' } }),
  });
  const conn = makeConnection(OceanConnection);
  conn.ensureDaemonHealthy = async () => {};
  await conn.connect();
  conn.sessionId = 'current-session';
  spawns[0].child.emit('error', new Error('late process failure'));
  assert.equal(conn.process, null);
  assert.equal(conn.connected, false);
  assert.equal(conn.sessionId, null);
  assert.equal(shown.length, 0);
});

test('retired pending connect rejects its own spawn failure without clearing a replacement', async () => {
  let signalFirstInitialize;
  const firstInitializeStarted = new Promise((resolve) => { signalFirstInitialize = resolve; });
  let attempts = 0;
  const { OceanConnection, spawns } = loadConnection({
    resolveAcpPath: resolved,
    initialize: () => {
      attempts += 1;
      if (attempts === 1) {
        signalFirstInitialize();
        return new Promise(() => {});
      }
      return Promise.resolve({ agentInfo: { name: 'Replacement' } });
    },
  });
  const conn = makeConnection(OceanConnection);
  conn.ensureDaemonHealthy = async () => {};
  const oldFailure = assert.rejects(conn.connect(), /Failed to start ocean-acp/);
  await firstInitializeStarted;
  const retired = spawns[0].child;
  conn.disconnect();
  await conn.connect();
  const replacementConnection = conn.connection;
  retired.emit('error', enoent);
  await oldFailure;
  assert.equal(conn.process, spawns[1].child);
  assert.equal(conn.connection, replacementConnection);
  assert.equal(conn.connected, true);
});
