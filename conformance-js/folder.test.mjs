import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import test from 'node:test';
import { digestText } from './lib/digest.mjs';
import { loadFixtures } from './lib/fixtures.mjs';
import { canonicalJSON } from './lib/json.mjs';

const digestBytes = (bytes) => `sha256:${createHash('sha256').update(bytes).digest('hex')}`;

function entry(node) {
  if ('link' in node) return { link: node.link };
  if ('folder' in node) return { folder: true };
  return { digest: digestBytes('text' in node ? Buffer.from(node.text, 'utf8') : Buffer.from(node.bytes)) };
}

/** The entries of a bound folder: nothing left out, and only folders without entries. */
function entries(tree, ignoredNames) {
  const leftOut = new Set(['.git', '.ata', ...ignoredNames]);
  const kept = new Map();
  for (const [path, node] of Object.entries(tree)) {
    const segments = path.split('/');
    const end = segments.findIndex((segment) => leftOut.has(segment));
    const length = end === -1 ? segments.length : end;
    for (let depth = 1; depth <= length; depth += 1) {
      const at = segments.slice(0, depth).join('/');
      if (depth === segments.length) kept.set(at, entry(node));
      else if (!kept.has(at)) kept.set(at, { folder: true });
    }
  }
  const paths = [...kept.keys()];
  return Object.fromEntries([...kept].filter(([path, value]) => !value.folder
    || !paths.some((other) => other.startsWith(`${path}/`))));
}

for (const vector of loadFixtures('folder', 'cases').cases) {
  test(`folder: ${vector.name}`, () => {
    const document = { format: 'folder/0', entries: entries(vector.tree, vector.ignored_names) };
    const canonical = canonicalJSON(document);
    assert.equal(canonical, vector.canonical);
    assert.equal(digestText(canonical), vector.digest);
  });
}
