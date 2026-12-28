import { createHash } from 'node:crypto';
import { canonicalJSON, extensionName, fields, isBoolean, isObject, isString, own, parse, plain, requireThat, unique } from './json.mjs';
import { valueJSON } from './value.mjs';

export const digestText = (text) => `sha256:${createHash('sha256').update(text, 'utf8').digest('hex')}`;
export const isDigest = (value) => isString(value) && /^sha256:[0-9a-f]{64}(?![\s\S])/u.test(value);

const name = (value) => isString(value) && /^[a-z0-9][a-z0-9._-]*(?![\s\S])/u.test(value);
const STANDARD_COMPONENTS = ['args_after', 'changed_files', 'exit_code', 'files', 'result', 'stderr', 'stdout'];
const component = (value) => STANDARD_COMPONENTS.includes(value) || extensionName(value);

function fixed(object, required, optional = []) {
  fields(object, required, [...required, ...optional], extensionName);
  for (const key of Object.keys(object)) {
    if (extensionName(key)) object[key] = plain(object[key]);
  }
}

function body(document) {
  fixed(document, ['steps', 'points']);
  const { steps, points } = document;
  requireThat(Array.isArray(steps) && steps.length !== 0, 'expected scenario steps');
  for (const step of steps) {
    fixed(step, ['action'], ['input']);
    requireThat(name(step.action), 'invalid action');
    if (own(step, 'input')) step.input = valueJSON(step.input);
  }
  requireThat(isObject(points) && Object.keys(points).length !== 0, 'expected scenario points');
  for (const [key, point] of Object.entries(points)) {
    requireThat(name(key), 'invalid point name');
    fixed(point, ['after_step', 'components']);
    point.after_step = plain(point.after_step);
    requireThat(Number.isSafeInteger(point.after_step) && point.after_step >= 0
      && point.after_step < steps.length, 'invalid step index');
    requireThat(Array.isArray(point.components) && point.components.length !== 0
      && point.components.every(component), 'invalid point components');
    unique(point.components, 'duplicate point component');
  }
}

function observed(components) {
  requireThat(isObject(components) && Object.keys(components).length !== 0, 'expected observation components');
  for (const [key, value] of Object.entries(components)) {
    requireThat(component(key), 'invalid observation component');
    if (key !== 'result') {
      components[key] = valueJSON(value);
      continue;
    }
    fixed(value, [], ['ok', 'error']);
    requireThat(own(value, 'ok') !== own(value, 'error'), 'expected one result branch');
    if (own(value, 'ok')) {
      value.ok = valueJSON(value.ok);
    } else {
      fixed(value.error, ['kind'], ['message', 'native']);
      requireThat(value.error.kind === 'error' || extensionName(value.error.kind), 'invalid error kind');
      for (const key of ['message', 'native']) {
        requireThat(!own(value.error, key) || isString(value.error[key]), `invalid error ${key}`);
      }
    }
  }
}

function observation(document) {
  fixed(document, ['schema', 'scenario_id', 'point', 'observation']);
  requireThat(document.schema === 'urn:ata-protocol:schema:scenario:0'
    && isDigest(document.scenario_id) && name(document.point), 'invalid observation record');
  observed(document.observation);
}

function contract(document) {
  fixed(document, ['schema', 'unit', 'revision', 'compare', 'rules']);
  document.revision = plain(document.revision);
  requireThat(document.schema === 'urn:ata-protocol:schema:contract:1'
    && isString(document.unit) && document.unit.length > 0
    && Number.isSafeInteger(document.revision) && document.revision >= 1, 'invalid contract');
  fixed(document.compare, ['key_order', 'messages'], ['error_native']);
  requireThat(
    isBoolean(document.compare.key_order)
      && isBoolean(document.compare.messages)
      && (!own(document.compare, 'error_native') || isBoolean(document.compare.error_native)),
    'invalid comparison settings',
  );
  requireThat(isObject(document.rules), 'expected contract rules');
  for (const [id, rule] of Object.entries(document.rules)) {
    requireThat(name(id), 'invalid rule id');
    requireThat(isObject(rule), 'invalid rule');
    const asserts = rule.category === 'must-change' || rule.category === 'new-requirement';
    requireThat(asserts || ['may-differ', 'match-type', 'excluded'].includes(rule.category), 'invalid rule category');
    fixed(rule, asserts ? ['category', 'selector', 'expected'] : ['category', 'selector']);
    fixed(rule.selector, asserts ? ['scenario', 'path'] : ['path'], ['scenario', 'path']);
    const { path } = rule.selector;
    requireThat(isString(path) && /^[a-z0-9][a-z0-9._-]*:\$[^\r\n]*(?![\s\S])/u.test(path)
      && (!own(rule.selector, 'scenario') || isDigest(rule.selector.scenario)), 'invalid selector envelope');
    const root = path.endsWith(':$') && path.indexOf(':') === path.length - 2;
    requireThat((rule.category !== 'new-requirement' || root) && (rule.category !== 'may-differ' || !root),
      'rule category does not allow selector location');
    requireThat(rule.category !== 'match-type' || !/^[^:]*:\$(\.result(\.error.*)?)?$/u.test(path),
      'match-type must select a value');
    if (asserts) observed(rule.expected);
  }
}

export function readDigestDocument(format, text) {
  const document = parse(text);
  switch (format) {
    case 'body': body(document); break;
    case 'observation': observation(document); break;
    case 'contract': contract(document); break;
    default: throw new TypeError('unknown digest format');
  }
  return document;
}

export const writeDigestDocument = canonicalJSON;
