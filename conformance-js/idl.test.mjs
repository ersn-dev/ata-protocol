import assert from 'node:assert/strict';
import test from 'node:test';
import { loadFixtures } from './lib/fixtures.mjs';
import { readIDL, writeIDL } from './lib/idl.mjs';

for (const vector of loadFixtures('idl', 'cases').cases) {
  test(vector.name, () => {
    if (vector.valid === false) {
      assert.throws(() => readIDL(vector.input), TypeError);
      return;
    }
    const doc = readIDL(vector.input);
    assert.equal(writeIDL(doc), vector.canonical);
    assert.deepEqual(doc.units.map(writeIDL), vector.canonical_units);
  });
}
