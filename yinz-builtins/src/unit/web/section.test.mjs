// node --test: plugin section host lifecycle and module context (DOM-free).
import test from 'node:test';
import assert from 'node:assert/strict';
import { flush, staticUrl } from './fakes.mjs';

const { createSectionContext, createSectionHost, restoreScroll } = await import(staticUrl('section-host.js'));
const { agentCardItems, detailCardGroups, parseHash } = await import(staticUrl('app-route.js'));

const SECTION = Object.freeze({ id: 'lab', label: 'Lab', module: '/static/plugins/lab/main.js' });

test('agent cards accept plain text and build links only to known sections', () => {
  const card = { id: 'issue', section: 'lab', registration: 'a'.repeat(32), text: '#3618 · triaged', badge: true, path: 'issues/3618' };
  const rival = { ...card, section: 'rival', registration: 'b'.repeat(32), badge: false, text: '<b>', path: undefined };
  const sections = [{ ...SECTION, registration: card.registration }, { id: 'rival', registration: rival.registration }];
  assert.deepEqual(agentCardItems([card, rival, card], sections), [
    { key: 'lab:issue', owner: sections[0], text: '#3618 · triaged', badge: true, href: '#/s/lab/issues/3618' },
    { key: 'rival:issue', owner: sections[1], text: '<b>', badge: false, href: null },
  ]);
  assert.deepEqual(agentCardItems(undefined, sections), []);
  assert.deepEqual(agentCardItems([card], [SECTION]), []);
  for (const bad of [{ registration: undefined }, { registration: rival.registration }, { section: 'gone' }, { path: '../a' }, { path: 'https://x' }, { path: '%2F/x' },
    { path: null }, { text: 'x'.repeat(129) }, { text: '\n' }, { badge: 'yes' }, { id: '' }]) {
    assert.deepEqual(agentCardItems([{ ...card, ...bad }], sections), []);
  }
});

test('detail groups use only the displayed live conversation, run and section registrations', () => {
  const lab = { ...SECTION, registration: 'a'.repeat(32) };
  const other = { id: 'other', label: 'Lab', registration: 'b'.repeat(32) };
  const issue = { section: lab.id, registration: lab.registration, id: 'issue', text: '#1', badge: true };
  const ref = { id: 'live:dev:7', kind: 'codex', session_id: 'conv-1' };
  const live = { id: ref.id, ref, run: 'run-7' };
  const listed = { ...live, plugin_cards: [
    issue, { ...issue, section: other.id, registration: other.registration, text: '#2' },
    { ...issue, id: 'title', text: 'Fix login' }, { ...issue, id: 'old', registration: other.registration },
  ] };
  const groups = (row, agent, run) => detailCardGroups(row, agent, run, [lab, other]);
  assert.deepEqual(groups(listed, live, live.run).map(([owner, items]) => [owner, items.map(i => i.text)]),
    [[lab, ['#1', 'Fix login']], [other, ['#2']]]);
  for (const changed of [{ session_id: 'conv-2' }, { kind: 'claude' }, { id: 'live:dev:8' }, { session_id: '' }]) {
    assert.deepEqual(groups({ ...listed, ref: { ...ref, ...changed } }, live, live.run), []);
  }
  assert.deepEqual(groups(listed, null, live.run), []);
  assert.deepEqual(groups(null, live, live.run), []);
  assert.deepEqual(groups(live, live, live.run), []);
  assert.deepEqual(groups(listed, live, 'archive'), []);
  assert.deepEqual(groups({ ...listed, run: 'new' }, live, live.run), []);
  assert.deepEqual(groups(listed, { ...live, run: 'new' }, live.run), []);
  assert.equal(groups({ ...listed, run: null }, { ...live, run: null }, undefined).length, 2);
  const detail_id = 'peer-detail:v1:' + 'a'.repeat(64);
  const peer = { ...listed, current_session: false, detail_id, ref: { ...ref, id: detail_id } };
  assert.equal(groups(peer, peer, peer.run).length, 2);
  assert.deepEqual(groups(peer, live, live.run), []);
});

function fakeEnv() {
  const calls = [];
  const listeners = new Set();
  return {
    calls,
    listeners,
    config: { title: 'yinz', sections: [SECTION] },
    api: {
      get: (path, options) => {
        calls.push(['get', path, options]);
        return Promise.resolve({ ok: true });
      },
      post: (path, body, options) => {
        calls.push(['post', path, body, options]);
        return Promise.resolve({ ok: true });
      },
    },
    pushHash: (...args) => calls.push(['push', ...args]),
    replaceHash: (...args) => calls.push(['replace', ...args]),
    toast: (text) => calls.push(['toast', text]),
    visibility: {
      isHidden: () => false,
      subscribe(listener) {
        listeners.add(listener);
        return () => listeners.delete(listener);
      },
    },
  };
}

function harness(modules, env = fakeEnv()) {
  const states = [];
  const logged = [];
  const imports = [];
  const cache = new Map();
  let element;
  const make = () => createSectionHost({
    importModule: (url) => {
      imports.push(url);
      const module = modules[url];
      return module instanceof Error ? Promise.reject(module) : Promise.resolve(module);
    },
    makeElement: () => (element = { id: 'mount' }),
    cache,
    makeContext: (controller) => createSectionContext({ env, section: SECTION, controller }),
    onState: (state) => states.push(state),
    logError: (error, section) => logged.push([section?.id, error]),
  });
  return { env, states, logged, imports, get element() { return element; }, make };
}

function recordingModule({ update = true, failOn } = {}) {
  const log = [];
  let ctx = null;
  return {
    log,
    get ctx() {
      return ctx;
    },
    mount(element, context) {
      ctx = context;
      log.push(['mount', element.id, context.route.path]);
      if (failOn === 'mount') throw new Error('mount failed');
      const instance = {
        unmount() {
          log.push(['unmount']);
          if (failOn === 'unmount') throw new Error('cleanup failed');
        },
      };
      if (update) {
        instance.update = ({ path }) => {
          log.push(['update', path, context.route.path]);
          if (failOn === 'update') throw new Error('update failed');
        };
      }
      return instance;
    },
  };
}

test('mount, update, cleanup and a cached import per module URL', async () => {
  const module = recordingModule();
  const { states, imports, make } = harness({ [SECTION.module]: module });
  const host = make();
  await host.open(SECTION, 'runs/1');
  assert.deepEqual(states.map((s) => s.status), ['loading', 'ready']);
  assert.deepEqual(module.log, [['mount', 'mount', 'runs/1']]);
  await host.update('runs/2');
  assert.deepEqual(module.log.at(-1), ['update', 'runs/2', 'runs/2']);
  assert.equal(module.ctx.route.path, 'runs/2');
  await host.update('runs/2');
  assert.equal(module.log.length, 2, 'an unchanged path is not an update');
  host.close();
  assert.deepEqual(module.log.at(-1), ['unmount']);
  assert.equal(module.ctx.signal.aborted, true);
  // A second visit reuses the import.
  const again = make();
  await again.open(SECTION, '');
  assert.deepEqual(imports, [SECTION.module]);
  again.close();
});

test('without update, a subpath change remounts; a cleanup function is accepted', async () => {
  const log = [];
  const module = {
    mount(_element, ctx) {
      log.push(['mount', ctx.route.path]);
      return () => log.push(['cleanup', ctx.route.path]);
    },
  };
  const { make } = harness({ [SECTION.module]: module });
  const host = make();
  await host.open(SECTION, '');
  await host.update('a/b');
  assert.deepEqual(log, [['mount', ''], ['cleanup', ''], ['mount', 'a/b']]);
  host.close();
  assert.deepEqual(log.at(-1), ['cleanup', 'a/b']);
});

test('late cleanup after a subpath remount cannot clear the new page', async () => {
  let finish;
  const module = {
    mount(element, ctx) {
      element.text = ctx.route.path;
      if (ctx.route.path === 'issues/1') return new Promise(resolve => {
        finish = () => resolve(() => { element.text = ''; });
      });
    },
  };
  const page = harness({ [SECTION.module]: module });
  const host = page.make();
  const first = host.open(SECTION, 'issues/1');
  await flush();
  const previous = page.element;
  await host.update('issues/2');
  assert.equal(page.element.text, 'issues/2');
  finish();
  await first;
  assert.equal(previous.text, '');
  assert.equal(page.element.text, 'issues/2');
  assert.equal(host.state.status, 'ready');
  host.close();
});

test('a stale ctx cannot navigate, toast or keep visibility listeners', async () => {
  const module = recordingModule();
  const { env, make } = harness({ [SECTION.module]: module });
  const host = make();
  await host.open(SECTION, '');
  const { ctx } = module;
  assert.ok(Object.isFrozen(ctx));
  ctx.visibility.subscribe(() => {});
  assert.equal(env.listeners.size, 1);
  ctx.navigate('runs/42');
  ctx.navigate('', { replace: true });
  ctx.openAgents();
  ctx.openTimeline({ id: 'agent:7', run: 'r1' });
  ctx.toast('hi');
  assert.deepEqual(env.calls, [
    ['push', '#/s/lab/runs/42'],
    ['replace', '#/s/lab'],
    ['push', '#/'],
    ['push', '#/a/agent%3A7?run=r1&tab=timeline', undefined, { id: 'lab', path: '' }],
    ['toast', 'hi'],
  ]);
  assert.deepEqual(parseHash(env.calls[3][1]), { view: 'detail', id: 'agent:7', run: 'r1', tab: 'timeline', bind: true });
  host.close();
  env.calls.length = 0;
  ctx.navigate('runs/43');
  ctx.openAgents();
  ctx.openTimeline({ id: 'agent:7' });
  ctx.toast('late');
  assert.deepEqual(env.calls, []);
  assert.equal(env.listeners.size, 0);
  assert.deepEqual(ctx.visibility.subscribe(() => {})(), undefined);
  assert.equal(env.listeners.size, 0);
});

test('ctx.navigate and openTimeline reject paths outside the grammar', async () => {
  const module = recordingModule();
  const { env, make } = harness({ [SECTION.module]: module });
  const host = make();
  await host.open(SECTION, '');
  for (const bad of ['café', 'a b', 'a//b', '/a', '%2', 'a?b', 'a#b', 'x'.repeat(1025)]) {
    assert.throws(() => module.ctx.navigate(bad), TypeError, bad);
  }
  assert.throws(() => module.ctx.openTimeline({ id: ' ' }), TypeError);
  assert.throws(() => module.ctx.openTimeline({ id: 'a', run: 7 }), TypeError);
  assert.deepEqual(env.calls, []);
  module.ctx.navigate(encodeURIComponent('café ü'));
  assert.deepEqual(env.calls, [['push', '#/s/lab/caf%C3%A9%20%C3%BC']]);
  host.close();
});

test('ctx.api allows only /api/ paths, a signal and a bounded timeout', async () => {
  const module = recordingModule();
  const { env, make } = harness({ [SECTION.module]: module });
  const host = make();
  await host.open(SECTION, '');
  const { api, signal } = module.ctx;
  for (const bad of ['/static/x', 'https://evil.example/api/x', '//evil.example/api/x', 'api/x', 7]) {
    assert.throws(() => api.get(bad), TypeError);
    assert.throws(() => api.post(bad, {}), TypeError);
  }
  await api.get('/api/fixture', { auth: false, handleUnauthenticated: false, timeoutMs: 5 });
  await api.post('/api/fixture', { a: 1 }, { body: 'x', timeoutMs: 1e9 });
  const [get, post] = env.calls;
  assert.deepEqual(Object.keys(get[2]).sort(), ['signal', 'timeoutMs']);
  assert.equal(get[2].timeoutMs, 1000);
  assert.equal(get[2].signal, signal);
  assert.deepEqual(post.slice(0, 3), ['post', '/api/fixture', { a: 1 }]);
  assert.equal(post[3].timeoutMs, 300000);
  // A module signal is combined with the mount's, which aborts in-flight requests on unmount.
  let settle;
  env.api.get = (path, options) => {
    env.calls.push(['get', path, options]);
    return new Promise((resolve) => { settle = resolve; });
  };
  const own = new AbortController();
  const pending = api.get('/api/fixture', { signal: own.signal });
  const combined = env.calls[2][2].signal;
  assert.notEqual(combined, signal);
  assert.equal(combined.aborted, false);
  host.close();
  assert.equal(combined.aborted, true);
  settle({ ok: false });
  assert.deepEqual(await pending, { ok: false });
});

function countListeners(target) {
  const counts = { added: 0, removed: 0 };
  const add = target.addEventListener.bind(target);
  const remove = target.removeEventListener.bind(target);
  target.addEventListener = (...args) => { counts.added += 1; add(...args); };
  target.removeEventListener = (...args) => { counts.removed += 1; remove(...args); };
  return counts;
}

test('ctx.api releases the combining abort listeners when each request settles', async () => {
  const module = recordingModule();
  const { env, make } = harness({ [SECTION.module]: module });
  const host = make();
  await host.open(SECTION, '');
  const { api, signal } = module.ctx;
  const mountListeners = countListeners(signal);
  const owners = [];
  for (let i = 0; i < 100; i += 1) {
    const own = new AbortController();
    owners.push([own, countListeners(own.signal)]);
    await (i % 2 ? api.post('/api/fixture', {}, { signal: own.signal }) : api.get('/api/fixture', { signal: own.signal }));
  }
  assert.deepEqual(mountListeners, { added: 100, removed: 100 });
  assert.ok(owners.every(([, counts]) => counts.added === 1 && counts.removed === 1));
  // A settled request's module signal no longer reaches the request.
  const [first] = owners[0];
  const firstCombined = env.calls[0][2].signal;
  first.abort();
  assert.equal(firstCombined.aborted, false);

  // A rejected request and a synchronous throw release them too.
  env.api.get = () => Promise.reject(new Error('network'));
  await assert.rejects(api.get('/api/fixture', { signal: new AbortController().signal }), /network/);
  env.api.post = () => { throw new Error('sync'); };
  assert.throws(() => api.post('/api/fixture', {}, { signal: new AbortController().signal }), /sync/);
  assert.deepEqual(mountListeners, { added: 102, removed: 102 });
  // An already-aborted module signal adds nothing.
  const aborted = new AbortController();
  aborted.abort();
  env.api.get = (_path, options) => Promise.resolve(options.signal.aborted);
  assert.equal(await api.get('/api/fixture', { signal: aborted.signal }), true);
  assert.deepEqual(mountListeners, { added: 102, removed: 102 });
  host.close();
});

test('import rejection, a missing mount and throwing lifecycles become error states', async () => {
  const cases = [
    [new Error('404'), 'open'],
    [{}, 'open'],
    [{ mount: 'not a function' }, 'open'],
    [recordingModule({ failOn: 'mount' }), 'open'],
    [recordingModule({ failOn: 'update' }), 'update'],
    [recordingModule({ update: false, failOn: 'unmount' }), 'update'],
  ];
  for (const [module, phase] of cases) {
    const { states, logged, make } = harness({ [SECTION.module]: module });
    const host = make();
    await host.open(SECTION, '');
    if (phase === 'update') {
      assert.equal(states.at(-1).status, 'ready');
      await host.update('next');
    }
    assert.equal(states.at(-1).status, 'error', `${phase}: ${JSON.stringify(states)}`);
    assert.equal(typeof states.at(-1).error, 'string');
    // Only a module that did not load suggests that its plugin is down.
    assert.equal(states.at(-1).unloaded, module instanceof Error);
    // The page shows a generic banner, so the original error is reported for the author.
    assert.equal(logged.length, 1, `${phase}: ${JSON.stringify(logged)}`);
    assert.equal(logged[0][0], SECTION.id);
    if (module instanceof Error) assert.equal(logged[0][1], module);
    else if (module.log) assert.match(logged[0][1].message, /failed$/);
    else assert.match(String(logged[0][1].message), /mount\(element, ctx\)/);
    host.close();
  }
  // A throwing cleanup on leave is contained too.
  const leaving = recordingModule({ failOn: 'unmount' });
  const { make } = harness({ [SECTION.module]: leaving });
  const host = make();
  await host.open(SECTION, '');
  assert.doesNotThrow(() => host.close());
});

test('a failed mount retries on navigation and late imports after close are ignored', async () => {
  let fail = true;
  const log = [];
  const module = {
    mount(_element, ctx) {
      log.push(ctx.route.path);
      if (fail) throw new Error('first');
    },
  };
  const { states, make } = harness({ [SECTION.module]: module });
  const host = make();
  await host.open(SECTION, 'a');
  assert.equal(states.at(-1).status, 'error');
  fail = false;
  await host.update('b');
  assert.equal(states.at(-1).status, 'ready');
  assert.deepEqual(log, ['a', 'b']);
  host.close();

  let release;
  const slow = createSectionHost({
    importModule: () => new Promise((resolve) => { release = resolve; }),
    makeElement: () => ({}),
    makeContext: () => ({}),
    onState: (state) => states.push(state),
  });
  const before = states.length;
  const opened = slow.open(SECTION, '');
  slow.close();
  await flush();
  release({ mount: () => assert.fail('mounted after close') });
  await opened;
  await flush();
  assert.deepEqual(states.slice(before).map((s) => s.status), ['loading']);
});

test('the default error report goes to console.error with the section id and original error', async () => {
  const failure = new TypeError('rows is undefined');
  const calls = [];
  const original = console.error;
  console.error = (...args) => calls.push(args);
  try {
    const states = [];
    const host = createSectionHost({
      importModule: () => Promise.resolve({ mount() { throw failure; } }),
      makeElement: () => ({}),
      makeContext: () => ({}),
      onState: (state) => states.push(state),
    });
    await host.open(SECTION, '');
    assert.equal(states.at(-1).status, 'error');
    assert.equal(calls.length, 1);
    assert.equal(calls[0][0], 'yinz: section "lab" failed: rows is undefined');
    assert.equal(calls[0][1], failure);
    host.close();
  } finally {
    console.error = original;
  }
  // A throwing reporter cannot break containment.
  const states = [];
  const host = createSectionHost({
    importModule: () => Promise.resolve({ mount() { throw failure; } }),
    makeElement: () => ({}),
    makeContext: () => ({}),
    onState: (state) => states.push(state),
    logError: () => { throw new Error('reporter'); },
  });
  await host.open(SECTION, '');
  assert.equal(states.at(-1).status, 'error');
  host.close();
});

function fakeTimers() {
  const timers = new Map();
  let next = 0;
  return {
    timers,
    setTimeout: (fn, ms) => { next += 1; timers.set(next, { fn, ms }); return next; },
    clearTimeout: (id) => { timers.delete(id); },
    fire() { for (const [id, { fn }] of [...timers]) { timers.delete(id); fn(); } },
  };
}

function fakePort(height) {
  return {
    height,
    client: 100,
    scrollTop: 0,
    scrolls: [],
    scrollTo({ top }) {
      this.scrolls.push(top);
      this.scrollTop = Math.max(0, Math.min(top, this.height - this.client));
    },
  };
}

test('restoreScroll follows growing content until the offset is reachable', () => {
  const port = fakePort(150);
  const timers = fakeTimers();
  let attempt;
  let unwatched = 0;
  restoreScroll({ port: () => port, top: 600, timers, watch: (run) => { attempt = run; return () => { unwatched += 1; }; } });
  assert.equal(port.scrollTop, 50);
  assert.equal(unwatched, 0);
  port.height = 400;
  attempt();
  assert.equal(port.scrollTop, 300);
  port.height = 2000;
  attempt();
  assert.equal(port.scrollTop, 600);
  assert.equal(unwatched, 1);
  assert.equal(timers.timers.size, 0);
  // Later growth no longer moves the user's view.
  attempt();
  assert.deepEqual(port.scrolls, [600, 600, 600]);
});

test('restoreScroll ends at once when reachable, and on input, timeout or cancel', () => {
  const ready = fakePort(2000);
  let unwatched = 0;
  const watch = () => () => { unwatched += 1; };
  restoreScroll({ port: () => ready, top: 600, timers: fakeTimers(), watch });
  assert.equal(ready.scrollTop, 600);
  assert.equal(unwatched, 1);

  // User input ends the restore before the content arrives.
  const short = fakePort(150);
  let attempt;
  let cancel;
  restoreScroll({ port: () => short, top: 600, timers: fakeTimers(), watch: (run, stop) => { attempt = run; cancel = stop; return () => { unwatched += 1; }; } });
  cancel();
  assert.equal(unwatched, 2);
  short.height = 2000;
  attempt();
  assert.equal(short.scrollTop, 50);

  // The timeout ends it too.
  const timers = fakeTimers();
  const slow = fakePort(150);
  restoreScroll({ port: () => slow, top: 600, timers, timeoutMs: 5000, watch: (run) => { attempt = run; return () => { unwatched += 1; }; } });
  assert.equal([...timers.timers.values()][0].ms, 5000);
  timers.fire();
  assert.equal(unwatched, 3);
  slow.height = 2000;
  attempt();
  assert.equal(slow.scrollTop, 50);

  // The returned function cancels, and a missing port is retried later.
  let port = null;
  const stop = restoreScroll({ port: () => port, top: 600, timers: fakeTimers(), watch: (run) => { attempt = run; return () => { unwatched += 1; }; } });
  port = fakePort(150);
  attempt();
  assert.equal(port.scrollTop, 50);
  stop();
  stop();
  assert.equal(unwatched, 4);
});

test('action selections must match the displayed agent and exact event and never carry a submission', () => {
  const owner = { ...SECTION, registration: 'a'.repeat(32) };
  const agent = { id: 'live:dev:7', kind: 'codex', session_id: 'conv-1' };
  const event = { run: 'r', revision: 2, kind: 'message' };
  const selection = { token: 'b'.repeat(64), agent, card: 'issue', event };
  const item = { id: 'issue', section: owner.id, registration: owner.registration, text: 'Note', badge: false };
  const action = (change, target = event) => agentCardItems([{ ...item,
    action: { label: 'Comment', selection: { ...selection, ...change } } }], [owner], agent, target)[0].action;
  assert.deepEqual(action({ comment: 'injected' }).selection, selection);
  assert.equal(action({}, null), undefined);
  assert.equal(action({ event: null }, null).selection.event, null);
  for (const change of [{ token: '' }, { card: 'other' }, { agent: { ...agent, session_id: 'different' } },
    { event: null }, { event: { ...event, revision: 3 } }, { event: { ...event, run: 'other' } }]) {
    assert.equal(action(change), undefined);
  }
});

test('action selections distinguish identical publisher labels and expire with the offer', () => {
  const sections = ['lab', 'rival'].map(id => ({ id, label: 'Lab', registration: 'a'.repeat(32) }));
  const agent = { id: 'live:dev:7', kind: 'codex', session_id: 'conv-1' };
  const cards = sections.map(({ id, registration }) => ({
    id: 'issue', section: id, registration, text: '#1', badge: true,
    action: { label: 'Check', selection: { token: 'b'.repeat(64), agent, card: 'issue', event: null } },
  }));
  const [first, second] = agentCardItems(cards, sections, agent).map(item => item.action);
  assert.equal(first.publisher, 'Lab (lab)');
  assert.equal(second.publisher, 'Lab (rival)');
  assert.notEqual(first.key, second.key);
  const [only] = agentCardItems(cards, sections.slice(0, 1), agent);
  assert.equal(only.action.publisher, 'Lab');
  assert.equal(only.action.key, first.key);
  cards[0].action.selection.token = 'c'.repeat(64);
  assert.notEqual(agentCardItems(cards, sections, agent)[0].action.key, first.key);
});

test('Inspector selection is publisher scoped and needs both live reads for a recorded run', async () => {
  const { inspectorViews } = await import(staticUrl('app-route.js'));
  const { refreshedSections } = await import(staticUrl('api.js'));
  const lab = { ...SECTION, registration: 'a'.repeat(32) };
  const other = { id: 'other', label: 'Other', module: '/static/plugins/other/main.js', registration: 'b'.repeat(32) };
  const sections = refreshedSections([lab, other], []);
  assert.equal(refreshedSections([lab, other], sections), sections);
  assert.deepEqual(refreshedSections([{ ...lab, module: other.module }], sections), []);
  const ref = { id: 'live:dev:7', kind: 'codex', session_id: 'one' };
  const agent = { ref, id: ref.id, run: 'first' };
  const issue = { id: 'issue', section: 'lab', registration: lab.registration, text: '#1', badge: true, path: 'issues/1',
    inspector: { label: 'Lab', publisher: 7, version: 'a'.repeat(64) } };
  const rival = { ...issue, section: 'other', registration: other.registration,
    inspector: { label: 'Other', publisher: 8, version: 'b'.repeat(64) } };
  const versions = [issue.inspector.version, rival.inspector.version];
  const views = (cards, live = agent, allowed = versions, directory = sections) =>
    inspectorViews(detailCardGroups({ ...agent, plugin_cards: cards }, live, live.run, directory), live.ref, live.run, allowed);
  const both = views([issue, rival]);
  assert.deepEqual(both.map(view => view.label), ['Lab', 'Other']);
  assert.notEqual(both[0].id, both[1].id);
  assert.equal(views([{ ...issue, text: '#1 · updated' }])[0].key, both[0].key);
  assert.deepEqual(views([issue], agent, []), []);
  assert.deepEqual(views([issue], { ...agent, ref: { ...ref, session_id: 'replacement' } }), []);
  assert.deepEqual(views([issue], { ...agent, run: 'second' }), []);
  const replacement = { ...lab, registration: 'c'.repeat(32) };
  const next = refreshedSections([replacement], sections);
  assert.deepEqual(views([issue], agent, versions, next), []);
  const updated = views([{ ...issue, registration: replacement.registration }], agent, versions, next)[0];
  assert.equal(updated.id, both[0].id);
  assert.notEqual(updated.key, both[0].key);
  for (const bad of [{ label: ' ' }, { label: 'x'.repeat(33) }, { publisher: 'lab' }, { version: 'bad' }]) {
    assert.deepEqual(views([{ ...issue, inspector: { ...issue.inspector, ...bad } }]), []);
  }
  agent.run = null;
  assert.equal(views([issue], agent, [])[0].run, null);
});

test('a slow Inspector aborts immediately, cleans up late and cannot change another view', async () => {
  const env = fakeEnv();
  const states = [];
  let context, finish, cleaned = 0;
  const host = createSectionHost({
    makeElement: () => ({}), entry: 'mountInspector',
    importModule: async () => ({
      mountInspector(_element, ctx) {
        context = ctx;
        ctx.visibility.subscribe(() => {});
        return new Promise(resolve => { finish = resolve; });
      },
    }),
    makeContext: controller => createSectionContext({ env, section: SECTION, controller,
      inspector: { card: 'issue', agent: { id: 'pane', kind: 'codex', session_id: 'one' }, run: 'run' } }),
    onState: state => states.push(state.status),
  });
  const pending = host.open(SECTION, 'issues/1');
  await flush();
  assert.equal(context.inspector.agent.session_id, 'one');
  assert.equal(context.route.path, 'issues/1');
  assert.ok(Object.isFrozen(context.inspector.agent));
  host.close();
  assert.equal(context.signal.aborted, true);
  assert.equal(env.listeners.size, 0);
  context.navigate('late');
  context.toast('late');
  finish(() => { cleaned += 1; });
  await pending;
  assert.equal(cleaned, 1);
  assert.deepEqual(env.calls, []);
  assert.deepEqual(states, ['loading']);
});
