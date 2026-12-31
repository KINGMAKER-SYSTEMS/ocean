// Contract test for the live smoke/gauntlet shell scripts (issue #281).
//
// The proxy's session gate never serves `/api/` unauthenticated, and its
// `has_auth` is hardcoded `true` because voice is daemon-owned. So:
//   - smoke.sh must present OCEAN_SURFACE_USER/OCEAN_SURFACE_PASS on every
//     proxy request, must always run the voice checks (4 and 5), and must
//     not point at an `xai.key` file nothing reads.
//   - capture-gauntlet-cli.sh must create its session with `workspace_root`
//     (the daemon's AgentSessionCreateRequest has no alias for
//     `workspace_path`) and must exit when no session id comes back.
//   - finish.sh must not prompt for or write an xAI key (voice credentials
//     are daemon-owned), and must preflight the credentials run-surface.sh
//     requires instead of exec-ing into a guaranteed FATAL (#280).
//
// Source checks cover smoke/gauntlet wiring; the real smoke script and finish.sh
// also run with isolated command shims (and, for finish.sh, a sibling launch
// stub), never live-network, provider traffic or live services.
//
// Run:  node scripts/surface-scripts.test.mjs

import assert from 'node:assert';
import { readFile, writeFile, mkdtemp, mkdir, rm } from 'node:fs/promises';
import { spawnSync } from 'node:child_process';
import { tmpdir } from 'node:os';
import { fileURLToPath } from 'node:url';
import { dirname, join } from 'node:path';

const here = dirname(fileURLToPath(import.meta.url));

const smoke = await readFile(join(here, '..', 'smoke.sh'), 'utf8');
const gauntlet = await readFile(
  join(here, 'capture-gauntlet-cli.sh'),
  'utf8',
);
const finish = await readFile(join(here, '..', 'finish.sh'), 'utf8');


const args = '${AUTH_ARGS[@]+"${AUTH_ARGS[@]}"}';

// --- smoke.sh: proxy credentials -------------------------------------------

// Credentials are applied to every proxy call as a reusable curl argument
// array built from the same variables run-surface.sh requires.
assert.match(
  smoke,
  /AUTH_ARGS=\(-u "\$OCEAN_SURFACE_USER:\$OCEAN_SURFACE_PASS"\)/,
  'smoke.sh builds -u from OCEAN_SURFACE_USER/OCEAN_SURFACE_PASS',
);
assert.match(
  smoke,
  /AUTH_ARGS=\(\)/,
  'smoke.sh clears the credential args when either variable is empty',
);
for (const path of ['/health', '/api/config', '/api/tts', '/api/stt']) {
  const lines = smoke
    .split('\n')
    .filter((line) => line.includes('curl') && line.includes(`"$PROXY${path}"`));
  assert.ok(
    lines.length > 0,
    `a curl line targets ${path}`,
  );
  assert.ok(
    lines.every((line) => line.includes(args)),
    `every ${path} curl presents the credential args: ${lines.join(' | ')}`,
  );
}

// --- smoke.sh: voice checks always run -------------------------------------

assert.ok(
  !smoke.includes('if [ "$HAS_AUTH" = "true" ]'),
  'voice checks are not gated on has_auth',
);
assert.ok(
  !/"4-5\. voice checks SKIPPED/.test(smoke),
  'no skip branch for voice checks',
);
assert.match(
  smoke,
  /hdr "4\. live TTS/,
  'TTS check always runs',
);
assert.match(
  smoke,
  /hdr "5\. live STT/,
  'STT check always runs',
);

// --- smoke.sh: no dead xai.key hint ----------------------------------------

assert.ok(
  !smoke.includes('xai.key'),
  'smoke.sh no longer tells the user to drop an xAI key',
);

// --- capture-gauntlet-cli.sh: workspace_root -------------------------------

// Only the session-create JSON body may not mention workspace_path; the
// explanatory comment is allowed to name the dead field it replaced.
const createBody = gauntlet
  .split('\n')
  .filter((line) => line.includes('-d '))
  .join(' ');
assert.ok(
  !createBody.includes('workspace_path'),
  `gauntlet session-create body must not send workspace_path: ${createBody}`,
);
assert.ok(
  createBody.includes("'{\"workspace_root\":") && createBody.includes('$(pwd)'),
  `gauntlet session-create body sends workspace_root anchored to pwd: ${createBody}`,
);

// --- capture-gauntlet-cli.sh: fail on missing session id -------------------

assert.match(
  gauntlet,
  /if \[ -z "\$SESSION_ID" \]/,
  'gauntlet script checks for an empty session id',
);
assert.match(
  gauntlet,
  /exit 1/,
  'gauntlet script exits nonzero when creation fails',
);

// --- finish.sh: no xAI key prompt or write (#280) ---------------------------

// Voice credentials are daemon-owned: finish.sh must not prompt for, read,
// or persist an xAI key. The proxy never reads xai.key (#281), so a key
// file written here would be consumed by nothing.
assert.ok(
  !finish.includes('xai.key'),
  'finish.sh no longer points at an xai.key file nothing reads',
);
assert.ok(
  !finish.includes('KEY_FILE'),
  'finish.sh defines no key file to write',
);
assert.ok(
  !/read -rs/.test(finish),
  'finish.sh does not prompt for a hidden xAI key',
);
assert.ok(
  !finish.includes('chmod 600'),
  'finish.sh writes no credential file',
);

// --- finish.sh: preflight the credentials run-surface.sh requires (#280) -----

// The gate run-surface.sh enforces must be checked before the build and the
// exec, so a missing credential is a message here, not a FATAL from the
// child launcher.
const finishBody = finish.slice(finish.indexOf('bold "Ocean Surface'));
const launchIdx = finishBody.indexOf('bold "launching');
assert.ok(
  launchIdx > 0,
  'finish.sh has a launch step for the preflight to guard',
);
const preflight = finishBody.slice(0, launchIdx);
for (const token of [
  'OCEAN_SURFACE_AUTH',
  'OCEAN_SURFACE_BIND',
  'OCEAN_SURFACE_USER',
  'OCEAN_SURFACE_PASS',
]) {
  assert.ok(
    preflight.includes(token),
    `finish.sh preflight checks ${token} before launching`,
  );
}
assert.ok(
  preflight.includes('127.0.0.1'),
  'finish.sh explains the trusted-localhost auth-off escape hatch',
);
assert.ok(
  finishBody.indexOf('OCEAN_SURFACE_USER') < finishBody.indexOf('trunk build'),
  'finish.sh checks credentials before building the bundle',
);
assert.match(
  finish,
  /exec "\$REPO\/run-surface\.sh"/,
  'finish.sh still launches through run-surface.sh',
);

// --- build/deploy entry points: rustup must select rust-toolchain.toml -------

for (const [path, home] of [
  ['run-surface.sh', '$HOME'],
  ['run-tauri.sh', '$HOME'],
  ['finish.sh', '$HOME'],
  ['ops/install-surface-proxy.sh', '$OWNER_HOME'],
  ['deploy/ocean-surface-proxy.sh', '$OWNER_HOME'],
  ['deploy/ocean-surface-auto-deploy.sh', '$OWNER_HOME'],
  ['deploy/dev.risingtides.ocean-surface-auto-deploy.plist', '__OCEAN_HOME__'],
]) {
  const source = await readFile(join(here, '..', path), 'utf8');
  assert.ok(
    !source.includes('.rustup/toolchains/'),
    `${path} must not bypass rustup with a direct toolchain directory`,
  );
  const searchPath = path.endsWith('.plist')
    ? source.match(/<key>PATH<\/key>\s*<string>([^<]+)<\/string>/)?.[1]
    : source.match(/^export PATH="([^"]+)"/m)?.[1];
  assert.equal(
    searchPath?.split(':')[0],
    `${home}/.cargo/bin`,
    `${path} must prefer rustup proxies over inherited/system tools`,
  );
}


// --- both scripts: each turn carries a freshly minted message_id ------------

assert.match(
  smoke,
  /MESSAGE_ID="\$\((?:uuidgen|python3)[^\n]*uuid/,
  'smoke.sh mints a message id per turn',
);
assert.ok(
  /-d '\{"message_id":"'"\$MESSAGE_ID"'"/.test(smoke),
  'smoke.sh sends message_id in the POST /v1/agent/turns body',
);
assert.match(
  gauntlet,
  /MESSAGE_ID="\$\((?:uuidgen|python3)[^\n]*uuid/,
  'gauntlet script mints a message id per turn',
);
assert.match(
  gauntlet,
  /-d "\{\s*\\"message_id\\": \\"\$MESSAGE_ID\\"/,
  'gauntlet curl fallback sends message_id in the POST /v1/agent/turns body',
);
assert.ok(
  gauntlet.includes('/v1/messages/$MESSAGE_ID'),
  'gauntlet curl fallback reads the turn back by message id',
);
assert.ok(!gauntlet.includes('turn_id'), 'gauntlet no longer greps turn_id');

// --- smoke.sh: execute with disposable commands and synthetic credentials ----

const fixture = await mkdtemp(join(tmpdir(), 'ocean-smoke-auth-'));
try {
  const bin = join(fixture, 'bin');
  await mkdir(bin);
  const record = join(fixture, 'requests.jsonl');
  const curl = '#!' + process.execPath + '\n' + [
    "const fs = require('node:fs');",
    "const args = process.argv.slice(2);",
    "const url = args.find(arg => arg.startsWith('http://'));",
    "if (!url || !url.startsWith('http://fixture.invalid/')) process.exit(99);",
    "fs.appendFileSync(process.env.SMOKE_REQUEST_LOG, JSON.stringify(args) + '\\n');",
    "const route = new URL(url).pathname;",
    "switch (route) {",
    "case '/health': console.log('{\"ok\":true}'); break;",
    "case '/api/config': console.log('{\"daemon_url\":\"http://fixture.invalid\",\"has_auth\":true}'); break;",
    "case '/v1/agent/events': fs.writeSync(1, 'data: {\"type\":\"assistant_text_delta\",\"delta\":\"smoke ok\"}\\ndata: {\"type\":\"turn_finished\"}\\n'); fs.writeFileSync(process.env.SMOKE_SSE_READY, 'ready'); break;",
    "case '/v1/agent/turns': console.log('{\"ok\":true}'); break;",
    "case '/api/tts': fs.writeFileSync(args[args.indexOf('-o') + 1], Buffer.alloc(601)); process.stdout.write('200'); break;",
    "case '/api/stt': console.log('{\"ok\":true}'); break;",
    "default: process.exit(98);",
    "}",
  ].join('\n');
  await writeFile(join(bin, 'curl'), curl, { mode: 0o755 });
  await writeFile(join(bin, 'mktemp'), '#!' + process.execPath + '\n' +
    "const fs = require('node:fs'); const p = require('node:path'); console.log(p.join(fs.mkdtempSync(p.join(process.env.SMOKE_FIXTURE_DIR, 'tmp-')), 'artifact'));\n", { mode: 0o755 });
  // Synchronize on the background fixture's completed write, not wall time.
  await writeFile(join(bin, 'sleep'), '#!' + process.execPath + '\n' +
    "const fs = require('node:fs'); const deadline = Date.now() + 5000; while (!fs.existsSync(process.env.SMOKE_SSE_READY)) { if (Date.now() >= deadline) process.exit(1); Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 10); }\n",
    { mode: 0o755 });
  await writeFile(join(bin, 'ffmpeg'), '#!/bin/sh\nexit 0\n', { mode: 0o755 });
  const cases = [
    ['unset', {}],
    ['empty', { OCEAN_SURFACE_USER: '', OCEAN_SURFACE_PASS: '' }],
    ['user only', { OCEAN_SURFACE_USER: 'fixture user' }],
    ['password only', { OCEAN_SURFACE_PASS: 'fixture password' }],
    ['configured', { OCEAN_SURFACE_USER: 'fixture user', OCEAN_SURFACE_PASS: 'fixture : $pass *' }],
  ];
  for (const [name, credentials] of cases) {
    await writeFile(record, '');
    await rm(join(fixture, 'sse-ready'), { force: true });
    const result = spawnSync('/bin/bash', [join(here, '..', 'smoke.sh')], {
      encoding: 'utf8', timeout: 10000,
      env: {
        PATH: bin + ':/usr/bin:/bin',
        HOME: process.env.HOME, TMPDIR: fixture, XDG_CONFIG_HOME: fixture,
        OCEAN_AUTH_FILE: join(fixture, 'unused-auth.json'),
        OCEAN_CODEX_AUTH_FILE: join(fixture, 'unused-codex-auth.json'),
        PROXY: 'http://fixture.invalid', DAEMON: 'http://fixture.invalid',
        SMOKE_REQUEST_LOG: record, SMOKE_FIXTURE_DIR: fixture,
        SMOKE_SSE_READY: join(fixture, 'sse-ready'), ...credentials,
      },
    });
    assert.equal(result.error, undefined, name + ': smoke process starts');
    assert.equal(result.status, 0, name + ': ' + result.stdout + '\n' + result.stderr);
    assert.doesNotMatch(result.stderr, /unbound variable/, name);
    const calls = (await readFile(record, 'utf8')).trim().split('\n').map(JSON.parse);
    assert.equal(calls.length, 6, name + ': all expected requests execute');
    for (const route of ['/health', '/api/config', '/api/tts', '/api/stt']) {
      const matching = calls.filter(args => args.includes('http://fixture.invalid' + route));
      assert.equal(matching.length, 1, name + ': ' + route + ' runs once');
      const args = matching[0], authIndex = args.indexOf('-u');
      if (name === 'configured') {
        assert.ok(authIndex >= 0, route + ': credentials present');
        assert.equal(args[authIndex + 1], credentials.OCEAN_SURFACE_USER + ':' + credentials.OCEAN_SURFACE_PASS,
          route + ': credential whitespace and metacharacters stay in one argument');
      } else {
        assert.equal(authIndex, -1, name + ': ' + route + ' has no partial auth');
        assert.ok(!args.includes(''), name + ': no empty optional argument');
      }
    }
    const turnCalls = calls.filter(args => args.includes('http://fixture.invalid/v1/agent/turns'));
    assert.equal(turnCalls.length, 1, name + ': one turn POST');
    const turnBody = JSON.parse(turnCalls[0][turnCalls[0].indexOf('-d') + 1]);
    assert.equal(typeof turnBody.message_id, 'string', name + ': turn body has message_id');
    assert.ok(turnBody.message_id.length > 0, name + ': message_id is not empty');
    for (const args of calls.filter(args => args.some(arg => arg.startsWith('http://fixture.invalid/v1/')))) {
      assert.ok(!args.includes('-u'), name + ': proxy credentials never sent to daemon');
    }
  }
  console.log('PASS: actual smoke script, five synthetic credential configurations');
} finally {
  await rm(fixture, { recursive: true, force: true });
}

// --- finish.sh: execute preflight without network, builds or a real launch --

// Bash functions deliberately shadow curl/trunk even after finish.sh prepends
// the real HOME/.cargo/bin. HOME itself stays unchanged, and the sibling launch
// script is a disposable stub; no production program is run by these fixtures.
const fixtureBash = process.env.OCEAN_TEST_BASH || '/bin/bash';
const fixtureRoot = await mkdtemp(join(tmpdir(), 'ocean-finish-preflight-'));
const failures = [];
try {
  await writeFile(join(fixtureRoot, 'finish.sh'), finish);
  await writeFile(join(fixtureRoot, 'bash-env'), [
    'curl() { printf "curl\\n" >> "$FIXTURE_LOG"; }',
    'trunk() { printf "trunk\\n" >> "$FIXTURE_LOG"; }',
    '',
  ].join('\n'));
  await writeFile(join(fixtureRoot, 'run-surface.sh'), [
    '#!/bin/bash',
    '[[ "$HOME" == "$FIXTURE_EXPECTED_HOME" ]] || exit 88',
    'printf "launch\\n" >> "$FIXTURE_LOG"',
    '',
  ].join('\n'), { mode: 0o700 });
  const cases = [
    { name: 'unset', credentials: {}, admitted: false },
    { name: 'empty', credentials: { OCEAN_SURFACE_USER: '', OCEAN_SURFACE_PASS: '' }, admitted: false },
    { name: 'user only', credentials: { OCEAN_SURFACE_USER: 'fixture-user' }, admitted: false },
    { name: 'password only', credentials: { OCEAN_SURFACE_PASS: 'fixture-pass' }, admitted: false },
    { name: 'spaces', credentials: { OCEAN_SURFACE_USER: '   ', OCEAN_SURFACE_PASS: 'fixture-pass' }, admitted: false },
    { name: 'tab user', credentials: { OCEAN_SURFACE_USER: '\t', OCEAN_SURFACE_PASS: 'fixture-pass' }, admitted: false },
    { name: 'newline password', credentials: { OCEAN_SURFACE_USER: 'fixture-user', OCEAN_SURFACE_PASS: '\n' }, admitted: false },
    { name: 'valid', credentials: { OCEAN_SURFACE_USER: 'fixture user', OCEAN_SURFACE_PASS: 'fixture pass' }, admitted: true },
    { name: 'auth off IPv4 loopback', credentials: { OCEAN_SURFACE_AUTH: 'off', OCEAN_SURFACE_BIND: '127.0.0.1:18790' }, admitted: true },
    { name: 'auth off IPv6 loopback', credentials: { OCEAN_SURFACE_AUTH: 'off', OCEAN_SURFACE_BIND: '[::1]:18790' }, admitted: true },
    { name: 'auth off nonloopback', credentials: { OCEAN_SURFACE_AUTH: 'off', OCEAN_SURFACE_BIND: '0.0.0.0:18790' }, admitted: false, loopbackError: true },
  ];
  for (const [index, test] of cases.entries()) {
    const log = join(fixtureRoot, 'calls-' + index);
    const env = {
      HOME: process.env.HOME,
      PATH: '/usr/bin:/bin',
      TMPDIR: fixtureRoot,
      XDG_CONFIG_HOME: join(fixtureRoot, 'config'),
      OCEAN_AUTH_FILE: join(fixtureRoot, 'absent-ocean-auth.json'),
      OCEAN_CODEX_AUTH_FILE: join(fixtureRoot, 'absent-codex-auth.json'),
      OCEAN_DAEMON_URL: 'http://127.0.0.1:1',
      BASH_ENV: join(fixtureRoot, 'bash-env'),
      FIXTURE_LOG: log,
      FIXTURE_EXPECTED_HOME: process.env.HOME,
      ...test.credentials,
    };
    const result = spawnSync(fixtureBash, [join(fixtureRoot, 'finish.sh')], {
      env,
      encoding: 'utf8',
      timeout: 5000,
    });
    const calls = (await readFile(log, 'utf8')).trim().split('\n');
    try {
      assert.ifError(result.error);
      assert.equal(result.status, test.admitted ? 0 : 1, 'exit status');
      assert.deepEqual(calls, test.admitted ? ['curl', 'trunk', 'launch'] : ['curl'], 'side effects');
      assert.doesNotMatch(result.stderr, /unbound variable/, 'nounset must not replace preflight');
      if (!test.admitted) {
        assert.match(result.stdout, test.loopbackError
          ? /allowed only with a loopback bind/
          : /operator login is on, but .* are not both set/, 'actionable preflight');
      }
    } catch (error) {
      failures.push(test.name + ': ' + error.message);
    }
  }
  assert.deepEqual(failures, [], 'finish.sh executable preflight cases');
} finally {
  await rm(fixtureRoot, { recursive: true, force: true });
}

console.log('ALL PASS: Surface shell script contracts, actual smoke script and 11 finish preflight cases');
