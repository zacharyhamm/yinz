// Plugin section lifecycle (DOM-free).
//
// A registered section names a same-origin module that exports
// `mount(element, ctx)` and optionally `mountInspector(element, ctx)`.
// Either may resolve to a cleanup function or an object with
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
// off authentication or the signed-in app's 401 handling. `release` removes
// the listeners that combine a module signal with the mount's; call it when
// the request settles so a long-lived mount does not collect one per request.
function requestOptions(options, signal) {
  const own = options && typeof options === 'object' ? options : {};
  const result = {};
  let release = () => {};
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
      release = () => {
        signal.removeEventListener('abort', abort);
        extra.removeEventListener('abort', abort);
      };
    }
    result.signal = controller.signal;
  } else {
    result.signal = signal;
  }
  return { options: result, release };
}

/**
 * The module's only supported API. `controller` is the host's per-mount state:
 * { active, signal, path, unsubscribe: Set }.
 */
export function createSectionContext({ env, section, controller, inspector = null }) {
  const live = () => controller.active;
  function send(path, options, invoke) {
    const url = apiPath(path);
    const request = requestOptions(options, controller.signal);
    if (inspector) request.options.inspectorSection = section;
    let pending;
    try {
      pending = invoke(url, request.options);
    } catch (error) {
      request.release();
      throw error;
    }
    return Promise.resolve(pending).finally(request.release);
  }
  const api = Object.freeze({
    get(path, options) {
      return send(path, options, (url, request) => env.api.get(url, request));
    },
    post(path, body, options) {
      return send(path, options, (url, request) => env.api.post(url, body, request));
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
    ...(inspector ? { inspector: Object.freeze({
      card: inspector.card, agent: Object.freeze({ ...inspector.agent }), run: inspector.run,
    }) } : {}),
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

// The page shows only a generic error, so the cause goes to the browser
// console for the plugin author.
function logSectionError(error, section) {
  console.error(`yinz: section "${section?.id ?? '?'}" failed: ${describe(error)}`, error);
}

/**
 * createSectionHost({ importModule, makeElement, makeContext, onState, cache, logError })
 * - importModule(url) returns a promise of the module namespace.
 * - makeElement() supplies an isolated element for each mount.
 * - makeContext(controller) builds ctx (createSectionContext in the app).
 * - onState({ status: 'loading'|'ready'|'error', error?, unloaded? }) reports changes.
 *   `unloaded` marks a module that could not be imported, as while its plugin is down.
 * - cache maps module URL to its import promise; share it to import once.
 * - logError(error, section) reports the original failure (logSectionError by default).
 */
export function createSectionHost({
  importModule, makeElement, makeContext, onState = () => {}, cache = new Map(), logError = logSectionError,
  entry = 'mount',
}) {
  let generation = 0;
  let mounted = null; // { controller, instance }
  let path = '';
  let state = null;
  let closed = false;
  let current = null; // { url, section }

  function report(next) {
    state = next;
    if (!closed) onState(next);
  }

  function log(error, section) {
    try {
      logError(error, section);
    } catch {
      // Reporting must not turn a contained failure into an uncaught one.
    }
  }

  function fail(error, { unloaded = false } = {}) {
    log(error, current?.section);
    report({ status: 'error', error: describe(error), unloaded });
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
    const previous = mounted;
    mounted = null;
    if (!previous) return true;
    const { controller, instance } = previous;
    deactivate(controller);
    try {
      const cleanup = instance.unmount?.();
      if (cleanup?.then) Promise.resolve(cleanup).catch(error => log(error, previous.section));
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
      if (ticket === generation && !closed) fail(error, { unloaded: true });
      return;
    }
    if (ticket !== generation || closed) return;
    if (!namespace || typeof namespace[entry] !== 'function') {
      fail(new Error(`section module does not export ${entry}(element, ctx)`));
      return;
    }
    const abort = new AbortController();
    const controller = { active: true, abort, signal: abort.signal, path, unsubscribe: new Set() };
    // Make even a pending mount abortable. A late cleanup belongs to this
    // detached element only, and cannot replace a newer view or its status.
    mounted = { controller, section, instance: {} };
    try {
      const ctx = makeContext(controller, section);
      const result = namespace[entry](makeElement(), ctx);
      const instance = normalize(result?.then ? await result : result);
      if (!controller.active) {
        await instance.unmount?.();
        return;
      }
      mounted.instance = instance;
    } catch (error) {
      if (!controller.active) return;
      mounted = null;
      deactivate(controller);
      fail(error);
      return;
    }
    report({ status: 'ready' });
  }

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

/**
 * Restores a scroll offset once the content is tall enough to reach it.
 * A section's module renders after mount, often after its own requests, so a
 * single scrollTo on return would clamp to the top. Each attempt scrolls
 * `port()` to `top`; the restore ends when the offset is reached, when
 * `watch` reports user input (its `cancel`), after `timeoutMs`, or when the
 * returned function is called.
 * - port() returns the scroll container (or null while it is absent).
 * - watch(attempt, cancel) calls attempt when the content may have grown and
 *   returns a function that stops watching.
 */
export function restoreScroll({ port, top, watch, timeoutMs = 10000, timers = globalThis }) {
  let finished = false;
  let unwatch = null;
  let timer = null;
  const finish = () => {
    if (finished) return;
    finished = true;
    timers.clearTimeout(timer);
    unwatch?.();
  };
  const attempt = () => {
    if (finished) return;
    const element = port();
    if (!element) return;
    element.scrollTo({ top, behavior: 'instant' });
    if (Math.abs(element.scrollTop - top) <= 1) finish();
  };
  timer = timers.setTimeout(finish, timeoutMs);
  const stop = watch(attempt, finish);
  if (finished) stop?.();
  else unwatch = stop;
  attempt();
  return finish;
}
