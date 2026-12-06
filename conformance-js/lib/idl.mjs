import { canonicalJSON, extensionName, fields, isBoolean, isObject, isString, own, parse, plain, requireThat, unique } from './json.mjs';

function type(value) {
  requireThat(isObject(value) && isString(value.type), 'expected IDL type');
  requireThat(!own(value, 'nullable') || value.nullable === true, 'nullable must be true');
  if (extensionName(value.type)) {
    for (const key of Object.keys(value)) {
      requireThat(!key.startsWith('x-') || extensionName(key), 'invalid extension member name');
    }
    return;
  }
  function members(required, optional = []) {
    fields(value, ['type', ...required], ['type', 'nullable', ...required, ...optional], extensionName);
  }
  switch (value.type) {
    case 'null': case 'bool': case 'string': case 'bytes': case 'unknown':
      members([]);
      break;
    case 'int':
      members(['bits', 'signed']);
      requireThat(value.bits === 'unbounded' || (Number.isInteger(value.bits)
        && value.bits >= 1 && value.bits <= 0xffffffff), 'invalid integer width');
      requireThat(isBoolean(value.signed), 'signed must be boolean');
      break;
    case 'float':
      members(['bits']);
      requireThat(value.bits === 32 || value.bits === 64, 'invalid floating-point width');
      break;
    case 'list':
      members(['items'], ['len']);
      requireThat(!own(value, 'len') || (Number.isSafeInteger(value.len) && value.len >= 0),
        'invalid list length');
      type(value.items);
      break;
    case 'map':
      members(['key', 'value']);
      type(value.key);
      type(value.value);
      break;
    default: throw new TypeError('unknown IDL type');
  }
}

export function readIDL(text) {
  const document = plain(parse(text));
  fields(document, ['schema', 'units']);
  requireThat(document.schema === 'urn:ata-protocol:schema:idl:0' && Array.isArray(document.units),
    'invalid IDL envelope');
  for (const unit of document.units) {
    const keys = ['id', 'kind', 'params', 'returns'];
    fields(unit, keys, keys, extensionName);
    requireThat(isString(unit.id) && unit.kind === 'function' && Array.isArray(unit.params), 'invalid unit');
    for (const param of unit.params) {
      fields(param, ['name', 'type'], ['name', 'type'], extensionName);
      requireThat(isString(param.name), 'invalid parameter name');
      type(param.type);
    }
    unique(unit.params.map(({ name }) => name), 'duplicate parameter name');
    type(unit.returns);
  }
  unique(document.units.map(({ id }) => id), 'duplicate IDL unit');
  return document;
}

export const writeIDL = canonicalJSON;
