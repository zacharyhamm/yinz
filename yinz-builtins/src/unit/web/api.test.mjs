// node --test: transport, credentials, polling and static-tree policy.
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { FakeClock, FakeFetch, LogStorage, STATIC_DIR, flush, response, staticUrl } from './fakes.mjs';

const api = await import(staticUrl('api.js'));
const {
  agentTabKey, cardDetail, controlTarget, detailCardRow, detailHash, detailListRow, groupHash, parseHash, resumeHash, sectionHash, validSectionPath, viewHash,
} = await import(staticUrl('app-route.js'));
const {
  KEYS, createApi, createPoller, createTokenStore, safeStorage, requestUrl, parseRetryAfter,
  describeError, normalizeConfig, saveReturn, takeReturn, logoutNotice, freshnessText,
} = api;

test('Siri pairing link resolves the installed shortcut and preserves its text input', async () => {
  const { pairingLink } = await import(staticUrl('views/siri.js'));
  const origin = 'https://phone.example:8443';
  const code = 'pair+&%';
  const link = pairingLink(origin, code);
  assert.match(link, /[?]name=Talk%20to%20Yinz&/);
  const query = new URL(link).searchParams;
  assert.equal(query.get('input'), 'text');
  assert.deepEqual(JSON.parse(query.get('text')), { origin, code });
});

test('last view stores canonical routes and resumes only a unique matching agent and run', () => {
  const agent = { id: 'live:dev:7', run: 'run-7', session: 'dev' };
  const hash = detailHash({ ...agent, tab: 'split' });
  const saved = parseHash(hash + '&unknown=discard');
  assert.equal(viewHash(saved), hash);
  assert.equal(resumeHash(saved, [agent], 'dev'), hash);
  for (const rows of [[], [agent, agent], [{ ...agent, run: 'other' }], [{ ...agent, session: 'peer' }]]) {
    assert.equal(resumeHash(saved, rows, 'dev'), '');
  }
  const archived = hash + '&bind=0';
  assert.equal(resumeHash(parseHash(archived), [agent], 'dev'), archived);
  const peer = { ...agent, session: 'peer', detail_id: 'peer-detail:v1:' + 'a'.repeat(64) };
  const peerHash = detailHash({ id: peer.detail_id, run: peer.run, tab: 'term' });
  assert.equal(resumeHash(parseHash(peerHash), [peer], 'dev'), peerHash);
  const term = detailHash({ id: agent.id, tab: 'term' });
  for (const provider of ['codex', 'claude']) {
    assert.equal(resumeHash(parseHash(term), [{ ...agent, provider, run: '' }], 'dev'), '');
  }
  const peerTerm = detailHash({ id: peer.detail_id, tab: 'term' });
  assert.equal(resumeHash(parseHash(peerTerm), [{ ...peer, run: '' }], 'dev'), peerTerm);
});

test('last view drops missing groups, unknown sections and invalid routes', () => {
  const key = JSON.stringify(['dev', 2]);
  const saved = parseHash(groupHash(key));
  assert.equal(resumeHash(saved, [], 'dev', [{ key }]), groupHash(key));
  assert.equal(resumeHash(saved, [], 'dev', []), '');
  const section = '#/s/lab/items/42';
  assert.equal(viewHash(parseHash(section, [{ id: 'lab' }])), section);
  for (const hash of [section, '#/', null, '#/a/%', 'https://bad.example/']) assert.equal(viewHash(parseHash(hash)), '');
});

test('group routes round trip session-scoped IDs and fallback buckets', () => {
  const session = ' dev  界🙂/?# ';
  const keys = [[session, 0], [session, 0xffffffff], ['peer', 0], [session, null], [null, null]];
  const urls = keys.map((key) => groupHash(JSON.stringify(key)));
  assert.equal(new Set(urls).size, keys.length);
  const storage = safeStorage(() => new LogStorage());
  for (const [index, hash] of urls.entries()) {
    assert.deepEqual(parseHash(hash), { view: 'list', groupKey: JSON.stringify(keys[index]) });
    assert.equal(saveReturn(storage, hash), true);
    assert.equal(takeReturn(storage), hash);
  }
});

test('malformed group routes open Agents home', () => {
  const invalid = [[null, 0], ['', 0], [' ', null], [42, null], ['dev', -1], ['dev', 1.5],
    ['dev', 0x100000000], ['dev', '0'], ['dev'], ['dev', 0, 'extra'], { session: 'dev', id: 0 }];
  for (const hash of ['#/g/', '#/g/%xx', '#/g/garbage', ...invalid.map((key) => groupHash(JSON.stringify(key)))]) {
    assert.deepEqual(parseHash(hash), { view: 'list' });
  }
});

test('a card names the tab only when the page has nothing to decide', () => {
  const agent = (state, run) => ({ id: 'live:dev:7', current_session: true, state, run, ref: { id: 'live:dev:7', kind: 'codex', session_id: 's' } });
  assert.equal(cardDetail(agent('waiting', 'run-7'), 'local').tab, undefined);
  assert.equal(cardDetail(agent('busy', 'run-7'), 'local').tab, 'timeline');
  assert.equal(cardDetail(agent('idle', ''), 'local').tab, 'term');
  assert.equal(parseHash(detailHash(cardDetail(agent('waiting', 'run-7'), 'local'))).tab, null);
});

test('card tabs follow the bound agent and leave stored runs on Timeline', () => {
  const id = 'live:dev:7';
  const detail_id = `peer-detail:v1:${'a'.repeat(64)}`;
  const tabs = new Map([[id, 'timeline'], [detail_id, 'split']]);
  const row = { id, run: 'run-7', state: 'waiting' };
  assert.equal(cardDetail(row, 'local', tabs).tab, 'timeline');
  const peer = { ...row, current_session: false, detail_id };
  assert.equal(cardDetail(peer, 'local', tabs).tab, 'split');
  tabs.set(id, 'term');
  assert.equal(cardDetail({ ...peer, detail_id: null }, 'local', tabs).tab, 'timeline');
});

test('card tabs survive run changes but reset for a replacement in the same pane', async () => {
  const { centerView } = await import(staticUrl('app-route.js'));
  const id = 'live-agent:0::dev:7';
  const ref = { id, kind: 'codex', session_id: 'conv-1' };
  const key = agentTabKey(id, ref);
  const tabs = new Map([[key, 'term']]);
  const row = { id, ref, run: 'run-7b', state: 'busy' };
  const open = (agent) => parseHash(detailHash(cardDetail(agent, 'dev', tabs)));
  assert.equal(open(row).tab, 'term');
  assert.equal(open({ ...row, ref: { ...ref, session_id: 'conv-2' } }).tab, 'timeline');
  assert.equal(open({ ...row, ref: { ...ref, kind: 'claude' } }).tab, 'timeline');

  tabs.set(key, 'timeline');
  const replacement = { id, kind: 'claude', session_id: 'conv-2' };
  const route = open({ ...row, ref: replacement, run: null });
  assert.equal(centerView(route.tab, { tier: 'phone', actions: true }), 'term');
});

test('peer cards use a scoped selection and a stripped selector allows only stored history', () => {
  const detailId = `peer-detail:v1:${'a'.repeat(64)}`;
  const otherId = `peer-detail:v1:${'b'.repeat(64)}`;
  const peer = { id: 'live-agent:4:host:old:terminal_7', detail_id: detailId,
    current_session: false, state: 'waiting', ref: { id: detailId, kind: 'codex', session_id: 'shared' } };
  const other = { ...peer, detail_id: otherId, run: 'other-run' };
  const route = parseHash(detailHash(cardDetail(peer, 'local')));
  assert.deepEqual(route, { view: 'detail', id: detailId, run: '', tab: 'term', bind: true });
  assert.equal(detailListRow([other, peer], route.id), peer);
  assert.equal(detailListRow([peer, other], otherId), other);
  assert.equal(detailListRow([other], route.id), null);
  assert.equal(detailListRow([peer, peer], route.id), null);
  assert.equal(detailListRow([peer, other], peer.id), null);
  assert.equal(detailListRow([peer], peer.id), null);
  assert.deepEqual(controlTarget(peer, 'local'), peer.ref);
  assert.equal(controlTarget(other, 'local'), null);
  assert.equal(controlTarget({ ...peer, ref: { ...peer.ref, id: peer.id } }, 'local'), null);
  const oldSelector = `peer-detail:${'a'.repeat(64)}`;
  assert.equal(detailListRow([{ ...peer, detail_id: oldSelector }], oldSelector), null);
  assert.equal(controlTarget({ ...peer, detail_id: oldSelector, ref: { ...peer.ref, id: oldSelector } }, 'local'), null);
  assert.equal(cardDetail({ ...peer, detail_id: null }, 'local'), null);
  assert.equal(cardDetail({ ...peer, detail_id: undefined, current_session: undefined,
    tab_group_session: 'peer' }, 'local'), null);
  assert.deepEqual(parseHash(detailHash(cardDetail({ ...other, detail_id: null }, 'local'))),
    { view: 'detail', id: other.id, run: 'other-run', tab: 'timeline', bind: false });
});

test('stored peer routes select exactly one card with the requested public ID and run', () => {
  const original = { id: 'peer:7', run: 'original', current_session: false };
  const replacement = { ...original, run: 'replacement' };
  const route = parseHash(detailHash(cardDetail(original, 'local')));
  assert.equal(detailCardRow([replacement], route, 'local'), null);
  assert.equal(detailCardRow([replacement, original], route, 'local'), original);
  assert.equal(detailCardRow([replacement, original, { ...original }], route, 'local'), null);
  assert.equal(detailCardRow([original], { ...route, run: '' }, 'local'), null);
  const archive = { ...route, run: 'older', lineage: { id: original.id, run: original.run, archive: 'older', storedPeer: true } };
  assert.equal(detailCardRow([replacement, original], archive, 'local'), original);
  const published = { ...original, detail_id: `peer-detail:v1:${'a'.repeat(64)}` };
  assert.equal(detailCardRow([replacement, published], route, 'local'), published);
  assert.equal(detailCardRow([published, original], route, 'local'), null);
  assert.equal(detailCardRow([published, { ...original, current_session: true }], route, 'local'), null);
  assert.equal(detailCardRow([{ ...published, run: 'replacement' }], route, 'local'), null);
  assert.equal(detailCardRow([published], archive, 'local'), published);
  assert.equal(detailCardRow([published, original], archive, 'local'), null);
  assert.equal(detailCardRow([replacement], archive, 'local'), null);
  assert.equal(detailCardRow([original, { ...original }], archive, 'local'), null);
});

test('stored lineage routes keep selecting the bound agent across runs', () => {
  const local = { id: 'local:7', run: 'current', current_session: true };
  const peer = { id: 'peer:7', run: 'current', current_session: false, detail_id: `peer-detail:v1:${'a'.repeat(64)}` };
  for (const row of [local, peer]) {
    const card = cardDetail(row, 'local');
    for (const run of ['previous', 'origin']) {
      const route = parseHash(detailHash({ ...card, run, bind: false }));
      assert.equal(detailCardRow([local, peer], route, 'local'), null);
      route.lineage = { id: card.id, run: row.run, archive: run };
      assert.equal(detailCardRow([local, peer], route, 'local'), row);
      assert.equal(detailCardRow([{ ...row, run: 'replacement' }], route, 'local'), null);
      assert.equal(detailCardRow([row, { ...row }], route, 'local'), null);
    }
  }
});

test('a previous run opened from a bound local card keeps its selection when a peer shares the archive', () => {
  const local = { id: 'agent:7', run: 'current', current_session: true };
  const peer = { ...local, run: 'previous', current_session: false };
  const card = cardDetail(local, 'local');
  const direct = parseHash(detailHash({ ...card, run: peer.run, bind: false }));
  const route = { ...direct, lineage: { id: card.id, run: card.run, archive: direct.run } };

  assert.equal(detailCardRow([local, peer], route, 'local'), local);
  assert.equal(detailCardRow([peer], route, 'local'), null);
  assert.equal(detailCardRow([{ ...local, run: 'newer' }, peer], route, 'local'), null);
  assert.equal(detailCardRow([local, { ...local }, peer], route, 'local'), null);
  assert.equal(detailCardRow([local, peer], direct, 'local'), peer);
});

function setup({ token = 'yzw1_token', remember = false, fail = null } = {}) {
  const log = [];
  const clock = new FakeClock();
  const local = new LogStorage(log, { fail });
  const session = new LogStorage(log, { fail });
  const tokens = createTokenStore({ local: safeStorage(() => local), session: safeStorage(() => session) });
  if (token) tokens.set(token, remember);
  const fetch = new FakeFetch(log);
  const events = [];
  const client = createApi({
    fetch: fetch.fetch,
    origin: 'https://phone.example',
    tokens,
    now: clock.now,
    setTimeout: clock.setTimeout,
    clearTimeout: clock.clearTimeout,
    onUnauthenticated: (e) => events.push(e),
  });
  return { log, clock, local, session, tokens, fetch, client, events };
}

test('bearer only in the Authorization header of same-origin relative requests', async () => {
  const { fetch, client } = setup();
  fetch.push(response(200, { ok: 1 }));
  const r = await client.get('/api/agents');
  assert.equal(r.ok, true);
  const call = fetch.calls[0];
  assert.equal(call.url, '/api/agents');
  assert.equal(call.init.headers.Authorization, 'Bearer yzw1_token');
  assert.equal(call.init.credentials, 'same-origin');
  assert.ok(!call.url.includes('yzw1'));
  await assert.rejects(() => client.get('https://evil.example/api'), /same-origin/);
  await assert.rejects(() => client.get('//evil.example/api'), /same-origin/);
  assert.equal(fetch.calls.length, 1);
});

test('sockets carry the token in the first message, never the URL', () => {
  const { tokens, fetch, events } = setup();
  const opened = [];
  class FakeSocket extends EventTarget {
    constructor(url) {
      super();
      this.url = url;
      this.sent = [];
      opened.push(this);
    }
    send(text) {
      this.sent.push(text);
    }
  }
  const make = (origin) => createApi({ fetch: fetch.fetch, tokens, WebSocket: FakeSocket, origin, onUnauthenticated: (e) => events.push(e) });
  const client = make('https://phone.example:8443');
  const socket = client.socket('/api/agent/term/socket', { agent: { id: 'a' }, token: 'ignored' });
  assert.equal(socket.ws.url, 'wss://phone.example:8443/api/agent/term/socket');
  assert.ok(!socket.ws.url.includes('yzw1'));
  assert.deepEqual(socket.ws.sent, []);
  socket.ws.dispatchEvent(new Event('open'));
  socket.ws.dispatchEvent(new Event('open'));
  assert.deepEqual(socket.ws.sent.map((text) => JSON.parse(text)), [{ agent: { id: 'a' }, token: 'yzw1_token' }]);
  assert.equal(make('http://127.0.0.1:7419').socket('/s', {}).ws.url, 'ws://127.0.0.1:7419/s');
  assert.throws(() => client.socket('//evil.example/s', {}), /same-origin/);
  // A rejected socket runs the sign-in handling once, for its own generation.
  socket.unauthenticated();
  socket.unauthenticated();
  assert.equal(events.length, 1);
  assert.equal(tokens.get(), null);
  assert.equal(client.socket('/s', {}), null, 'no token, no socket');
  assert.equal(opened.length, 2);
});

test('token storage: remember uses localStorage and removes the other store', () => {
  const { local, session, tokens } = setup({ token: null });
  session.map.set(KEYS.token, 'yzw1_old');
  const r = tokens.set('yzw1_new', true);
  assert.deepEqual([r.ok, r.remembered, r.persisted], [true, true, true]);
  assert.equal(local.map.get(KEYS.token), 'yzw1_new');
  assert.equal(session.map.has(KEYS.token), false);
  tokens.set('yzw1_tab', false);
  assert.equal(session.map.get(KEYS.token), 'yzw1_tab');
  assert.equal(local.map.has(KEYS.token), false);
  // Corrupt values are dropped rather than sent.
  session.map.set(KEYS.token, 'bad token\n');
  assert.equal(tokens.get(), 'yzw1_tab'); // page-memory copy only
  assert.equal(session.map.has(KEYS.token), false);
});

test('token storage failures never claim remember succeeded', () => {
  const log = [];
  const local = new LogStorage(log, { fail: 'quota' });
  const session = new LogStorage(log);
  const tokens = createTokenStore({ local: safeStorage(() => local), session: safeStorage(() => session) });
  const r = tokens.set('yzw1_x', true);
  assert.equal(r.ok, true);
  assert.equal(r.remembered, false);
  assert.match(r.warning, /this tab only/);
  const denied = createTokenStore({
    local: safeStorage(() => { throw new Error('SecurityError'); }),
    session: safeStorage(() => { throw new Error('SecurityError'); }),
  });
  const d = denied.set('yzw1_x', false);
  assert.equal(d.ok, false);
  assert.equal(d.persisted, false);
  assert.match(d.warning, /blocking site storage/);
  assert.equal(denied.get(), 'yzw1_x');
  assert.deepEqual(denied.clear(), { ok: false });
});

test('Inspector requests pin their own section and only a native 401 signs out', async () => {
  const { createSectionContext } = await import(staticUrl('section-host.js'));
  const { fetch, client, tokens, events } = setup();
  const section = { id: 'lab', registration: 'a'.repeat(32) };
  const { api } = createSectionContext({
    env: { api: client, config: {} }, section, controller: new AbortController(), inspector: { card: 'issue' },
  });
  const path = '/api/plugins/lab/issues/1';
  fetch.push(response(401, {}), response(200, {}), response(200, {}), response(200, {}),
    response(401, {}, { 'WWW-Authenticate': 'Bearer' }));
  assert.equal((await api.get(path, { inspectorSection: null })).status, 401);
  assert.equal(tokens.get(), 'yzw1_token');
  assert.deepEqual(events, []);
  assert.ok((await api.post('/api/plugins/%6cab?update', {})).ok);
  await api.get('/api/plugins/laboratory/issues/1');
  await api.get('/api/agents');
  assert.deepEqual(fetch.calls.map(call => call.init.headers['X-Yinz-Section-Registration']),
    [section.registration, section.registration, undefined, undefined]);
  assert.equal((await api.get(path)).status, 401);
  assert.equal(tokens.get(), null);
  assert.equal(events.length, 1);
});

test('401 clears the bearer, saves the route and fires once per auth generation', async () => {
  const { fetch, client, tokens, session, events } = setup();
  fetch.push(
    response(401, { error: { code: 'unauthenticated' } }, { 'WWW-Authenticate': 'Bearer' }),
    response(401, { error: { code: 'unauthenticated' } }),
  );
  const gen = client.authGeneration;
  const [a, b] = await Promise.all([client.get('/api/agents'), client.get('/api/history?run=r')]);
  assert.equal(a.status, 401);
  assert.equal(b.status, 401);
  assert.equal(events.length, 1);
  assert.equal(tokens.get(), null);
  assert.ok(client.stale(a));
  assert.equal(client.authGeneration, gen + 1);
  assert.equal(saveReturn(safeStorage(() => session), '#/a/x?run=r&tab=screen'), true);
  assert.equal(takeReturn(safeStorage(() => session)), '#/a/x?run=r&tab=screen');
  assert.equal(takeReturn(safeStorage(() => session)), '');
  // Unsafe hashes are not stored.
  saveReturn(safeStorage(() => session), 'javascript:alert(1)');
  assert.equal(takeReturn(safeStorage(() => session)), '');
});

test('logout: empty 204 without JSON parsing; failure still clears local credentials', async () => {
  const ok = setup();
  ok.fetch.push(response(204));
  const r = await ok.client.logout();
  assert.equal(r.confirmed, true);
  assert.deepEqual(ok.fetch.calls[0].body, {});
  assert.equal(ok.fetch.calls[0].url, '/api/logout');
  assert.equal(ok.fetch.calls[0].init.headers['Content-Type'], 'application/json');
  assert.equal(ok.tokens.get(), null);
  assert.equal(logoutNotice(r), 'Signed out.');

  const offline = setup();
  offline.fetch.push(new TypeError('network down'));
  const all = await offline.client.logout({ all: true });
  assert.equal(offline.fetch.calls[0].url, '/api/logout-all');
  assert.equal(all.confirmed, false);
  assert.equal(offline.tokens.get(), null);
  assert.equal(offline.events.length, 0);
  assert.match(logoutNotice({ ...all, all: true }), /revocation is unconfirmed/);
});

test('logout: an expired token only confirms single-device logout', async () => {
  for (const all of [false, true]) {
    const { client, fetch, tokens, events } = setup();
    fetch.push(response(401, { error: { code: 'unauthenticated' } }));
    const outcome = await client.logout({ all });
    assert.equal(outcome.result.status, 401);
    assert.equal(outcome.confirmed, !all);
    assert.equal(tokens.get(), null);
    assert.equal(events.length, 0);
    assert.equal(logoutNotice({ ...outcome, all }), all
      ? 'Signed out on this device; server revocation is unconfirmed.' : 'Signed out.');
  }
});

test('deadlines: GET 10 s, POST 45 s; abort is a timeout, not cancellation', async () => {
  const { fetch, client, clock } = setup();
  fetch.hold();
  const get = client.get('/api/agents');
  await flush();
  assert.deepEqual(clock.pending(), [10000]);
  await clock.advance(10000);
  assert.equal((await get).kind, 'timeout');
  fetch.hold();
  const post = client.post('/api/agent/keys', { agent: {}, keys: ['esc'] });
  await flush();
  assert.deepEqual(clock.pending(), [45000]);
  await clock.advance(45000);
  assert.equal((await post).kind, 'timeout');
  // Caller cancellation is distinguished from a deadline.
  fetch.hold();
  const c = new AbortController();
  const aborted = client.get('/api/agents', { signal: c.signal });
  c.abort();
  assert.equal((await aborted).kind, 'aborted');
});

test('error text: optional message with code fallbacks and Retry-After', () => {
  assert.equal(describeError({ ok: false, kind: 'http', status: 503, code: 'no_password' }), 'No web password is set. Run `yinz set-password` on the host.');
  assert.match(describeError({ ok: false, kind: 'http', status: 429, code: 'rate_limited', retryAfterMs: 61000 }), /Try again in 61 s/);
  assert.equal(describeError({ ok: false, kind: 'http', status: 404, code: 'not_found', message: 'Agent not found' }), 'Agent not found');
  assert.equal(describeError({ ok: false, kind: 'http', status: 503, code: 'updating' }), 'Yinz is updating.');
  assert.equal(describeError({ ok: false, kind: 'http', status: 413, code: null }), 'The request is too large.');
  assert.equal(describeError({ ok: false, kind: 'http', status: 418, code: null }), 'Request failed (HTTP 418).');
  assert.equal(parseRetryAfter('5', 0), 5000);
  assert.equal(parseRetryAfter(new Date(10_000).toUTCString(), 4000), 6000);
  assert.equal(parseRetryAfter('soon', 0), null);
});

test('requestUrl converts native navigation requests and reapplies tz', () => {
  assert.equal(
    requestUrl({ op: 'history', run: 'R', agent: 'live:s:7', worker: null, before: null, after_revision: 42 }, 'UTC'),
    '/api/history?run=R&agent=live%3As%3A7&after_revision=42&tz=UTC',
  );
  const earlier = requestUrl({ op: 'history', run: 'R', worker: 'w', before: { created_at_ms: null, revision: 2 }, after_revision: null }, null);
  const u = new URL(earlier, 'http://x');
  assert.deepEqual(JSON.parse(u.searchParams.get('before')), { created_at_ms: null, revision: 2 });
  assert.equal(u.searchParams.has('after_revision'), false);
  assert.equal(requestUrl({ op: 'history', run: 'R', from: null, query: '' }), '/api/history?run=R');
  assert.equal(requestUrl({ op: 'tools', run: 'R', revisions: [5, 10] }, 'UTC'), '/api/tools?run=R&revisions=5%2C10&tz=UTC');
  const tools = new URL(requestUrl({ op: 'tools', run: 'R', range: { start: null, end: { created_at_ms: 9, revision: 3 }, worker: null }, before: null }), 'http://x');
  assert.deepEqual(JSON.parse(tools.searchParams.get('range')), { start: null, end: { created_at_ms: 9, revision: 3 }, worker: null });
  assert.throws(() => requestUrl({ op: 'resume', run: 'R' }));
});

function poller(client, clock, fetch, opts = {}) {
  let hidden = false;
  const updates = [];
  const p = createPoller({
    run: ({ signal }) => client.get('/api/agents', { signal }),
    intervalMs: 3000,
    now: clock.now,
    setTimeout: clock.setTimeout,
    clearTimeout: clock.clearTimeout,
    isHidden: () => hidden,
    onUpdate: (s) => updates.push(s),
    ...opts,
  });
  return { p, updates, setHidden: (h) => { hidden = h; } };
}

test('polling is single-flight: manual refresh joins the active request', async () => {
  const { fetch, client, clock } = setup();
  const held = fetch.hold();
  const { p } = poller(client, clock, fetch);
  const first = p.start();
  const manual = p.refresh();
  const again = p.refresh();
  await flush();
  assert.equal(fetch.calls.length, 1);
  held.resolve(response(200, { agents: [] }));
  await Promise.all([first, manual, again]);
  assert.equal(fetch.calls.length, 1);
  assert.deepEqual(clock.pending(), [3000]);
  fetch.push(response(200, { agents: [1] }));
  await clock.advance(3000);
  assert.equal(fetch.calls.length, 2);
  assert.deepEqual(p.state.data, { agents: [1] });
  p.stop();
  assert.deepEqual(clock.pending(), []);
});

test('a post-mutation refresh waits for an older read and then reads the new list once', async () => {
  const { fetch, client, clock } = setup();
  const held = fetch.hold();
  const { p } = poller(client, clock, fetch);
  const first = p.start();
  await flush();
  const refreshed = p.refresh({ afterInflight: true });
  const another = p.refresh({ afterInflight: true });
  fetch.push(response(200, { agents: [] }));
  assert.equal(fetch.calls.length, 1);
  held.resolve(response(200, { agents: [1] }));
  await Promise.all([first, refreshed, another]);
  assert.equal(fetch.calls.length, 2);
  assert.deepEqual(p.state.data, { agents: [] });
  p.stop();
});

test('queued refreshes settle while hidden and the list reads once on resume', async () => {
  const { fetch, client, clock } = setup();
  const held = fetch.hold();
  const { p, setHidden } = poller(client, clock, fetch);
  const first = p.start();
  await flush();
  const refreshed = p.refresh({ afterInflight: true });
  const another = p.refresh({ afterInflight: true });
  setHidden(true);
  p.visibilityChanged();
  held.resolve(response(200, { agents: [1] }));
  const states = await Promise.all([first, refreshed, another]);
  assert.equal(fetch.calls.length, 1);
  for (const state of states) {
    assert.deepEqual(state.data, { agents: [1] });
    assert.equal(state.paused, true);
  }
  assert.deepEqual(clock.pending(), []);

  fetch.push(response(200, { agents: [2] }));
  setHidden(false);
  p.visibilityChanged();
  await flush();
  assert.equal(fetch.calls.length, 2);
  assert.deepEqual(p.state.data, { agents: [2] });
  p.stop();
});

test('changing polling cadence preserves in-flight reads and Retry-After', async () => {
  const { fetch, client, clock } = setup();
  const held = fetch.hold();
  const { p } = poller(client, clock, fetch);
  const first = p.start();
  await flush();
  p.setIntervalMs(1000);
  assert.equal(fetch.calls.length, 1);
  held.resolve(response(200, { agents: [] }));
  await first;
  assert.deepEqual(clock.pending(), [1000]);

  fetch.push(response(503, { error: { code: 'busy' } }, { 'retry-after': '7' }));
  await clock.advance(1000);
  assert.equal(p.state.retryAfterAt, clock.now() + 7000);
  p.setIntervalMs(3000);
  await p.refresh();
  assert.equal(fetch.calls.length, 2);
  assert.deepEqual(clock.pending(), [7000]);

  fetch.push(response(200, { agents: [] }));
  await clock.advance(7000);
  assert.equal(fetch.calls.length, 3);
  assert.deepEqual(clock.pending(), [3000]);
  p.stop();
});

test('hidden documents pause polling; foreground refreshes immediately', async () => {
  const { fetch, client, clock } = setup();
  const { p, setHidden } = poller(client, clock, fetch);
  fetch.push(response(200, { n: 1 }));
  await p.start();
  setHidden(true);
  p.visibilityChanged();
  assert.deepEqual(clock.pending(), []);
  await clock.advance(60000);
  assert.equal(fetch.calls.length, 1);
  setHidden(false);
  fetch.push(response(200, { n: 2 }));
  p.visibilityChanged();
  await flush();
  assert.equal(fetch.calls.length, 2);
  assert.deepEqual(p.state.data, { n: 2 });
  p.stop();
});

test('the pause boundary survives a late success and the first resumed read', async () => {
  const { fetch, client, clock } = setup();
  const { p, setHidden } = poller(client, clock, fetch);
  const old = fetch.hold();
  const first = p.start();
  await flush();
  setHidden(true);
  p.visibilityChanged();
  const boundary = p.requestId;
  old.resolve(response(200, { agents: [1] }));
  await first;
  const fresh = fetch.hold();
  setHidden(false);
  p.visibilityChanged();
  await flush();
  assert.equal(p.state.paused, false);
  assert.equal(p.state.pausedRequestId, boundary);
  assert.equal(p.state.dataRequestId, boundary);
  fresh.resolve(response(200, { agents: [] }));
  await flush();
  assert.ok(p.state.dataRequestId > p.state.pausedRequestId);
  p.stop();
});

test('backoff 2 s doubling to a 30 s bound, Retry-After honored, no storms', async () => {
  const { fetch, client, clock } = setup();
  const { p } = poller(client, clock, fetch);
  const delays = [];
  for (let i = 0; i < 6; i += 1) fetch.push(new TypeError('offline'));
  await p.start();
  for (let i = 0; i < 5; i += 1) {
    delays.push(clock.pending()[0]);
    await clock.advance(clock.pending()[0]);
  }
  delays.push(clock.pending()[0]);
  assert.deepEqual(delays, [2000, 4000, 8000, 16000, 30000, 30000]);
  assert.equal(p.state.status, 'offline');
  assert.match(freshnessText({ ...p.state, updatedAt: clock.now() - 120000 }, clock.now()), /^Offline · updated 2m ago$/);
  // Manual refresh during backoff (no Retry-After) issues one request, not a storm.
  fetch.push(response(503, { error: { code: 'busy' } }, { 'Retry-After': '7' }));
  await p.refresh();
  assert.equal(fetch.calls.length, 7);
  assert.deepEqual(clock.pending(), [7000]);
  await p.refresh();
  await p.refresh();
  assert.equal(fetch.calls.length, 7, 'refresh waits out Retry-After');
  assert.match(freshnessText(p.state, clock.now()), /Retrying in 7s/);
  fetch.push(response(200, { ok: true }));
  await clock.advance(7000);
  assert.equal(fetch.calls.length, 8);
  assert.equal(p.state.status, 'ok');
  assert.deepEqual(clock.pending(), [3000]);
  p.stop();
});

test('stopped or superseded pollers fence late completions and cancel work', async () => {
  const { fetch, client, clock } = setup();
  const held = fetch.hold();
  const { p, updates } = poller(client, clock, fetch);
  p.start();
  await flush();
  const signal = fetch.calls[0].init.signal;
  p.stop(); // navigation away
  assert.equal(signal.aborted, true);
  held.resolve(response(200, { late: true }));
  await flush();
  assert.equal(p.state.data, undefined);
  assert.ok(updates.every((u) => u.data === undefined));
  assert.deepEqual(clock.pending(), []);
});

test('auth generation fences results produced before re-login', async () => {
  const { fetch, client } = setup();
  const held = fetch.hold();
  const pending = client.get('/api/agents');
  await flush();
  client.bumpAuthGeneration();
  held.resolve(response(200, { agents: ['old'] }));
  const r = await pending;
  assert.equal(r.ok, true);
  assert.equal(client.stale(r), true);
});

test('401 stops polling instead of retrying', async () => {
  const { fetch, client, clock } = setup();
  const { p } = poller(client, clock, fetch);
  fetch.push(response(401, { error: { code: 'unauthenticated' } }));
  await p.start();
  assert.equal(p.state.status, 'unauthenticated');
  assert.deepEqual(clock.pending(), []);
});

test('bootstrap config accepts only the whitelist', () => {
  const c = normalizeConfig({ title: 'x'.repeat(65), poll: { list_ms: 5 }, quick_keys: ['esc', 'rm -rf', '1'], secret: 'no' });
  assert.equal(c.title, 'yinz');
  assert.equal(c.poll.list_ms, 3000);
  assert.deepEqual(c.quick_keys, ['esc', '1']);
  assert.equal('secret' in c, false);
  assert.deepEqual(normalizeConfig(null).timeouts, { get_ms: 10000, post_ms: 45000 });
  assert.deepEqual(normalizeConfig(null).sections, []);
  assert.deepEqual(normalizeConfig({ sections: 'nope' }).sections, []);
});

test('bootstrap sections keep valid, unique entries up to the limit', () => {
  const ok = (id, label = 'Lab', module = `/static/plugins/${id}/main.js`) => ({ id, label, module });
  const sections = normalizeConfig({
    sections: [
      ok('lab', 'Swamp Lab'),
      { ...ok('extra'), secret: 'dropped' },
      ok('lab', 'Duplicate'),
      ok('Upper'), ok('-lead'), ok('a'.repeat(33)), ok(7),
      ok('blank', '   '), ok('ctl', 'bad\u0007'), ok('c1', 'bad\u0085'), ok('long', 'x'.repeat(33)), ok('wide', '🙂'.repeat(32)),
      ok('abs', 'L', 'https://evil.example/static/plugins/x/main.js'), ok('proto', 'L', '//evil.example/static/plugins/x/main.js'),
      ok('app', 'L', '/static/app.js'), ok('flat', 'L', '/static/plugins/main.js'), ok('up', 'L', '/static/plugins/x/../app.js'),
      ok('dot', 'L', '/static/plugins/./x/main.js'), ok('query', 'L', '/static/plugins/x/main.js?v=1'),
      ok('css', 'L', '/static/plugins/x/main.css'), ok('huge', 'L', `/static/plugins/x/${'a'.repeat(240)}.js`),
      null, 'string',
      ...['s1', 's2', 's3', 's4', 's5', 's6', 's7'].map((id) => ok(id)),
    ],
  }).sections;
  assert.deepEqual(sections.map((s) => s.id), ['lab', 'extra', 'wide', 's1', 's2', 's3', 's4', 's5']);
  assert.deepEqual(sections[0], { id: 'lab', label: 'Swamp Lab', module: '/static/plugins/lab/main.js' });
  assert.equal('secret' in sections[1], false);
  assert.ok(Object.isFrozen(sections) && Object.isFrozen(sections[0]));
});

test('section routes round-trip exact URL-safe subpaths for registered ids only', () => {
  const sections = [{ id: 'lab' }, { id: 'x-2' }];
  const storage = safeStorage(() => new LogStorage());
  assert.deepEqual(parseHash('#/s/lab', sections), { view: 'section', id: 'lab', path: '' });
  assert.equal(sectionHash('lab'), '#/s/lab');
  const texts = ['café ü', 'a b', 'x/y', '"<>`', '?#%', '界🙂'];
  const segments = texts.map((text) => encodeURIComponent(text));
  const paths = ['runs/42', "!$&'()*+,;=:@~-._", 'A/b/C%2F%20', segments.join('/'), 'x'.repeat(1024)];
  for (const route of paths) {
    const hash = sectionHash('x-2', route);
    assert.deepEqual(parseHash(hash, sections), { view: 'section', id: 'x-2', path: route });
    // Browsers keep these hashes verbatim, so location.hash reads back unchanged.
    const url = new URL('https://phone.example/');
    url.hash = hash;
    assert.equal(url.hash, hash);
    assert.equal(saveReturn(storage, hash), true);
    assert.equal(takeReturn(storage), hash);
  }
  assert.deepEqual(parseHash(sectionHash('lab', segments.join('/')), sections).path.split('/').map(decodeURIComponent), texts);
  for (const bad of ['café', 'a b', 'a"b', 'a<b', 'a`b', 'a?b', 'a#b', 'a//b', '/a', 'a/', '%', '%2', '%zz', 'a\\b', 'a^b', 'a{b}',
    'a|b', 'a[b]', 'x'.repeat(1025), '\u0000']) {
    assert.equal(validSectionPath(bad), false, bad);
    assert.throws(() => sectionHash('lab', bad), TypeError);
    assert.deepEqual(parseHash(`#/s/lab/${bad}`, sections), { view: 'list' }, bad);
  }
  assert.throws(() => sectionHash('Lab'), TypeError);
  for (const hash of ['#/s/nope', '#/s/lab/', '#/s/', '#/s', '#/s/LAB', '#/s/lab?x=1']) {
    assert.deepEqual(parseHash(hash, sections), { view: 'list' }, hash);
  }
  // Without registrations every section hash opens Agents.
  assert.deepEqual(parseHash('#/s/lab'), { view: 'list' });
  // Existing routes are unchanged.
  assert.deepEqual(parseHash(groupHash('["s",0]'), sections), { view: 'list', groupKey: '["s",0]' });
  assert.equal(parseHash(detailHash({ id: 'a', run: 'r' }), sections).view, 'detail');
});

// ---- static tree policy -------------------------------------------------------

const SERVED = /\.(js|mjs|css|svg|png|ico|webmanifest|shortcut|json|woff2|txt)$/;

function walk(dir, out = []) {
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    const p = path.join(dir, entry.name);
    if (entry.isDirectory()) walk(p, out);
    else out.push(p);
  }
  return out;
}

function specifiers(source) {
  const out = [];
  const re = /(?:^|[;\s}])(?:import|export)\s*(?:[\w*{}\s,$]+?\s*from\s*)?["']([^"']+)["']|import\s*\(\s*(["'`]?)([^"'`)]*)\2\s*\)/g;
  let m;
  while ((m = re.exec(source))) out.push(m[1] ?? `dynamic:${m[2]}${m[3]}`);
  // Minified vendor files: `from"x"` without whitespace.
  for (const f of source.matchAll(/from\s*"([^"]+)"/g)) out.push(f[1]);
  return [...new Set(out)];
}

test('static import graph resolves to local files with relative specifiers only', () => {
  const entries = ['app.js', 'login.js'];
  const seen = new Set();
  const queue = entries.map((e) => path.join(STATIC_DIR, e));
  while (queue.length) {
    const file = queue.pop();
    if (seen.has(file)) continue;
    seen.add(file);
    assert.ok(fs.existsSync(file), `missing module ${path.relative(STATIC_DIR, file)}`);
    const source = fs.readFileSync(file, 'utf8');
    const relative = path.relative(STATIC_DIR, file);
    for (const spec of specifiers(source)) {
      // The section loader is the one audited computed import (views/section.js).
      if (spec === 'dynamic:url' && relative === path.join('views', 'section.js')) continue;
      assert.ok(!spec.startsWith('dynamic:'), `dynamic import in ${file}: ${spec}`);
      assert.match(spec, /^\.\.?\//, `non-relative specifier ${spec} in ${path.relative(STATIC_DIR, file)}`);
      const target = path.resolve(path.dirname(file), spec);
      assert.ok(target.startsWith(STATIC_DIR + path.sep), `escapes static tree: ${spec}`);
      assert.ok(SERVED.test(target), `unserved extension: ${spec}`);
      queue.push(target);
    }
  }
  for (const m of ['api.js', 'timeline.js', 'submission.js', 'views/ui.js', 'views/list.js', 'views/detail.js', 'views/sheets.js',
    'views/inspector.js', 'section-host.js', 'views/section.js', 'views/shell.js',
    'vendor/preact.module.js', 'vendor/hooks.module.js', 'vendor/htm.module.js']) {
    assert.ok(seen.has(path.join(STATIC_DIR, m)), `${m} not reachable from entries`);
  }
});

test('static tree stays within served limits and CSP policy', () => {
  const files = walk(STATIC_DIR);
  const served = files.filter((f) => SERVED.test(f));
  let total = 0;
  for (const f of served) {
    const size = fs.statSync(f).size;
    total += size;
    assert.ok(size <= 2 * 1024 * 1024, `${f} too large`);
    assert.ok(path.relative(STATIC_DIR, f).split(path.sep).length <= 6, `${f} too deep`);
  }
  assert.ok(served.length <= 256);
  assert.ok(total <= 8 * 1024 * 1024);
  for (const required of ['app.js', 'login.js', 'app.css', 'manifest.webmanifest', 'icon.svg', 'icon-192.png', 'icon-512.png',
    'vendor/LICENSE-preact.txt', 'vendor/LICENSE-htm.txt']) {
    assert.ok(served.includes(path.join(STATIC_DIR, required)), `missing ${required}`);
  }
  const app = served.filter((f) => /\.m?js$/.test(f) && !f.includes(`${path.sep}vendor${path.sep}`));
  const sectionLoader = path.join(STATIC_DIR, 'views', 'section.js');
  for (const f of [...app, ...served.filter((f) => f.includes(`${path.sep}vendor${path.sep}`) && f.endsWith('.js'))]) {
    const s = fs.readFileSync(f, 'utf8');
    assert.ok(!/\beval\s*\(|new\s+Function\s*\(/.test(s), `eval/new Function in ${f}`);
    const imports = [...s.matchAll(/import\s*\(/g)];
    if (f !== sectionLoader) {
      assert.equal(imports.length, 0, `dynamic import in ${f}`);
      continue;
    }
    // Exactly one, inside the audited importSection definition.
    const definition = 'const importSection = (url) => import(url);';
    const start = s.indexOf(definition);
    assert.equal(imports.length, 1, `dynamic imports in ${f}`);
    assert.ok(start >= 0 && imports[0].index > start && imports[0].index < start + definition.length, `import( outside importSection in ${f}`);
  }
  for (const f of app) {
    const s = fs.readFileSync(f, 'utf8');
    const rel = path.relative(STATIC_DIR, f);
    const dangerous = (s.match(/dangerouslySetInnerHTML/g) || []).length;
    assert.equal(dangerous, rel === path.join('views', 'ui.js') ? 1 : 0, `dangerouslySetInnerHTML in ${rel}`);
    assert.ok(!/\.innerHTML|outerHTML|insertAdjacentHTML|document\.write/.test(s), `HTML sink in ${rel}`);
    assert.ok(!/\bstyle\s*=|\bstyle:\s|setAttribute\(\s*['"]style|\.style\./.test(s), `inline style in ${rel}`);
    assert.ok(!/\son[a-z]+\s*=\s*["']/.test(s), `on* attribute markup in ${rel}`);
    const logging = [...s.matchAll(/console\.(log|info|debug|warn|error)/g)];
    if (rel !== 'section-host.js') {
      assert.equal(logging.length, 0, `console logging in ${rel}`);
      continue;
    }
    // Exactly one audited sink: a failed plugin section's own error, which the
    // page replaces with a generic banner. Credentials never reach it.
    const reporter = 'function logSectionError(error, section) {';
    const start = s.indexOf(reporter);
    const end = start < 0 ? -1 : s.indexOf('\n}\n', start);
    assert.equal(logging.length, 1, `console logging in ${rel}`);
    assert.equal(logging[0][0], 'console.error', `console logging in ${rel}`);
    assert.ok(start >= 0 && logging[0].index > start && logging[0].index < end, `console logging outside logSectionError in ${rel}`);
  }
  const manifest = JSON.parse(fs.readFileSync(path.join(STATIC_DIR, 'manifest.webmanifest'), 'utf8'));
  assert.equal(manifest.start_url, '/');
  assert.equal(manifest.scope, '/');
  assert.equal(manifest.display, 'standalone');
  const png = (name) => {
    const b = fs.readFileSync(path.join(STATIC_DIR, name));
    assert.equal(b.subarray(0, 8).toString('hex'), '89504e470d0a1a0a');
    return [b.readUInt32BE(16), b.readUInt32BE(20)];
  };
  for (const icon of manifest.icons) {
    const name = icon.src.replace('/static/', '');
    assert.ok(fs.existsSync(path.join(STATIC_DIR, name)), icon.src);
    if (icon.type === 'image/png') {
      const [w, h] = png(name);
      assert.equal(icon.sizes, `${w}x${h}`);
    } else {
      assert.equal(icon.type, 'image/svg+xml');
      assert.equal(icon.sizes, 'any');
    }
  }
  assert.ok(files.some((f) => /sw\.js$/.test(f)), 'push service worker is shipped');
  assert.equal(manifest.id, '/');
});

test('view modules import without a DOM; DOM entry points parse as ES modules', async () => {
  const { execFileSync } = await import('node:child_process');
  for (const m of ['push.js', 'views/notifications.js', 'views/ui.js', 'views/sheets.js', 'views/list.js', 'views/detail.js', 'views/composer.js', 'views/keys.js', 'app-route.js',
    'views/inspector.js', 'section-host.js', 'views/section.js', 'views/shell.js']) {
    const mod = await import(staticUrl(m));
    assert.ok(Object.keys(mod).length > 0, m);
  }
  for (const entry of ['app.js', 'login.js', 'sw.js']) {
    execFileSync(process.execPath, ['--input-type=module', '--check'], { input: fs.readFileSync(path.join(STATIC_DIR, entry)) });
  }
});

const { decodeBinaryFrame } = await import(staticUrl('views/term.js'));
const exampleHeader = '{"type":"frame","terminal":{"cols":120,"rows":40,"cursor":"abc:1024","snapshot":false,"snapshot_continues":false,"supports_kitty_keyboard_protocol":false},"input":true}';

function binaryMessage(header, output = []) {
  const json = Buffer.from(header);
  const bytes = new Uint8Array(4 + json.length + output.length);
  new DataView(bytes.buffer).setUint32(0, json.length);
  bytes.set(json, 4);
  bytes.set(output, 4 + json.length);
  return bytes.buffer;
}

test('binary-v1 shared example keeps arbitrary output and empty settlement as byte views', () => {
  for (const output of [[0, 0xff, 0x1b, 0x5b], []]) {
    const buffer = new Uint8Array([0, 0, 0, 0xa8, ...Buffer.from(exampleHeader), ...output]).buffer;
    const { terminal: { data, ...terminal }, ...envelope } = decodeBinaryFrame(buffer, true);
    assert.deepEqual({ ...envelope, terminal }, JSON.parse(exampleHeader));
    assert.ok(data instanceof Uint8Array);
    assert.equal(data.buffer, buffer);
    assert.equal(data.byteOffset, 172);
    assert.deepEqual([...data], output);
  }
});

test('binary terminal limits cover the prefix, UTF-8 header and entire message', () => {
  const buffer = binaryMessage(exampleHeader);
  for (let size = 0; size < buffer.byteLength; size++) {
    assert.throws(() => decodeBinaryFrame(buffer.slice(0, size), true), /length/);
  }
  for (const length of [0, 0xffffffff]) {
    const invalid = buffer.slice();
    new DataView(invalid).setUint32(0, length);
    assert.throws(() => decodeBinaryFrame(invalid, true), /length/);
  }
  const max = 4 * 1024 * 1024;
  const full = binaryMessage(exampleHeader.padEnd(1024), new Uint8Array(max - 1028));
  assert.equal(decodeBinaryFrame(full, true).terminal.data.length, max - 1028);
  assert.throws(() => decodeBinaryFrame(binaryMessage(exampleHeader.padEnd(1025)), true), /length/);
  assert.throws(() => decodeBinaryFrame(binaryMessage(exampleHeader, new Uint8Array(max + 1 - buffer.byteLength)), true), /length/);
  const invalid = Buffer.from(exampleHeader);
  invalid[invalid.indexOf('abc')] = 0xff; // replacement decoding would accept this cursor
  assert.throws(() => decodeBinaryFrame(binaryMessage(invalid), true), TypeError);
  assert.throws(() => decodeBinaryFrame(binaryMessage('{'), true), SyntaxError);
});

test('binary frames require valid geometry, cursor, flags and admission-only input', () => {
  const { terminal } = JSON.parse(exampleHeader);
  const decode = (message, admission = true) => decodeBinaryFrame(binaryMessage(JSON.stringify(message)), admission);
  const frame = (changes) => ({ type: 'frame', terminal: { ...terminal, ...changes } });
  for (const message of [null, {}, { type: 'error', terminal }, { type: 'frame', terminal: null },
    { type: 'frame', terminal: [] }, ...[0, -1, 1.5, 4097, '120', null, undefined].flatMap((n) => [frame({ cols: n }), frame({ rows: n })]),
    ...['', 1, null, undefined, 'é'.repeat(33), '\ud800'].map((cursor) => frame({ cursor })),
    frame({ data: '' }), frame({ input: true }), frame({ snapshot: 1 }), frame({ snapshot_continues: 'false' }),
    frame({ supports_kitty_keyboard_protocol: undefined }), { ...frame(), input: 'true' }, { ...frame(), input: null }]) {
    assert.throws(() => decode(message), /Invalid terminal frame/, JSON.stringify(message));
  }
  for (const input of [true, false]) {
    assert.equal(decode({ ...frame(), input }).input, input);
    assert.throws(() => decode({ ...frame(), input }, false), /Invalid terminal frame/);
  }
  assert.equal(decode(frame({ cols: 4096, rows: 1, cursor: 'é'.repeat(32) })).input, undefined);
});

test('xterm parses split UTF-8 and escape sequences across binary updates', async () => {
  const { Terminal } = await import(staticUrl('vendor/xterm.mjs'));
  const term = new Terminal({ allowProposedApi: true });
  const { type, terminal } = JSON.parse(exampleHeader);
  try {
    for (const output of [[0xe7], [0x95, 0x8c, 0x1b, 0x5b], [0x33, 0x31, 0x6d, 0x41]]) {
      const frame = decodeBinaryFrame(binaryMessage(JSON.stringify({ type, terminal }), output), false);
      await new Promise((done) => term.write(frame.terminal.data, done));
    }
    const line = term.buffer.active.getLine(0);
    assert.equal(line.translateToString(true), '界A');
    assert.equal(line.getCell(2).getFgColor(), 1);
  } finally {
    term.dispose();
  }
});

test('terminal typing is sent or lost a burst at a time', async () => {
  const { createTypingGate } = await import(staticUrl('views/term.js'));
  const clock = new FakeClock();
  const says = [];
  const gate = createTypingGate({ gapMs: 1000, onChange: (state) => says.push(state), setTimeout: clock.setTimeout, clearTimeout: clock.clearTimeout });
  const latest = () => says.at(-1);
  assert.equal(gate.admits(true), true);
  assert.equal(latest(), null);
  // Keys while the terminal takes no input are lost, and so is the rest of the burst.
  assert.equal(gate.admits(false), false);
  assert.equal(latest(), 'burst');
  for (let i = 0; i < 5; i += 1) {
    await clock.advance(999);
    assert.equal(gate.admits(true), false);
  }
  assert.equal(latest(), 'burst');
  // After a pause, typing is sent again. The loss is told until then.
  await clock.advance(1000);
  assert.equal(latest(), 'told');
  assert.equal(gate.admits(true), true);
  assert.equal(latest(), null);
  assert.deepEqual(clock.pending(), []);
  // Esc and Ctrl+C do not wait for the pause, but they need a terminal that takes input.
  assert.equal(gate.admits(false, true), false);
  assert.equal(latest(), 'burst');
  assert.equal(gate.admits(true, true), true);
  // They do not end the burst: "ihello", Esc and "dd" must not become Esc and "dd".
  assert.equal(latest(), 'burst');
  assert.equal(gate.admits(true), false);
  await clock.advance(999);
  assert.equal(gate.admits(true, true), true);
  await clock.advance(999);
  assert.equal(gate.admits(true), false);
  await clock.advance(1000);
  assert.equal(latest(), 'told');
  assert.equal(gate.admits(true, true), true);
  assert.equal(latest(), null);
  assert.equal(gate.admits(true), true);
  // An input method shows its typing before it sends anything. That is no pause.
  gate.extend();
  assert.equal(latest(), null);
  gate.lose();
  await clock.advance(900);
  gate.extend();
  await clock.advance(900);
  assert.equal(gate.admits(true), false);
  // Refresh and Reconnect start afresh. Unmounting leaves no timer that reports.
  gate.lose();
  gate.reset();
  assert.equal(latest(), null);
  assert.equal(gate.admits(true), true);
  // Keys that a dead connection took before the ones typed now: told, but nothing is dropped.
  gate.tell();
  assert.equal(latest(), 'told');
  assert.equal(gate.admits(true), true);
  assert.equal(latest(), null);
  gate.lose();
  gate.tell();
  assert.equal(latest(), 'burst');
  gate.stop();
  const count = says.length;
  await clock.advance(5000);
  assert.equal(says.length, count);
});

test('the terminal has one status line', async () => {
  const { terminalStatus } = await import(staticUrl('views/term.js'));
  const desktop = (state) => terminalStatus({ desktop: true, ...state });
  const waiting = (state) => { const { text, busy, wayIn } = desktop(state); assert.equal(wayIn, null); return [text, busy]; };
  assert.deepEqual(waiting({ phase: 'connecting' }), ['Connecting to the terminal…', true]);
  assert.deepEqual(waiting({ phase: 'paused' }), ['Reconnecting… typing is paused.', true]);
  // A planned rollover keeps what is typed, so it does not call typing paused.
  assert.deepEqual(waiting({ phase: 'holding' }), ['Reconnecting…', true]);
  // A banner names the trouble, so the line does not promise a reconnect.
  assert.deepEqual(waiting({ phase: 'paused', trouble: true }), ['Typing is paused.', false]);
  assert.deepEqual(waiting({ phase: 'connecting', trouble: true }), ['Typing is paused.', false]);
  assert.deepEqual(waiting({ phase: 'stopped' }), ['Typing is paused.', false]);
  // Where typing goes, or the control that leads there.
  assert.deepEqual(desktop({ phase: 'live', typing: true }), { text: 'Typing goes to this agent.', hint: 'F6 leaves the terminal.', busy: false, wayIn: null });
  assert.deepEqual(desktop({ phase: 'live' }), { text: null, hint: null, busy: false, wayIn: 'Type in terminal' });
  // Lost keys are told in every phase, and stay told beside the way in.
  assert.deepEqual(waiting({ phase: 'connecting', lost: 'burst' }), ['Connecting… some keys were not sent.', true]);
  assert.deepEqual(waiting({ phase: 'paused', lost: 'told' }), ['Reconnecting… some keys were not sent.', true]);
  assert.deepEqual(waiting({ phase: 'paused', trouble: true, lost: 'burst' }), ['Typing is paused. Some keys were not sent.', false]);
  assert.equal(desktop({ phase: 'live', typing: true, lost: 'burst' }).text, 'Some keys were not sent. Pause, then type again.');
  assert.equal(desktop({ phase: 'live', typing: true, lost: 'told' }).text, 'Some keys were not sent. Check the line.');
  assert.deepEqual(desktop({ phase: 'live', lost: 'told' }), { text: 'Some keys were not sent.', hint: null, busy: false, wayIn: 'Type again' });
  assert.equal(desktop({ phase: 'live', typing: true, lost: 'told', copied: true }).text, 'Copied.');
  // Narrower windows keep a short line and say nothing while all is well.
  const phone = (state) => terminalStatus(state).text;
  assert.equal(phone({ phase: 'connecting' }), 'Connecting…');
  assert.equal(phone({ phase: 'paused' }), 'Reconnecting…');
  assert.equal(phone({ phase: 'paused', trouble: true }), null);
  assert.equal(phone({ phase: 'live', typing: true }), null);
  // From 720px there is room to name the way out while the focus is inside.
  const wide = (state) => { const { text, hint, wayIn } = terminalStatus({ wide: true, ...state }); return [text, hint, wayIn]; };
  assert.deepEqual(wide({ phase: 'live', typing: true }), [null, 'F6 leaves Term.', null]);
  assert.deepEqual(wide({ phase: 'live' }), [null, null, null]);
  assert.deepEqual(wide({ phase: 'stopped', typing: true }), [null, null, null]);
  assert.equal(terminalStatus({ phase: 'live', typing: true }).hint, null);
  assert.equal(terminalStatus({ phase: 'live' }).wayIn, null);
  assert.equal(phone({ phase: 'live', lost: 'burst' }), 'Some keys were not sent. Pause, then type again.');
});

test('hash routes round-trip and never accept malformed ids', async () => {
  const { parseHash, detailHash } = await import(staticUrl('app-route.js'));
  const hash = detailHash({ id: 'live:dev:7', run: 'run 1', tab: 'term' });
  assert.equal(hash, '#/a/live%3Adev%3A7?run=run+1&tab=term');
  assert.deepEqual(parseHash(hash.replace('tab=term', 'tab=screen')), parseHash(hash));
  assert.deepEqual(parseHash(hash), { view: 'detail', id: 'live:dev:7', run: 'run 1', tab: 'term', bind: true });
  assert.equal(parseHash(detailHash({ id: 'x', run: 'r', bind: false })).bind, false);
  assert.deepEqual(parseHash('#/'), { view: 'list' });
  assert.deepEqual(parseHash('#/a/%E0%A4%A'), { view: 'list' });
  assert.equal(parseHash('#/a/x?tab=evil').tab, null);
});

test('tab=split round-trips, with and without bind=0', async () => {
  const { parseHash, detailHash } = await import(staticUrl('app-route.js'));
  const live = detailHash({ id: 'x', run: 'r', tab: 'split' });
  assert.equal(live, '#/a/x?run=r&tab=split');
  assert.deepEqual(parseHash(live), { view: 'detail', id: 'x', run: 'r', tab: 'split', bind: true });
  const stored = detailHash({ id: 'x', run: 'r', tab: 'split', bind: false });
  assert.equal(stored, '#/a/x?run=r&tab=split&bind=0');
  assert.deepEqual(parseHash(stored), { view: 'detail', id: 'x', run: 'r', tab: 'split', bind: false });
  assert.equal(detailHash(parseHash(live)), live);
  // Unknown tabs still fall back to the default and are never written.
  assert.equal(parseHash('#/a/x?run=r&tab=splits').tab, null);
  assert.equal(detailHash({ id: 'x', run: 'r', tab: 'splits' }), '#/a/x?run=r');
});

test('centerView: Split shows on desktop for live agents', async () => {
  const { centerView } = await import(staticUrl('app-route.js'));
  const live = { actions: true, pending: false };
  const pending = { actions: false, pending: true };
  const gone = { actions: false, pending: false };
  for (const agent of [live, pending, gone]) {
    assert.equal(centerView('split', { tier: 'phone', ...agent }), 'timeline');
  }
  assert.equal(centerView('term', { tier: 'phone', ...live }), 'term');
  assert.equal(centerView('term', { tier: 'phone', ...pending }), 'term');
  assert.equal(centerView('term', { tier: 'phone', ...gone }), 'timeline');
  assert.equal(centerView('details', { tier: 'phone', ...live }), 'details');
  assert.equal(centerView('timeline', { tier: 'phone', ...live }), 'timeline');
  // Drawer tier (720-1099 px): Split shows Term with a live or pending agent.
  assert.equal(centerView('split', { tier: 'split', ...live }), 'term');
  assert.equal(centerView('split', { tier: 'split', ...pending }), 'term');
  assert.equal(centerView('split', { tier: 'split', ...gone }), 'timeline');
  assert.equal(centerView('details', { tier: 'split', ...live }), 'timeline');
  assert.equal(centerView('split', { tier: 'desktop', ...live }), 'split');
  assert.equal(centerView('split', { tier: 'desktop', ...pending }), 'term');
  assert.equal(centerView('details', { tier: 'desktop', ...live }), 'timeline');
  // Stored runs (bind=0), gone, rejected and unavailable agents fall back to Timeline.
  for (const tier of ['phone', 'split', 'desktop']) {
    assert.equal(centerView('split', { tier, ...gone }), 'timeline');
    assert.equal(centerView('term', { tier, ...gone }), 'timeline');
    assert.equal(centerView('term', { tier, ...pending }), 'term');
    assert.equal(centerView('timeline', { tier, ...live }), 'timeline');
    assert.equal(centerView(null, { tier, ...live }), 'timeline');
  }
});

test('splitBlocked names the first reason Split is unavailable', async () => {
  const { splitBlocked } = await import(staticUrl('app-route.js'));
  const unavailable = 'Actions are disabled while the agent is unavailable.';
  assert.equal(splitBlocked({ actions: true }), null);
  assert.equal(splitBlocked({ actions: false }), unavailable);
  assert.equal(splitBlocked({ actions: false, connecting: true }), 'Still connecting to this agent.');
});

test('freshnessText says that nothing has loaded yet instead of giving an age', () => {
  const error = { ok: false, kind: 'network', status: 0 };
  assert.equal(freshnessText({ status: 'offline', updatedAt: null, error }, 1000), 'Offline · not loaded yet');
  assert.match(freshnessText({ status: 'error', updatedAt: null, error }, 1000), / · not loaded yet$/);
  assert.match(freshnessText({ status: 'retrying', updatedAt: null, error, retryAfterAt: 5000 }, 1000), / Retrying in 4s · not loaded yet$/);
  assert.equal(freshnessText({ status: 'idle', updatedAt: undefined }, 1000), 'not loaded yet');
  assert.equal(freshnessText({ status: 'ok', updatedAt: 1000 }, 1000), 'updated just now');
});

test('history entry markers: first load, new entries, traversals and foreign state', async () => {
  const { entryState } = await import(staticUrl('app-route.js'));
  const first = entryState(null, null);
  assert.deepEqual(first, { state: { yinzIndex: 0, yinzBack: false }, lastIndex: 0, changed: true });
  const pushed = entryState(null, first.lastIndex);
  assert.deepEqual(pushed, { state: { yinzIndex: 1, yinzBack: true }, lastIndex: 1, changed: true });
  // Traversal back to a known entry keeps its marker and moves the last index.
  const back = entryState(first.state, pushed.lastIndex);
  assert.deepEqual(back, { state: first.state, lastIndex: 0, changed: false });
  // A reload of a deep-linked entry stays without an app entry behind it.
  assert.equal(entryState({ yinzIndex: 4, yinzBack: false }, null).state.yinzBack, false);
  // Foreign keys survive marking; non-object states are replaced.
  assert.deepEqual(entryState({ other: 1 }, 2).state, { other: 1, yinzIndex: 3, yinzBack: true });
  assert.deepEqual(entryState('x', null).state, { yinzIndex: 0, yinzBack: false });
});

test('waiting age uses the server clock and only adds time since the response', async () => {
  const { waitingAge } = await import(staticUrl('api.js'));
  const MIN = 60000;
  const server = 1_000_000_000_000;
  // The device clock runs a day behind; only its elapsed 0 ms counts.
  const device = server - 1440 * MIN;
  const label = (age) => waitingAge({ last_hook_at_ms: server - age }, server, device, device)?.label ?? null;
  assert.deepEqual([0, MIN - 1, MIN, 59 * MIN, 60 * MIN, 47 * 60 * MIN, 48 * 60 * MIN].map(label),
    ['<1m', '<1m', '1m', '59m', '1h', '47h', '2d']);
  // A report newer than the response is not a negative age.
  assert.equal(label(-5 * MIN), '<1m');
  assert.equal(label(30 * 1440 * MIN), '30d');
  assert.equal(label(30 * 1440 * MIN + 1), null);
  assert.equal(waitingAge({ last_hook_at_ms: server - 4 * MIN }, server, device, device + MIN).label, '5m');
  assert.equal(waitingAge({ last_hook_at_ms: server - MIN }, server, device, device).spoken, 'waiting about 1 minute');
  assert.equal(waitingAge({ last_hook_at_ms: server - 120 * MIN }, server, device, device).spoken, 'waiting about 2 hours');
  for (const at of [null, undefined, '5', NaN]) assert.equal(waitingAge({ last_hook_at_ms: at }, server, device, device), null);
  assert.equal(waitingAge({ last_hook_at_ms: server }, undefined, device, device), null);
  assert.equal(waitingAge(null, server, device, device), null);
});

test('agent cards rank unseen finishes, questions, then latest prompts within each group', async () => {
  const { groupAgents, trackFinished } = await import(staticUrl('views/list.js'));
  const rows = [
    { id: 'unknown', state: 'busy', last_hook_at_ms: 999 },
    { id: 'other', session: 'peer', state: 'busy', last_prompt_at_ms: 999 },
    { id: 'permission', state: 'waiting', waiting_for_answer: false, last_prompt_at_ms: 40 },
    { id: 'question', state: 'waiting', waiting_for_answer: true, last_prompt_at_ms: 20 },
    { id: 'idle', state: 'idle', last_prompt_at_ms: 50 },
    { id: 'finished', state: 'idle', last_prompt_at_ms: 10 },
    { id: 'working', state: 'busy', last_prompt_at_ms: 40, last_reply: { revision: 100 } },
    { id: 'newer question', state: 'waiting', waiting_for_answer: true, last_prompt_at_ms: 30 },
    { id: 'undated', state: 'waiting', last_prompt_at_ms: null },
  ];
  const before = trackFinished(null, [{ ...rows[5], state: 'busy' }]);
  const seen = trackFinished(before, rows);
  const order = (history) => groupAgents(rows, history).map((group) => group.rows.map((row) => row.id));
  assert.deepEqual(order(seen), [
    ['finished', 'newer question', 'question', 'idle', 'permission', 'working', 'unknown', 'undated'],
    ['other'],
  ]);
  const read = trackFinished(seen, rows, { open: rows[5] });
  assert.deepEqual(order(read), order(seen));
  const refreshed = trackFinished(read, structuredClone(rows));
  assert.deepEqual(order(refreshed), order(seen));
  rows[0].state = 'idle';
  assert.deepEqual(order(trackFinished(refreshed, rows))[0],
    ['unknown', 'newer question', 'question', 'idle', 'permission', 'working', 'finished', 'undated']);
});

test('an agent is marked as finished until it is opened, works again or leaves', async () => {
  const { finishKey, trackFinished, isFinished } = await import(staticUrl('views/list.js'));
  const row = (id, state, session_id = 'conv-1') => ({ id, state, ref: { id, kind: 'codex', session_id } });
  const marks = (seen, rows) => rows.filter((item) => isFinished(seen, item)).map(({ id }) => id).join();
  // The first list only sets the baseline.
  let rows = [row('a', 'idle'), row('b', 'busy'), row('c', 'busy'), row('d', 'waiting'), row('e', 'busy')];
  let seen = trackFinished(null, rows, { open: rows[2] });
  assert.equal(marks(seen, rows), '');
  // The open agent, one that was interrupted and one that was waiting are not marked.
  rows = [row('a', 'idle'), row('b', 'idle'), row('c', 'idle'), row('d', 'idle'), row('e', 'idle')];
  const interruptions = new Map([[finishKey(rows[4]), { at: 0, requestId: 1 }]]);
  seen = trackFinished(seen, rows, { open: rows[2], interruptions, updatedAt: 1000, dataRequestId: 2 });
  assert.equal(marks(seen, rows), 'b');
  // A list that changes nothing keeps the same value, so nothing renders again.
  assert.equal(trackFinished(seen, rows, { open: rows[2] }), seen);
  assert.equal(marks(trackFinished(seen, rows, { open: rows[1] }), rows), '');
  assert.equal(marks(trackFinished(seen, []), rows), '');
  const working = [row('b', 'busy')];
  const again = trackFinished(seen, working);
  assert.equal(marks(again, working), '');
  assert.equal(marks(trackFinished(again, [row('b', 'idle')]), [row('b', 'idle')]), 'b');
  // Another conversation in the pane has not finished.
  const replaced = [row('b', 'idle', 'conv-2')];
  assert.equal(marks(trackFinished(again, replaced), replaced), '');
});

test('Finished belongs to the scoped agent, even with duplicate public IDs and shared conversations', async () => {
  const { trackFinished, isFinished } = await import(staticUrl('views/list.js'));
  const agent = { id: 'live:dev:7', state: 'idle', ref: { id: 'live:dev:7', kind: 'codex', session_id: 'shared' } };
  const detail_id = `peer-detail:v1:${'a'.repeat(64)}`;
  const peer = { ...agent, detail_id, current_session: false, ref: { ...agent.ref, id: detail_id } };
  const before = trackFinished(null, [agent, { ...peer, state: 'busy' }]);
  const seen = trackFinished(before, [agent, peer], { open: agent });
  assert.equal(isFinished(seen, peer), true);
  assert.equal(isFinished(seen, agent), false);
  const replacement = { ...agent, ref: { ...agent.ref, kind: 'claude' } };
  const working = trackFinished(null, [{ ...agent, state: 'busy' }]);
  assert.equal(isFinished(trackFinished(working, [replacement]), replacement), false);
});

test('incomplete peer identities do not share Finished badges', async () => {
  const { trackFinished, isFinished } = await import(staticUrl('views/list.js'));
  for (const ref of [{ id: '', kind: 'codex', session_id: 'shared' }, { id: 'ambiguous', kind: 'codex', session_id: '' }]) {
    const first = { id: 'live:dev:1', state: 'idle', ref };
    const second = { id: 'live:dev:2', state: 'idle', ref };
    const before = trackFinished(null, [first, { ...second, state: 'busy' }]);
    const seen = trackFinished(before, [first, second]);
    assert.equal(isFinished(seen, first), false);
    assert.equal(isFinished(seen, second), true);
  }
});

test('an interruption does not suppress Finished on the next conversation in the same pane', async () => {
  const { finishKey, trackFinished, isFinished } = await import(staticUrl('views/list.js'));
  const ref = { id: 'live:dev:7', kind: 'codex', session_id: 'first' };
  const interrupted = finishKey({ ref });
  const row = { id: ref.id, state: 'idle', ref: { ...ref, session_id: 'second' } };
  const before = trackFinished(null, [{ ...row, state: 'busy' }]);
  const interruptions = new Map([[interrupted, { at: 0, requestId: 1 }]]);
  const seen = trackFinished(before, [row], { interruptions, updatedAt: 1000, dataRequestId: 2 });
  assert.equal(isFinished(seen, row), true);
  assert.equal(interruptions.size, 0);
});

test('a cached list and a late read across a visibility change cannot clear a newer interruption', async () => {
  const { finishKey, trackFinished, isFinished } = await import(staticUrl('views/list.js'));
  const row = { id: 'pane', ref: { id: 'pane', kind: 'codex', session_id: 'one' }, state: 'idle' };
  const busy = { ...row, state: 'busy' };
  const { fetch, client, clock } = setup();
  const { p, setHidden } = poller(client, clock, fetch);
  const interruptions = new Map();
  let seen = null;
  function track(open = false) {
    const { data, updatedAt, dataRequestId } = p.state;
    seen = trackFinished(seen, data.agents, {
      open: open ? data.agents[0] : null, interruptions, updatedAt, dataRequestId,
    });
  }
  fetch.push(response(200, { agents: [row] }));
  await p.start();
  track(true);
  const held = fetch.hold();
  const pending = p.refresh();
  await flush();
  interruptions.set(finishKey(row), { at: clock.now(), requestId: p.requestId });
  setHidden(true);
  p.visibilityChanged();
  track();
  assert.equal(interruptions.size, 1);

  await clock.advance(500);
  held.resolve(response(200, { agents: [row] }));
  await pending;
  track();
  assert.equal(interruptions.size, 1);

  fetch.push(response(200, { agents: [busy] }), response(200, { agents: [row] }));
  setHidden(false);
  p.visibilityChanged();
  track(true);
  assert.equal(interruptions.size, 1);
  await flush();
  assert.equal(p.state.data.agents[0].state, 'busy');
  track();
  assert.equal(interruptions.size, 1);
  await p.refresh();
  track();
  assert.equal(isFinished(seen, row), false);
  assert.equal(interruptions.size, 0);
  p.stop();
});

test('only the interrupted task loses its Finished badge', async () => {
  const { finishKey, trackFinished, isFinished } = await import(staticUrl('views/list.js'));
  const row = { id: 'pane', ref: { id: 'pane', kind: 'codex', session_id: 'one' }, state: 'idle' };
  const busy = { ...row, state: 'busy' };
  const interruptions = new Map([[finishKey(row), { at: 500, requestId: 2 }]]);
  let seen = trackFinished(null, [busy]);
  // A delayed busy response cannot prove that work continued after Esc.
  seen = trackFinished(seen, [busy], { interruptions, updatedAt: 10500, dataRequestId: 2 });
  assert.equal(interruptions.size, 1);
  seen = trackFinished(seen, [row], { interruptions, updatedAt: 11000, dataRequestId: 3 });
  assert.equal(isFinished(seen, row), false);
  seen = trackFinished(seen, [busy], { interruptions, updatedAt: 14000, dataRequestId: 4 });
  seen = trackFinished(seen, [row], { interruptions, updatedAt: 17000, dataRequestId: 5 });
  assert.equal(isFinished(seen, row), true);
});

test('only a fresh busy list can expire an interruption after ten seconds', async () => {
  const { finishKey, trackFinished, isFinished } = await import(staticUrl('views/list.js'));
  const row = { id: 'pane', ref: { id: 'pane', kind: 'codex', session_id: 'one' }, state: 'idle' };
  const busy = { ...row, state: 'busy' };
  const interruptions = new Map([[finishKey(row), { at: 500, requestId: 2 }]]);
  let seen = trackFinished(null, [busy]);
  seen = trackFinished(seen, [busy], { interruptions, updatedAt: 10499, dataRequestId: 3 });
  assert.equal(interruptions.size, 1);
  seen = trackFinished(seen, [busy], { interruptions, updatedAt: 10500, dataRequestId: 4 });
  assert.equal(interruptions.size, 0);
  seen = trackFinished(seen, [row], { interruptions, updatedAt: 10501, dataRequestId: 5 });
  assert.equal(isFinished(seen, row), true);
});
