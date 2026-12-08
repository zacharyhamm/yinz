// Plugin section lifecycle (DOM-free).
//
// A registered section names a same-origin module that exports
// `mount(element, ctx)`. mount may return a cleanup function or an object with
// optional `unmount()` and `update({ path })`. The host loads the module once
// per URL, mounts it, passes subpath changes to update (or remounts without
// one), and turns every import, export or lifecycle failure into an 'error'
// state instead of an uncaught error. After unmount the module's ctx is inert:
// its signal is aborted and its navigation, toast and visibility calls do nothing.

import { detailHash, sectionHash, validSectionPath } from './app-route.js';

const API_PREFIX = '/api/';

function apiPath(path) {
  if (typeof path !== 'string' || !path.startsWith(API_PREFIX)) throw new TypeError('section requests must use /api/ paths');
  return path;
}

// Modules may pass only a signal and a bounded timeout, so they cannot turn
// off authentication or the signed-in app's 401 handling.
function requestOptions(options, signal) {
  const own = options && typeof options === 'object' ? options : {};
  const result = {};
  const timeout = own.timeoutMs;
  if (Number.isFinite(timeout)) result.timeoutMs = Math.min(300000, Math.max(1000, Math.round(timeout)));
  const extra = own.signal;
  if (extra && typeof extra.addEventListener === 'function' && extra !== signal) {
    const controller = new AbortController();
    const abort = () => controller.abort();
    if (signal.aborted || extra.aborted) abort();
    else {
      signal.addEventListener('abort', abort, { once: true });
      extra.addEventListener('abort', abort, { once: true });
    }
    result.signal = controller.signal;
  } else {
    result.signal = signal;
  }
  return result;
}

/**
 * The module's only supported API. `controller` is the host's per-mount state:
 * { active, signal, path, unsubscribe: Set }.
 */
export function createSectionContext({ env, section, controller }) {
  const live = () => controller.active;
  const api = Object.freeze({
    get(path, options) {
      return env.api.get(apiPath(path), requestOptions(options, controller.signal));
    },
    post(path, body, options) {
      return env.api.post(apiPath(path), body, requestOptions(options, controller.signal));
    },
  });
  const visibility = Object.freeze({
    isHidden: () => env.visibility.isHidden(),
    subscribe(listener) {
      if (!live() || typeof listener !== 'function') return () => {};
      const unsubscribe = env.visibility.subscribe(listener);
      controller.unsubscribe.add(unsubscribe);
      return () => {
        controller.unsubscribe.delete(unsubscribe);
        unsubscribe();
      };
    },
  });
  return Object.freeze({
    api,
    section: Object.freeze({ id: section.id, label: section.label }),
    get route() {
      return Object.freeze({ path: controller.path });
    },
    navigate(path, { replace = false } = {}) {
      if (path !== '' && !validSectionPath(path)) throw new TypeError('invalid section path');
      if (!live()) return;
      const hash = sectionHash(section.id, path);
      if (replace) env.replaceHash(hash);
      else env.pushHash(hash);
    },
    openAgents() {
      if (live()) env.pushHash('#/');
    },
    openTimeline({ id, run = '', bind = true } = {}) {
      if (typeof id !== 'string' || id.trim() === '') throw new TypeError('openTimeline needs an agent id');
      if (typeof run !== 'string') throw new TypeError('openTimeline run must be a string');
      if (!live()) return;
      env.pushHash(detailHash({ id, run, tab: 'timeline', bind: bind !== false }), undefined,
        { id: section.id, path: controller.path });
    },
    config: Object.freeze({ title: env.config.title }),
    visibility,
    toast(text) {
      if (live()) env.toast(text);
    },
    get signal() {
      return controller.signal;
    },
  });
}

function deactivate(controller) {
  controller.active = false;
  controller.abort.abort();
  for (const unsubscribe of controller.unsubscribe) {
    try {
      unsubscribe();
    } catch {
      // A visibility listener that is already gone needs no cleanup.
    }
  }
  controller.unsubscribe.clear();
}

function describe(error) {
  return error instanceof Error && error.message ? error.message : String(error);
}

/**
 * createSectionHost({ importModule, element, makeContext, onState, cache })
 * - importModule(url) returns a promise of the module namespace.
 * - makeContext(controller) builds ctx (createSectionContext in the app).
 * - onState({ status: 'loading'|'ready'|'error', error? }) reports changes.
 * - cache maps module URL to its import promise; share it to import once.
 */
export function createSectionHost({ importModule, element, makeContext, onState = () => {}, cache = new Map() }) {
  let generation = 0;
  let mounted = null; // { controller, instance }
  let path = '';
  let state = null;
  let closed = false;

  function report(next) {
    state = next;
    if (!closed) onState(next);
  }

  function fail(error) {
    report({ status: 'error', error: describe(error) });
  }

  function load(url) {
    let pending = cache.get(url);
    if (!pending) {
      pending = Promise.resolve().then(() => importModule(url));
      cache.set(url, pending);
    }
    return pending;
  }

  // Returns false when the module's cleanup threw.
  function teardown() {
    const current = mounted;
    mounted = null;
    if (!current) return true;
    const { controller, instance } = current;
    deactivate(controller);
    try {
      instance.unmount?.();
      return true;
    } catch (error) {
      fail(error);
      return false;
    }
  }

  function normalize(result) {
    if (typeof result === 'function') return { unmount: result };
    if (result && typeof result === 'object') {
      return {
        unmount: typeof result.unmount === 'function' ? () => result.unmount() : null,
        update: typeof result.update === 'function' ? (next) => result.update(next) : null,
      };
    }
    return {};
  }

  async function mount(url, section) {
    const ticket = ++generation;
    report({ status: 'loading' });
    let namespace;
    try {
      namespace = await load(url);
    } catch (error) {
      if (ticket === generation && !closed) fail(error);
      return;
    }
    if (ticket !== generation || closed) return;
    if (!namespace || typeof namespace.mount !== 'function') {
      fail(new Error('section module does not export mount(element, ctx)'));
      return;
    }
    const abort = new AbortController();
    const controller = { active: true, abort, signal: abort.signal, path, unsubscribe: new Set() };
    let instance;
    try {
      const ctx = makeContext(controller, section);
      instance = normalize(namespace.mount(element, ctx));
    } catch (error) {
      deactivate(controller);
      fail(error);
      return;
    }
    mounted = { controller, instance };
    report({ status: 'ready' });
  }

  let current = null; // { url, section }

  return {
    get state() {
      return state;
    },
    get path() {
      return path;
    },
    open(section, nextPath = '') {
      closed = false;
      current = { url: section.module, section };
      path = nextPath;
      if (!teardown()) return Promise.resolve();
      return mount(section.module, section);
    },
    update(nextPath = '') {
      if (closed || !current || nextPath === path) return Promise.resolve();
      path = nextPath;
      if (mounted?.instance.update) {
        mounted.controller.path = nextPath;
        try {
          mounted.instance.update({ path: nextPath });
        } catch (error) {
          teardown();
          fail(error);
        }
        return Promise.resolve();
      }
      // Without update, a subpath change remounts the module with its new route.
      // A failed section retries on navigation too, using the cached import.
      if (!teardown()) return Promise.resolve();
      return mount(current.url, current.section);
    },
    close() {
      generation += 1;
      teardown();
      closed = true;
      current = null;
    },
  };
}
