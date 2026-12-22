// node --test: prompt submission safety (persist-before-fetch, same-id retry,
// no automatic resubmission, clearing only on native "submitted").
import test from 'node:test';
import assert from 'node:assert/strict';
import { FakeClock, FakeFetch, LogStorage, flush, response, staticUrl } from './fakes.mjs';

const { createApi, createTokenStore, safeStorage, MemoryStorage, KEYS } = await import(staticUrl('api.js'));
const { createSubmissions, classifyPromptResult, classifyDiscardResult, targetKey, UNKNOWN_TEXT, DISCARDED_TEXT } = await import(staticUrl('submission.js'));

const A = { id: 'live:local:7', kind: 'codex', session_id: 'conv-1' };
const A2 = { id: 'live:local:7', kind: 'codex', session_id: 'conv-2' };

function setup({ fail = null, storage: existing = null } = {}) {
  const log = [];
  const clock = new FakeClock();
  const session = existing || new LogStorage(log, { fail });
  session.log = log;
  const tokens = createTokenStore({ local: safeStorage(() => new MemoryStorage()), session: safeStorage(() => new MemoryStorage()) });
  tokens.set('yzw1_t', false);
  const fetch = new FakeFetch(log);
  const api = createApi({ fetch: fetch.fetch, tokens, now: clock.now, setTimeout: clock.setTimeout, clearTimeout: clock.clearTimeout });
  let n = 0;
  const subs = createSubmissions({ storage: safeStorage(() => session), api, uuid: () => `uuid-${++n}`, now: clock.now });
  return { log, clock, session, fetch, api, subs };
}

const ok = (outcome, submission_id, extra = {}) => response(200, { response: { outcome, submission_id, acknowledged: true, ...extra } });

test('scoped peers with the same conversation retain isolated recovery records after reload', () => {
  const { subs, session } = setup();
  const peer = { ...A, id: `peer-detail:v1:${'a'.repeat(64)}` };
  const replacement = { ...peer, id: `peer-detail:v1:${'b'.repeat(64)}` };
  subs.setDraft(A, 'old unscoped record');
  subs.setDraft(peer, 'peer text');
  subs.setDraft(replacement, 'other peer text');
  const reloaded = setup({ storage: session }).subs;
  assert.deepEqual(reloaded.staleRecords(peer.id).map(({ draft }) => draft), ['peer text']);
  assert.deepEqual(reloaded.staleRecords(replacement.id).map(({ draft }) => draft), ['other peer text']);
  reloaded.discardUnavailable(peer, 'draft');
  assert.deepEqual(reloaded.staleRecords(peer.id), []);
  assert.equal(reloaded.get(replacement).draft, 'other peer text');
  assert.equal(reloaded.get(A).draft, 'old unscoped record');
});

test('a scoped retry-time snapshot miss preserves the frozen attempt and independent edit', async () => {
  const peer = { ...A, id: `peer-detail:v1:${'a'.repeat(64)}` };
  const { subs, fetch, session } = setup();
  subs.setDraft(peer, 'original text');
  const lost = fetch.hold();
  const first = subs.send(peer);
  lost.reject(new TypeError('lost response'));
  await first;
  subs.setDraft(peer, 'edited text');
  const miss = fetch.hold();
  const retry = subs.retry(peer);
  miss.resolve(response(409, { error: { code: 'target_changed', message: 'Agent disappeared or changed identity' } }));
  assert.equal((await retry).classification.verificationLost, true);
  const again = setup({ storage: session });
  assert.equal(again.subs.view(peer).state, 'unknown');
  assert.equal(again.subs.get(peer).draft, 'edited text');
  assert.equal(again.fetch.calls.length, 0);
  const matched = again.fetch.hold();
  const resent = again.subs.retry(peer);
  matched.resolve(ok('submitted', 'uuid-1'));
  await resent;
  assert.deepEqual([fetch.calls[0].body, fetch.calls[1].body], [again.fetch.calls[0].body, again.fetch.calls[0].body]);
  assert.equal(again.subs.get(peer).draft, 'edited text');
});

test('legacy HTTP 409 recovery requires verification of the same scoped pending record', async () => {
  const peer = { ...A, id: `peer-detail:v1:${'a'.repeat(64)}` };
  const other = { ...peer, id: `peer-detail:v1:${'b'.repeat(64)}` };
  const { subs, fetch, session } = setup();
  subs.setDraft(peer, 'saved');
  const conflict = fetch.hold();
  const send = subs.send(peer);
  conflict.resolve(response(409, { error: { code: 'target_changed' } }));
  await send;
  const again = setup({ storage: session }).subs;
  again.restoreVerifiedRetry(other);
  assert.equal(again.view(peer).state, 'incompatible');
  const key = targetKey(peer);
  const saved = JSON.parse(session.map.get(key));
  session.map.set(key, JSON.stringify({ ...saved, incompatible: { ...saved.incompatible, replacement: other } }));
  const replaced = setup({ storage: session }).subs;
  replaced.restoreVerifiedRetry(peer);
  assert.equal(replaced.view(peer).state, 'incompatible');
  session.map.set(key, JSON.stringify(saved));
  const returned = setup({ storage: session }).subs;
  returned.restoreVerifiedRetry(peer);
  assert.equal(returned.view(peer).state, 'unknown');
  assert.equal(returned.view(peer).submission_id, 'uuid-1');
});

test('scoped discard changes only the chosen text and protects a sending attempt', async () => {
  const peer = { ...A, id: `peer-detail:v1:${'c'.repeat(64)}` };
  for (const field of ['draft', 'attempt', 'shared']) {
    const { subs, fetch, session } = setup();
    subs.setDraft(peer, 'attempt text');
    const lost = fetch.hold();
    const send = subs.send(peer);
    subs.discardUnavailable(peer, 'shared');
    assert.equal(subs.view(peer).state, 'sending');
    lost.reject(new TypeError('lost response'));
    await send;
    if (field !== 'shared') subs.setDraft(peer, 'edited text');
    subs.discardUnavailable(peer, field);
    const again = setup({ storage: session }).subs.get(peer);
    assert.equal(again.draft, field === 'attempt' ? 'edited text' : '');
    assert.equal(again.pending?.text, field === 'draft' ? 'attempt text' : undefined);
    assert.equal(again.pending?.submission_id, field === 'draft' ? 'uuid-1' : undefined);
    assert.equal(fetch.calls.length, 1);
  }
});

test('persists the safety record before the prompt fetch, with the exact body', async () => {
  const { log, session, fetch, subs } = setup();
  subs.setDraft(A, 'hello\nworld');
  const held = fetch.hold();
  const sending = subs.send(A);
  await flush();
  const key = targetKey(A);
  const lastWrite = log.map((e, i) => [e, i]).filter(([e]) => e[0] === 'set' && e[1] === key).pop()[1];
  const fetchAt = log.findIndex((e) => e[0] === 'fetch');
  assert.ok(lastWrite < fetchAt, 'storage write precedes fetch');
  const stored = JSON.parse(session.map.get(key));
  assert.deepEqual(stored.target, A);
  assert.deepEqual(stored.pending && [stored.pending.submission_id, stored.pending.text, stored.pending.state], ['uuid-1', 'hello\nworld', 'sending']);
  assert.equal(fetch.calls.length, 1);
  assert.equal(fetch.calls[0].url, '/api/agent/prompt');
  assert.deepEqual(fetch.calls[0].body, { agent: A, submission_id: 'uuid-1', text: 'hello\nworld' });
  assert.equal(subs.view(A).state, 'sending');
  // A second Send while pending is refused without a request.
  assert.equal((await subs.send(A)).ok, false);
  held.resolve(ok('submitted', 'uuid-1'));
  await sending;
  assert.equal(fetch.calls.length, 1);
  assert.equal(subs.view(A).state, 'idle');
  assert.equal(subs.get(A).draft, '');
  assert.equal(session.map.has(key), false);
});

test('persistence failure blocks Send and keeps the draft in memory', async () => {
  const { fetch, subs } = setup({ fail: 'quota' });
  const d = subs.setDraft(A, 'keep me');
  assert.equal(d.ok, false);
  assert.equal(subs.persistenceProblem(A), 'quota');
  const r = await subs.send(A);
  assert.equal(r.ok, false);
  assert.equal(r.persistence, true);
  assert.equal(fetch.calls.length, 0);
  assert.equal(subs.get(A).draft, 'keep me');
  assert.equal(subs.get(A).pending, null);
  // Read-back mismatch (silent storage) also blocks.
  const silent = setup({ storage: new LogStorage([], { readback: false }) });
  silent.subs.setDraft(A, 'x');
  assert.equal((await silent.subs.send(A)).ok, false);
  assert.equal(silent.fetch.calls.length, 0);
});

test('only "submitted" with the matching id clears; 2xx/acknowledged/started never do', async () => {
  for (const [label, reply] of [
    ['ok outcome', ok('ok', 'uuid-1')],
    ['completed', ok('completed', 'uuid-1')],
    ['started failure', ok('failed', 'uuid-1', { prompt_delivery: 'started' })],
    ['missing delivery', ok('failed', 'uuid-1')],
    ['timed out', ok('timed_out', 'uuid-1', { prompt_delivery: 'started' })],
    ['other id', ok('submitted', 'uuid-other')],
    ['malformed', response(200, { nope: true })],
    ['not json', response(200, 'garbage')],
    ['504', response(504, { error: { code: 'timeout' } })],
    ['502', response(502, { error: { code: 'plugin_failed' } })],
    ['network', new TypeError('down')],
  ]) {
    const { fetch, subs } = setup();
    subs.setDraft(A, 'text');
    fetch.push(reply);
    await subs.send(A);
    const v = subs.view(A);
    assert.equal(v.state, 'unknown', label);
    assert.ok(v.message.startsWith(UNKNOWN_TEXT), label);
    assert.equal(v.submission_id, 'uuid-1', label);
    assert.equal(v.text, 'text', label);
    assert.equal(fetch.calls.length, 1, `${label}: no automatic retry`);
  }
});

test('abort/timeout of a prompt is uncertain, and retry reuses the same id and text', async () => {
  const { fetch, subs, clock } = setup();
  subs.setDraft(A, 'once');
  fetch.hold();
  const p = subs.send(A);
  await flush();
  await clock.advance(45000);
  await p;
  assert.equal(subs.view(A).state, 'unknown');
  // Editing creates a separate draft; the pending attempt is immutable.
  subs.setDraft(A, 'once, edited');
  assert.equal(subs.get(A).pending.text, 'once');
  fetch.push(ok('submitted', 'uuid-1'));
  await subs.retry(A);
  assert.equal(fetch.calls.length, 2);
  assert.deepEqual(fetch.calls[1].body, fetch.calls[0].body);
  assert.deepEqual(fetch.calls[1].body, { agent: A, submission_id: 'uuid-1', text: 'once' });
  // Submitted clears the attempt but not text edited since.
  assert.equal(subs.view(A).state, 'idle');
  assert.equal(subs.get(A).draft, 'once, edited');
});

test('definite failures keep the draft and allow an explicit new attempt with a new id', async () => {
  for (const reply of [
    ok('rejected', 'uuid-1', { message: 'Agent is not waiting for input' }),
    ok('failed', 'uuid-1', { prompt_delivery: 'not_sent', message: 'busy' }),
    response(400, { error: { code: 'invalid', message: 'text must be nonblank' } }),
    response(429, { error: { code: 'rate_limited' } }, { 'Retry-After': '3' }),
  ]) {
    const { fetch, subs } = setup();
    subs.setDraft(A, 'again');
    fetch.push(reply);
    await subs.send(A);
    assert.equal(subs.view(A).state, 'failed');
    assert.equal(subs.get(A).draft, 'again');
    fetch.push(ok('submitted', 'uuid-2'));
    await subs.send(A);
    assert.equal(fetch.calls[1].body.submission_id, 'uuid-2');
    assert.equal(subs.view(A).state, 'idle');
  }
});

test('rehydration after reload never auto-submits; sending becomes unknown', async () => {
  const first = setup();
  first.subs.setDraft(A, 'survive');
  first.fetch.hold();
  first.subs.send(A); // page "dies" mid-flight
  await flush();
  const stored = first.session;
  const second = setup({ storage: stored });
  const v = second.subs.view(A);
  assert.equal(v.state, 'unknown');
  assert.equal(v.submission_id, 'uuid-1');
  assert.equal(v.text, 'survive');
  await flush();
  assert.equal(second.fetch.calls.length, 0, 'no automatic resubmission');
  assert.equal(JSON.parse(stored.map.get(targetKey(A))).pending.state, 'unknown');
  second.fetch.push(ok('submitted', 'uuid-1'));
  await second.subs.retry(A);
  assert.equal(second.fetch.calls[0].body.submission_id, 'uuid-1');
});

test('corrupt or foreign records are dropped, not sent', async () => {
  const s = new LogStorage([]);
  s.map.set(targetKey(A), '{not json');
  const { subs, fetch } = setup({ storage: s });
  assert.equal(subs.view(A).state, 'idle');
  assert.equal(s.map.has(targetKey(A)), false);
  s.map.set(targetKey(A), JSON.stringify({ v: 1, target: A2, draft: 'x', pending: { submission_id: 'z', text: 'x', state: 'unknown' } }));
  const again = setup({ storage: s });
  assert.equal(again.subs.view(A).state, 'idle');
  assert.equal(fetch.calls.length + again.fetch.calls.length, 0);
});

test('409 and target outcomes disable the original attempt; adopting needs a user decision', async () => {
  const { fetch, subs } = setup();
  subs.setDraft(A, 'for conv-1');
  fetch.push(response(409, { error: { code: 'target_changed', message: 'Agent disappeared or changed identity' } }));
  await subs.send(A);
  assert.equal(subs.view(A).state, 'incompatible');
  assert.equal(subs.sendProblem(A), 'This draft belongs to a previous agent identity.');
  assert.equal((await subs.send(A)).ok, false);
  assert.equal((await subs.retry(A)).ok, false);
  assert.equal(fetch.calls.length, 1);
  // The stale record is discoverable for the same pane id, not for the current identity.
  assert.deepEqual(subs.staleRecords(A.id, A2).map((r) => r.target), [A]);
  assert.deepEqual(subs.staleRecords(A.id, A), []);
  const fresh = subs.adopt(A, A2);
  assert.equal(fresh.draft, 'for conv-1');
  assert.equal(subs.get(A).pending.submission_id, 'uuid-1', 'original record kept');
  assert.equal(subs.get(A).pending.text, 'for conv-1');
  fetch.push(ok('submitted', 'uuid-2'));
  await subs.send(A2);
  assert.deepEqual(fetch.calls[1].body, { agent: A2, submission_id: 'uuid-2', text: 'for conv-1' });
  subs.discard(A);
  assert.deepEqual(subs.staleRecords(A.id, A2), []);

  const outcome = setup();
  outcome.subs.setDraft(A, 'x');
  outcome.fetch.push(ok('target_changed', 'uuid-1', { prompt_delivery: 'not_sent' }));
  await outcome.subs.send(A);
  assert.equal(outcome.subs.view(A).state, 'incompatible');
});

test('retarget while a prompt is in flight: replacement never receives it', async () => {
  const { fetch, subs } = setup();
  subs.setDraft(A, 'racing');
  const held = fetch.hold();
  const p = subs.send(A);
  await flush();
  subs.markIncompatible(A, { replacement: A2, reason: 'The agent started a new conversation.' });
  held.resolve(ok('timed_out', 'uuid-1', { prompt_delivery: 'started' }));
  await p;
  const v = subs.view(A);
  assert.equal(v.state, 'incompatible');
  assert.equal(subs.get(A).pending.submission_id, 'uuid-1');
  assert.equal(subs.get(A2).draft, '');
  assert.equal(fetch.calls.length, 1);
  assert.equal(subs.sendProblem(A2), 'Write a prompt first.');
});

test('reopening a disabled record keeps the text and needs a new explicit Send', async () => {
  const { fetch, subs } = setup();
  subs.setDraft(A, 'after retarget');
  fetch.push(ok('timed_out', 'uuid-1'));
  await subs.send(A);
  subs.markIncompatible(A, { reason: 'The agent moved to a new run.' });
  assert.equal(subs.view(A).state, 'incompatible');
  subs.setDraft(A, '');
  subs.reopen(A);
  assert.equal(subs.view(A).state, 'idle');
  assert.equal(subs.get(A).draft, 'after retarget');
  assert.equal(fetch.calls.length, 1, 'reopen never sends');
  fetch.push(ok('submitted', 'uuid-2'));
  await subs.send(A);
  assert.equal(fetch.calls[1].body.submission_id, 'uuid-2');
});

test('late replies for a discarded attempt are ignored', async () => {
  const { fetch, subs } = setup();
  subs.setDraft(A, 'late');
  const held = fetch.hold();
  const p = subs.send(A);
  await flush();
  subs.discard(A);
  held.resolve(ok('submitted', 'uuid-1'));
  const r = await p;
  assert.equal(r.stale, true);
  assert.equal(subs.get(A).draft, 'late');
  assert.equal(subs.view(A).state, 'idle');
});

test('auth loss during sending is uncertain and keeps identity', async () => {
  const { fetch, subs } = setup();
  subs.setDraft(A, 'auth');
  fetch.push(response(401, { error: { code: 'unauthenticated' } }));
  await subs.send(A);
  const v = subs.view(A);
  assert.equal(v.state, 'unknown');
  assert.equal(v.submission_id, 'uuid-1');
});

test('prompt validation mirrors native rules without a request', async () => {
  const { fetch, subs } = setup();
  subs.setDraft(A, '   ');
  assert.equal((await subs.send(A)).ok, false);
  subs.setDraft(A, 'bell\u0007');
  assert.equal((await subs.send(A)).ok, false);
  subs.setDraft(A, 'x'.repeat(32769));
  assert.equal((await subs.send(A)).ok, false);
  subs.setDraft(A, 'fine');
  assert.equal((await subs.send(A, { canPrompt: false, reason: 'Agent has no conversation ID' })).reason, 'Agent has no conversation ID');
  assert.equal(fetch.calls.length, 0);
  assert.equal(classifyPromptResult({ ok: true, data: { response: { outcome: 'submitted', submission_id: 'a' } } }, 'a').state, 'submitted');
  assert.equal(KEYS.submissionPrefix, 'yinz.web.v1.submission:');
});

test('command delivery returns the composer to idle and preserves edits made while sending', async () => {
  const { subs, fetch } = setup();
  subs.setDraft(A, '/custom:review arguments\nmore');
  const held = fetch.hold();
  const sending = subs.send(A);
  await flush();
  assert.equal(fetch.calls[0].body.text, '/custom:review arguments\nmore');
  subs.setDraft(A, 'next prompt');
  held.resolve(ok('command_sent', 'uuid-1', { acknowledged: false, message: 'Command sent; completion is not verified. Check pane output.' }));
  const result = await sending;
  assert.equal(result.classification.state, 'command_sent');
  assert.equal(subs.get(A).pending, null);
  assert.equal(subs.get(A).draft, 'next prompt');
  assert.deepEqual(subs.view(A), { state: 'idle' });
  const mismatch = classifyPromptResult({ ok: true, data: { response: { outcome: 'command_sent', submission_id: 'wrong' } } }, 'uuid-1');
  assert.equal(mismatch.state, 'unknown');
});

test('steering a working agent clears the attempt so the next message can be sent', async () => {
  const { subs, fetch } = setup();
  for (const id of ['uuid-1', 'uuid-2']) {
    subs.setDraft(A, 'continue');
    fetch.push(ok('steered', id, { acknowledged: false, prompt_delivery: 'started', message: 'Sent to the working agent.' }));
    const result = await subs.send(A);
    assert.equal(result.classification.state, 'steered');
    assert.equal(subs.get(A).draft, '');
    assert.deepEqual(subs.view(A), { state: 'idle' });
  }
});

const BLOCKED = 'Agent has an unresolved pending submission';

async function refusedByUnconfirmed(extra = {}) {
  const t = setup();
  t.subs.setDraft(A, 'blocked text');
  t.fetch.push(ok('rejected', 'uuid-1', { message: BLOCKED, unconfirmed_submission: 'web-earlier.1', ...extra }));
  await t.subs.send(A);
  return t;
}

test('a refusal naming an unconfirmed submission carries it; invalid IDs are dropped', () => {
  const result = (extra) => ({ ok: true, data: { response: { outcome: 'rejected', submission_id: 'a', message: BLOCKED, ...extra } } });
  assert.equal(classifyPromptResult(result({ unconfirmed_submission: 'Az09._-' }), 'a').unconfirmed, 'Az09._-');
  const held = classifyPromptResult(result({ prompt_delivery: 'not_sent', unconfirmed_submission: 'web-1' }), 'a');
  assert.deepEqual([held.state, held.unconfirmed], ['failed', 'web-1']);
  const busy = classifyPromptResult({ ok: true, data: { response: { outcome: 'failed', submission_id: 'a', prompt_delivery: 'not_sent', unconfirmed_submission: 'web-1' } } }, 'a');
  assert.deepEqual([busy.state, busy.unconfirmed], ['failed', 'web-1']);
  for (const bad of ['has space', '', 'x'.repeat(65), 7, null, 'a/b', '\u00e9']) {
    const c = classifyPromptResult(result({ unconfirmed_submission: bad }), 'a');
    assert.equal(c.state, 'failed');
    assert.equal(Object.hasOwn(c, 'unconfirmed'), false, String(bad));
  }
  assert.equal(Object.hasOwn(classifyPromptResult(result({}), 'a'), 'unconfirmed'), false);
});

test('the unconfirmed submission survives reload and invalid stored IDs are dropped', async () => {
  const { subs, session } = await refusedByUnconfirmed();
  assert.deepEqual(subs.view(A), { state: 'failed', message: BLOCKED, unconfirmed: 'web-earlier.1' });
  assert.equal(subs.get(A).draft, 'blocked text');
  const again = setup({ storage: session }).subs;
  assert.deepEqual(again.view(A), { state: 'failed', message: BLOCKED, unconfirmed: 'web-earlier.1' });
  const key = targetKey(A);
  const saved = JSON.parse(session.map.get(key));
  session.map.set(key, JSON.stringify({ ...saved, lastFailure: { ...saved.lastFailure, unconfirmed: 'bad id' } }));
  assert.deepEqual(setup({ storage: session }).subs.view(A), { state: 'failed', message: BLOCKED });
  session.map.set(key, JSON.stringify({ ...saved, lastFailure: { ...saved.lastFailure, notice: 'yes' } }));
  assert.equal(setup({ storage: session }).subs.view(A).state, 'failed');
});

test('discarding the unconfirmed submission posts its ID and keeps the draft', async () => {
  const { subs, fetch, session } = await refusedByUnconfirmed();
  fetch.push(ok('ok', 'web-earlier.1'));
  const r = await subs.discardUnconfirmed(A);
  assert.equal(r.ok, true);
  assert.equal(fetch.calls[1].url, '/api/agent/discard-submission');
  assert.deepEqual(fetch.calls[1].body, { agent: A, submission_id: 'web-earlier.1' });
  assert.deepEqual(subs.view(A), { state: 'notice', message: DISCARDED_TEXT });
  assert.equal(subs.get(A).draft, 'blocked text');
  assert.equal(fetch.calls.filter((c) => c.url === '/api/agent/prompt').length, 1, 'discard never resends');
  assert.deepEqual(setup({ storage: session }).subs.view(A), { state: 'notice', message: DISCARDED_TEXT });
  assert.equal((await subs.discardUnconfirmed(A)).ok, false, 'nothing left to discard');
  assert.equal(fetch.calls.length, 2);
  fetch.push(ok('submitted', 'uuid-2'));
  await subs.send(A);
  assert.equal(subs.view(A).state, 'idle');
});

test('an already released claim drops the offer and shows the native message', async () => {
  const { subs, fetch } = await refusedByUnconfirmed();
  fetch.push(ok('status_unavailable', 'web-earlier.1', { message: 'No unconfirmed submission remains' }));
  await subs.discardUnconfirmed(A);
  assert.deepEqual(subs.view(A), { state: 'notice', message: 'No unconfirmed submission remains' });
  assert.equal(subs.get(A).lastFailure.unconfirmed, null);
});

test('a refused or failed discard keeps the offer and shows why', async () => {
  for (const [reply, message] of [
    [ok('rejected', 'web-earlier.1', { message: 'A newer prompt is awaiting acknowledgement' }), 'A newer prompt is awaiting acknowledgement'],
    [ok('target_changed', 'web-earlier.1', { message: 'Agent changed identity' }), 'Agent changed identity'],
    [ok('ok', 'web-other'), 'Not discarded: ok'],
    [response(200, { nope: true }), 'Not discarded: the reply could not be read.'],
  ]) {
    const { subs, fetch } = await refusedByUnconfirmed();
    fetch.push(reply);
    await subs.discardUnconfirmed(A);
    assert.deepEqual(subs.view(A), { state: 'failed', message, unconfirmed: 'web-earlier.1' }, message);
    assert.equal(subs.get(A).draft, 'blocked text');
  }
  const network = await refusedByUnconfirmed();
  network.fetch.push(new TypeError('down'));
  await network.subs.discardUnconfirmed(A);
  const v = network.subs.view(A);
  assert.deepEqual([v.state, v.unconfirmed, v.message.startsWith('Not discarded: ')], ['failed', 'web-earlier.1', true]);
  assert.equal(classifyDiscardResult(null, 'x').unconfirmed, 'x');
});

test('a late discard reply cannot overwrite a newer attempt', async () => {
  const { subs, fetch } = await refusedByUnconfirmed();
  const held = fetch.hold();
  const discard = subs.discardUnconfirmed(A);
  await flush();
  subs.dismissFailure(A);
  held.resolve(ok('ok', 'web-earlier.1'));
  assert.equal((await discard).stale, true);
  assert.deepEqual(subs.view(A), { state: 'idle' });
});
