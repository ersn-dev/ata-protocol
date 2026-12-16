import assert from 'node:assert/strict';
import test from 'node:test';
import { digestText } from './lib/digest.mjs';
import { loadFixtures } from './lib/fixtures.mjs';
import { canonicalJSON, extensionName, fields, isObject, isString, own, parse, plain, requireThat } from './lib/json.mjs';

const sourcePattern = /^(ata|tool:[^/]+)$/u;
const categoryPattern = /^(ata|tool:[^/]+)\/.+$/u;
const contractCategories = ['preserve', 'must-change', 'excluded', 'may-differ', 'new-requirement'];
const contractResults = ['match', 'differs-as-allowed', 'meets-new-expectation', 'meets-requirement', 'mismatch'];

function validateEnvelope(envelope) {
  fields(envelope, ['schema', 'unit', 'source', 'tool', 'target', 'phase', 'status', 'items', 'text', 'data']);
  requireThat(envelope.schema === 'urn:ata-protocol:schema:agent-context:0', 'invalid schema');
  requireThat(isString(envelope.unit) && envelope.unit.length > 0, 'invalid unit');
  requireThat([envelope.source, envelope.tool, envelope.target].every((value) => isString(value) && value.length > 0),
    'invalid source, tool or target');
  requireThat(['work', 'review'].includes(envelope.phase), 'invalid phase');
  requireThat(['discovered', 'recorded', 'verified', 'not-supported'].includes(envelope.status), 'invalid status');
  requireThat(Array.isArray(envelope.items), 'items must be an array');
  for (const item of envelope.items) {
    fields(item, ['id', 'source', 'severity', 'category', 'message'],
      ['id', 'source', 'severity', 'category', 'message', 'contract', 'location', 'evidence'],
      (key) => key.startsWith('x-'));
    requireThat(isString(item.id) && item.id.length > 0, 'invalid item id');
    requireThat(isString(item.source) && sourcePattern.test(item.source), 'invalid item source');
    requireThat(['error', 'warning', 'info'].includes(item.severity), 'invalid item severity');
    requireThat(isString(item.category) && categoryPattern.test(item.category), 'invalid item category');
    requireThat(isString(item.message), 'invalid item message');
    if (own(item, 'contract')) {
      fields(item.contract, ['category', 'result']);
      requireThat(contractCategories.includes(item.contract.category), 'invalid contract category');
      requireThat(contractResults.includes(item.contract.result), 'invalid contract result');
    }
    if (own(item, 'location')) requireThat(isObject(item.location), 'location must be an object');
    if (own(item, 'evidence')) {
      requireThat(Array.isArray(item.evidence), 'evidence must be an array');
      for (const entry of item.evidence) {
        fields(entry, ['kind', 'value']);
        requireThat(['baseline', 'expectation', 'target'].includes(entry.kind), 'invalid evidence kind');
        requireThat(isString(entry.value), 'invalid evidence value');
      }
    }
  }
  requireThat(Array.isArray(envelope.text), 'text must be an array');
  for (const entry of envelope.text) {
    fields(entry, ['source', 'body']);
    requireThat(isString(entry.source) && sourcePattern.test(entry.source) && isString(entry.body), 'invalid text entry');
  }
  requireThat(isObject(envelope.data), 'data must be an object');
  for (const key of Object.keys(envelope.data)) {
    requireThat(sourcePattern.test(key) && (key !== 'ata' || !extensionName(key)), 'invalid data source');
  }
}

for (const vector of loadFixtures('agent-context', 'cases').cases) {
  test(vector.name, () => {
    const parsed = plain(parse(JSON.stringify(vector.envelope)));
    validateEnvelope(parsed);
    const text = canonicalJSON(parsed);
    assert.equal(text, vector.canonical);
    assert.equal(digestText(text), vector.digest);
  });
}
