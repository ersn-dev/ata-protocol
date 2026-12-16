import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import { isDigest } from './lib/digest.mjs';
import { extensionName, fields, isBoolean, isObject, isString, own, parse, plain, requireThat, unique } from './lib/json.mjs';

const namePattern = /^[a-z0-9][a-z0-9._-]*(?![\s\S])/u;
const pathPattern = /^[a-z0-9][a-z0-9._-]*:\$/u;
const statuses = [
  'match',
  'differs-as-allowed',
  'excluded',
  'meets-new-expectation',
  'meets-requirement',
  'mismatch',
  'missing',
  'not-run',
];
const allowedStatusesByCategory = {
  preserve: ['match', 'mismatch', 'missing', 'not-run'],
  'may-differ': ['match', 'differs-as-allowed', 'missing', 'not-run'],
  'excluded': ['excluded', 'missing', 'not-run'],
  'must-change': ['meets-new-expectation', 'mismatch', 'missing', 'not-run'],
  'new-requirement': ['meets-requirement', 'mismatch', 'missing', 'not-run'],
};
const diffKinds = ['type', 'value', 'missing', 'extra', 'length', 'error-kind', 'message'];

function validateArm(arm) {
  fields(arm, ['kind', 'counts', 'points', 'unapplied'],
    ['kind', 'reason', 'counts', 'points', 'unexpected', 'unapplied', 'warnings'],
    extensionName);
  requireThat(['visible', 'hidden', 'sealed'].includes(arm.kind), 'invalid arm kind');
  if (own(arm, 'reason')) requireThat(isString(arm.reason) && arm.reason.length > 0, 'invalid reason');
  requireThat(isObject(arm.counts), 'counts must be an object');
  for (const [key, value] of Object.entries(arm.counts)) {
    requireThat(statuses.includes(key) && Number.isSafeInteger(value) && value >= 1, `invalid count ${key}`);
  }
  requireThat(Array.isArray(arm.points), 'points must be an array');
  for (const point of arm.points) {
    fields(point, ['scenario_id', 'point', 'outcomes'],
      ['scenario_id', 'point', 'baseline_kind', 'baseline', 'target', 'outcomes'],
      extensionName);
    requireThat(isDigest(point.scenario_id), 'invalid point scenario_id');
    requireThat(isString(point.point) && namePattern.test(point.point), 'invalid point name');
    if (own(point, 'baseline')) {
      requireThat(own(point, 'baseline_kind') && ['reproduced', 'observed'].includes(point.baseline_kind),
        'baseline requires baseline_kind');
    } else if (own(point, 'baseline_kind')) {
      requireThat(['reproduced', 'observed'].includes(point.baseline_kind), 'invalid baseline_kind');
    }
    requireThat(Array.isArray(point.outcomes) && point.outcomes.length >= 1, 'outcomes must be non-empty');
    for (const outcome of point.outcomes) {
      fields(outcome, ['category', 'status'],
        ['category', 'status', 'rule_id', 'path', 'expectation', 'differences'],
        extensionName);
      const allowed = allowedStatusesByCategory[outcome.category];
      requireThat(allowed !== undefined && allowed.includes(outcome.status),
        `invalid status ${outcome.status} for ${outcome.category}`);
      requireThat(own(outcome, 'rule_id') === own(outcome, 'path'), 'rule_id and path must appear together');
      if (outcome.category !== 'preserve') {
        requireThat(own(outcome, 'rule_id') && own(outcome, 'path'), 'explicit rule outcome requires rule_id and path');
      }
      if (own(outcome, 'rule_id')) requireThat(isString(outcome.rule_id) && namePattern.test(outcome.rule_id), 'invalid rule_id');
      if (own(outcome, 'path')) requireThat(isString(outcome.path) && pathPattern.test(outcome.path), 'invalid outcome path');
      if (own(outcome, 'expectation')) {
        requireThat(['must-change', 'new-requirement'].includes(outcome.category),
          'expectation is only allowed on must-change or new-requirement');
      }
      if (['mismatch', 'differs-as-allowed'].includes(outcome.status)) {
        requireThat(Array.isArray(outcome.differences) && outcome.differences.length >= 1,
          'mismatch and differs-as-allowed require differences');
        for (const diff of outcome.differences) {
          fields(diff, ['path', 'kind'], ['path', 'kind', 'expected', 'actual'], extensionName);
          requireThat(isString(diff.path) && pathPattern.test(diff.path), 'invalid diff path');
          requireThat(diffKinds.includes(diff.kind), 'invalid diff kind');
          if (own(diff, 'expected')) requireThat(isString(diff.expected), 'invalid diff expected');
          if (own(diff, 'actual')) requireThat(isString(diff.actual), 'invalid diff actual');
        }
      } else {
        requireThat(!own(outcome, 'differences'), 'differences only allowed on mismatch or differs-as-allowed');
      }
    }
  }
  requireThat(Array.isArray(arm.unapplied) && arm.unapplied.every((id) => isString(id) && namePattern.test(id)),
    'invalid unapplied');
  unique(arm.unapplied, 'duplicate unapplied rule id');
  if (own(arm, 'warnings')) {
    requireThat(Array.isArray(arm.warnings) && arm.warnings.every(isString), 'invalid warnings');
  }
}

const api = plain(parse(readFileSync(new URL('../conformance/state/api.json', import.meta.url), 'utf8')));
let validated = 0;
for (const entry of api.exchanges) {
  const report = entry.exchange?.response?.comparison;
  if (!report) continue;
  validated += 1;
  test(`evidence report (${entry.exchange.operation}): ${entry.name}`, () => {
    if (entry.valid) {
      validateArm(report);
    } else {
      assert.throws(() => validateArm(report), TypeError);
    }
  });
}

test('api exchanges carry comparisons to validate', () => {
  assert.ok(validated > 0, 'no exchange with a comparison found');
});

const sealedStatuses = ['pass', 'fail', 'not-run', 'unavailable'];

function validateIndependence(ind) {
  fields(ind, ['sealed', 'execution_isolation'], ['hidden', 'sealed', 'execution_isolation'], extensionName);
  requireThat(isBoolean(ind.execution_isolation), 'execution_isolation must be boolean');
  if (own(ind, 'hidden')) {
    fields(ind.hidden, ['commitment_digest', 'status'], ['commitment_digest', 'status'], extensionName);
    requireThat(isDigest(ind.hidden.commitment_digest), 'invalid hidden commitment_digest');
    requireThat(['used', 'not-run'].includes(ind.hidden.status), 'invalid hidden status');
  }
  fields(ind.sealed, ['status', 'batch_size', 'remaining'],
    ['status', 'reason', 'batch_size', 'remaining', 'revealed_digest'],
    extensionName);
  requireThat(sealedStatuses.includes(ind.sealed.status), 'invalid sealed status');
  requireThat(Number.isSafeInteger(ind.sealed.batch_size) && ind.sealed.batch_size >= 0, 'invalid sealed batch_size');
  requireThat(Number.isSafeInteger(ind.sealed.remaining) && ind.sealed.remaining >= 0, 'invalid sealed remaining');
  if (own(ind.sealed, 'reason')) {
    requireThat(isString(ind.sealed.reason) && ind.sealed.reason.length > 0, 'invalid sealed reason');
  }
  if (own(ind.sealed, 'revealed_digest')) {
    requireThat(isDigest(ind.sealed.revealed_digest), 'invalid sealed revealed_digest');
  }
}

const asPlain = (value) => plain(parse(JSON.stringify(value)));

test('evidence: sealed arm kind validates and unknown arm kind fails', () => {
  const sealedArm = {
    kind: 'sealed',
    counts: { match: 2 },
    points: [
      {
        scenario_id: 'sha256:1111111111111111111111111111111111111111111111111111111111111111',
        point: 'after-call',
        baseline_kind: 'reproduced',
        baseline: { result: { ok: 1 } },
        target: { result: { ok: 1 } },
        outcomes: [{ category: 'preserve', status: 'match' }],
      },
    ],
    unapplied: [],
  };
  validateArm(asPlain(sealedArm));
  assert.throws(() => validateArm(asPlain({ ...sealedArm, kind: 'fresh' })), TypeError);
});

test('evidence: independence.sealed valid shapes', () => {
  const digest = 'sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa';
  validateIndependence(asPlain({
    sealed: { status: 'pass', batch_size: 10, remaining: 40, revealed_digest: digest },
    execution_isolation: false,
  }));
  validateIndependence(asPlain({
    hidden: { commitment_digest: digest, status: 'used' },
    sealed: { status: 'fail', reason: 'sealed mismatch', batch_size: 10, remaining: 30, revealed_digest: digest, 'x-tag': 1 },
    execution_isolation: false,
  }));
  validateIndependence(asPlain({
    sealed: { status: 'not-run', reason: 'phase 1 failed', batch_size: 0, remaining: 50 },
    execution_isolation: false,
  }));
  validateIndependence(asPlain({
    sealed: { status: 'unavailable', reason: 'no sealed scenarios remaining', batch_size: 0, remaining: 0 },
    execution_isolation: false,
  }));
});

test('evidence: independence.sealed rejects legacy and invalid shapes', () => {
  assert.throws(() => validateIndependence(asPlain({
    fresh: false,
    independent_generators: [],
    execution_isolation: false,
  })), TypeError);
  assert.throws(() => validateIndependence(asPlain({
    sealed: { status: 'used', batch_size: 10, remaining: 0 },
    execution_isolation: false,
  })), TypeError);
  assert.throws(() => validateIndependence(asPlain({
    sealed: { status: 'pass', batch_size: -1, remaining: 0 },
    execution_isolation: false,
  })), TypeError);
  assert.throws(() => validateIndependence(asPlain({
    sealed: { status: 'pass', batch_size: 10, remaining: 0, revealed_digest: 'bad' },
    execution_isolation: false,
  })), TypeError);
  assert.throws(() => validateIndependence(asPlain({
    sealed: { status: 'unavailable', reason: '', batch_size: 0, remaining: 0 },
    execution_isolation: false,
  })), TypeError);
});
