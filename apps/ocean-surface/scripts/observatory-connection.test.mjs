// Run with: node --test scripts/observatory-connection.test.mjs
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';

const floor = readFileSync(
  new URL('../crates/ocean-surface-ui/src/observatory/mod.rs', import.meta.url),
  'utf8',
);

test('Ocean Floor reactively replaces the connection dot state class', () => {
  assert.match(
    floor,
    /<span\s+class\s*=\s*move\s*\|\|\s*format!\(\s*"ocean-floor__connection is-\{\}"\s*,\s*client\.connection\.get\(\)\.label\(\)\s*\)>\s*<span class="ocean-floor__connection-dot">/,
  );
});
