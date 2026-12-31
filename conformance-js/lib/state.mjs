import { createHmac, timingSafeEqual } from 'node:crypto';
import { digestText, isDigest } from './digest.mjs';
import { canonicalJSON, fields, isBoolean, isObject, isString, own, parse, plain, requireThat, unique } from './json.mjs';

const sessionVersion = 'urn:ata-protocol:schema:session:1';
const namePattern = /^[a-z0-9][a-z0-9._-]*(?![\s\S])/u;
const isName = (value) => isString(value) && namePattern.test(value);
const seqNumber = (value) => Number.isSafeInteger(value) && value >= 1;
const proposal = (value) => isString(value) && /^p-[1-9][0-9]*(?![\s\S])/u.test(value);
const signature = (value) => isString(value) && /^hmac-sha256:[0-9a-f]{64}(?![\s\S])/u.test(value);
const isPathPart = (part) => part !== '' && part !== '..' && !/[\\:\u0000/]/u.test(part);
const recoveryReasons = ['unknown-key', 'rollback', 'fork'];

// The proposal actions that take effect under each decision mode without the user.
const coveredActions = {
  ask: [],
  auto: ['set-contract'],
  skip: ['re-record', 'remove-inputs', 'set-contract', 'set-policy'],
};
const isMode = (value) => isString(value) && own(coveredActions, value);
const covers = (mode, action) => isMode(mode) && coveredActions[mode].includes(action);

function session(record) {
  fields(record, ['schema', 'project_id', 'target', 'workspace'],
    ['schema', 'project_id', 'manifest_name', 'manifest', 'target', 'source', 'snapshot', 'workspace']);
  requireThat(record.schema === sessionVersion && isString(record.project_id)
    && /^[a-f0-9]{32}(?![\s\S])/u.test(record.project_id), 'invalid session identity');
  requireThat(own(record, 'manifest_name') !== own(record, 'manifest'), 'session must specify exactly one of manifest_name or manifest');
  if (own(record, 'manifest_name')) requireThat(isName(record.manifest_name), 'invalid manifest_name');
  if (own(record, 'manifest')) {
    requireThat(isString(record.manifest) && record.manifest.split('/').every(isPathPart), 'invalid manifest path');
  }
  requireThat(isName(record.target), 'invalid target name');
  if (own(record, 'source')) requireThat(isName(record.source), 'invalid source name');
  if (own(record, 'snapshot')) requireThat(isBoolean(record.snapshot), 'invalid snapshot flag');
  requireThat(isString(record.workspace), 'invalid workspace path');
  const parts = record.workspace.split('/');
  requireThat(parts.every(isPathPart) && parts.find((part) => part !== '.') !== '.ata', 'invalid workspace path');
}

function head(record) {
  fields(record, ['seq', 'digest']);
  requireThat(seqNumber(record.seq) && isDigest(record.digest), 'invalid state head');
}

function timestamp(value) {
  const match = isString(value) && /^(\d{4})-(\d\d)-(\d\d)[Tt](\d\d):(\d\d):(\d\d)(?:\.\d+)?(?:[Zz]|\+00:00)(?![\s\S])/u.exec(value);
  if (!match) return false;
  const [year, month, day, hour, minute, second] = match.slice(1).map(Number);
  const leapYear = year % 4 === 0 && (year % 100 !== 0 || year % 400 === 0);
  const lastDay = [31, leapYear ? 29 : 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31][month - 1];
  return day >= 1 && day <= lastDay && hour <= 23 && minute <= 59
    && (second <= 59 || (second === 60 && hour === 23 && minute === 59
      && day === lastDay && (month === 6 || month === 12)));
}

function log(record) {
  requireThat(isObject(record), 'expected log event');
  const envelope = ['seq', 'prev_digest', 'event', 'sig', 'at'];
  function members(required, optional = []) {
    const keys = [...envelope, ...required];
    fields(record, keys, [...keys, ...optional]);
  }
  requireThat(seqNumber(record.seq) && (record.seq === 1 ? record.prev_digest === null : isDigest(record.prev_digest))
    && signature(record.sig) && timestamp(record.at), 'invalid log event envelope');
  switch (record.event) {
    case 'discover':
      members(['units']);
      requireThat(Array.isArray(record.units), 'invalid discovery units');
      for (const unit of record.units) {
        if (isString(unit)) {
          requireThat(unit.length > 0, 'invalid discovery unit');
        } else {
          fields(unit, ['id', 'source']);
          requireThat(isString(unit.id) && unit.id.length > 0 && isName(unit.source), 'invalid discovery unit');
        }
      }
      unique(record.units.map((unit) => (isString(unit) ? unit : unit.id)), 'duplicate discovery unit');
      break;
    case 'record':
      members(['baselines']);
      requireThat(Array.isArray(record.baselines) && record.baselines.length > 0, 'expected baseline batch');
      for (const entry of record.baselines) {
        fields(entry, ['unit', 'baseline_digest'], ['unit', 'source', 'baseline_digest', 'approval', 'extends', 'added']);
        requireThat(isString(entry.unit) && isDigest(entry.baseline_digest)
          && (!own(entry, 'source') || isName(entry.source))
          && (!own(entry, 'approval') || proposal(entry.approval))
          && (!own(entry, 'extends')
            || entry.extends === null || (!own(entry, 'approval') && isDigest(entry.extends)))
          && own(entry, 'extends') === own(entry, 'added')
          && (!own(entry, 'added') || (Array.isArray(entry.added) && entry.added.length > 0
            && entry.added.every(isDigest))),
          'invalid baseline entry');
        if (own(entry, 'added')) unique(entry.added, 'duplicate added scenario');
      }
      unique(record.baselines.map(({ unit }) => unit), 'duplicate baseline unit');
      break;
    case 'propose': {
      const base = ['id', 'unit', 'reason', 'action'];
      requireThat(proposal(record.id) && isString(record.unit) && isString(record.reason), 'invalid proposal');
      if (record.action === 're-record') {
        members([...base, 'candidate_digest', 'replaces']);
        requireThat(isDigest(record.candidate_digest) && (record.replaces === null || seqNumber(record.replaces)),
          'invalid re-record proposal');
      } else if (record.action === 'remove-inputs') {
        members([...base, 'scenario_ids', 'root']);
        const ids = record.scenario_ids;
        requireThat(Array.isArray(ids) && ids.length > 0
          && ids.every((id, i) => isDigest(id) && (i === 0 || ids[i - 1] < id))
          && seqNumber(record.root), 'invalid remove-inputs proposal');
      } else if (record.action === 'set-contract') {
        members([...base, 'contract_digest', 'prior_contract_digest']);
        requireThat(isDigest(record.contract_digest)
          && (record.prior_contract_digest === null || isDigest(record.prior_contract_digest)),
          'invalid set-contract proposal');
      } else if (record.action === 'set-policy') {
        members([...base, 'policy_digest', 'prior_policy_digest']);
        requireThat(isDigest(record.policy_digest)
          && (record.prior_policy_digest === null || isDigest(record.prior_policy_digest)),
          'invalid set-policy proposal');
      } else {
        throw new TypeError('unknown proposal action');
      }
      break;
    }
    case 'approve': case 'reject':
      members(['proposal', 'proposal_digest'], record.event === 'approve' ? ['mode'] : []);
      requireThat(proposal(record.proposal) && isDigest(record.proposal_digest)
        && (!own(record, 'mode') || (isMode(record.mode) && record.mode !== 'ask')), 'invalid decision');
      break;
    case 'mode':
      members(['mode']);
      requireThat(isMode(record.mode), 'invalid decision mode');
      break;
    case 'gate': {
      const commonProof = ['target_revision', 'plan_digest', 'observations_digest', 'report_digest'];
      const baselineProof = ['baseline_digest', 'original_revision'];
      const base = ['unit', 'passed', 'inputs_digest', 'counts', 'reasons'];
      if (record.passed) {
        if (own(record, 'baseline_digest') || own(record, 'original_revision')) {
          members([...base, ...baselineProof, ...commonProof], ['contract_digest', 'policy_digest', 'revealed_digest', 'forced']);
        } else {
          members([...base, ...commonProof, 'contract_digest'], ['policy_digest', 'revealed_digest', 'forced']);
        }
      } else {
        members(base, [...baselineProof, ...commonProof, 'contract_digest', 'policy_digest', 'revealed_digest', 'forced']);
      }
      requireThat(isString(record.unit) && isBoolean(record.passed) && isDigest(record.inputs_digest)
        && isObject(record.counts) && Array.isArray(record.reasons) && record.reasons.every(isString)
        && record.passed === (record.reasons.length === 0)
        && (!own(record, 'forced') || record.forced === true), 'invalid gate result');
      for (const [key, count] of Object.entries(record.counts)) {
        requireThat(['match', 'differs-as-allowed', 'excluded', 'meets-new-expectation', 'meets-requirement', 'mismatch', 'missing', 'not-run'].includes(key)
          && Number.isSafeInteger(count) && count >= 0, 'invalid gate count');
      }
      for (const key of ['baseline_digest', 'plan_digest', 'observations_digest', 'report_digest', 'contract_digest', 'policy_digest', 'revealed_digest']) {
        requireThat(!own(record, key) || isDigest(record[key]), `invalid ${key} digest`);
      }
      for (const key of ['original_revision', 'target_revision']) {
        requireThat(!own(record, key) || isString(record[key]), `invalid ${key}`);
      }
      break;
    }
    case 'rerun-refused':
      members(['unit', 'mode']);
      requireThat(isString(record.unit) && record.mode === 'ask', 'invalid rerun-refused event');
      break;
    case 'recover':
      members(['reason', 'replaces']);
      requireThat(recoveryReasons.includes(record.reason), 'invalid recovery reason');
      if (record.replaces !== null) head(record.replaces);
      break;
    case 'snapshot':
      members(['snapshot_digest', 'replaces']);
      requireThat(isDigest(record.snapshot_digest)
        && (record.replaces === null || isDigest(record.replaces)), 'invalid snapshot event');
      break;
    case 'reproduce':
      members(['unit', 'baseline_digest', 'original_revision', 'original_observations_digest'], ['fingerprints_digest']);
      requireThat(isString(record.unit)
        && isDigest(record.baseline_digest)
        && isString(record.original_revision) && record.original_revision.length >= 1
        && isDigest(record.original_observations_digest)
        && (!own(record, 'fingerprints_digest') || isDigest(record.fingerprints_digest)),
        'invalid reproduce event');
      break;
    default: throw new TypeError('unknown log event');
  }
}

// The `decisions` member of a gate report, a gate response or a unit's status.
export function decisions(record) {
  fields(record, ['mode', 'mode_changes', 'accepted', 'undecided'],
    ['mode', 'mode_changes', 'recovered', 'accepted', 'undecided', 'differences']);
  requireThat(Array.isArray(record.mode_changes), 'invalid mode changes');
  for (const change of record.mode_changes) {
    fields(change, ['at', 'mode']);
    requireThat(timestamp(change.at) && isMode(change.mode), 'invalid mode change');
  }
  requireThat(record.mode === (record.mode_changes.at(-1)?.mode ?? 'ask'), 'the mode is not the one set last');
  requireThat(!own(record, 'recovered') || recoveryReasons.includes(record.recovered), 'invalid recovery reason');
  const entry = (item, required, optional = []) => {
    const all = item.action === 're-record' ? required : [...required, 'changes'];
    fields(item, all, [...all, ...optional]);
    requireThat(proposal(item.proposal) && coveredActions.skip.includes(item.action) && isString(item.reason)
      && (!own(item, 'changes') || (Array.isArray(item.changes)
        && item.changes.every((line) => isString(line) && line.length > 0))), 'invalid listed proposal');
  };
  requireThat(Array.isArray(record.accepted) && Array.isArray(record.undecided), 'invalid proposal lists');
  for (const item of record.accepted) {
    entry(item, ['proposal', 'action', 'accepted_by', 'at', 'reason']);
    requireThat(timestamp(item.at) && (item.accepted_by === 'user' || (covers(item.accepted_by, item.action)
      && record.mode_changes.some(({ mode }) => mode === item.accepted_by))), 'invalid acceptance');
  }
  for (const item of record.undecided) entry(item, ['proposal', 'action', 'reason'], ['rejected_before']);
  const listed = [...record.accepted, ...record.undecided].map((item) => item.proposal);
  unique(listed, 'proposal listed twice');
  for (const item of record.undecided.filter((undecided) => own(undecided, 'rejected_before'))) {
    requireThat(proposal(item.rejected_before) && !listed.includes(item.rejected_before), 'invalid rejected proposal');
  }
  if (own(record, 'differences')) {
    fields(record.differences, [], ['user', 'auto', 'skip', 'tool']);
    requireThat(Object.values(record.differences).every(seqNumber), 'invalid difference count');
  }
}

export function readState(format, text) {
  const record = plain(parse(text));
  switch (format) {
    case 'session': session(record); break;
    case 'head': head(record); break;
    case 'log': log(record); break;
    case 'decisions': decisions(record); break;
    default: throw new TypeError('unknown state format');
  }
  return record;
}

export const writeState = canonicalJSON;

export function signingText({ sig, ...body }) {
  return canonicalJSON(body);
}

export function sign(record, key) {
  requireThat(key.length === 32, 'state key must have 32 bytes');
  return `hmac-sha256:${createHmac('sha256', key).update(signingText(record), 'utf8').digest('hex')}`;
}

function verifies(record, key) {
  return timingSafeEqual(Buffer.from(record.sig), Buffer.from(sign(record, key)));
}

function samePin(a, b) {
  if (a === null || b === null) return a === b;
  return a.seq === b.seq && a.digest === b.digest;
}

// The decision mode in force after these authenticated events, or null when an approval names a
// mode that was not in force or does not cover its proposal.
function modeAfter(events) {
  let mode = 'ask';
  const actions = new Map();
  for (const event of events) {
    if (event.event === 'mode') {
      mode = event.mode;
    } else if (event.event === 'propose') {
      actions.set(event.id, event.action);
    } else if (event.event === 'approve' && own(event, 'mode')
      && (event.mode !== mode || !covers(mode, actions.get(event.proposal)))) {
      return null;
    }
  }
  return mode;
}

// The chain consists only of complete LF-terminated records. A partial tail is not committed.
export function readChain(text, key, pin) {
  const events = [];
  const digests = [];
  const proposals = new Set();
  let previous = null;
  let cursor = 0;
  for (let end = text.indexOf('\n', cursor); end !== -1; end = text.indexOf('\n', cursor)) {
    let event;
    try {
      event = readState('log', text.slice(cursor, end));
    } catch (error) {
      if (!(error instanceof TypeError)) throw error;
      return { error: 'invalid_state_file' };
    }
    if (event.seq !== events.length + 1 || event.prev_digest !== previous) return { error: 'invalid_state_file' };
    if (event.event === 'propose') {
      if (proposals.has(event.id)) return { error: 'invalid_state_file' };
      proposals.add(event.id);
    }
    previous = digestText(writeState(event));
    events.push(event);
    digests.push(previous);
    cursor = end + 1;
  }
  const untrusted = (recovery) => ({ trusted_from: null, recovery, mode: 'ask' });
  if (key === null) return untrusted('unknown-key');

  // A valid recover already covered by the pin can start an authenticated suffix.
  // For a recover that would advance the pin, require the exact replaced pin.
  let recoveryIndex = -1;
  for (let i = events.length - 1; i >= 0; i--) {
    const event = events[i];
    if (event.event === 'recover' && (event.seq <= (pin?.seq ?? 0) || samePin(event.replaces, pin))
      && verifies(event, key)) {
      recoveryIndex = i;
      break;
    }
  }
  const start = Math.max(0, recoveryIndex);
  if (recoveryIndex < 0 && events.length > 0 && !verifies(events[0], key)) return untrusted('unknown-key');
  for (let i = start + 1; i < events.length; i++) {
    const event = events[i];
    if (!verifies(event, key) || (event.event === 'recover' && event.seq > (pin?.seq ?? 0))) {
      return { error: 'invalid_state_file' };
    }
  }
  const recover = events[recoveryIndex];
  if (pin !== null && !(recover && samePin(recover.replaces, pin))) {
    if (pin.seq > events.length) return untrusted('rollback');
    if (digests[pin.seq - 1] !== pin.digest) return untrusted('fork');
  }
  const mode = modeAfter(events.slice(start));
  if (mode === null) return { error: 'invalid_state_file' };
  return { trusted_from: start + 1, recovery: recover?.reason ?? null, mode };
}
