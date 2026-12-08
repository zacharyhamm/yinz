// node --test: plugin section host lifecycle and module context (DOM-free).
import test from 'node:test';
import assert from 'node:assert/strict';
import { flush, staticUrl } from './fakes.mjs';

const { createSectionContext, createSectionHost } = await import(staticUrl('section-host.js'));
const { parseHash } = await import(staticUrl('app-route.js'));

const SECTION = Object.freeze({ id: 'lab', label: 'Lab', module: '/static/plugins/lab/main.js' });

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
  const imports = [];
  const cache = new Map();
  const element = { id: 'mount' };
  const make = () => createSectionHost({
    importModule: (url) => {
      imports.push(url);
      const module = modules[url];
      return module instanceof Error ? Promise.reject(module) : Promise.resolve(module);
    },
    element,
    cache,
    makeContext: (controller) => createSectionContext({ env, section: SECTION, controller }),
    onState: (state) => states.push(state),
  });
  return { env, states, imports, element, make };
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
  // A module signal is combined with the mount's, which aborts on unmount.
  const own = new AbortController();
  await api.get('/api/fixture', { signal: own.signal });
  const combined = env.calls[2][2].signal;
  assert.notEqual(combined, signal);
  assert.equal(combined.aborted, false);
  host.close();
  assert.equal(combined.aborted, true);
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
    const { states, make } = harness({ [SECTION.module]: module });
    const host = make();
    await host.open(SECTION, '');
    if (phase === 'update') {
      assert.equal(states.at(-1).status, 'ready');
      await host.update('next');
    }
    assert.equal(states.at(-1).status, 'error', `${phase}: ${JSON.stringify(states)}`);
    assert.equal(typeof states.at(-1).error, 'string');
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
    element: {},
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
