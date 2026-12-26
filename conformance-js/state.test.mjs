import assert from 'node:assert/strict';
import test from 'node:test';
import { digestText } from './lib/digest.mjs';
import { loadFixtures } from './lib/fixtures.mjs';
import { readChain, readState, sign, signingText, writeState } from './lib/state.mjs';

const fixture = loadFixtures('state', 'cases', 'hmac', 'chains');
assert.match(fixture.key_hex, /^[0-9a-f]{64}$/u);
const key = Buffer.from(fixture.key_hex, 'hex');

for (const vector of fixture.cases) {
  test(`${vector.format}: ${vector.name}`, () => {
    if (vector.valid === false) {
      assert.throws(() => readState(vector.format, vector.input), TypeError);
      return;
    }
    assert.equal(writeState(readState(vector.format, vector.input)), vector.canonical);
  });
}

for (const vector of fixture.hmac) {
  test(`HMAC: ${vector.name}`, () => {
    const event = readState('log', vector.line);
    assert.equal(signingText(event), vector.signing_input);
    const sig = sign(event, key);
    assert.equal(sig, vector.signature);
    const line = writeState({ ...event, sig });
    assert.equal(line, vector.line);
    assert.equal(writeState({ seq: event.seq, digest: digestText(line) }), vector.head);
  });
}

const logText = (lines) => lines.map((line) => `${line}\n`).join('');
for (const vector of fixture.chains) {
  test(`chain: ${vector.name}`, () => {
    assert.deepEqual(readChain(logText(vector.lines), vector.key ? key : null, vector.pin), vector.expected);
  });
}

test('complete noncanonical lines authenticate, but an unterminated tail does not commit', () => {
  const vector = fixture.chains.find(({ lines, key, expected }) => lines.length >= 2 && key
    && expected.trusted_from === 1 && expected.recovery === null);
  const line = readState('log', vector.lines[0]);
  const pin = { seq: line.seq, digest: digestText(writeState(line)) };
  assert.deepEqual(readChain(`  ${vector.lines[0]}  \n${vector.lines[1]}`, key, pin),
    { trusted_from: 1, recovery: null, mode: 'ask' });
  assert.deepEqual(readChain(`${vector.lines[0]}\ninvalid\n`, key, pin), { error: 'invalid_state_file' });
});
