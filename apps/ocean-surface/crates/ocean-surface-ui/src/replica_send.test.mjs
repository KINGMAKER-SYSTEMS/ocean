import assert from 'node:assert/strict';
import { webcrypto } from 'node:crypto';

function storage(initial = []) {
  const values = new Map(initial);
  return {
    get length() { return values.size; },
    key: index => [...values.keys()][index] ?? null,
    getItem: key => values.get(key) ?? null,
    setItem: (key, value) => values.set(key, value),
    removeItem: key => values.delete(key),
    values,
  };
}
globalThis.localStorage = storage();
globalThis.sessionStorage = storage();
Object.defineProperty(globalThis, 'crypto', { value: webcrypto, configurable: true });
const held = new Map();
const queues = new Map();
Object.defineProperty(globalThis, 'navigator', { configurable: true, value: { locks: {
  request(key, options, fn) {
    if (options.ifAvailable) {
      if (held.has(key)) return Promise.resolve(fn(null));
      held.set(key, true);
      return Promise.resolve(fn({ name: key })).finally(() => held.delete(key));
    }
    const previous = queues.get(key) ?? Promise.resolve();
    const current = previous.catch(() => {}).then(async () => {
      held.set(key, true);
      try { return await fn({ name: key }); } finally { held.delete(key); }
    });
    queues.set(key, current);
    return current;
  },
  query: async () => ({ held: [...held.keys()].map(name => ({ name })) }),
} } });
const firstSession = sessionStorage;
const first = await import('./replica_send.mjs?first');
const digest = 'a'.repeat(64);
const one = JSON.parse(await first.reserveReplicaSend('room', digest));
const retry = JSON.parse(await first.reserveReplicaSend('room', digest));
assert.deepEqual(retry, one);
await assert.rejects(first.reserveReplicaSend('room', 'b'.repeat(64)));
await assert.rejects(first.settleReplicaSend(one.record_key, '0'.repeat(64), 'accepted'));

// A cloned or overlapping reload must fail closed rather than fork an intent.
globalThis.sessionStorage = storage([...sessionStorage.values]);
const cloned = await import('./replica_send.mjs?cloned');
await assert.rejects(cloned.reserveReplicaSend('room', digest), /already active/);
// An independent tab has its own lease and its own intent.
globalThis.sessionStorage = storage();
const second = await import('./replica_send.mjs?second');
const other = JSON.parse(await second.reserveReplicaSend('room', digest));
assert.notEqual(other.client_event_id, one.client_event_id);
assert.notEqual(other.record_key, one.record_key);
globalThis.sessionStorage = firstSession;
await first.settleReplicaSend(one.record_key, one.client_event_id, 'accepted');
assert.equal(JSON.parse(localStorage.getItem(one.record_key)).current.state, 'accepted');
assert.equal(JSON.parse(localStorage.getItem(other.record_key)).current.state, 'pending');
const next = JSON.parse(await first.reserveReplicaSend('room', digest));
assert.notEqual(next.client_event_id, one.client_event_id);
assert.equal(JSON.parse(localStorage.getItem(one.record_key)).history[0].client_event_id, one.client_event_id);

// A matching orphan is recovered with its original ID; a changed draft is held.
const orphanTab = 'f'.repeat(64);
localStorage.setItem(`orphan.${orphanTab}`, JSON.stringify({ current: { client_event_id: 'c'.repeat(64), body_sha256: digest, state: 'pending' }, history: [] }));
await assert.rejects(first.reserveReplicaSend('orphan', 'b'.repeat(64)), /requires recovery/);
const recovered = JSON.parse(await first.reserveReplicaSend('orphan', digest));
assert.equal(recovered.client_event_id, 'c'.repeat(64));
assert.equal(recovered.recovered, true);
await first.settleReplicaSend(recovered.record_key, recovered.client_event_id, 'accepted');
assert.equal(JSON.parse(localStorage.getItem(recovered.record_key)).current.state, 'accepted');

// A new browser session must consume an old terminal receipt before a new same-body intent.
globalThis.sessionStorage = storage();
const restarted = await import('./replica_send.mjs?restarted');
const prior = JSON.parse(await restarted.reserveReplicaSend('orphan', digest));
assert.equal(prior.client_event_id, 'c'.repeat(64));
assert.equal(prior.recovered, true);
await restarted.settleReplicaSend(prior.record_key, prior.client_event_id, 'accepted');
const fresh = JSON.parse(await restarted.reserveReplicaSend('orphan', digest));
assert.notEqual(fresh.client_event_id, prior.client_event_id);
assert.equal(fresh.recovered, false);

// Restoring the same tab session after its page releases the lease retains its ID.
globalThis.sessionStorage = firstSession;
const beforeReload = JSON.parse(await first.reserveReplicaSend('reload-room', digest));
held.delete(`ocean.replica-tab.${firstSession.getItem('ocean.replica-tab')}`);
const reloaded = await import('./replica_send.mjs?reloaded');
const afterReload = JSON.parse(await reloaded.reserveReplicaSend('reload-room', digest));
assert.equal(afterReload.client_event_id, beforeReload.client_event_id);
assert.equal(afterReload.recovered, false);

// A refused overlapping session can retry once the former page releases its lease.
const overlapId = 'd'.repeat(64);
globalThis.sessionStorage = storage([['ocean.replica-tab', overlapId]]);
held.set(`ocean.replica-tab.${overlapId}`, true);
const overlap = await import('./replica_send.mjs?overlap');
await assert.rejects(overlap.reserveReplicaSend('overlap-room', digest), /already active/);
held.delete(`ocean.replica-tab.${overlapId}`);
assert.equal(JSON.parse(await overlap.reserveReplicaSend('overlap-room', digest)).recovered, false);
console.log('replica send reservation tests passed');
