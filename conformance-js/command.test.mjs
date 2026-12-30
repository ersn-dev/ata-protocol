import assert from 'node:assert/strict';
import test from 'node:test';
import { readDigestDocument } from './lib/digest.mjs';
import { loadFixtures } from './lib/fixtures.mjs';
import { isObject, isString, own, requireThat } from './lib/json.mjs';

const SUPPORTED = new Set(['stdout', 'stderr', 'exit_code', 'files', 'changed_files']);

const isBytes = (value) => isObject(value) && own(value, '$bytes');
const isMap = (value) => isObject(value) && Array.isArray(value.$map);
const byBytes = (one, other) => Buffer.compare(Buffer.from(one, 'utf8'), Buffer.from(other, 'utf8'));

/** What `changed_files` has for a path: content, nothing, a link or an empty folder. */
function isChange(value) {
  if (value === null || isBytes(value)) return true;
  if (!isMap(value) || value.$map.length !== 1) return false;
  const [[kind, detail]] = value.$map;
  return kind === 'link' ? isString(detail) : kind === 'folder' && detail === true;
}

function isPortableInputPath(path) {
  if (!isString(path) || path === '' || /[\\:\0]/u.test(path)) return false;
  const segments = path.split('/');
  return segments.every((segment) => !['', '.', '..', '.git', '.ata'].includes(segment));
}

function pathsOverlap(one, other) {
  return one === other || one.startsWith(`${other}/`) || other.startsWith(`${one}/`);
}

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
      } else if (key === 'files') {
        requireThat(isMap(value), 'files must be a $map');
        const seen = [];
        for (const [path, content] of value.$map) {
          requireThat(isPortableInputPath(path), 'invalid input file path');
          requireThat(isBytes(content), 'files values must be bytes');
          requireThat(!seen.some((existing) => pathsOverlap(existing, path)), 'overlapping input file paths');
          seen.push(path);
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
    if (name === 'changed_files') {
      requireThat(isMap(value), 'changed_files must be a $map');
      let previous;
      for (const [path, change] of value.$map) {
        requireThat(isString(path) && path.split('/').every((segment) => !['', '.', '..'].includes(segment)),
          'a changed path must lie in the run directory');
        requireThat(previous === undefined || byBytes(previous, path) < 0, 'changed paths must be in order');
        requireThat(isChange(change), 'invalid change');
        previous = path;
      }
    }
  }
}

/** The folders on the way to a path. */
const parents = (path) => path.split('/').slice(0, -1).map((_, index, all) => all.slice(0, index + 1).join('/'));
const isAt = (path, folder) => path === folder || path.startsWith(`${folder}/`);

function put(tree, path, node) {
  for (const folder of parents(path)) tree.set(folder, { folder: true });
  tree.set(path, node);
}

function act(tree, action) {
  if ('write' in action) return put(tree, action.write, { text: action.text });
  if ('link' in action) return put(tree, action.link, { link: action.to });
  if ('folder' in action) return put(tree, action.folder, { folder: true });
  for (const path of [...tree.keys()]) {
    if (isAt(path, action.remove)) tree.delete(path);
  }
  return undefined;
}

/** The value of `changed_files` for what a scenario started with and what is there now. */
function changedFiles(start, now, ignoredNames) {
  const leftOut = new Set(['.git', '.ata', ...ignoredNames]);
  const counted = (tree) => {
    const kept = [...tree].filter(([path]) => !path.split('/').some((name) => leftOut.has(name)));
    return new Map(kept.map(([path, node]) => {
      const holds = node.folder && kept.some(([other]) => other !== path && isAt(other, path));
      return [path, holds ? undefined : node];
    }));
  };
  const [before, after] = [counted(start), counted(now)];
  const same = (one, other) => JSON.stringify(one) === JSON.stringify(other);
  const changes = [];
  for (const [path, node] of after) {
    if (node === undefined || same(node, before.get(path))) continue;
    if ('text' in node) changes.push([path, { $bytes: Buffer.from(node.text, 'utf8').toString('base64') }]);
    else changes.push([path, { $map: Object.entries(node) }]);
  }
  for (const [path, node] of before) {
    if (node !== undefined && !after.has(path)) changes.push([path, null]);
  }
  return { $map: changes.sort(([one], [other]) => byBytes(one, other)) };
}

const fixtures = loadFixtures('command', 'runs', 'changes', 'observations');

for (const vector of fixtures.changes) {
  test(`command changes: ${vector.name}`, () => {
    const start = new Map();
    for (const [path, node] of Object.entries(vector.start)) put(start, path, node);
    const now = new Map(start);
    const seen = vector.steps.map((actions) => {
      for (const action of actions) act(now, action);
      return changedFiles(start, now, vector.ignored_names);
    });
    assert.deepEqual(seen, vector.changed_files);
    for (const value of vector.changed_files) {
      validateCommandObservation({
        schema: 'urn:ata-protocol:schema:scenario:0',
        scenario_id: `sha256:${'0'.repeat(64)}`,
        point: 'done',
        observation: { changed_files: value },
      });
    }
  });
}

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
