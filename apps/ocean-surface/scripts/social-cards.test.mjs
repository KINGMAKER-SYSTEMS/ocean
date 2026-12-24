// Tests for the agent's video and map cards (index.html).
//
// An agent chooses the text in these cards, so the page builds them from
// elements: each value has to arrive unchanged as an attribute or a text node.
//
// Run:  node scripts/social-cards.test.mjs
//
// Runs the page's own inline script against a small fake page. The fake refuses
// HTML text, so a card that writes any fails its test.

import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import vm from 'node:vm';

const html = readFileSync(new URL('../index.html', import.meta.url), 'utf8');
const [, script] = html.match(/<script>([\s\S]*?)<\/script>/);

class FakeElement {
  constructor(tag) {
    this.tag = tag;
    this.attributes = {};
    this.children = [];
    this.style = {};
  }
  setAttribute(name, value) { this.attributes[name] = String(value); }
  append(...nodes) { this.children.push(...nodes); }
  appendChild(node) { this.append(node); }
  replaceChildren(...nodes) { this.children = nodes; }
  addEventListener() {}
  set textContent(text) { this.children = [text]; }
  set innerHTML(text) { throw new Error(`HTML text written into <${this.tag}>: ${text}`); }
}

// Run the page script and return the card's container beside the page's globals.
function openPage() {
  const card = new FakeElement('div');
  card.append('loading…');
  const page = {
    URL,
    URLSearchParams,
    console: { warn() {} },
    setInterval,
    clearInterval,
    setTimeout: (run, delay) => setTimeout(run, delay).unref(),
    location: { hostname: 'localhost' },
    navigator: {},
    customElements: { whenDefined: async () => {} },
    google: { maps: { importLibrary: async () => {}, marker: {}, LatLngBounds: class {} } },
    document: {
      scripts: [],
      body: { appendChild: (loaded) => loaded.onload() },
      createElement: (tag) => new FakeElement(tag),
      getElementById: () => card,
    },
  };
  page.window = page;
  vm.runInNewContext(script, page);
  return { card, page };
}

// A node as [tag, attributes, ...children], and text as itself.
const outline = (node) =>
  typeof node === 'string' ? node : [node.tag, node.attributes, ...node.children.map(outline)];

async function videoCard(platform, url) {
  const { card, page } = openPage();
  await page.oceanRenderSocialVideo('card', platform, url);
  return card.children.map(outline);
}

async function mapCard(props, key = 'test-key') {
  const { card, page } = openPage();
  await page.oceanRenderMap('card', key, 'test-map', JSON.stringify(props), () => {});
  return card.children.map(outline);
}

// Text that would read as HTML if it were ever parsed.
const markup = '"><b title="x">bold</b>&amp;';

test('a TikTok card keeps its address as attributes and text', async () => {
  const url = `https://www.tiktok.com/@name/video/123?note=${markup}`;
  assert.deepEqual(await videoCard('tiktok', url), [
    ['blockquote', {
      class: 'tiktok-embed',
      cite: url,
      style: 'max-width:605px;min-width:280px;margin:0 auto;',
      'data-video-id': '123',
    }, ['section', {}, ['a', { target: '_blank', rel: 'noopener', href: url }, url]]],
  ]);
});

test('a TikTok short link has no video id', async () => {
  const [[tag, attributes]] = await videoCard('tiktok', 'https://vm.tiktok.com/abc/');
  assert.equal(tag, 'blockquote');
  assert.equal('data-video-id' in attributes, false);
});

test('an Instagram card keeps its address as attributes and text', async () => {
  const url = `https://www.instagram.com/reel/abc/?note=${markup}`;
  assert.deepEqual(await videoCard('instagram', url), [
    ['blockquote', {
      class: 'instagram-media',
      'data-instgrm-permalink': url,
      'data-instgrm-version': '14',
      style: 'margin:0;max-width:540px;width:100%;',
    }, ['a', { target: '_blank', rel: 'noopener', href: url }, url]],
  ]);
});

test("an address that is not on the platform's site is only text", async () => {
  for (const url of [
    'https://example.com/tiktok.com',
    'https://tiktok.com.example.com/x',
    'https://example.com\\@tiktok.com/x',
    'https://tiktok.com@example.com/x',
    'https://www.instagram.com/reel/abc/',
    'http://www.tiktok.com/@name/video/123',
    'tiktok.com/@name/video/123',
  ]) {
    assert.deepEqual(await videoCard('tiktok', url), [url]);
  }
});

test('a place card keeps the place id as an attribute', async () => {
  assert.deepEqual(await mapCard({ place_id: markup }), [
    ['gmp-place-details', {},
      ['gmp-place-details-place-request', { place: markup }],
      ['gmp-place-all-content', {}]],
  ]);
});

test('a search card keeps the query as an attribute', async () => {
  const [, [tag, , search]] = await mapCard({ query: markup });
  assert.equal(tag, 'div');
  assert.deepEqual(search, ['gmp-place-search', { selectable: '', orientation: 'vertical' },
    ['gmp-place-all-content', {}],
    ['gmp-place-text-search-request', { 'text-query': markup, 'max-result-count': '10' }]]);
});

test('a map without a key says so', async () => {
  assert.deepEqual(await mapCard({}, ''), [
    ['div', { class: 'ocean-map__loading' }, 'map key not configured'],
  ]);
});
