import assert from 'node:assert/strict';
import { test } from 'node:test';
import { listenNativeEvent } from '../crates/ocean-surface-ui/src/host/native_events.mjs';

function fixture({ event = 'path-changed', readyCommand, listenError, readyError } = {}) {
  const callbacks = new Map();
  const calls = [];
  const queued = [];
  let release;
  let resolve;
  let reject;
  let shellReady = false;
  const pending = new Promise((yes, no) => { resolve = yes; reject = no; });
  const emit = payload => callbacks.get(17)?.({ event, id: 23, payload });
  globalThis.window = { __TAURI_INTERNALS__: {
    transformCallback(callback, once = false) {
      assert.equal(once, false);
      callbacks.set(17, callback);
      return 17;
    },
    unregisterCallback(id) { calls.push(['unregister', id]); callbacks.delete(id); },
    invoke(command, args) {
      calls.push([command, args]);
      if (command === 'plugin:event|listen') {
        assert.deepEqual(args, { event, target: { kind: 'Any' }, handler: 17 });
        if (listenError) throw listenError;
        return pending;
      }
      if (readyCommand && command === readyCommand) {
        shellReady = true;
        for (const payload of queued.splice(0)) emit(payload);
        if (readyError) return Promise.reject(readyError);
        return new Promise(yes => { release = yes; });
      }
      assert.equal(command, 'plugin:event|unlisten');
      assert.deepEqual(args, { event, eventId: 23 });
      return Promise.resolve();
    },
  } };
  return {
    callbacks, calls, queued, resolve, reject,
    finishReady: () => release(),
    send(payload) {
      if (readyCommand && !shellReady) queued.push(payload);
      else emit(payload);
    },
  };
}

for (const [event, payloads] of [
  ['path-changed', [{ path: '/root/a' }, { path: '/root/b' }]],
  ['daemon-status', [{ state: 'running' }, { state: 'stopped' }]],
]) {
  test(`${event} delivers repeated payloads and cleans up on disposal`, async () => {
    const f = fixture({ event });
    const received = [];
    const listener = listenNativeEvent(event, payload => received.push(payload));
    const queuedCallback = f.callbacks.get(17);
    f.resolve(23);
    assert.equal(await listener.ready, true);
    for (const payload of payloads) f.send(payload);
    assert.deepEqual(received, payloads);
    listener.dispose();
    assert.equal(f.callbacks.size, 0);
    queuedCallback({ payload: {} });
    listener.dispose();
    assert.deepEqual(received, payloads);
    assert.deepEqual(f.calls.slice(1), [
      ['unregister', 17],
      ['plugin:event|unlisten', { event, eventId: 23 }],
    ]);
  });
}

for (const [event, readyCommand, payload] of [
  ['menu-command', 'ui_ready', 'toggle-rooms'],
  ['deep-link', 'deep_link_ready', 'ocean://session/example'],
]) {
  test(`${event} waits for subscription confirmation before replay`, async () => {
    const f = fixture({ event, readyCommand });
    f.send(payload);
    const received = [];
    const listener = listenNativeEvent(event, value => received.push(value), readyCommand);
    await Promise.resolve();
    assert.deepEqual(received, []);
    assert.deepEqual(f.queued, [payload]);
    assert.deepEqual(f.calls.map(([command]) => command), ['plugin:event|listen']);

    f.resolve(23);
    await Promise.resolve();
    // Replay can arrive while the readiness command is still in flight.
    assert.deepEqual(received, [payload]);
    assert.deepEqual(f.queued, []);
    f.finishReady();
    assert.equal(await listener.ready, true);
    f.send(payload);
    assert.deepEqual(received, [payload, payload]);
    assert.deepEqual(f.calls.map(([command]) => command), ['plugin:event|listen', readyCommand]);
    listener.dispose();
  });
}

test('cancellation before admission rejects queued delivery and unlistens late admission', async () => {
  const f = fixture();
  const listener = listenNativeEvent('path-changed', () => assert.fail('retired callback ran'));
  const queuedCallback = f.callbacks.get(17);
  listener.dispose();
  assert.equal(f.callbacks.size, 0);
  queuedCallback({ payload: {} });
  f.resolve(23);
  assert.equal(await listener.ready, false);
  queuedCallback({ payload: {} });
  assert.deepEqual(f.calls.slice(1), [
    ['unregister', 17],
    ['plugin:event|unlisten', { event: 'path-changed', eventId: 23 }],
  ]);
});

test('rejected menu subscription keeps startup events queued and frees the callback', async t => {
  const warning = t.mock.method(console, 'warn', () => {});
  const f = fixture({ event: 'menu-command', readyCommand: 'ui_ready' });
  f.send('toggle-rooms');
  const listener = listenNativeEvent('menu-command', () => assert.fail('failed callback ran'), 'ui_ready');
  const queuedCallback = f.callbacks.get(17);
  f.reject(new Error('admission rejected'));
  assert.equal(await listener.ready, false);
  assert.equal(f.callbacks.size, 0);
  assert.deepEqual(f.queued, ['toggle-rooms']);
  assert.equal(warning.mock.callCount(), 1);
  queuedCallback({ payload: {} });
  listener.dispose();
  assert.deepEqual(f.calls.slice(1), [['unregister', 17]]);
});

test('synchronous IPC failure also unregisters the callback', async t => {
  t.mock.method(console, 'warn', () => {});
  const f = fixture({ listenError: new Error('IPC unavailable') });
  const listener = listenNativeEvent('path-changed', () => assert.fail('failed callback ran'));
  assert.equal(await listener.ready, false);
  assert.equal(f.callbacks.size, 0);
  assert.deepEqual(f.calls.slice(1), [['unregister', 17]]);
});

test('missing event IPC never claims readiness', () => {
  const f = fixture({ event: 'menu-command', readyCommand: 'ui_ready' });
  delete window.__TAURI_INTERNALS__.transformCallback;
  assert.throws(() => listenNativeEvent('menu-command', () => {}, 'ui_ready'), /event IPC is unavailable/);
  assert.equal(f.callbacks.size, 0);
  assert.deepEqual(f.calls, []);
});

test('an absent event ID never claims readiness', async t => {
  t.mock.method(console, 'warn', () => {});
  const f = fixture({ event: 'menu-command', readyCommand: 'ui_ready' });
  const listener = listenNativeEvent('menu-command', () => {}, 'ui_ready');
  f.resolve(undefined);
  assert.equal(await listener.ready, false);
  assert.equal(f.callbacks.size, 0);
  assert.deepEqual(f.calls.slice(1), [['unregister', 17]]);
});

test('acknowledgement transport failure leaves a confirmed listener active', async t => {
  const warning = t.mock.method(console, 'warn', () => {});
  const readyError = new Error('reply lost');
  const f = fixture({ event: 'menu-command', readyCommand: 'ui_ready', readyError });
  const received = [];
  const listener = listenNativeEvent('menu-command', value => received.push(value), 'ui_ready');
  f.resolve(23);
  assert.equal(await listener.ready, true);
  assert.equal(warning.mock.callCount(), 1);
  f.send('toggle-rooms');
  assert.deepEqual(received, ['toggle-rooms']);
  listener.dispose();
});
