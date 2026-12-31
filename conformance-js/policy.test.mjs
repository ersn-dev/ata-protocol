import assert from 'node:assert/strict';
import test from 'node:test';
import { digestText, isDigest } from './lib/digest.mjs';
import { loadFixtures } from './lib/fixtures.mjs';
import {
  canonicalJSON,
  extensionName,
  fields,
  isObject,
  isString,
  own,
  parse,
  plain,
  requireThat,
  unique,
} from './lib/json.mjs';

const POLICY_SCHEMA = 'urn:ata-protocol:schema:policy:1';
const namePattern = /^[a-z0-9][a-z0-9._-]*(?![\s\S])/u;
const bindingKeyPattern =
  /^(?:(?:file|lock|prepared|shared)\.[a-z0-9][a-z0-9._-]*|manifest|contract|policy|baseline-set|target-artifact|scenario-pool|host)(?![\s\S])/u;

const isName = (value) => isString(value) && namePattern.test(value);
const isBindingKey = (value) => isString(value) && bindingKeyPattern.test(value);

function validateCheckerPin(pin) {
  fields(pin, ['name', 'digest'], ['name', 'digest'], extensionName);
  requireThat(isName(pin.name), 'invalid checker name');
  requireThat(isDigest(pin.digest), 'invalid checker digest');
}

function validateCheck(check) {
  fields(check, ['kind', 'checker', 'scenarios', 'bound'], ['kind', 'checker', 'scenarios', 'bound'], extensionName);
  requireThat(
    check.kind === 'differential' || check.kind === 'independence' || extensionName(check.kind),
    'invalid check kind',
  );
  validateCheckerPin(check.checker);
  if (check.scenarios !== 'selection') {
    requireThat(
      Array.isArray(check.scenarios) && check.scenarios.length >= 1 && check.scenarios.every(isDigest),
      'invalid scenarios scope',
    );
    unique(check.scenarios, 'duplicate scenario digest');
  }
  requireThat(
    Array.isArray(check.bound) && check.bound.every(isBindingKey),
    'invalid bound keys',
  );
  unique(check.bound, 'duplicate binding key');
}

function readPolicy(text) {
  const doc = plain(parse(text));
  fields(doc, ['schema', 'unit', 'revision'],
    ['schema', 'unit', 'revision', 'hidden_count', 'sealed', 'environment', 'copy_scan', 'checks'],
    extensionName);
  requireThat(doc.schema === POLICY_SCHEMA, 'invalid policy schema');
  requireThat(isString(doc.unit) && doc.unit.length >= 1, 'invalid unit');
  requireThat(Number.isSafeInteger(doc.revision) && doc.revision >= 1, 'invalid revision');
  if (own(doc, 'hidden_count')) {
    requireThat(Number.isSafeInteger(doc.hidden_count) && doc.hidden_count >= 0, 'invalid hidden_count');
  }
  if (own(doc, 'sealed')) {
    fields(doc.sealed, ['batch_size'], ['batch_size'], extensionName);
    requireThat(Number.isSafeInteger(doc.sealed.batch_size) && doc.sealed.batch_size >= 0, 'invalid sealed.batch_size');
  }
  if (own(doc, 'environment')) {
    requireThat(['local', 'separate'].includes(doc.environment), 'invalid environment');
  }
  if (own(doc, 'copy_scan')) {
    fields(doc.copy_scan, [], ['ignore'], extensionName);
    if (own(doc.copy_scan, 'ignore')) {
      requireThat(
        Array.isArray(doc.copy_scan.ignore)
          && doc.copy_scan.ignore.every((entry) => isString(entry) && entry.length >= 1),
        'invalid copy_scan.ignore',
      );
      unique(doc.copy_scan.ignore, 'duplicate copy_scan.ignore entry');
    }
  }
  if (own(doc, 'checks')) {
    requireThat(isObject(doc.checks), 'checks must be an object');
    for (const [id, check] of Object.entries(doc.checks)) {
      requireThat(isName(id), `invalid check id ${id}`);
      validateCheck(check);
    }
  }
  return doc;
}

// Tool Protocol §5.3: checker identity digest over canonical JSON of
// {"entry": <the target's checkers entry as declared>, "files": {<key>: sha256(raw bytes)}}
// where `files` covers only the keys listed in `entry.files`.
function computeCheckerIdentity(entry, files) {
  const normalizedEntry = plain(parse(JSON.stringify(entry)));
  const fileDigests = Object.create(null);
  for (const key of normalizedEntry.files) {
    requireThat(own(files, key), `missing file binding ${key}`);
    fileDigests[key] = digestText(files[key].content);
  }
  const canonical = canonicalJSON({ entry: normalizedEntry, files: fileDigests });
  return { canonical, digest: digestText(canonical) };
}

const fixture = loadFixtures('policy', 'cases', 'checker_identities');

for (const vector of fixture.cases) {
  test(`policy: ${vector.name}`, () => {
    if (vector.valid === false) {
      assert.throws(() => readPolicy(vector.input), TypeError);
      return;
    }
    const doc = readPolicy(vector.input);
    const canonical = canonicalJSON(doc);
    assert.equal(canonical, vector.canonical);
    assert.equal(digestText(canonical), vector.digest);
    assert.equal(canonicalJSON(readPolicy(canonical)), canonical);
  });
}

const computedDigests = new Map();
for (const vector of fixture.checker_identities) {
  test(`checker identity: ${vector.name}`, () => {
    const { canonical, digest } = computeCheckerIdentity(vector.entry, vector.files);
    assert.equal(canonical, vector.canonical);
    assert.equal(digest, vector.digest);
    computedDigests.set(vector.name, digest);
  });
}

test('checker identity sensitivity and invariance relationships', () => {
  const base = computedDigests.get('minimal single-file checker');
  assert.ok(base);
  for (const sensitive of [
    'file content sensitivity (one byte changed in implementation file)',
    'command sensitivity (adding argument changes digest)',
    'slots sensitivity (adding slots changes digest)',
    'version sensitivity (changing version changes digest)',
    'extension sensitivity (adding x-extension changes digest)',
    'inputs declaration sensitivity (adding inputs changes digest)',
  ]) {
    assert.notEqual(computedDigests.get(sensitive), base, sensitive);
  }
  assert.equal(
    computedDigests.get('input file and lock file content invariance'),
    computedDigests.get('multi-file checker with unsorted keys, inputs, slots, and extension'),
  );
  const reference = computedDigests.get('file reference in the command');
  assert.notEqual(reference, base);
  for (const invariant of [
    'file reference invariance (the referenced file moved)',
    'symlink invariance (the referenced file is a symlink to its bytes)',
  ]) {
    assert.equal(computedDigests.get(invariant), reference, invariant);
  }
});
