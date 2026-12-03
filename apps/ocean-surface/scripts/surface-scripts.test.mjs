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
// These scripts are live-network utilities, so this test checks their source
// statically — the daemon/proxy fixtures they need are not startable here.
//
// Run:  node scripts/surface-scripts.test.mjs

import assert from 'node:assert';
import { readFile } from 'node:fs/promises';
import { fileURLToPath } from 'node:url';
import { dirname, join } from 'node:path';

const here = dirname(fileURLToPath(import.meta.url));

const smoke = await readFile(join(here, '..', 'smoke.sh'), 'utf8');
const gauntlet = await readFile(
  join(here, 'capture-gauntlet-cli.sh'),
  'utf8',
);
const finish = await readFile(join(here, '..', 'finish.sh'), 'utf8');


const args = '"${AUTH_ARGS[@]}"';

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

console.log('ALL PASS: Surface shell script contracts');
