const assert = require('node:assert/strict');
const { test } = require('node:test');
const { readFileSync } = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const ts = require('typescript');

// Run the production resolver at the bundled location without the host's PATH/files.
function resolvePath({ configured = '', files = [], dirs = ['/installed/bin'], platform = 'linux' } = {}) {
  const paths = platform === 'win32' ? path.win32 : path.posix;
  const root = platform === 'win32' ? 'C:\\ocean' : '/ocean';
  const home = paths.join(root, 'home');
  const dist = paths.join(root, 'apps/ocean-surface/vscode-extension/dist');
  const filename = path.join(__dirname, '../src/acpPath.ts');
  const output = ts.transpileModule(readFileSync(filename, 'utf8'), {
    compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2022 },
  }).outputText;
  const module = { exports: {} };
  const mocks = {
    'node:fs': { existsSync: (file) => files.includes(file) },
    'node:os': { homedir: () => home },
    'node:path': paths,
    vscode: { workspace: { getConfiguration: () => ({ get: () => configured }) } },
  };
  vm.runInNewContext(output, {
    require: (id) => mocks[id], module, exports: module.exports, __dirname: dist,
    process: { platform, env: { PATH: dirs?.join(paths.delimiter) } },
  }, { filename });
  return module.exports.resolveOceanAcpPath();
}

const release = '/ocean/platform/ocean-os/target/release/ocean-acp';
const debug = '/ocean/platform/ocean-os/target/debug/ocean-acp';
const installed = '/installed/bin/ocean-acp';
const cargo = '/ocean/home/.cargo/bin/ocean-acp';

test('explicit setting takes precedence over auto-detection', () => {
  assert.equal(resolvePath({ configured: ' /custom/acp ', files: ['/custom/acp', release, installed] }), '/custom/acp');
});
test('monorepo release precedes debug and PATH', () => {
  assert.equal(resolvePath({ files: [release, debug, installed, cargo] }), release);
});
test('monorepo debug is found when release is absent', () => {
  assert.equal(resolvePath({ files: [debug, installed] }), debug);
});
test('PATH precedes home-directory guesses and keeps its directory order', () => {
  assert.equal(resolvePath({ dirs: ['/first', '/installed/bin'], files: ['/first/ocean-acp', installed, cargo, '/ocean/home/dev/ocean-os/target/release/ocean-acp'] }), '/first/ocean-acp');
});
test('missing configured path falls back to detection', () => {
  assert.equal(resolvePath({ configured: '/missing', files: [installed] }), installed);
});
test('cargo installation remains a fallback with no PATH', () => {
  assert.equal(resolvePath({ dirs: null, files: [cargo] }), cargo);
});
test('retired standalone and incorrect apps/ocean-os layouts are not detected', () => {
  assert.throws(() => resolvePath({ files: [
    '/ocean/home/dev/ocean-os/target/release/ocean-acp',
    '/ocean/home/ocean-os/target/debug/ocean-acp',
    '/ocean/home/ocean-os-repo/target/release/ocean-acp',
    '/ocean/apps/ocean-os/target/release/ocean-acp',
  ] }), /binary not found.*platform\/ocean-os/);
});
test('Windows detects the monorepo executable and semicolon-separated PATH', () => {
  const winRelease = 'C:\\ocean\\platform\\ocean-os\\target\\release\\ocean-acp.exe';
  const winInstalled = 'C:\\installed\\ocean-acp.exe';
  assert.equal(resolvePath({ platform: 'win32', files: [winRelease] }), winRelease);
  assert.equal(resolvePath({ platform: 'win32', dirs: ['C:\\missing', 'C:\\installed'], files: [winInstalled] }), winInstalled);
});
