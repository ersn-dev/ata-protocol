import assert from 'node:assert/strict';
import test from 'node:test';
import { digestText } from './lib/digest.mjs';
import { loadFixtures } from './lib/fixtures.mjs';
import { canonicalJSON, parse, plain } from './lib/json.mjs';

for (const vector of loadFixtures('agent-context', 'cases').cases) {
  test(vector.name, () => {
    const text = canonicalJSON(plain(parse(JSON.stringify(vector.envelope))));
    assert.equal(text, vector.canonical);
    assert.equal(digestText(text), vector.digest);
  });
}
