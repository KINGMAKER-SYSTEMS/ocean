// Durable per-tab intent records contain IDs and digests, never message text.
const TAB_STORAGE = 'ocean.replica-tab';
const TAB_LOCK_PREFIX = 'ocean.replica-tab.';
const ACK_PREFIX = 'ocean.replica-ack.';
let tabPromise;

function authority() {
  if (!globalThis.navigator?.locks || !globalThis.localStorage || !globalThis.sessionStorage || !globalThis.crypto?.getRandomValues) {
    throw new Error('message retry storage unavailable');
  }
  return globalThis.navigator.locks;
}

function randomId() {
  const bytes = new Uint8Array(32);
  crypto.getRandomValues(bytes);
  return Array.from(bytes, b => b.toString(16).padStart(2, '0')).join('');
}

function validId(value) { return typeof value === 'string' && /^[0-9a-f]{64}$/.test(value); }

// A live lease disambiguates browser-cloned sessionStorage. Reloading a tab
// reuses its session ID after the previous page releases the lock.
async function ownTab() {
  const locks = authority();
  if (!tabPromise) {
    const attempt = (async () => {
    let id = sessionStorage.getItem(TAB_STORAGE);
    if (id !== null && !validId(id)) throw new Error('invalid client session');
    id ??= randomId();
    const acquired = await new Promise((resolve, reject) => {
      locks.request(TAB_LOCK_PREFIX + id, { ifAvailable: true }, lock => {
        if (!lock) { resolve(false); return; }
        resolve(true);
        return new Promise(() => {}); // held until this document is destroyed
      }).catch(reject);
    });
    // A cloned or still-unloading page can carry the same sessionStorage.
    // Refuse it instead of guessing whether it represents a new intent.
    if (!acquired) throw new Error('client session already active');
    sessionStorage.setItem(TAB_STORAGE, id);
    if (sessionStorage.getItem(TAB_STORAGE) !== id) throw new Error('client session unavailable');
    return id;
    })();
    tabPromise = attempt.catch(error => { tabPromise = undefined; throw error; });
  }
  return tabPromise;
}

function decode(raw) {
  const value = JSON.parse(raw);
  if (!value || Object.keys(value).sort().join(',') !== 'current,history' ||
      !Array.isArray(value.history) || value.history.length > 2048 ||
      !value.current || Object.keys(value.current).sort().join(',') !== 'body_sha256,client_event_id,state' ||
      !validId(value.current.client_event_id) || !validId(value.current.body_sha256) ||
      !['pending', 'accepted', 'rejected'].includes(value.current.state) ||
      !value.history.every(row => row && Object.keys(row).sort().join(',') === 'body_sha256,client_event_id,state' &&
        validId(row.client_event_id) && validId(row.body_sha256) && ['accepted', 'rejected'].includes(row.state))) {
    throw new Error('message retry record invalid');
  }
  return value;
}

export async function reserveReplicaSend(roomKey, digest) {
  const locks = authority();
  if (!validId(digest)) throw new Error('invalid message digest');
  const tab = await ownTab();
  return locks.request(roomKey, { mode: 'exclusive' }, async () => {
    const recordKey = `${roomKey}.${tab}`;
    const held = new Set((await locks.query()).held.map(lock => lock.name));
    const raw = localStorage.getItem(recordKey);
    let record = raw === null ? null : decode(raw);
    if (record?.current.state === 'pending') {
      if (record.current.body_sha256 !== digest) throw new Error('message awaiting receipt');
      return JSON.stringify({ client_event_id: record.current.client_event_id, record_key: recordKey, recovered: false });
    }
    // A lost tab may have submitted before its response was lost. Recover its
    // exact ID instead of inventing another. Terminal tombstones are consumed
    // once per client session before a new identical intent is minted.
    const keys = [];
    for (let i = 0; i < localStorage.length; i++) {
      const key = localStorage.key(i);
      if (key?.startsWith(`${roomKey}.`)) keys.push(key);
    }
    keys.sort();
    for (const otherKey of keys) {
      const otherTab = otherKey.slice(roomKey.length + 1);
      if (!validId(otherTab)) throw new Error('invalid client session record');
      const otherRaw = localStorage.getItem(otherKey);
      if (otherRaw === null) continue;
      const other = decode(otherRaw);
      if (otherKey !== recordKey && other.current.state === 'pending' && !held.has(TAB_LOCK_PREFIX + otherTab)) {
        if (other.current.body_sha256 !== digest) throw new Error('earlier client message requires recovery');
        return JSON.stringify({ client_event_id: other.current.client_event_id, record_key: otherKey, recovered: true });
      }
      // A different live tab owns its independent intents. If its lease is
      // gone, consume any matching unacknowledged terminal receipt first.
      if (otherKey !== recordKey && held.has(TAB_LOCK_PREFIX + otherTab)) continue;
      for (const row of [...other.history, other.current]) {
        if (row.state !== 'pending' && row.body_sha256 === digest && sessionStorage.getItem(ACK_PREFIX + row.client_event_id) !== '1') {
          return JSON.stringify({ client_event_id: row.client_event_id, record_key: otherKey, recovered: true });
        }
      }
    }
    const history = record ? [...record.history, record.current] : [];
    if (history.length > 2048) throw new Error('message receipt history full');
    record = { current: { client_event_id: randomId(), body_sha256: digest, state: 'pending' }, history };
    const encoded = JSON.stringify(record);
    localStorage.setItem(recordKey, encoded);
    if (localStorage.getItem(recordKey) !== encoded) throw new Error('message retry record changed');
    return JSON.stringify({ client_event_id: record.current.client_event_id, record_key: recordKey, recovered: false });
  });
}

export async function settleReplicaSend(recordKey, id, state) {
  const locks = authority();
  if (!['accepted', 'rejected'].includes(state)) throw new Error('invalid receipt state');
  const split = recordKey.lastIndexOf('.');
  if (split < 0 || !validId(recordKey.slice(split + 1))) throw new Error('invalid client session');
  return locks.request(recordKey.slice(0, split), { mode: 'exclusive' }, () => {
    const raw = localStorage.getItem(recordKey);
    if (raw === null) throw new Error('message retry record missing');
    const record = decode(raw);
    const row = [record.current, ...record.history].find(item => item.client_event_id === id);
    if (!row || !['pending', state].includes(row.state)) throw new Error('message retry record changed');
    row.state = state;
    localStorage.setItem(recordKey, JSON.stringify(record));
    sessionStorage.setItem(ACK_PREFIX + id, '1');
    if (sessionStorage.getItem(ACK_PREFIX + id) !== '1') throw new Error('message acknowledgement unavailable');
  });
}
