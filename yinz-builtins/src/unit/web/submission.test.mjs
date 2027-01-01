// node --test: prompt submission safety (persist-before-fetch, same-id retry,
// no automatic resubmission, clearing only on native "submitted").
import test from 'node:test';
import assert from 'node:assert/strict';
import { FakeClock, FakeFetch, LogStorage, flush, response, staticUrl } from './fakes.mjs';

const { createApi, createTokenStore, safeStorage, MemoryStorage, KEYS } = await import(staticUrl('api.js'));
const { awaitingPrompt, createSubmissions, classifyPromptResult, classifyDiscardResult, outcomeNotice, savedText, targetKey, COMMAND_FOLLOW_MS, UNKNOWN_TEXT, DISCARDED_TEXT, MOVED_TEXT, STEERED_TEXT } = await import(staticUrl('submission.js'));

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

test('a browser without randomUUID can still send and retry the same prompt', async () => {
  const { session, fetch, api } = setup();
  const subs = createSubmissions({ storage: safeStorage(() => session), api });
  subs.setDraft(A, 'send this');
  const crypto = globalThis.crypto;
  const previous = Object.getOwnPropertyDescriptor(crypto, 'randomUUID');
  Object.defineProperty(crypto, 'randomUUID', { configurable: true, value: undefined });
  try {
    fetch.push(new TypeError('offline'));
    await subs.send(A);
  } finally {
    if (previous) Object.defineProperty(crypto, 'randomUUID', previous);
    else delete crypto.randomUUID;
  }
  const id = fetch.calls[0].body.submission_id;
  assert.match(id, /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/);
  fetch.push(ok('submitted', id));
  await subs.retry(A);
  assert.deepEqual(fetch.calls[1].body, fetch.calls[0].body);
  assert.equal(subs.view(A).state, 'idle');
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

// A sent message leaves the draft at once, so the words typed next are a message of their own.

const NEW_ID = { ...A, session_id: 'conv-3' };
const PEER = { ...A, id: `peer-detail:v1:${'d'.repeat(64)}` };
const refusedReply = (id) => ok('rejected', id, { message: 'busy', prompt_delivery: 'not_sent' });

/** A message on its way, with text typed since. `finish` settles it. */
async function inFlight({ target = A, text = 'first', typed = 'second', ...options } = {}) {
  const t = setup(options);
  t.subs.setDraft(target, text);
  const held = t.fetch.hold();
  const sending = t.subs.send(target);
  await flush();
  if (typed) t.subs.setDraft(target, typed);
  return { ...t, finish: (reply) => { if (reply instanceof Error) held.reject(reply); else held.resolve(reply); return sending; } };
}
const reload = (t) => setup({ storage: t.session });
const texts = (t) => t.fetch.calls.filter((call) => call.url === '/api/agent/prompt').map((call) => call.body.text);

test('one durable write records the attempt and empties the draft', async () => {
  const t = await inFlight({ typed: '' });
  const key = targetKey(A);
  const writes = t.log.slice(0, t.log.findIndex(([op]) => op === 'fetch')).filter(([op, k]) => op === 'set' && k === key);
  assert.equal(writes.length, 2, 'the typed draft, then the attempt');
  const stored = JSON.parse(t.session.map.get(key));
  assert.deepEqual([stored.draft, stored.pending.text, stored.pending.state], ['', 'first', 'sending']);
  await t.finish(ok('submitted', 'uuid-1'));
  assert.equal(t.session.map.has(key), false);
});

test('text typed while a message is on its way is sent alone, and only when asked', async () => {
  const t = await inFlight();
  assert.equal((await t.subs.send(A)).ok, false, 'one message at a time');
  await t.finish(ok('submitted', 'uuid-1'));
  assert.equal(t.subs.get(A).draft, 'second');
  assert.deepEqual(texts(t), ['first'], 'the delivery sent nothing else');
  t.fetch.push(ok('submitted', 'uuid-2'));
  await t.subs.send(A);
  assert.deepEqual(texts(t), ['first', 'second']);
});

test('typing the same text again while it is on its way keeps it as a new draft', async () => {
  const t = await inFlight({ typed: 'first' });
  await t.finish(ok('submitted', 'uuid-1'));
  assert.equal(t.subs.get(A).draft, 'first');
});

test('a refused text returns to a blank box and is never joined to newer text', async () => {
  const blank = await inFlight({ typed: ' \n' });
  await blank.finish(refusedReply('uuid-1'));
  assert.equal(blank.subs.get(A).draft, 'first');
  assert.deepEqual(blank.subs.view(A), { state: 'failed', message: 'busy' });

  const t = await inFlight();
  await t.finish(refusedReply('uuid-1'));
  assert.equal(t.subs.get(A).draft, 'second');
  assert.equal(t.subs.get(A).lastFailure.text, 'first');
  const again = reload(t).subs;
  assert.deepEqual([again.get(A).draft, again.get(A).lastFailure.text], ['second', 'first'], 'both texts survive a reload');
  again.restoreFailed(A);
  assert.deepEqual([again.get(A).draft, again.get(A).lastFailure.text], ['first\nsecond', '']);
  again.restoreFailed(A);
  assert.equal(again.get(A).draft, 'first\nsecond', 'a second press adds nothing');
  assert.equal(t.fetch.calls.length, 1);
});

test('a refused text stays until the user deals with it, whatever is sent next', async () => {
  const t = await inFlight();
  await t.finish(ok('rejected', 'uuid-1', { message: 'busy', unconfirmed_submission: 'web-earlier.1' }));
  assert.equal(t.subs.get(A).lastFailure.unconfirmed, 'web-earlier.1');
  const held = t.fetch.hold();
  const sending = t.subs.send(A);
  await flush();
  assert.equal(t.subs.view(A).state, 'sending');
  assert.deepEqual([t.subs.get(A).lastFailure.text, t.subs.get(A).lastFailure.unconfirmed], ['first', null]);
  t.subs.setDraft(A, 'third');
  held.resolve(refusedReply('uuid-2'));
  await sending;
  assert.deepEqual([t.subs.get(A).draft, t.subs.get(A).lastFailure.text], ['third', 'first\nsecond']);
  t.fetch.push(ok('submitted', 'uuid-3'));
  await t.subs.send(A);
  assert.equal(t.subs.get(A).lastFailure.text, 'first\nsecond', 'a delivery dropped the refused texts');
  t.subs.dismissFailure(A);
  assert.equal(savedText(t.subs.get(A)), '');
  assert.equal(t.session.map.has(targetKey(A)), false);
});

test('discarding an unconfirmed submission keeps the refused text', async () => {
  const t = await inFlight();
  await t.finish(ok('rejected', 'uuid-1', { message: 'busy', unconfirmed_submission: 'web-earlier.1' }));
  t.fetch.push(ok('ok', 'web-earlier.1'));
  await t.subs.discardUnconfirmed(A);
  assert.equal(t.subs.view(A).state, 'notice');
  assert.equal(t.subs.get(A).lastFailure.text, 'first');
});

test('an uncertain attempt returns its text to a blank box only, and Discard never drops newer text', async () => {
  const blank = await inFlight({ typed: '' });
  await blank.finish(new TypeError('down'));
  assert.deepEqual([blank.subs.get(A).draft, blank.subs.view(A).text], ['first', 'first']);
  blank.subs.discard(A);
  assert.equal(blank.subs.get(A).draft, 'first');

  const t = await inFlight();
  await t.finish(new TypeError('down'));
  assert.deepEqual([t.subs.get(A).draft, t.subs.view(A).state, t.subs.view(A).text], ['second', 'unknown', 'first']);
  t.subs.discard(A);
  assert.deepEqual([t.subs.get(A).draft, t.subs.view(A).state], ['second', 'idle']);
  assert.equal(t.fetch.calls.length, 1);
});

test('a retry takes back only its own text and repeats the same submission', async () => {
  for (const [typed, left] of [['', ''], ['second', 'second']]) {
    const t = await inFlight({ typed });
    await t.finish(new TypeError('down'));
    const held = t.fetch.hold();
    const retry = t.subs.retry(A);
    await flush();
    assert.equal(t.subs.get(A).draft, left, 'the box while the retry is on its way');
    held.resolve(ok('submitted', 'uuid-1'));
    await retry;
    assert.equal(savedText(t.subs.get(A)), left);
    assert.deepEqual(t.fetch.calls[1].body, t.fetch.calls[0].body);
  }
  // Uncertain again: the text is back in the box.
  const again = await inFlight({ typed: '' });
  await again.finish(new TypeError('down'));
  again.fetch.push(new TypeError('down'));
  await again.subs.retry(A);
  assert.deepEqual([again.subs.get(A).draft, again.subs.view(A).state], ['first', 'unknown']);
});

test('a retry that is refused on its way to native leaves the first attempt uncertain', async () => {
  const t = await inFlight({ typed: '' });
  await t.finish(new TypeError('down'));
  t.fetch.push(response(429, { error: { code: 'rate_limited' } }, { 'Retry-After': '3' }));
  await t.subs.retry(A);
  assert.equal(t.subs.view(A).state, 'unknown');
  assert.match(t.subs.view(A).message, /The retry was not sent/);
  assert.equal(t.subs.view(A).submission_id, 'uuid-1');
  assert.equal((await t.subs.send(A)).ok, false, 'the text can not be sent again under a new ID');
});

test('a reload while sending returns the text to a blank box and keeps newer text', async () => {
  for (const [typed, draft] of [['', 'first'], ['second', 'second']]) {
    const again = reload(await inFlight({ typed }));
    assert.deepEqual([again.subs.view(A).state, again.subs.view(A).text, again.subs.get(A).draft], ['unknown', 'first', draft]);
    assert.equal(again.fetch.calls.length, 0);
  }
});

test('discarding a message on its way returns its text to a blank box and ignores the reply', async () => {
  for (const [typed, draft] of [['', 'first'], ['second', 'second']]) {
    const t = await inFlight({ typed });
    t.subs.discard(A);
    assert.equal(t.subs.get(A).draft, draft);
    assert.equal((await t.finish(ok('steered', 'uuid-1'))).stale, true);
    assert.deepEqual([t.subs.get(A).draft, t.subs.view(A).state, t.subs.queued(A).length], [draft, 'idle', 0]);
  }
});

test('a changed target keeps every text for the user to reopen', async () => {
  const conflict = response(409, { error: { code: 'target_changed' } });
  const t = await inFlight();
  await t.finish(conflict);
  assert.deepEqual([t.subs.view(A).state, t.subs.get(A).draft, t.subs.get(A).pending.text], ['incompatible', 'second', 'first']);
  t.subs.reopen(A);
  assert.deepEqual([t.subs.view(A).state, t.subs.get(A).draft], ['idle', 'first\nsecond']);
  // The text that was put back is not doubled.
  const blank = await inFlight({ typed: '' });
  await blank.finish(conflict);
  assert.equal(blank.subs.get(A).draft, 'first');
  blank.subs.reopen(A);
  assert.deepEqual([blank.subs.view(A).state, blank.subs.get(A).draft], ['idle', 'first']);
  // Discard drops the text its panel shows, and not what was typed since.
  for (const [typed, left] of [['second', 'second'], ['', '']]) {
    const dropped = await inFlight({ typed });
    await dropped.finish(conflict);
    dropped.subs.discard(A);
    assert.deepEqual([dropped.subs.view(A).state, dropped.subs.get(A).draft, dropped.session.map.has(targetKey(A))], ['idle', left, left !== '']);
  }
});

test('a delivery to a replaced conversation leaves the text typed since', async () => {
  const t = await inFlight();
  t.subs.markIncompatible(A, { replacement: A2, reason: 'changed' });
  await t.finish(ok('submitted', 'uuid-1'));
  assert.deepEqual([t.subs.get(A).pending, t.subs.get(A).draft, t.subs.view(A).state], [null, 'second', 'incompatible']);
  const refused = await inFlight();
  refused.subs.markIncompatible(A, { replacement: A2, reason: 'changed' });
  await refused.finish(refusedReply('uuid-1'));
  assert.equal(savedText(refused.subs.staleRecords(A.id, A2)[0]), 'first\nsecond');
});

test('adopting keeps every old text ahead of what the new conversation has', async () => {
  const t = await inFlight();
  await t.finish(response(409, { error: { code: 'target_changed' } }));
  t.subs.setDraft(A2, 'third');
  assert.equal(t.subs.adopt(A, A2).draft, 'first\nsecond\nthird');
  assert.deepEqual(t.subs.get(A).adopted, A2);
  t.subs.discardSaved(A);
  assert.equal(t.subs.get(A2).draft, 'first\nsecond\nthird');
});

test('a refused text alone is a saved record of an earlier conversation', async () => {
  const t = await inFlight();
  await t.finish(refusedReply('uuid-1'));
  t.subs.setDraft(A, '');
  t.subs.markIncompatible(A, { replacement: A2, reason: 'changed' });
  assert.deepEqual(t.subs.staleRecords(A.id, A2).map(savedText), ['first']);
  t.subs.discardSaved(A);
  assert.deepEqual(t.subs.staleRecords(A.id, A2), []);
});

test('discarding saved text of an unavailable agent removes it', () => {
  const { subs, session } = setup();
  subs.setDraft(A, 'saved');
  subs.discardSaved(A);
  assert.equal(session.map.has(targetKey(A)), false);
});

test('discarding a refused text of a conversation that came back keeps the draft', async () => {
  const t = await inFlight();
  await t.finish(refusedReply('uuid-1'));
  t.subs.markIncompatible(A, { replacement: A2, reason: 'changed' });
  t.subs.discard(A);
  assert.deepEqual([t.subs.view(A).state, t.subs.get(A).draft, t.subs.get(A).lastFailure], ['idle', 'second', null]);
});

test('a draft that could not follow holds the first send of what is typed next', async () => {
  const t = await inFlight({ typed: 'Do not ' });
  await t.finish(response(409, { error: { code: 'target_changed' } }));
  assert.equal(t.subs.followDraft(A, A2), false);
  t.subs.holdNext(A, A2);
  // Any key can be the first one after the change.
  for (const typed of [' ', '', '\n', ' delete the sources']) t.subs.setDraft(A2, typed);
  const sent = t.fetch.calls.length;
  for (const { subs } of [t, reload(t)]) assert.equal((await subs.send(A2)).held, true);
  assert.equal(t.fetch.calls.length, sent);
  // Nothing was being typed, or the new conversation has its own text: nothing to hold.
  const idle = setup();
  idle.subs.holdNext(A, A2);
  assert.equal(idle.subs.get(A2).moved, false);
  idle.subs.setDraft(A, 'old');
  idle.subs.setDraft(A2, 'own');
  idle.subs.holdNext(A, A2);
  assert.equal(idle.subs.get(A2).moved, false);
});

test('an undelivered message to a replaced conversation still reports its outcome', async () => {
  for (const [reply, state] of [[response(429, {}), 'failed'], [ok('submitted', 'uuid-1'), undefined]]) {
    const t = await inFlight();
    t.subs.markIncompatible(A, { replacement: A2, reason: 'changed' });
    const told = [];
    t.subs.subscribe((target, classification) => told.push(classification?.state));
    await t.finish(reply);
    assert.deepEqual(told, [state]);
  }
});

test('scoped peers: an attempt shares its text with the box only once it is back there', async () => {
  const t = await inFlight({ target: PEER, typed: '' });
  t.subs.discardUnavailable(PEER, 'draft');
  assert.deepEqual([t.subs.get(PEER).draft, t.subs.get(PEER).pending.text], ['', 'first']);
  await t.finish(new TypeError('down'));
  assert.equal(t.subs.get(PEER).draft, t.subs.get(PEER).pending.text, 'shared');
  t.subs.discardUnavailable(PEER, 'draft');
  assert.equal(t.subs.get(PEER).draft, 'first', 'shared text is discarded as one');
  t.subs.discardUnavailable(PEER, 'shared');
  assert.equal(t.session.map.has(targetKey(PEER)), false);
});

test('scoped peers: a refused text is discarded on its own', async () => {
  for (const [field, left] of [['refused', 'second'], ['draft', 'first']]) {
    const t = await inFlight({ target: PEER });
    await t.finish(refusedReply('uuid-1'));
    assert.deepEqual(t.subs.staleRecords(PEER.id).map(savedText), ['first\nsecond']);
    t.subs.discardUnavailable(PEER, field);
    assert.equal(savedText(reload(t).subs.get(PEER)), left);
  }
  // Discarding a later attempt leaves the refused text and the edit.
  for (const [typed, field, left] of [['third', 'attempt', 'first\nthird'], ['', 'shared', 'first']]) {
    const t = await inFlight({ target: PEER });
    await t.finish(refusedReply('uuid-1'));
    const lost = t.fetch.hold();
    const sending = t.subs.send(PEER);
    await flush();
    t.subs.setDraft(PEER, typed);
    lost.reject(new TypeError('down'));
    await sending;
    t.subs.discardUnavailable(PEER, field);
    assert.deepEqual([t.subs.get(PEER).pending, savedText(t.subs.get(PEER))], [null, left], field);
  }
});

test('discarding the final refused peer prompt clears the disabled record after a target change', async () => {
  const t = await inFlight({ target: PEER });
  await t.finish(refusedReply('uuid-1'));
  t.fetch.push(response(409, { error: { code: 'target_changed' } }));
  await t.subs.send(PEER);
  t.subs.discardUnavailable(PEER, 'shared');
  assert.deepEqual(t.subs.staleRecords(PEER.id).map(savedText), ['first']);
  const legacy = { ...t.subs.get(PEER), lastFailure: null };
  t.subs.discardUnavailable(PEER, 'refused');
  assert.deepEqual(t.subs.staleRecords(PEER.id), []);
  assert.equal(t.session.map.has(targetKey(PEER)), false);
  t.session.setItem(targetKey(PEER), JSON.stringify(legacy));
  assert.equal(reload(t).subs.view(PEER).state, 'idle');
  assert.equal(t.session.map.has(targetKey(PEER)), false);
});

// A draft follows its pane to a new conversation (/clear, /new, or a change in the terminal).

test('a draft follows a conversation replaced elsewhere, and its first send is held', async () => {
  const t = setup();
  t.subs.setDraft(A, 'half a sentence');
  assert.equal(t.subs.followDraft(A, A2), true);
  assert.equal(t.session.map.has(targetKey(A)), false);
  t.subs.setDraft(A2, 'half a sentence and the rest');
  const again = reload(t);
  for (const { subs, fetch } of [t, again]) {
    assert.equal(subs.sendProblem(A2), null, 'Send stays available');
    const held = await subs.send(A2);
    assert.deepEqual([held.ok, held.held, held.reason], [false, true, MOVED_TEXT]);
    assert.equal((await subs.send(A2)).held, true, 'only a confirmed send passes');
    assert.equal(fetch.calls.length, 0);
  }
  again.fetch.push(refusedReply('uuid-1'));
  await again.subs.send(A2, { confirmed: true });
  assert.deepEqual(again.fetch.calls[0].body, { agent: A2, submission_id: 'uuid-1', text: 'half a sentence and the rest' });
  again.fetch.push(ok('submitted', 'uuid-2'));
  await again.subs.send(A2);
  assert.equal(again.fetch.calls.length, 2, 'the user has decided once');
});

test('emptying the box ends the hold', async () => {
  const t = setup();
  t.subs.setDraft(A, 'old');
  t.subs.followDraft(A, A2);
  t.subs.setDraft(A2, '');
  t.subs.setDraft(A2, 'new');
  t.fetch.push(ok('submitted', 'uuid-1'));
  assert.equal((await t.subs.send(A2)).ok, true);
});

test('the slash command that this page sent last lets the draft follow silently, once', async () => {
  for (const [outcome, before] of [['command_sent', true], ['command_sent', false], ['steered', true]]) {
    // The reply can also arrive after the new conversation does.
    const t = await inFlight({ text: '/clear', typed: 'next task' });
    if (before) await t.finish(ok(outcome, 'uuid-1'));
    assert.equal(t.subs.followDraft(A, A2), true);
    t.subs.markIncompatible(A, { reason: 'changed' });
    if (!before) {
      assert.equal(t.subs.get(A).pending.text, '/clear', 'the command stays with its conversation');
      await t.finish(ok(outcome, 'uuid-1'));
    }
    assert.deepEqual(t.subs.staleRecords(A.id, A2), []);
    t.fetch.push(refusedReply('uuid-2'));
    assert.equal((await t.subs.send(A2)).ok, true);
    assert.equal(t.fetch.calls[1].body.text, 'next task');
    assert.equal(t.subs.followDraft(A2, NEW_ID), true);
    assert.equal((await t.subs.send(NEW_ID)).held, true, 'the next change was not this command');
  }
});

test('a slash command waives the confirmation only for a short time after it', async () => {
  for (const [wait, held] of [[COMMAND_FOLLOW_MS, false], [COMMAND_FOLLOW_MS + 1, true]]) {
    const t = await inFlight({ text: '/compact', typed: 'next task' });
    // A slow reply does not use up the time.
    await t.clock.advance(1000);
    await t.finish(ok('command_sent', 'uuid-1'));
    await t.clock.advance(wait);
    assert.equal(t.subs.followDraft(A, A2), true);
    assert.equal(t.subs.get(A2).moved, held, `after ${wait} ms`);
  }
});

test('only the last send counts, and only if it was not refused', async () => {
  const t = setup();
  for (const [text, id] of [['/clear', 'uuid-1'], ['a prompt', 'uuid-2']]) {
    t.subs.setDraft(A, text);
    t.fetch.push(ok('submitted', id));
    await t.subs.send(A);
  }
  t.subs.setDraft(A, 'next');
  t.subs.followDraft(A, A2);
  assert.equal(t.subs.get(A2).moved, true);
  const refused = setup();
  refused.subs.setDraft(A, '/clear');
  refused.fetch.push(refusedReply('uuid-1'));
  await refused.subs.send(A);
  refused.subs.followDraft(A, A2);
  assert.equal(refused.subs.get(A2).moved, true);
});

test('a failed or uncertain slash command cannot waive confirmation after discarding it', async () => {
  for (const reply of [response(409, { error: { code: 'target_changed' } }), new TypeError('offline')]) {
    const t = await inFlight({ text: '/clear', typed: 'next message' });
    await t.finish(reply);
    t.subs.discard(A);
    assert.equal(t.subs.followDraft(A, A2), true);
    assert.equal((await t.subs.send(A2)).held, true);
    assert.deepEqual(texts(t), ['/clear']);
  }
});

test('text typed while a prompt is on its way follows, and the prompt does not', async () => {
  const t = await inFlight();
  assert.equal(t.subs.followDraft(A, A2), true);
  t.subs.markIncompatible(A, { replacement: A2, reason: 'changed' });
  assert.deepEqual([t.subs.get(A2).draft, t.subs.get(A2).moved, t.subs.get(A2).pending], ['second', true, null]);
  await t.finish(new TypeError('down'));
  assert.deepEqual(t.subs.staleRecords(A.id, A2).map(savedText), ['first']);
  assert.equal(t.fetch.calls.length, 1);
});

test('a refused text follows beside the draft without its unconfirmed claim', async () => {
  const t = await inFlight();
  await t.finish(ok('rejected', 'uuid-1', { message: 'busy', unconfirmed_submission: 'web-earlier.1' }));
  t.subs.followDraft(A, A2);
  const rec = t.subs.get(A2);
  assert.deepEqual([rec.draft, rec.lastFailure.text, rec.lastFailure.unconfirmed], ['second', 'first', null]);
  assert.deepEqual(t.subs.staleRecords(A.id, A2), []);
});

test('uncertain attempts, other kinds, scoped peers and occupied conversations are not followed', async () => {
  const stays = (t, from, to, why) => {
    const before = JSON.stringify([t.subs.get(from), t.subs.get(to)]);
    assert.equal(t.subs.followDraft(from, to), false, why);
    assert.equal(JSON.stringify([t.subs.get(from), t.subs.get(to)]), before, why);
  };
  for (const typed of ['', 'second']) {
    const t = await inFlight({ typed });
    await t.finish(new TypeError('down'));
    stays(t, A, A2, 'an uncertain attempt');
    const held = t.fetch.hold();
    void t.subs.retry(A);
    await flush();
    t.subs.setDraft(A, 'edited');
    stays(t, A, A2, 'a retry on its way');
    held.resolve(ok('submitted', 'uuid-1'));
  }
  const t = setup();
  stays(t, A, A2, 'nothing to move');
  t.subs.setDraft(A, 'draft');
  stays(t, A, A, 'the same conversation');
  stays(t, A, { ...A2, kind: 'claude' }, 'another agent kind');
  stays(t, A, { ...A2, id: 'live:local:8' }, 'another pane');
  t.subs.setDraft(A2, 'has text');
  stays(t, A, A2, 'the new conversation has a draft');
  t.subs.markIncompatible(A, { reason: 'changed' });
  t.subs.setDraft(A2, '');
  stays(t, A, A2, 'a disabled record');
  t.subs.setDraft(PEER, 'peer draft');
  stays(t, PEER, { ...PEER, session_id: 'conv-2' }, 'a scoped peer');
});

test('a draft that can not be saved for the new conversation stays with the old one', () => {
  const t = setup();
  t.subs.setDraft(A, 'draft');
  const { setItem } = t.session;
  t.session.setItem = (key, value) => {
    if (key === targetKey(A2)) throw new Error('quota');
    return setItem.call(t.session, key, value);
  };
  assert.equal(t.subs.followDraft(A, A2), false);
  assert.deepEqual([t.subs.get(A).draft, t.subs.get(A2).draft], ['draft', '']);
  assert.equal(reload(t).subs.get(A).draft, 'draft');
});

test('delivered messages are kept for display until they are settled', async () => {
  const t = setup();
  for (const [text, id, outcome] of [['one', 'uuid-1', 'steered'], ['two', 'uuid-2', 'steered'], ['three', 'uuid-3', 'submitted'], ['/x', 'uuid-4', 'command_sent']]) {
    t.subs.setDraft(A, text);
    t.fetch.push(ok(outcome, id));
    await t.subs.send(A, { seen: { prompt: text.length } });
  }
  assert.deepEqual(t.subs.queued(A).map(({ text, seen, taken }) => [text, seen.prompt, taken]), [['one', 3, false], ['two', 3, false], ['three', 5, true]]);
  assert.ok(t.subs.queued(A).every(({ at }) => at <= performance.now()));
  assert.deepEqual(t.subs.queued(A2), []);
  t.subs.settleQueued(A, (messages) => messages.filter(({ text }) => text === 'two'));
  assert.deepEqual(t.subs.queued(A).map(({ text }) => text), ['two']);
  t.subs.settleQueued(A);
  assert.deepEqual(t.subs.queued(A), []);
  assert.equal(t.fetch.calls.length, 4, 'nothing queued is sent again');
});

test('a delivered message waits for the prompt that holds its text', () => {
  const sent = (text, prompt = 1) => ({ submission_id: text, text, seen: { run: 'r', prompt } });
  const prompt = (revision, markdown, truncated = false) => ({ revision, markdown, truncated });
  const left = (messages, prompts) => awaitingPrompt(messages, prompts).map(({ text }) => text);
  const [a, b, c] = ['Message A', 'Message B', 'Message C'].map((text) => sent(text));
  // An earlier message, or a prompt typed at the terminal, is not the one that waits.
  assert.deepEqual(left([a, b], [prompt(2, 'Message A')]), ['Message B']);
  assert.deepEqual(left([b], [prompt(2, 'Message A'), prompt(3, 'Say Message B again')]), ['Message B']);
  assert.deepEqual(left([a, b], [prompt(2, 'Message A'), prompt(3, 'Message B')]), []);
  // Messages are taken in order, one by one or several as one prompt.
  assert.deepEqual(left([a, b, c], [prompt(2, 'Message B')]), ['Message C']);
  assert.deepEqual(left([a, b, c], [prompt(2, 'Message A\n\nMessage B')]), ['Message C']);
  // Prompts that the page already showed do not count, and neither does one for two messages.
  assert.deepEqual(left([sent('go', 2)], [prompt(2, 'go')]), ['go']);
  const again = awaitingPrompt([sent('go'), sent('go')], [prompt(2, 'go')]);
  assert.deepEqual(again.map(({ seen }) => seen), [{ run: 'r', prompt: 2 }]);
  assert.equal(awaitingPrompt(again, [prompt(2, 'go')]), again);
  assert.deepEqual(left(again, [prompt(2, 'go'), prompt(3, 'go')]), []);
  // The record trims a prompt, drops control characters and expands tabs. A page shortens it.
  assert.deepEqual(left([sent(' one\ttwo\r\n\n  three\u0007 \n')], [prompt(2, 'one    two\n\n  three')]), []);
  const long = `first line\n${'x'.repeat(3000)}\nlast line`;
  const cut = prompt(2, `${long.slice(0, 2000)}…`, true);
  assert.deepEqual(left([sent(long), b], [cut]), ['Message B']);
  assert.deepEqual(left([sent('xx'), b], [cut]), ['xx', 'Message B']);
  // Nothing to compare: it waits for the agent to be idle.
  assert.deepEqual(left([sent('\u0007'), { text: 'Message A', seen: null }], [prompt(2, 'Message A')]), ['\u0007', 'Message A']);
});

test('invalid stored marks are dropped', () => {
  const s = new LogStorage([]);
  s.map.set(targetKey(A), JSON.stringify({ v: 1, target: A, draft: '', moved: true, lastFailure: { message: 'no', text: { evil: 1 } } }));
  s.map.set(targetKey(A2), JSON.stringify({ v: 1, target: A2, draft: 'x', moved: 'yes' }));
  const { subs } = setup({ storage: s });
  assert.deepEqual([subs.get(A).moved, subs.get(A).lastFailure.text, subs.get(A2).moved], [false, '', false]);
});

test('the list summary puts an undelivered prompt before one on its way and a draft', async () => {
  const { subs, session, fetch } = setup();
  assert.equal(subs.summary(A), null);
  subs.setDraft(A, ' \n');
  assert.equal(subs.summary(A), null);
  subs.setDraft(A, 'half a thought');
  assert.equal(subs.summary(A), 'draft');
  assert.equal(setup({ storage: session }).subs.summary(A), 'draft');
  const held = fetch.hold();
  const send = subs.send(A);
  await flush();
  assert.equal(subs.summary(A), 'sending');
  subs.setDraft(A, 'the next message');
  assert.equal(subs.summary(A), 'sending');
  held.resolve(ok('rejected', 'uuid-1', { message: 'Refused' }));
  await send;
  assert.equal(subs.summary(A), 'unsent');
  // Releasing the claim that caused the refusal leaves a notice, and the text unsent.
  for (const [text, mark] of [['refused text', 'unsent'], ['', 'draft']]) {
    subs.get(A).lastFailure = { ...subs.get(A).lastFailure, notice: true, text };
    assert.equal(subs.summary(A), mark);
  }
  subs.dismissFailure(A);
  assert.equal(subs.summary(A), 'draft');
});

test('the list summary keeps an uncertain prompt until it is sent or discarded', async () => {
  const { subs, session, fetch } = setup();
  subs.setDraft(A, 'is this delivered?');
  fetch.push(new TypeError('down'));
  await subs.send(A);
  // It may have arrived, so the list does not call it unsent.
  assert.equal(subs.summary(A), 'uncertain');
  assert.equal(setup({ storage: session }).subs.summary(A), 'uncertain');
  subs.markIncompatible(A, { replacement: A2, reason: 'changed' });
  assert.equal(subs.summary(A2), 'uncertain');
  subs.get(A).incompatible = null;
  fetch.push(ok('submitted', 'uuid-1'));
  await subs.retry(A);
  assert.equal(subs.summary(A), null);
});

test('the list summary tells a refused target from an unknown outcome', async () => {
  const conflict = () => response(409, { error: { code: 'target_changed' } });
  const { subs, session, fetch } = setup();
  subs.setDraft(A, 'for the first conversation');
  fetch.push(conflict());
  await subs.send(A);
  assert.equal(subs.summary(A), 'unsent');
  assert.equal(setup({ storage: session }).subs.summary(A), 'unsent');
  // A refused retry leaves the first attempt as uncertain as it was.
  const lost = setup();
  lost.subs.setDraft(A, 'is this delivered?');
  lost.fetch.push(new TypeError('down'));
  await lost.subs.send(A);
  lost.fetch.push(conflict());
  await lost.subs.retry(A);
  assert.equal(lost.subs.summary(A), 'uncertain');
});

test('the list summary counts text left with an earlier conversation, except for peers', () => {
  const { subs } = setup();
  subs.setDraft(A, 'for the first conversation');
  assert.equal(subs.summary(A2), 'draft');
  // Opening the agent marks the record. The text was still never sent.
  subs.markIncompatible(A, { replacement: A2, reason: 'changed' });
  assert.equal(subs.summary(A2), 'draft');
  subs.adopt(A, A2);
  subs.setDraft(A2, '');
  assert.equal(subs.summary(A2), null);
  const peer = { ...A, id: `peer-detail:v1:${'a'.repeat(64)}` };
  subs.setDraft(peer, 'for the peer');
  assert.equal(subs.summary(peer), 'draft');
  assert.equal(subs.summary({ ...peer, session_id: 'conv-2' }), null);
});

test('an outcome names an agent that is not on screen, and only a failure looks like one', () => {
  const failed = { state: 'failed', message: 'Refused' };
  const unknown = { state: 'unknown', message: UNKNOWN_TEXT };
  assert.deepEqual(outcomeNotice(failed, '[7] Tests'), { text: '[7] Tests: not sent. Refused', failed: true });
  assert.deepEqual(outcomeNotice({ state: 'failed', message: 'Not sent: busy' }, '[7] Tests'), { text: '[7] Tests: not sent. busy', failed: true });
  assert.deepEqual(outcomeNotice({ state: 'incompatible', message: 'Gone.' }, '[7] Tests'), { text: '[7] Tests: not sent. Gone.', failed: true });
  assert.deepEqual(outcomeNotice(unknown, '[7] Tests'), { text: `[7] Tests: ${UNKNOWN_TEXT}`, failed: true });
  assert.deepEqual(outcomeNotice({ state: 'steered' }, '[7] Tests'), { text: `[7] Tests: ${STEERED_TEXT}`, failed: false });
  for (const classification of [undefined, { state: 'submitted' }, { state: 'command_sent' }]) {
    assert.equal(outcomeNotice(classification, '[7] Tests'), null);
  }
});

test('discarding a slash command before its reply restores the next conversation hold', async () => {
  for (const discard of ['discard', 'discardSaved']) {
    const t = await inFlight({ text: '/clear', typed: 'next task' });
    t.subs.markIncompatible(A, { reason: 'changed' });
    t.subs[discard](A);
    if (discard === 'discardSaved') t.subs.setDraft(A, 'next task');
    await t.finish(new TypeError('offline'));
    assert.equal(t.subs.followDraft(A, A2), true);
    assert.equal((await t.subs.send(A2)).held, true);
    assert.deepEqual(texts(t), ['/clear']);
  }
});

// A past prompt takes the place of the draft, which Undo brings back until the prompt is edited or sent.

const undoable = (subs, target = A) => subs.get(target).replaced?.draft ?? null;

/** A box that holds the past prompt `first` in place of the user's own words. */
function chosen(target = A) {
  const t = setup();
  t.subs.setDraft(target, 'my own words');
  t.subs.replaceDraft(target, 'another prompt');
  t.subs.replaceDraft(target, 'first');
  return t;
}

test('the replaced draft is kept for each target and survives a reload', () => {
  const t = chosen();
  t.subs.replaceDraft(NEW_ID, 'first');
  const again = reload(t).subs;
  assert.deepEqual([undoable(again), undoable(again, NEW_ID)], ['my own words', null], 'a blank box had nothing to replace');
  again.undoReplace(A);
  assert.deepEqual([again.get(A).draft, undoable(again)], ['my own words', null]);
  again.undoReplace(A);
  assert.equal(again.get(A).draft, 'my own words', 'a second Undo changes nothing');
});

test('editing the prompt ends its Undo, also when the edit is taken back', () => {
  const { subs } = chosen();
  subs.setDraft(A, 'first!');
  subs.setDraft(A, 'first');
  assert.equal(undoable(subs), null);
});

test('an undelivered prompt returns with its Undo, and a delivered one ends it', async () => {
  for (const reply of [refusedReply('uuid-1'), new TypeError('lost'), response(409, { error: { code: 'target_changed' } })]) {
    const t = chosen();
    const held = t.fetch.hold();
    const sending = t.subs.send(A);
    await flush();
    assert.equal(undoable(t.subs), null, 'the prompt is on its way');
    assert.equal(undoable(reload(t).subs), 'my own words', 'a reload takes the prompt back');
    if (reply instanceof Error) held.reject(reply); else held.resolve(reply);
    await sending;
    assert.deepEqual([t.subs.get(A).draft, undoable(t.subs)], ['first', 'my own words']);
  }
  const t = chosen();
  t.fetch.push(ok('submitted', 'uuid-1'));
  await t.subs.send(A);
  t.subs.setDraft(A, 'first');
  assert.equal(undoable(t.subs), null, 'the same words typed again');
});

test('a retry and a discard on the way return the prompt with its Undo', async () => {
  const t = chosen();
  t.fetch.push(new TypeError('lost'));
  await t.subs.send(A);
  const held = t.fetch.hold();
  const retrying = t.subs.retry(A);
  await flush();
  assert.deepEqual([t.subs.get(A).draft, undoable(t.subs)], ['', null]);
  t.subs.discard(A);
  assert.deepEqual([t.subs.get(A).draft, undoable(t.subs)], ['first', 'my own words']);
  held.resolve(ok('submitted', 'uuid-1'));
  await retrying;
});

test('a prompt chosen while the same one is on its way keeps its own Undo', async () => {
  const t = chosen();
  const held = t.fetch.hold();
  const sending = t.subs.send(A);
  await flush();
  t.subs.setDraft(A, 'newer words');
  t.subs.replaceDraft(A, 'first');
  held.resolve(ok('submitted', 'uuid-1'));
  await sending;
  assert.equal(undoable(t.subs), 'newer words');
});

test('the replaced draft goes with the prompt to a new conversation', () => {
  const followed = chosen();
  assert.equal(followed.subs.followDraft(A, A2), true);
  assert.deepEqual([undoable(reload(followed).subs, A2), undoable(followed.subs)], ['my own words', null]);

  const adopted = chosen();
  adopted.subs.markIncompatible(A, { reason: 'moved' });
  adopted.subs.adopt(A, A2);
  assert.equal(undoable(adopted.subs, A2), 'my own words');

  const beside = chosen();
  beside.subs.setDraft(A2, 'text of the new conversation');
  beside.subs.adopt(A, A2);
  assert.equal(undoable(beside.subs, A2), null, 'Undo would drop the other text');
});
