import assert from 'node:assert/strict';
import test from 'node:test';
import { loadFixtures } from './lib/fixtures.mjs';
import { readValue, writeValue } from './lib/value.mjs';

for (const vector of loadFixtures('value', 'cases').cases) {
  test(vector.name, () => {
    if (vector.valid === false) {
      assert.throws(() => readValue(vector.input), TypeError);
      return;
    }
    const value = readValue(vector.input);
    assert.equal(value.type, vector.type);
    assert.equal(writeValue(value), vector.canonical);
  });
}
