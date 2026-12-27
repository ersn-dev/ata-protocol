import assert from 'node:assert/strict';
import test from 'node:test';
import { loadFixtures } from './lib/fixtures.mjs';

const NO_ORIGINAL_INVOCATION_KINDS = new Set([
  'no-original-invocation',
  'x-no-original-invocation',
]);

function originalLeftOut({ execution_isolation: isolation, original_present_paths: present }) {
  if (isolation.method === 'separate' && present.length > 0) return 'fail';
  if (isolation.method === 'none') return 'not-run';
  return isolation.original_absent_checked ? 'pass' : 'not-applicable';
}

function checkersStatus({ checkers, checkers_source: source, gate_passed: gatePassed }) {
  const statuses = checkers
    .filter((checker) => NO_ORIGINAL_INVOCATION_KINDS.has(checker.kind))
    .map((checker) => checker.status);
  if (statuses.length === 0) {
    return !gatePassed && source !== 'none' ? 'not-run' : 'not-applicable';
  }
  return ['fail', 'not-run'].find((status) => statuses.includes(status)) ?? 'pass';
}

function independenceFacts(input) {
  const sealed = input.sealed_status;
  return {
    'original-left-out': originalLeftOut(input),
    'copied-source': input.copy_scan_status ?? 'not-run',
    'secret-inputs': sealed === 'unavailable' ? 'not-run' : sealed,
    checkers: checkersStatus(input),
  };
}

const fixture = loadFixtures('confidence', 'cases');

test('independence fixtures: unique kebab-case names', () => {
  const seen = new Set();
  for (const entry of fixture.cases) {
    assert.match(entry.name, /^[a-z0-9]+(?:-[a-z0-9]+)*$/u);
    assert.ok(!seen.has(entry.name), `duplicate case name: ${entry.name}`);
    seen.add(entry.name);
  }
});

for (const entry of fixture.cases) {
  test(`independence: ${entry.name}`, () => {
    assert.deepEqual(independenceFacts(entry.input), entry.expected);
  });
}
