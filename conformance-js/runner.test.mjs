import assert from 'node:assert/strict';
import test from 'node:test';
import { isDigest } from './lib/digest.mjs';
import { loadFixtures } from './lib/fixtures.mjs';
import { extensionName, fields, isObject, isString, own, parse, plain, requireThat } from './lib/json.mjs';

const namePattern = /^[a-z0-9][a-z0-9._-]*(?![\s\S])/u;

function validateBindings(bindings) {
  fields(bindings, ['files', 'lock_files', 'artifacts']);
  for (const key of ['files', 'lock_files', 'artifacts']) {
    requireThat(isObject(bindings[key]), `${key} must be an object`);
    for (const [name, path] of Object.entries(bindings[key])) {
      requireThat(namePattern.test(name), `invalid binding name ${name}`);
      requireThat(isString(path) && path.length > 0, `invalid binding path for ${name}`);
    }
  }
}

function validateRunnerRequest(request) {
  fields(
    request,
    ['schema', 'side', 'scenarios', 'slots', 'bindings', 'driver'],
    ['schema', 'side', 'scenarios', 'slots', 'bindings', 'driver'],
    extensionName,
  );
  requireThat(request.schema === 'urn:ata-protocol:schema:runner-request:0', 'invalid runner-request schema');
  requireThat(['original', 'target'].includes(request.side), 'invalid side');
  requireThat(Array.isArray(request.scenarios), 'scenarios must be an array');
  for (const scenario of request.scenarios) {
    fields(scenario, ['scenario_id', 'body'], ['scenario_id', 'body'], extensionName);
    requireThat(isDigest(scenario.scenario_id), 'invalid scenario_id');
    requireThat(isObject(scenario.body), 'scenario body must be an object');
  }
  requireThat(isObject(request.slots), 'slots must be an object');
  validateBindings(request.bindings);
  fields(
    request.driver,
    ['name', 'version', 'execution', 'command', 'cwd', 'root', 'slots', 'bindings'],
    ['name', 'version', 'execution', 'command', 'cwd', 'root', 'slots', 'bindings'],
    extensionName,
  );
  requireThat(isString(request.driver.name) && namePattern.test(request.driver.name), 'invalid driver name');
  requireThat(isString(request.driver.version) && request.driver.version.length > 0, 'invalid driver version');
  requireThat(
    ['batch', 'sequence'].includes(request.driver.execution) || extensionName(request.driver.execution),
    'invalid driver execution',
  );
  requireThat(
    Array.isArray(request.driver.command)
      && request.driver.command.length > 0
      && request.driver.command.every((arg) => isString(arg) && arg.length > 0),
    'driver command must be a non-empty string array',
  );
  requireThat(isString(request.driver.cwd) && request.driver.cwd.length > 0, 'invalid driver cwd');
  requireThat(isString(request.driver.root) && request.driver.root.length > 0, 'invalid driver root');
  requireThat(isObject(request.driver.slots), 'driver slots must be an object');
  validateBindings(request.driver.bindings);
}

function validateRunnerReply(reply, assigned) {
  requireThat(isObject(reply), 'reply must be an object');
  const hasOk = own(reply, 'ok');
  const hasError = own(reply, 'error');
  requireThat(hasOk !== hasError && Object.keys(reply).length === 1, 'reply must have exactly one of ok or error');
  if (hasError) {
    fields(reply.error, ['code', 'message']);
    requireThat(isString(reply.error.code) && reply.error.code.length > 0, 'invalid error code');
    requireThat(isString(reply.error.message) && reply.error.message.length > 0, 'invalid error message');
    return;
  }
  fields(reply.ok, ['observations', 'failures'], ['observations', 'failures'], extensionName);
  requireThat(Array.isArray(reply.ok.observations), 'observations must be an array');
  requireThat(Array.isArray(reply.ok.failures), 'failures must be an array');
  const assignedSet = new Set(assigned);
  const failed = new Set();
  for (const failure of reply.ok.failures) {
    fields(failure, ['scenario_id', 'reason'], ['scenario_id', 'reason'], extensionName);
    requireThat(isDigest(failure.scenario_id), 'invalid failure scenario_id');
    requireThat(isString(failure.reason) && failure.reason.length > 0, 'invalid failure reason');
    requireThat(assignedSet.has(failure.scenario_id), 'unassigned failure scenario_id');
    requireThat(!failed.has(failure.scenario_id), 'duplicate failure scenario_id');
    failed.add(failure.scenario_id);
  }
  for (const obs of reply.ok.observations) {
    fields(obs, ['schema', 'scenario_id', 'point', 'observation'], ['schema', 'scenario_id', 'point', 'observation'], extensionName);
    requireThat(obs.schema === 'urn:ata-protocol:schema:scenario:0', 'invalid observation schema');
    requireThat(isDigest(obs.scenario_id), 'invalid observation scenario_id');
    requireThat(isString(obs.point) && namePattern.test(obs.point), 'invalid observation point');
    requireThat(isObject(obs.observation), 'observation must be an object');
    requireThat(!failed.has(obs.scenario_id), 'scenario has both observations and failure');
  }
}

const fixtures = loadFixtures('runner', 'requests', 'replies');
for (const vector of fixtures.requests) {
  test(`runner request: ${vector.name}`, () => {
    const parsed = plain(parse(JSON.stringify(vector.request)));
    if (vector.valid) {
      validateRunnerRequest(parsed);
    } else {
      assert.throws(() => validateRunnerRequest(parsed), TypeError);
    }
  });
}

for (const vector of fixtures.replies) {
  test(`runner reply: ${vector.name}`, () => {
    const parsed = plain(parse(JSON.stringify(vector.reply)));
    if (vector.valid) {
      validateRunnerReply(parsed, vector.assigned);
    } else {
      assert.throws(() => validateRunnerReply(parsed, vector.assigned), TypeError);
    }
  });
}
