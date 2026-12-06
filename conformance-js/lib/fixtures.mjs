import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

export function loadFixtures(family, ...groups) {
  const file = new URL(`../../conformance/${family}/cases.json`, import.meta.url);
  const fixture = JSON.parse(readFileSync(file, 'utf8'));
  for (const group of groups) {
    assert.ok(Array.isArray(fixture[group]) && fixture[group].length > 0, `${family}: missing ${group} vectors`);
  }
  return fixture;
}
