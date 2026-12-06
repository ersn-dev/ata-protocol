export function requireThat(condition, message) {
  if (!condition) throw new TypeError(message);
}

export const own = (object, key) => Object.hasOwn(object, key);
export const isObject = (value) => value !== null && typeof value === 'object'
  && Object.getPrototypeOf(value) === null;
export const isString = (value) => typeof value === 'string';
export const isBoolean = (value) => typeof value === 'boolean';
export const extensionName = (value) => isString(value) && /^x-[a-z0-9][a-z0-9._-]*(?![\s\S])/u.test(value);

export function fields(object, required, allowed = required, extra = () => false) {
  requireThat(isObject(object), 'expected an object');
  for (const key of required) requireThat(own(object, key), `missing member ${key}`);
  for (const key of Object.keys(object)) {
    requireThat(allowed.includes(key) || extra(key), `unexpected member ${key}`);
  }
}

export function unique(values, message) {
  requireThat(new Set(values).size === values.length, message);
}

export class NumberToken {
  constructor(text) { this.text = text; }
}

// Lexical number information is meaningful only in ADR-015 value positions.
export function parse(text) {
  const token = /[\x20\t\r\n]*([{}\[\]:,]|"(?:[^"\\\x00-\x1f]|\\(?:["\\/bfnrt]|u[0-9a-fA-F]{4}))*"|-?(?:0|[1-9][0-9]*)(?:\.[0-9]+)?(?:[eE][+-]?[0-9]+)?|true|false|null)/y;
  let cursor = 0;
  let next;
  function advance() {
    token.lastIndex = cursor;
    const match = token.exec(text);
    next = match?.[1];
    if (match) cursor = token.lastIndex;
  }
  function take(expected) {
    requireThat(next === expected, `expected ${expected} at ${cursor}`);
    advance();
  }
  function string(raw) {
    const result = JSON.parse(raw);
    requireThat(!/[\uD800-\uDFFF]/u.test(result), 'unpaired surrogate');
    return result;
  }
  function read(depth) {
    const raw = next;
    if (raw === '[' || raw === '{') {
      requireThat(depth < 2048, 'JSON nesting exceeds 2048 containers');
      advance();
      if (raw === '[') {
        const array = [];
        if (next !== ']') {
          while (true) {
            array.push(read(depth + 1));
            if (next !== ',') break;
            advance();
          }
        }
        take(']');
        return array;
      }
      const object = Object.create(null);
      if (next !== '}') {
        while (true) {
          requireThat(next?.startsWith('"'), `expected object member name at ${cursor}`);
          const key = string(next);
          requireThat(!own(object, key), `duplicate member ${key}`);
          advance();
          take(':');
          object[key] = read(depth + 1);
          if (next !== ',') break;
          advance();
        }
      }
      take('}');
      return object;
    }
    requireThat(raw !== undefined, `expected JSON value at ${cursor}`);
    advance();
    if (raw[0] === '"') return string(raw);
    if (raw === 'null') return null;
    if (raw === 'true' || raw === 'false') return raw === 'true';
    requireThat(/^[-0-9]/u.test(raw), `unexpected JSON token ${raw}`);
    return new NumberToken(raw);
  }
  advance();
  const value = read(0);
  requireThat(next === undefined && /^[\x20\t\r\n]*(?![\s\S])/u.test(text.slice(cursor)),
    'trailing text after JSON value');
  return value;
}

// Called only on opaque JSON subtrees, not on ADR-015 values.
export function plain(value) {
  if (value instanceof NumberToken) {
    const number = Number(value.text);
    requireThat(Math.abs(number) <= Number.MAX_SAFE_INTEGER, 'nonportable JSON number');
    return number;
  }
  if (Array.isArray(value)) {
    for (let i = 0; i < value.length; i++) value[i] = plain(value[i]);
  } else if (isObject(value)) {
    for (const key of Object.keys(value)) value[key] = plain(value[key]);
  }
  return value;
}

// RFC 8785 over validated, binary64 JSON data. Sorting explicitly also handles index keys.
export function canonicalJSON(value) {
  const chunks = [];
  function write(item) {
    if (Array.isArray(item)) {
      chunks.push('[');
      for (let i = 0; i < item.length; i++) {
        if (i) chunks.push(',');
        write(item[i]);
      }
      chunks.push(']');
    } else if (item !== null && typeof item === 'object') {
      chunks.push('{');
      let first = true;
      for (const key of Object.keys(item).sort()) {
        if (!first) chunks.push(',');
        first = false;
        chunks.push(JSON.stringify(key), ':');
        write(item[key]);
      }
      chunks.push('}');
    } else {
      chunks.push(JSON.stringify(item));
    }
  }
  write(value);
  return chunks.join('');
}
