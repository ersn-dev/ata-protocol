import assert from 'node:assert/strict';
import test from 'node:test';
import { readDigestDocument } from './lib/digest.mjs';
import { loadFixtures } from './lib/fixtures.mjs';
import { isObject, isString, own, requireThat } from './lib/json.mjs';

const SUPPORTED = new Set(['result', 'args_after', 'stdout', 'x-kwargs-after']);

function validateCallBody(rawBody) {
  const body = readDigestDocument('body', JSON.stringify(rawBody));
  requireThat(body.steps.length === 1, 'function-call profile requires one step');
  const step = body.steps[0];
  requireThat(step.action === 'call', 'function-call step action must be call');
  requireThat(own(step, 'input'), 'call step requires input');
  requireThat(isObject(step.input) && Array.isArray(step.input.$map), 'call input must be $map');
  let fn = null;
  let args = null;
  let hasKwargs = false;
  for (const [rawKey, value] of step.input.$map) {
    const key = isObject(rawKey) && own(rawKey, '$string') ? rawKey.$string : rawKey;
    if (key === 'fn') {
      fn = isObject(value) && own(value, '$string') ? value.$string : value;
      requireThat(isString(fn), 'fn must be a string');
    } else if (key === 'args') {
      args = isObject(value) && own(value, '$list') ? value.$list : value;
      requireThat(Array.isArray(args), 'args must be a list');
    } else if (key === 'kwargs') {
      requireThat(isObject(value) && Array.isArray(value.$map), 'kwargs must be a $map');
      for (const [kw] of value.$map) {
        const kwName = isObject(kw) && own(kw, '$string') ? kw.$string : kw;
        requireThat(isString(kwName), 'kwargs keys must be strings');
      }
      hasKwargs = true;
    } else {
      throw new TypeError(`unexpected call input key ${String(key)}`);
    }
  }
  requireThat(isString(fn) && Array.isArray(args), 'call input requires fn and args');
  for (const point of Object.values(body.points)) {
    requireThat(point.after_step === 0, 'function-call points require after_step 0');
    requireThat(
      point.components.every((name) => SUPPORTED.has(name)),
      'unsupported function-call component',
    );
  }
  return { hasKwargs };
}

function validateFunctionObservation(rawRecord) {
  const record = readDigestDocument('observation', JSON.stringify(rawRecord));
  const obs = record.observation;
  for (const name of Object.keys(obs)) {
    requireThat(SUPPORTED.has(name), `unsupported observation component ${name}`);
  }
  if (own(obs, 'args_after')) {
    const list = isObject(obs.args_after) && own(obs.args_after, '$list') ? obs.args_after.$list : obs.args_after;
    requireThat(Array.isArray(list), 'args_after must be a list');
  }
  if (own(obs, 'stdout')) {
    requireThat(isObject(obs.stdout) && own(obs.stdout, '$bytes'), 'stdout must be $bytes');
  }
  if (own(obs, 'x-kwargs-after')) {
    requireThat(isObject(obs['x-kwargs-after']) && Array.isArray(obs['x-kwargs-after'].$map), 'x-kwargs-after must be $map');
  }
}

const fixtures = loadFixtures('function-call', 'calls', 'observations');

for (const vector of fixtures.calls) {
  test(`function-call body: ${vector.name}`, () => {
    if (vector.valid) {
      validateCallBody(vector.body);
    } else {
      assert.throws(() => validateCallBody(vector.body), TypeError);
    }
  });
}

for (const vector of fixtures.observations) {
  test(`function-call observation: ${vector.name}`, () => {
    if (vector.valid) {
      validateFunctionObservation(vector.record);
    } else {
      assert.throws(() => validateFunctionObservation(vector.record), TypeError);
    }
  });
}
