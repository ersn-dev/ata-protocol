import assert from 'node:assert/strict';
import test from 'node:test';
import { readDigestDocument } from './lib/digest.mjs';
import { loadFixtures } from './lib/fixtures.mjs';
import { isObject, isString, own, requireThat } from './lib/json.mjs';

const SUPPORTED = new Set(['stdout', 'stderr', 'exit_code', 'files']);

const isBytes = (value) => isObject(value) && own(value, '$bytes');
const isMap = (value) => isObject(value) && Array.isArray(value.$map);

function validateRunBody(rawBody) {
  const body = readDigestDocument('body', JSON.stringify(rawBody));
  for (const step of body.steps) {
    requireThat(step.action === 'run', 'command step action must be run');
    requireThat(own(step, 'input') && isMap(step.input), 'run input must be a $map');
    let args = false;
    for (const [key, value] of step.input.$map) {
      if (key === 'args') {
        requireThat(Array.isArray(value) && value.every(isString), 'args must be a list of strings');
        args = true;
      } else if (key === 'stdin') {
        requireThat(isBytes(value), 'stdin must be bytes');
      } else if (key === 'env') {
        requireThat(isMap(value), 'env must be a $map');
        for (const [name, setting] of value.$map) {
          requireThat(isString(name) && name !== '' && !/[=\0]/u.test(name), 'invalid env name');
          requireThat(isString(setting) && !setting.includes('\0'), 'env values must be strings');
        }
      } else {
        throw new TypeError(`unexpected run input key ${String(key)}`);
      }
    }
    requireThat(args, 'run input requires args');
  }
  for (const point of Object.values(body.points)) {
    requireThat(point.components.every((name) => SUPPORTED.has(name)), 'unsupported command component');
  }
}

function validateCommandObservation(rawRecord) {
  const { observation } = readDigestDocument('observation', JSON.stringify(rawRecord));
  for (const [name, value] of Object.entries(observation)) {
    requireThat(SUPPORTED.has(name), `unsupported observation component ${name}`);
    if (name === 'stdout' || name === 'stderr') requireThat(isBytes(value), `${name} must be bytes`);
    if (name === 'exit_code') requireThat(Number.isInteger(value) || own(value, '$int'), 'exit_code must be an int');
    if (name === 'files') {
      requireThat(isMap(value), 'files must be a $map');
      for (const [path, content] of value.$map) {
        requireThat(isString(path) && isBytes(content), 'files must map paths to bytes');
      }
    }
  }
}

const fixtures = loadFixtures('command', 'runs', 'observations');

for (const vector of fixtures.runs) {
  test(`command body: ${vector.name}`, () => {
    if (vector.valid) {
      validateRunBody(vector.body);
    } else {
      assert.throws(() => validateRunBody(vector.body), TypeError);
    }
  });
}

for (const vector of fixtures.observations) {
  test(`command observation: ${vector.name}`, () => {
    if (vector.valid) {
      validateCommandObservation(vector.record);
    } else {
      assert.throws(() => validateCommandObservation(vector.record), TypeError);
    }
  });
}
