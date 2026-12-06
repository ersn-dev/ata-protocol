import assert from 'node:assert/strict';
import test from 'node:test';
import { digestText, readDigestDocument, writeDigestDocument } from './lib/digest.mjs';
import { loadFixtures } from './lib/fixtures.mjs';

for (const vector of loadFixtures('digest', 'cases').cases) {
  test(`${vector.format}: ${vector.name}`, () => {
    if (vector.valid === false) {
      assert.throws(() => readDigestDocument(vector.format, vector.input), TypeError);
      return;
    }
    const canonical = writeDigestDocument(readDigestDocument(vector.format, vector.input));
    assert.equal(canonical, vector.canonical);
    assert.equal(digestText(canonical), vector.digest);
  });
}
