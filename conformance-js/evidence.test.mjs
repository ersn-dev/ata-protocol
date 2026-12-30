import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import { isDigest } from './lib/digest.mjs';
import { extensionName, fields, isBoolean, isObject, isString, own, parse, plain, requireThat, unique } from './lib/json.mjs';
import { decisions } from './lib/state.mjs';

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
  'match-type': ['match', 'differs-as-allowed', 'mismatch', 'missing', 'not-run'],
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
        ['category', 'status', 'rule_id', 'path', 'expectation', 'differences', 'accepted_by'],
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
      requireThat(own(outcome, 'differences') || !['mismatch', 'differs-as-allowed'].includes(outcome.status),
        'mismatch and differs-as-allowed require differences');
      if (own(outcome, 'accepted_by')) {
        requireThat(own(outcome, 'differences') && outcome.status !== 'mismatch'
          && ['user', 'auto', 'skip', 'tool'].includes(outcome.accepted_by), 'invalid accepted_by');
      }
      if (own(outcome, 'differences')) {
        requireThat(!['meets-requirement', 'missing', 'not-run'].includes(outcome.status),
          `${outcome.status} compares nothing with the baseline`);
        requireThat(Array.isArray(outcome.differences) && outcome.differences.length >= 1,
          'differences must be non-empty');
        for (const diff of outcome.differences) {
          fields(diff, ['path', 'kind'], ['path', 'kind', 'expected', 'actual'], extensionName);
          requireThat(isString(diff.path) && pathPattern.test(diff.path), 'invalid diff path');
          requireThat(diffKinds.includes(diff.kind), 'invalid diff kind');
          if (own(diff, 'expected')) requireThat(isString(diff.expected), 'invalid diff expected');
          if (own(diff, 'actual')) requireThat(isString(diff.actual), 'invalid diff actual');
        }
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
let decided = 0;

// A gate response and every unit of a status name the decisions behind them.
function validateDecisions({ operation, response, error }) {
  requireThat(error === undefined, 'a response and an error exclude each other');
  requireThat(operation !== 'gate' || !own(response.event, 'sig'), 'the event is not a log line');
  for (const carrier of operation === 'gate' ? [response] : response.units) {
    requireThat(own(carrier, 'decisions'), 'the decisions are missing');
    decisions(carrier.decisions);
  }
}

for (const entry of api.exchanges) {
  const response = entry.exchange?.response;
  if (response && ['gate', 'status'].includes(entry.exchange.operation)) {
    decided += 1;
    test(`evidence decisions (${entry.exchange.operation}): ${entry.name}`, () => {
      if (entry.valid) validateDecisions(entry.exchange);
      else assert.throws(() => validateDecisions(entry.exchange), TypeError);
    });
  }
  const report = response?.comparison;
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

test('api exchanges carry comparisons and decisions to validate', () => {
  assert.ok(validated > 0, 'no exchange with a comparison found');
  assert.ok(decided > 0, 'no exchange with decisions found');
});

const sealedStatuses = ['pass', 'fail', 'not-run', 'unavailable'];
const madeFrom = ['start', 'added', 'generator'];
const isolationMethods = ['temp-dir', 'separate', 'none'];
const copyScanStatuses = ['pass', 'fail', 'not-run', 'not-applicable'];
const copyMatchKinds = ['contiguous', 'windows'];

function validateIndependence(ind) {
  fields(ind, ['sealed', 'execution_isolation'],
    ['hidden', 'sealed', 'execution_isolation', 'copy_scan'],
    extensionName);
  fields(ind.execution_isolation, ['method', 'original_absent_checked'],
    ['method', 'original_absent_checked'],
    extensionName);
  requireThat(isolationMethods.includes(ind.execution_isolation.method), 'invalid execution_isolation method');
  requireThat(isBoolean(ind.execution_isolation.original_absent_checked),
    'execution_isolation.original_absent_checked must be boolean');
  if (own(ind, 'hidden')) {
    fields(ind.hidden, ['commitment_digest', 'status'], ['commitment_digest', 'status'], extensionName);
    requireThat(isDigest(ind.hidden.commitment_digest), 'invalid hidden commitment_digest');
    requireThat(['used', 'not-run'].includes(ind.hidden.status), 'invalid hidden status');
  }
  fields(ind.sealed, ['status', 'batch_size'],
    ['status', 'reason', 'batch_size', 'batches', 'revealed_digest'],
    extensionName);
  requireThat(sealedStatuses.includes(ind.sealed.status), 'invalid sealed status');
  requireThat(Number.isSafeInteger(ind.sealed.batch_size) && ind.sealed.batch_size >= 0, 'invalid sealed batch_size');
  if (own(ind.sealed, 'batches')) {
    requireThat(Array.isArray(ind.sealed.batches) && ind.sealed.batches.length > 0, 'invalid sealed batches');
    for (const batch of ind.sealed.batches) {
      const members = ['made_from', 'count', 'failed', 'changing', 'exhausted'];
      fields(batch, members, members, extensionName);
      requireThat(madeFrom.includes(batch.made_from), 'invalid sealed batch made_from');
      for (const name of ['count', 'failed', 'changing']) {
        requireThat(Number.isSafeInteger(batch[name]) && batch[name] >= 0, `invalid sealed batch ${name}`);
      }
      requireThat(isBoolean(batch.exhausted), 'sealed batch exhausted must be boolean');
    }
  }
  if (own(ind.sealed, 'reason')) {
    requireThat(isString(ind.sealed.reason) && ind.sealed.reason.length > 0, 'invalid sealed reason');
  }
  if (own(ind.sealed, 'revealed_digest')) {
    requireThat(isDigest(ind.sealed.revealed_digest), 'invalid sealed revealed_digest');
  }
  if (own(ind, 'copy_scan')) {
    fields(ind.copy_scan, ['status'],
      ['status', 'fingerprints_digest', 'reason', 'matches', 'too_small_files'],
      extensionName);
    requireThat(copyScanStatuses.includes(ind.copy_scan.status), 'invalid copy_scan status');
    if (own(ind.copy_scan, 'fingerprints_digest')) {
      requireThat(isDigest(ind.copy_scan.fingerprints_digest), 'invalid copy_scan fingerprints_digest');
    }
    if (own(ind.copy_scan, 'reason')) {
      requireThat(isString(ind.copy_scan.reason) && ind.copy_scan.reason.length > 0, 'invalid copy_scan reason');
    }
    if (own(ind.copy_scan, 'matches')) {
      requireThat(Array.isArray(ind.copy_scan.matches), 'copy_scan.matches must be an array');
      for (const match of ind.copy_scan.matches) {
        fields(match, ['target_path', 'original_path', 'snippet', 'kind'],
          ['target_path', 'original_path', 'snippet', 'kind']);
        requireThat(isString(match.target_path) && match.target_path.length > 0, 'invalid match target_path');
        requireThat(isString(match.original_path) && match.original_path.length > 0, 'invalid match original_path');
        requireThat(isString(match.snippet) && match.snippet.length > 0, 'invalid match snippet');
        requireThat(copyMatchKinds.includes(match.kind), 'invalid match kind');
      }
    }
    if (own(ind.copy_scan, 'too_small_files')) {
      requireThat(Array.isArray(ind.copy_scan.too_small_files)
        && ind.copy_scan.too_small_files.every((entry) => isString(entry) && entry.length > 0),
        'invalid copy_scan too_small_files');
    }
  }
}

const asPlain = (value) => plain(parse(JSON.stringify(value)));
const baseIsolation = { method: 'temp-dir', original_absent_checked: false };
const startBatch = { made_from: 'start', count: 30, failed: 2, changing: 1, exhausted: false };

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
    sealed: { status: 'pass', batch_size: 30, batches: [startBatch], revealed_digest: digest },
    execution_isolation: baseIsolation,
  }));
  validateIndependence(asPlain({
    hidden: { commitment_digest: digest, status: 'used' },
    sealed: {
      status: 'fail',
      reason: 'sealed mismatch',
      batch_size: 42,
      batches: [
        startBatch,
        { made_from: 'added', count: 12, failed: 0, changing: 0, exhausted: true, 'x-tag': 1 },
        { made_from: 'generator', count: 30, failed: 0, changing: 0, exhausted: false },
      ],
      revealed_digest: digest,
      'x-tag': 1,
    },
    execution_isolation: { method: 'separate', original_absent_checked: true, 'x-env': 'ci' },
  }));
  validateIndependence(asPlain({
    sealed: { status: 'not-run', reason: 'phase 1 failed', batch_size: 0 },
    execution_isolation: { method: 'none', original_absent_checked: false },
  }));
  validateIndependence(asPlain({
    sealed: { status: 'unavailable', reason: 'nothing can be varied', batch_size: 0 },
    execution_isolation: baseIsolation,
  }));
  validateIndependence(asPlain({
    sealed: {
      status: 'unavailable',
      reason: 'too few inputs: the original failed on 290 and changed on 5',
      batch_size: 0,
      batches: [{ made_from: 'start', count: 0, failed: 290, changing: 5, exhausted: false }],
    },
    execution_isolation: baseIsolation,
  }));
});

test('evidence: independence.sealed rejects legacy and invalid shapes', () => {
  assert.throws(() => validateIndependence(asPlain({
    fresh: false,
    independent_generators: [],
    execution_isolation: baseIsolation,
  })), TypeError);
  assert.throws(() => validateIndependence(asPlain({
    sealed: { status: 'used', batch_size: 10 },
    execution_isolation: baseIsolation,
  })), TypeError);
  assert.throws(() => validateIndependence(asPlain({
    sealed: { status: 'pass', batch_size: -1 },
    execution_isolation: baseIsolation,
  })), TypeError);
  assert.throws(() => validateIndependence(asPlain({
    sealed: { status: 'pass', batch_size: 10, revealed_digest: 'bad' },
    execution_isolation: baseIsolation,
  })), TypeError);
  assert.throws(() => validateIndependence(asPlain({
    sealed: { status: 'unavailable', reason: '', batch_size: 0 },
    execution_isolation: baseIsolation,
  })), TypeError);
  assert.throws(() => validateIndependence(asPlain({
    sealed: { status: 'pass', batch_size: 10, remaining: 0 },
    execution_isolation: baseIsolation,
  })), TypeError);
});

test('evidence: independence.sealed.batches rejects invalid shapes', () => {
  const { count: _, ...withoutCount } = startBatch;
  for (const batches of [
    [],
    [withoutCount],
    [{ ...startBatch, made_from: 'recorded' }],
    [{ ...startBatch, count: -1 }],
    [startBatch, { ...startBatch, failed: -1 }],
    [{ ...startBatch, changing: 1.5 }],
    [{ ...startBatch, exhausted: 0 }],
    [{ ...startBatch, seed: 7 }],
  ]) {
    assert.throws(() => validateIndependence(asPlain({
      sealed: { status: 'pass', batch_size: 30, batches },
      execution_isolation: baseIsolation,
    })), TypeError);
  }
});

test('evidence: independence.execution_isolation rejects legacy boolean and invalid shapes', () => {
  const sealed = { status: 'not-run', batch_size: 0 };
  assert.throws(() => validateIndependence(asPlain({ sealed, execution_isolation: false })), TypeError);
  assert.throws(() => validateIndependence(asPlain({ sealed, execution_isolation: true })), TypeError);
  assert.throws(() => validateIndependence(asPlain({
    sealed,
    execution_isolation: { method: 'container', original_absent_checked: true },
  })), TypeError);
  assert.throws(() => validateIndependence(asPlain({
    sealed,
    execution_isolation: { method: 'temp-dir' },
  })), TypeError);
  assert.throws(() => validateIndependence(asPlain({
    sealed,
    execution_isolation: { method: 'temp-dir', original_absent_checked: 'yes' },
  })), TypeError);
  assert.throws(() => validateIndependence(asPlain({
    sealed,
    execution_isolation: { method: 'temp-dir', original_absent_checked: false, extra: 1 },
  })), TypeError);
});

test('evidence: independence.copy_scan valid shapes', () => {
  const digest = 'sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb';
  const sealed = { status: 'not-run', batch_size: 0 };
  validateIndependence(asPlain({
    sealed,
    execution_isolation: baseIsolation,
    copy_scan: { status: 'pass', fingerprints_digest: digest, too_small_files: ['src/tiny.rs'], 'x-v': 1 },
  }));
  validateIndependence(asPlain({
    sealed,
    execution_isolation: baseIsolation,
    copy_scan: {
      status: 'fail',
      fingerprints_digest: digest,
      reason: 'copied source detected',
      matches: [
        { target_path: 'src/a.rs', original_path: 'orig/a.py', snippet: 'def foo(): ...', kind: 'contiguous' },
        { target_path: 'src/b.rs', original_path: 'orig/b.py', snippet: 'window match', kind: 'windows' },
      ],
      too_small_files: [],
    },
  }));
  validateIndependence(asPlain({
    sealed,
    execution_isolation: baseIsolation,
    copy_scan: { status: 'not-run', reason: 'no fingerprints recorded' },
  }));
  validateIndependence(asPlain({
    sealed,
    execution_isolation: baseIsolation,
    copy_scan: { status: 'not-applicable' },
  }));
});

test('evidence: independence.copy_scan rejects invalid shapes', () => {
  const sealed = { status: 'not-run', batch_size: 0 };
  assert.throws(() => validateIndependence(asPlain({
    sealed,
    execution_isolation: baseIsolation,
    copy_scan: { status: 'unknown' },
  })), TypeError);
  assert.throws(() => validateIndependence(asPlain({
    sealed,
    execution_isolation: baseIsolation,
    copy_scan: { status: 'pass', fingerprints_digest: 'bad' },
  })), TypeError);
  assert.throws(() => validateIndependence(asPlain({
    sealed,
    execution_isolation: baseIsolation,
    copy_scan: { status: 'not-run', reason: '' },
  })), TypeError);
  assert.throws(() => validateIndependence(asPlain({
    sealed,
    execution_isolation: baseIsolation,
    copy_scan: {
      status: 'fail',
      matches: [{ target_path: 'a', original_path: 'b', snippet: 'c', kind: 'exact' }],
    },
  })), TypeError);
  assert.throws(() => validateIndependence(asPlain({
    sealed,
    execution_isolation: baseIsolation,
    copy_scan: {
      status: 'fail',
      matches: [{ target_path: 'a', original_path: 'b', kind: 'contiguous' }],
    },
  })), TypeError);
  assert.throws(() => validateIndependence(asPlain({
    sealed,
    execution_isolation: baseIsolation,
    copy_scan: {
      status: 'fail',
      matches: [{ target_path: 'a', original_path: 'b', snippet: 'c', kind: 'contiguous', 'x-extra': 1 }],
    },
  })), TypeError);
  assert.throws(() => validateIndependence(asPlain({
    sealed,
    execution_isolation: baseIsolation,
    copy_scan: { status: 'pass', too_small_files: [''] },
  })), TypeError);
});

const reportModes = ['default', 'strict'];
const contractOrPolicySources = ['approved', 'tool', 'default'];
const checkerSources = ['approved', 'tool', 'mixed', 'none'];

function validateReportModeAndDefaults(report) {
  if (own(report, 'mode')) {
    requireThat(reportModes.includes(report.mode), 'invalid report mode');
  }
  if (own(report, 'forced')) {
    requireThat(report.forced === true, 'invalid report forced flag');
  }
  if (own(report, 'defaults')) {
    fields(report.defaults, ['contract', 'policy', 'checkers'],
      ['contract', 'policy', 'checkers'],
      extensionName);
    requireThat(contractOrPolicySources.includes(report.defaults.contract),
      'invalid defaults.contract');
    requireThat(contractOrPolicySources.includes(report.defaults.policy),
      'invalid defaults.policy');
    requireThat(checkerSources.includes(report.defaults.checkers),
      'invalid defaults.checkers');
  }
}

test('evidence: report mode, forced, and defaults provenance valid shapes', () => {
  validateReportModeAndDefaults(asPlain({}));
  validateReportModeAndDefaults(asPlain({ mode: 'default' }));
  validateReportModeAndDefaults(asPlain({ forced: true }));
  validateReportModeAndDefaults(asPlain({
    mode: 'strict',
    forced: true,
    defaults: { contract: 'approved', policy: 'tool', checkers: 'mixed', 'x-note': 'v1' },
  }));
  validateReportModeAndDefaults(asPlain({
    mode: 'default',
    defaults: { contract: 'default', policy: 'default', checkers: 'none' },
  }));
  validateReportModeAndDefaults(asPlain({
    defaults: { contract: 'tool', policy: 'approved', checkers: 'approved' },
  }));
  validateReportModeAndDefaults(asPlain({
    defaults: { contract: 'tool', policy: 'tool', checkers: 'tool' },
  }));
});

test('evidence: report mode, forced, and defaults provenance reject invalid shapes', () => {
  assert.throws(() => validateReportModeAndDefaults(asPlain({ mode: 'fast' })), TypeError);
  assert.throws(() => validateReportModeAndDefaults(asPlain({ mode: true })), TypeError);
  assert.throws(() => validateReportModeAndDefaults(asPlain({ forced: false })), TypeError);
  assert.throws(() => validateReportModeAndDefaults(asPlain({ forced: 'yes' })), TypeError);
  assert.throws(() => validateReportModeAndDefaults(asPlain({
    defaults: { contract: 'tool', policy: 'tool' },
  })), TypeError);
  assert.throws(() => validateReportModeAndDefaults(asPlain({
    defaults: { contract: 'mixed', policy: 'tool', checkers: 'tool' },
  })), TypeError);
  assert.throws(() => validateReportModeAndDefaults(asPlain({
    defaults: { contract: 'tool', policy: 'none', checkers: 'tool' },
  })), TypeError);
  assert.throws(() => validateReportModeAndDefaults(asPlain({
    defaults: { contract: 'tool', policy: 'tool', checkers: 'default' },
  })), TypeError);
  assert.throws(() => validateReportModeAndDefaults(asPlain({
    defaults: { contract: 'tool', policy: 'tool', checkers: 'tool', extra: 1 },
  })), TypeError);
});
