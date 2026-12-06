import { canonicalJSON, isBoolean, isObject, isString, NumberToken, own, parse, plain, requireThat } from './json.mjs';

const decimal = /^(?:0|-?[1-9][0-9]*)(?![\s\S])/u;
const extension = /^\$x-[a-z0-9][a-z0-9._/-]*(?![\s\S])/u;
const base64 = /^(?:[A-Za-z0-9+/]{4})*(?:[A-Za-z0-9+/]{2}==|[A-Za-z0-9+/]{3}=)?(?![\s\S])/u;

function list(items) {
  requireThat(Array.isArray(items), 'expected a list');
  for (let i = 0; i < items.length; i++) items[i] = valueJSON(items[i]);
  return items;
}

function map(entries) {
  requireThat(Array.isArray(entries), 'expected map entries');
  const keys = new Set();
  for (const entry of entries) {
    requireThat(Array.isArray(entry) && entry.length === 2, 'expected map entry pair');
    entry[0] = valueJSON(entry[0]);
    const key = canonicalJSON(entry[0]);
    requireThat(!keys.has(key), 'duplicate map key');
    keys.add(key);
    entry[1] = valueJSON(entry[1]);
  }
  return entries;
}

export function valueJSON(input) {
  if (input instanceof NumberToken) {
    const number = Number(input.text);
    requireThat(decimal.test(input.text) && Number.isSafeInteger(number), 'invalid short integer');
    return number;
  }
  if (Array.isArray(input)) return list(input);
  if (!isObject(input)) return input;

  const noted = own(input, 'native');
  const keys = Object.keys(input);
  const tag = keys.find((key) => key.startsWith('$'));
  requireThat(tag !== undefined && keys.length === (noted ? 2 : 1), 'expected exactly one tag');
  requireThat(!noted || isString(input.native), 'native note must be a string');
  let payload = input[tag];
  switch (tag) {
    case '$null': requireThat(payload === null, 'invalid null payload'); break;
    case '$bool': requireThat(isBoolean(payload), 'invalid bool payload'); break;
    case '$int': {
      requireThat(isString(payload) && decimal.test(payload), 'invalid decimal integer');
      const number = Number(payload);
      if (noted || !Number.isSafeInteger(number)) return input;
      return number;
    }
    case '$string': requireThat(isString(payload), 'invalid string payload'); break;
    case '$list': payload = list(payload); break;
    case '$float':
      if (payload instanceof NumberToken) {
        payload = Number(payload.text);
        requireThat(Number.isFinite(payload) && !Object.is(payload, -0), 'invalid finite binary64');
      } else {
        requireThat(['NaN', 'inf', '-inf', '-0'].includes(payload), 'invalid special float');
      }
      input[tag] = payload;
      return input;
    case '$bytes':
      requireThat(isString(payload) && base64.test(payload)
        && Buffer.from(payload, 'base64').toString('base64') === payload, 'invalid canonical base64');
      return input;
    case '$map': map(payload); return input;
    default:
      requireThat(extension.test(tag), 'unknown value tag');
      input[tag] = plain(payload);
      return input;
  }
  return noted ? input : payload;
}

export function readValue(text) {
  const value = valueJSON(parse(text));
  let type;
  if (value === null) type = 'null';
  else if (Array.isArray(value)) type = 'list';
  else if (isObject(value)) {
    const tag = Object.keys(value).find((key) => key.startsWith('$'));
    type = tag.startsWith('$x-') ? 'extension' : tag.slice(1);
  } else if (typeof value === 'number') type = 'int';
  else if (isBoolean(value)) type = 'bool';
  else type = 'string';
  return { type, value };
}

export const writeValue = ({ value }) => canonicalJSON(value);
