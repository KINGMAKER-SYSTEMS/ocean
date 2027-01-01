// Contract test for the Ocean Floor forced-colors block (issue #2878, reducer
// contract §9.4).
//
// Windows High Contrast flattens author colors, so priority shown only by the
// colored .ocean-floor__priority-shape and selection shown only by a
// background tint both disappear. The forced-colors media block in
// styles/observatory.css has to carry the same information as text and
// borders: each attention item states its priority word before its reason,
// phase labels and attention items get a visible border instead of a tint,
// and the selected execution row uses the system Highlight/HighlightText pair.
//
// Run:  node --test scripts/observatory-forced-colors.test.mjs

import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';

const css = readFileSync(new URL('../styles/observatory.css', import.meta.url), 'utf8');

// Extract one balanced @media (forced-colors: active) block.
function forcedColorsBlock(source) {
  const opening = source.indexOf('@media (forced-colors: active)');
  assert.notEqual(opening, -1, 'observatory.css has a forced-colors media block');
  const start = source.indexOf('{', opening);
  let depth = 0;
  for (let i = start; i < source.length; i += 1) {
    if (source[i] === '{') depth += 1;
    if (source[i] === '}') {
      depth -= 1;
      if (depth === 0) return source.slice(start + 1, i);
    }
  }
  assert.fail('forced-colors media block is not balanced');
}

// Rule text of every selector list mentioning the given class (comments stripped).
function declarationsFor(block, selectorClass) {
  const rules = block.replace(/\/\*[\s\S]*?\*\//g, '').match(/([^{}]+)\{([^{}]*)\}/g) ?? [];
  return rules
    .map((rule) => rule.match(/([^{}]+)\{([^{}]*)\}/))
    .filter(([, selectors]) => selectors.includes(selectorClass))
    .map(([, , declarations]) => declarations);
}

const block = forcedColorsBlock(css);

test('the canvas scene still yields to the semantic list', () => {
  const hiding = declarationsFor(block, '.ocean-floor__canvas').join(' ');
  assert.match(hiding, /display:\s*none/, 'canvas is hidden in forced colors');
});

test('every attention priority reads as text before its reason', () => {
  for (const [priority, word] of [
    ['critical', 'Critical'],
    ['high', 'High'],
    ['medium', 'Medium'],
    ['low', 'Low'],
    ['info', 'Info'],
  ]) {
    const item = declarationsFor(block, `.ocean-floor__attention-item.is-${priority}::before`)
      .find((declarations) => declarations.includes(`"${word}"`));
    assert.ok(
      item,
      `.ocean-floor__attention-item.is-${priority}::before carries content "${word}"`,
    );
  }
});

test('attention items and phase labels use borders, not color tints', () => {
  const item = declarationsFor(block, '.ocean-floor__attention-item')
    .find((declarations) => /border:\s*1px solid CanvasText/.test(declarations));
  assert.ok(item, 'attention items get a visible CanvasText border');

  const phase = declarationsFor(block, '.ocean-floor__phase-label')
    .find((declarations) => /border:\s*1px solid CanvasText/.test(declarations));
  assert.ok(phase, 'phase labels get a visible CanvasText border');
});

test('the selected execution row uses the system Highlight pair', () => {
  const selected = declarationsFor(block, '.ocean-floor__execution-row.is-selected').join(' ');
  assert.match(selected, /background:\s*Highlight/, 'selected row background is Highlight');
  assert.match(selected, /color:\s*HighlightText/, 'selected row text is HighlightText');
});
