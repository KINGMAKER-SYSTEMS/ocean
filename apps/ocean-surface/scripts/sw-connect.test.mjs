// Tests what the service worker (public/sw.js) stores for offline use.
//
// Run:  node --test scripts/sw-connect.test.mjs
//
// Runs the worker with a fake network and a fake cache.

import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import vm from 'node:vm';

const worker = readFileSync(new URL('../public/sw.js', import.meta.url), 'utf8');
const ORIGIN = 'https://studio.example.ts.net:4783';

// What the worker keeps after the browser asked it for `path`.
async function storedAfter(path, mode) {
  const stored = [];
  const listeners = {};
  const cache = { put: async (key) => { stored.push(key.url ?? key); } };
  const response = { ok: true, clone: () => response };
  vm.runInNewContext(worker, {
    URL,
    AbortController,
    setTimeout,
    clearTimeout,
    self: {
      location: new URL(ORIGIN),
      addEventListener: (name, listener) => { listeners[name] = listener; },
    },
    caches: { open: async () => cache, match: async () => undefined },
    fetch: async () => response,
  });
  const request = { url: ORIGIN + path, method: 'GET', mode };
  let answer;
  listeners.fetch({ request, respondWith: (promise) => { answer = promise; } });
  await answer;
  await new Promise(setImmediate);
  return stored;
}

test('a visit to the Connect page stores nothing', async () => {
  for (const address of ['/connect', '/connect?next=%2F']) {
    assert.deepEqual(await storedAfter(address, 'navigate'), []);
  }
  assert.deepEqual(await storedAfter('/connect.js', 'no-cors'), []);
});

test('what Ocean says about itself is never stored', async () => {
  for (const path of ['/health', '/v1/me', '/api/config']) {
    assert.deepEqual(await storedAfter(path, 'cors'), []);
  }
  assert.equal((await storedAfter('/icon-192.png', 'no-cors')).length, 1);
});

test('a visit to the app stores the page to fall back to', async () => {
  assert.deepEqual(await storedAfter('/', 'navigate'), ['/__offline_shell__']);
  assert.deepEqual(await storedAfter('/connected', 'navigate'), ['/__offline_shell__']);
});
