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

function evaluateConfidenceV1(input) {
  const ranIndependently = evaluateIndependence(input);
  const anyCheckerFailed = input.checkers.some((checker) => checker.status === 'fail');

  if (
    input.gate_passed !== true ||
    input.stale === true ||
    ranIndependently === 'no' ||
    anyCheckerFailed
  ) {
    return { ran_independently: ranIndependently, level: 'none' };
  }

  if (ranIndependently === 'yes') {
    const allExact =
      input.comparison.key_order === true &&
      input.comparison.messages === true &&
      input.comparison.error_native === true &&
      input.comparison.has_contract_relaxations === false;
    const allCheckersPassed = input.checkers.every((checker) => checker.status === 'pass');

    if (
      input.execution_isolation.method === 'separate' &&
      allExact &&
      input.accepted_under_mode !== true &&
      allCheckersPassed
    ) {
      return { ran_independently: ranIndependently, level: 'high' };
    }

    return { ran_independently: ranIndependently, level: 'medium' };
  }

  return { ran_independently: ranIndependently, level: 'low' };
}

const fixture = loadFixtures('confidence', 'cases');

test('confidence fixtures: version and unique kebab-case names', () => {
  assert.equal(fixture.version, 'v1');
  const seen = new Set();
  for (const entry of fixture.cases) {
    assert.match(entry.name, /^[a-z0-9]+(?:-[a-z0-9]+)*$/u);
    assert.ok(!seen.has(entry.name), `duplicate case name: ${entry.name}`);
    seen.add(entry.name);
  }
});

for (const entry of fixture.cases) {
  test(`confidence v1: ${entry.name}`, () => {
    const actual = evaluateConfidenceV1(entry.input);
    assert.deepEqual(actual, entry.expected);
  });
}
