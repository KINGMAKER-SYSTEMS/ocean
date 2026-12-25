// Runs connect.js against a small fake page and a fake Ocean.
//
//   node --test src/devices/connect.test.mjs

import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import vm from 'node:vm';

const [script, html] = ['connect.js', 'connect.html']
  .map((name) => readFileSync(new URL(name, import.meta.url), 'utf8'));

const ORIGIN = 'https://studio.example.ts.net:4783';
const CODE = 'K7QF-2MXD';
const CHAT = '0f8fad5b-d9cb-469f-a165-70867728950e';
const KNOCK = `POST /v1/devices/knock ${JSON.stringify({ code: CODE })}`;
const SELF = 'GET /v1/devices/self';
const UNKNOWN = { ok: true, state: 'unknown' };
const WAITING = { ok: true, state: 'waiting' };
const CONNECTED = { ok: true, state: 'connected', name: 'iPhone', send: false, open: null };
const NUMBER = { ok: true, number: 47 };
const UNREACHABLE = /does not answer.*Tailscale/;

// Long enough for the script to use up its answers: its own waits end at once.
async function settle() {
  for (let turn = 0; turn < 20; turn += 1) await new Promise(setImmediate);
}

class FakeElement {
  constructor(id) {
    this.id = id;
    this.hidden = true;
    this.children = [];
    this.value = '';
    this.listeners = {};
  }
  addEventListener(name, listener) { this.listeners[name] = listener; }
  replaceChildren(...nodes) { this.children = nodes; }
  set textContent(text) { this.children = [text]; }
  get textContent() {
    return this.children.map((node) => node.textContent ?? String(node)).join('');
  }
  set innerHTML(text) { throw new Error(`HTML written into ${this.id}: ${text}`); }
}

// Open the page at `address`. Ocean gives the `answers` in turn: an object as
// JSON, a string as another program's page, and `null` for no answer. After the
// last one it leaves the page waiting.
async function open(address, answers, { standalone, kept = {} } = {}) {
  const elements = Object.fromEntries(
    [...html.matchAll(/ id="(\w+)"/g)].map(([, id]) => [id, new FakeElement(id)]));
  const url = new URL(address, ORIGIN);
  const page = {
    asked: [],
    went: null,
    reloaded: null,
    address: null,
    kept,
    input: elements.code,
    text: (id) => elements[id].textContent,
    problem: () => (elements.problem.hidden ? null : elements.problem.textContent),
    shown: () => ['install', 'join', 'number'].filter((id) => !elements[id].hidden),
    async tap(id) {
      if (id === 'connect') elements.join.listeners.submit({ preventDefault() {} });
      else elements[id].listeners.click();
      await settle();
    },
  };
  const location = {
    origin: url.origin,
    pathname: url.pathname,
    search: url.search,
    hash: url.hash,
    replace: (to) => { page.went = to; },
    reload: () => { page.reloaded = location.hash; },
  };
  const listeners = {};
  page.paste = (hash) => {
    location.hash = hash;
    listeners.hashchange?.();
  };
  vm.runInNewContext(script, {
    URL,
    URLSearchParams,
    document: {
      getElementById: (id) => elements[id],
      createElement: (tag) => new FakeElement(tag),
    },
    location,
    addEventListener: (name, listener) => { listeners[name] = listener; },
    history: { replaceState: (_state, _title, to) => { page.address = to; } },
    navigator: { standalone },
    localStorage: {
      getItem: (key) => kept[key] ?? null,
      setItem: (key, value) => { kept[key] = String(value); },
    },
    fetch: async (path, { method = 'GET', body } = {}) => {
      page.asked.push([method, path, body].filter(Boolean).join(' '));
      if (answers.length === 0) return new Promise(() => {});
      const answer = answers.shift();
      if (answer === null) throw new TypeError('Load failed');
      return { json: async () => (typeof answer === 'string' ? JSON.parse(answer) : answer) };
    },
    setTimeout: setImmediate,
  });
  await settle();
  return page;
}

test('only the tap sends the code', async () => {
  const page = await open(`/connect#${CODE}`, [UNKNOWN, NUMBER, WAITING, CONNECTED]);
  assert.deepEqual(page.asked, [SELF]);
  assert.deepEqual(page.shown(), ['join']);
  assert.equal(page.input.value, CODE);
  assert.equal(page.address, '/connect', 'the code left the address');

  await page.tap('connect');
  assert.deepEqual(page.asked, [SELF, KNOCK, SELF, SELF]);
  assert.equal(page.text('number'), 'Type 47 on your computer');
  assert.equal(page.went, `${ORIGIN}/`);
});

test('a new link in the same tab loads the page again', async () => {
  const page = await open(`/connect#${CODE}`, [UNKNOWN]);
  assert.equal(page.reloaded, null);
  page.paste('#NEWC-2345');
  assert.equal(page.reloaded, '#NEWC-2345');
});

test('the code names the chat to open', async () => {
  const joined = await open(`/connect#${CODE}`, [UNKNOWN, NUMBER, { ...CONNECTED, open: CHAT }]);
  await joined.tap('connect');
  assert.equal(joined.went, `/?session=${CHAT}`);

  // A device that is in follows a new link without using its code up.
  const again = await open(`/connect#${CODE}`, [CONNECTED, { ...CONNECTED, open: CHAT }]);
  assert.deepEqual(again.asked, [SELF, `${SELF}?code=${CODE}`]);
  assert.equal(again.went, `/?session=${CHAT}`);
});

test('a connected device goes on to a page of this Ocean and to no other site', async () => {
  const goes = async (next) =>
    (await open(`/connect?next=${encodeURIComponent(next)}`, [CONNECTED])).went;
  assert.equal(await goes(`/?session=${CHAT}#end`), `${ORIGIN}/?session=${CHAT}#end`);
  for (const next of [
    '',
    'https://example.com/',
    '//example.com/',
    '/\\example.com/',
    '\\\\example.com/',
    '/\t/example.com/',
    '/\n\\example.com/',
    ' //example.com/',
    'javascript:alert(1)',
    `blob:${ORIGIN}/1`,
    '//[',
  ]) {
    assert.match(await goes(next), /^(https:\/\/studio\.example\.ts\.net:4783)?\/$/, next);
  }
});

test('Safari on an iPhone says to use the Home Screen first', async () => {
  const page = await open(`/connect#${CODE}`, [UNKNOWN, NUMBER], { standalone: false });
  assert.deepEqual(page.shown(), ['install']);
  assert.equal(page.text('steps'),
    `Tap Share, then Add to Home Screen. Open Ocean from there and type ${CODE}.`);
  await page.tap('here');
  assert.deepEqual(page.shown(), ['join']);
  assert.deepEqual(page.asked, [SELF]);

  const app = await open('/connect?next=%2F', [UNKNOWN], { standalone: true });
  assert.deepEqual(app.shown(), ['join']);
});

test('each answer has its text, and a new code can follow', async () => {
  for (const [answer, text] of [
    [{ ok: false, error: 'wrong_code' }, /code is not right/],
    [{ ok: false, error: 'too_many_tries' }, /Too many wrong codes/],
    [{ ok: false, error: 'code_ended' }, /code has ended/],
    [{ ok: false, error: 'other_sign_in', message: 'Use the same account.' }, /^Use the same/],
    [{ ok: false, error: 'invalid_request' }, /\(invalid_request\)/],
    [null, UNREACHABLE],
    ['<h1>502</h1>', UNREACHABLE],
  ]) {
    const page = await open(`/connect#${CODE}`, [UNKNOWN, answer, NUMBER]);
    assert.equal(page.problem(), null);
    await page.tap('connect');
    assert.match(page.problem(), text);
    assert.deepEqual(page.shown(), ['join']);
    await page.tap('connect');
    assert.equal(page.problem(), null);
    assert.deepEqual(page.shown(), ['number']);
  }
  for (const [state, text] of [['refused', /did not let/], ['unknown', /code has ended/]]) {
    const page = await open(`/connect#${CODE}`, [UNKNOWN, NUMBER, WAITING, { ok: true, state }]);
    await page.tap('connect');
    assert.match(page.problem(), text);
    assert.deepEqual([page.shown(), page.input.value], [['join'], '']);
  }
});

test('a waiting page survives a lost connection and a restart of the app', async () => {
  const page = await open(`/connect#${CODE}`, [UNKNOWN, NUMBER, WAITING, null]);
  await page.tap('connect');
  assert.match(page.problem(), UNREACHABLE);
  assert.deepEqual(page.shown(), ['number']);

  const { kept } = page;
  const again = await open('/connect', [WAITING, WAITING, null, WAITING], { kept });
  assert.equal(again.text('number'), 'Type 47 on your computer');
  assert.equal(again.problem(), null, 'Ocean answers again');

  const lost = await open('/connect', [WAITING]);
  assert.match(lost.problem(), /no longer knows its number/);
  assert.deepEqual(lost.shown(), ['join']);

  const refused = await open('/connect', [{ ok: true, state: 'refused' }]);
  assert.match(refused.problem(), /did not let/);
  assert.deepEqual(refused.shown(), ['join']);
});

test('a device that was removed is told so, until it joins again', async () => {
  const page = await open('/connect?next=%2F%3Fsession%3Da1&gone=1',
    [UNKNOWN, NUMBER, CONNECTED]);
  assert.equal(page.problem(), 'This device is no longer connected.');
  assert.deepEqual(page.shown(), ['join']);
  await page.tap('connect');
  assert.equal(page.problem(), null);
  assert.equal(page.went, `${ORIGIN}/?session=a1`);
  assert.equal((await open('/connect?next=%2F', [UNKNOWN])).problem(), null);
});

test('a link that was used already is not offered again', async () => {
  for (const [state, text] of [['refused', /did not let/], ['waiting', /no longer knows/]]) {
    const page = await open(`/connect#${CODE}`, [{ ok: true, state }]);
    assert.match(page.problem(), text);
    assert.equal(page.input.value, '');

    const safari = await open(`/connect#${CODE}`, [{ ok: true, state }], { standalone: false });
    assert.match(safari.problem(), text);
    assert.match(safari.text('steps'), /type the code from your computer/);
  }
});
