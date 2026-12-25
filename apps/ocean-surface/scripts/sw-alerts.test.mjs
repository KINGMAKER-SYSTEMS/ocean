// Tests the alerts that the service worker (public/sw.js) shows on a connected device.
//
// Run:  node --test scripts/sw-alerts.test.mjs
//
// Runs the worker with a fake network. Its timers end at once.

import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import vm from 'node:vm';

const worker = readFileSync(new URL('../public/sw.js', import.meta.url), 'utf8');
const ORIGIN = 'https://studio.example.ts.net:4783';
const CHAT = '3f2b8c1e-9a4d-4e7b-8f10-0123456789ab';

function start(fetch, pages = []) {
  const [listeners, shown, opened, limits] = [{}, [], [], []];
  vm.runInNewContext(worker, {
    URL,
    AbortController,
    setTimeout: (done, ms, value) => {
      limits.push(ms);
      setImmediate(done, value);
    },
    clearTimeout,
    fetch,
    self: {
      location: new URL(ORIGIN),
      addEventListener: (name, listener) => { listeners[name] = listener; },
      registration: {
        showNotification: async (title, options) => { shown.push({ title, ...options }); },
      },
      clients: {
        matchAll: async () => pages,
        openWindow: async (url) => { opened.push(url); },
      },
    },
  });
  const send = async (name, event) => {
    let work;
    listeners[name]({ ...event, waitUntil: (promise) => { work = promise; } });
    await work;
  };
  return { send, shown, opened, limits };
}

const question = (more) => ({
  id: 'question:1', kind: 'question', chat: CHAT, title: 'Fix the build',
  text: 'It asks to use `bash`.', tool: 'bash', ...more,
});
const others = ['failed', 'stuck', 'plan_empty'].map((kind) => question({ kind }));
const answer = (needs_you) => async () => ({ json: async () => ({ ok: true, needs_you }) });

async function alertAfter(fetch) {
  const { send, shown, limits } = start(fetch);
  await send('push', {});
  assert.equal(shown.length, 1);
  assert.equal(shown[0].tag, 'ocean-waiting');
  assert.deepEqual(limits, [5000]);
  const { title, body, data } = shown[0];
  return { text: `${title}\n${body}`, chat: data.chat ?? null };
}

test('one question names its chat and its tool, and nothing else of the call', async () => {
  const asked = [];
  const alert = await alertAfter((path, options) => {
    asked.push([path, options.cache]);
    return answer([...others, question()])();
  });
  assert.deepEqual(asked, [['/v1/running', 'no-store']]);
  const text = 'Ocean needs an answer\nFix the build\nIt asks to use bash.';
  assert.deepEqual(alert, { text, chat: CHAT });

  // The page of a room is not that of a chat, so the list leads there.
  const room = await alertAfter(answer([question({ room: 'studio' })]));
  const inRoom = 'Ocean needs an answer\nIn a room\nIt asks to use bash.';
  assert.deepEqual(room, { text: inRoom, chat: null });
});

test('several questions are counted', async () => {
  const alert = await alertAfter(answer([question(), ...others, question(), question()]));
  assert.deepEqual(alert, { text: '3 questions wait for you\n', chat: null });
});

test('an answered question and a test alert say that nothing waits', async () => {
  const alert = await alertAfter(answer(others));
  assert.deepEqual(alert, { text: 'Nothing waits for you now\n', chat: null });
});

test('without an answer from Ocean there is an alert all the same', async () => {
  const refused = { ok: false, error: 'device_not_connected' };
  for (const fetch of [
    async () => { throw new TypeError('Tailscale is off'); },
    () => { throw new TypeError('at once'); },
    () => new Promise(() => {}),
    async () => ({ json: () => new Promise(() => {}) }),
    async () => ({ json: async () => { throw new SyntaxError('<html>'); } }),
    async () => ({ json: async () => refused }),
    async () => ({ json: async () => ({ needs_you: [question({ text: 7 })] }) }),
    async () => ({ json: async () => ({ needs_you: [null] }) }),
  ]) {
    const alert = await alertAfter(fetch);
    assert.deepEqual(alert, { text: 'Ocean needs an answer\nOpen Ocean to see it.', chat: null });
  }
});

test('a tap opens the chat that asks, or the list', async () => {
  const tap = async (data, pages) => {
    const { send, opened } = start(null, pages);
    let closed = false;
    await send('notificationclick', { notification: { data, close: () => { closed = true; } } });
    assert.ok(closed);
    return opened;
  };
  const one = { chat: CHAT, title: 'Fix the build' };
  const page = (path) => {
    const did = [];
    return {
      did,
      url: ORIGIN + path,
      focus: async () => { did.push('focus'); },
      postMessage: (message) => { did.push({ ...message }); },
    };
  };
  const connect = page('/connect?next=%2F');
  assert.deepEqual(await tap(one, []), [`/?session=${CHAT}`]);
  assert.deepEqual(await tap({}, [connect]), ['/?waiting=1']);
  assert.deepEqual(connect.did, []);
  for (const data of [one, {}]) {
    const app = page('/');
    assert.deepEqual(await tap(data, [connect, app]), []);
    const message = { type: 'OPEN_QUESTION', chat: null, title: '', ...data };
    assert.deepEqual(app.did, [message, 'focus']);
  }
});
