import assert from 'node:assert/strict';
import test from 'node:test';
import { loadFixtures } from './lib/fixtures.mjs';

const NO_ORIGINAL_INVOCATION_KINDS = new Set([
  'no-original-invocation',
  'x-no-original-invocation',
]);

function evaluateIndependence(input) {
  const {
    tool_snapshotted: toolSnapshotted = true,
    sealed_status: sealedStatus,
    execution_isolation: isolation,
    original_present_paths: originalPresentPaths,
    copy_scan_status: copyScanStatus,
    checkers,
  } = input;

  const originalPresentFailed =
    isolation.method === 'separate' && originalPresentPaths.length > 0;
  const invocationCheckerFailed = checkers.some(
    (checker) =>
      NO_ORIGINAL_INVOCATION_KINDS.has(checker.kind) && checker.status === 'fail',
  );

  if (
    sealedStatus === 'fail' ||
    copyScanStatus === 'fail' ||
    originalPresentFailed ||
    invocationCheckerFailed
  ) {
    return 'no';
  }

  const isolationPassed =
    (isolation.method === 'temp-dir' || isolation.method === 'separate') &&
    isolation.original_absent_checked === true;

  if (
    toolSnapshotted === true &&
    sealedStatus === 'pass' &&
    isolationPassed &&
    copyScanStatus === 'pass'
  ) {
    return 'yes';
  }

  return 'unknown';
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
    const actual = evaluateIndependence(entry.input);
    assert.equal(actual, entry.expected.ran_independently);
  });
}
