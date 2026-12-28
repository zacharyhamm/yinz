import test from 'node:test';
import assert from 'node:assert/strict';
import { staticUrl } from './fakes.mjs';
const { pushSupport, createPush, PushPermissionError } = await import(staticUrl('push.js'));

function fixture() {
  const calls = [];
  let current = null;
  const subscription = {
    endpoint: 'https://web.push.apple.com/test',
    toJSON() { return { endpoint: this.endpoint, keys: {} }; },
    async unsubscribe() { calls.push('unsubscribe'); current = null; },
  };
  const worker = { pushManager: {
    async getSubscription() { return current; },
    async subscribe(options) {
      calls.push(['subscribe', options]);
      subscription.options = { applicationServerKey: options.applicationServerKey.buffer };
      current = subscription;
      return current;
    },
  } };
  const win = { isSecureContext: true, PushManager: {}, matchMedia: () => ({ matches: true }), Notification: { permission: 'granted', requestPermission() { calls.push('permission'); return Promise.resolve('granted'); } } };
  const nav = { userAgent: 'iPhone', standalone: true, serviceWorker: { ready: Promise.resolve(worker) } };
  const api = { async get() { calls.push('get'); return { ok: true, data: { public_key: 'BAUG' } }; }, async post(path, body) { calls.push(['save', path, body]); return { ok: true }; } };
  return { calls, subscription, win, nav, api, register: async () => worker };
}
test('iOS requires HTTPS and Home Screen installation', () => {
  const f = fixture();
  assert.equal(pushSupport(f.win, f.nav), '');
  f.nav.standalone = false;
  f.win.matchMedia = () => ({ matches: false });
  assert.match(pushSupport(f.win, f.nav), /Add to Home Screen/);
  f.win.isSecureContext = false;
  assert.match(pushSupport(f.win, f.nav), /HTTPS/);
});
test('enable requests permission synchronously from the tap and saves encrypted push subscription', async () => {
  const f = fixture();
  const push = createPush(f);
  const enabling = push.enable();
  assert.deepEqual(f.calls, ['permission']);
  await enabling;
  assert.equal(f.calls[2][1].userVisibleOnly, true);
  assert.deepEqual([...f.calls[2][1].applicationServerKey], [4, 5, 6]);
  assert.equal(await push.sync(), true);
  await push.disable();
  assert.deepEqual(f.calls.at(-2), ['save', '/api/push', { endpoint: f.subscription.endpoint }]);
  assert.equal(f.calls.at(-1), 'unsubscribe');
});
test('denied permission and failed server registration are shown as failures', async () => {
  const f = fixture();
  f.win.Notification.requestPermission = async () => 'denied';
  await assert.rejects(createPush(f).enable(), PushPermissionError);
  assert.deepEqual(f.calls, []);
  f.win.Notification.requestPermission = async () => 'granted';
  f.api.post = async () => ({ ok: false });
  await assert.rejects(createPush(f).enable(), /Could not save/);
});

test('a browser subscription for a different server key stays off until explicitly re-enabled', async () => {
  const f = fixture();
  const push = createPush(f);
  await push.enable();
  f.api.get = async () => ({ ok: true, data: { public_key: 'BwgJ' } });
  f.calls.length = 0;
  assert.equal(await push.sync(), false);
  assert.deepEqual(f.calls, []);
  await push.enable();
  assert.equal(f.calls[1], 'unsubscribe');
  assert.deepEqual([...f.calls[2][1].applicationServerKey], [7, 8, 9]);
  assert.equal(await push.sync(), true);
});

test('sync does not restore a subscription disabled in another tab during the key request', async () => {
  const f = fixture();
  const push = createPush(f);
  const otherTab = createPush(f);
  await push.enable();
  f.calls.length = 0;
  f.api.get = async () => {
    await otherTab.disable();
    return { ok: true, data: { public_key: 'BAUG' } };
  };
  assert.equal(await push.sync(), false);
  assert.deepEqual(f.calls, [['save', '/api/push', { endpoint: f.subscription.endpoint }], 'unsubscribe']);
});

test('sync saves a replacement subscription only if it matches the server key', async () => {
  for (const compatible of [true, false]) {
    const f = fixture();
    const push = createPush(f);
    await push.enable();
    const { pushManager } = await f.register();
    const replacement = { ...f.subscription, endpoint: 'https://web.push.apple.com/new' };
    if (!compatible) replacement.options = { applicationServerKey: new Uint8Array([7, 8, 9]).buffer };
    f.api.get = async () => {
      pushManager.getSubscription = async () => replacement;
      return { ok: true, data: { public_key: 'BAUG' } };
    };
    f.calls.length = 0;
    assert.equal(await push.sync(), compatible);
    assert.deepEqual(f.calls, compatible ? [['save', '/api/push', replacement.toJSON()]] : []);
  }
});

test('sync stops if permission is revoked during the key request', async () => {
  const f = fixture();
  const push = createPush(f);
  await push.enable();
  f.api.get = async () => {
    f.win.Notification.permission = 'denied';
    return { ok: true, data: { public_key: 'BAUG' } };
  };
  f.calls.length = 0;
  assert.equal(await push.sync(), false);
  assert.deepEqual(f.calls, []);
});

test('reading browser Push status leaves permission and server ownership alone', async () => {
  const f = fixture();
  let registrations = 0;
  const push = createPush({ ...f, register: () => { registrations += 1; return f.register(); } });
  assert.deepEqual(await push.browserStatus(), { subscribed: false, permission: 'granted' });
  assert.equal(registrations, 0);
  await push.enable();
  const calls = f.calls.slice();
  assert.deepEqual(await push.browserStatus(), { subscribed: true, permission: 'granted' });
  f.win.Notification.permission = 'denied';
  assert.deepEqual(await push.browserStatus(), { subscribed: true, permission: 'denied' });
  assert.deepEqual(f.calls, calls);
});

test('service worker displays every push and focuses an existing app on notification tap', async () => {
  const { readFile } = await import('node:fs/promises');
  const { runInNewContext } = await import('node:vm');
  const handlers = {};
  const displayed = [];
  const opened = [];
  const client = {
    url: 'https://yinz.test/#/',
    async navigate(url) { opened.push(url); return { async focus() { opened.push('focus'); } }; },
  };
  const self = {
    addEventListener: (type, handler) => { handlers[type] = handler; },
    registration: { async showNotification(title, options) { displayed.push({ title, options }); } },
    location: { origin: 'https://yinz.test' },
    clients: { async matchAll() { return [client]; }, async openWindow(url) { opened.push(url); } },
  };
  runInNewContext(await readFile(new URL(staticUrl('sw.js')), 'utf8'), { self, URL, Response, fetch });
  let waiting;
  handlers.push({ data: { json: () => ({ title: 'session · title', body: 'body', tag: 'unique' }) }, waitUntil: (promise) => { waiting = promise; } });
  await waiting;
  assert.equal(displayed[0].title, 'session · title');
  assert.equal(displayed[0].options.body, 'body');
  assert.equal(displayed[0].options.data.url, '/#/');
  handlers.push({ data: { json() { throw new Error('invalid'); } }, waitUntil: (promise) => { waiting = promise; } });
  await waiting;
  assert.equal(displayed[1].title, 'Yinz');
  handlers.push({ data: { json: () => null }, waitUntil: (promise) => { waiting = promise; } });
  await waiting;
  assert.equal(displayed[2].title, 'Yinz');
  handlers.notificationclick({ notification: { close() { opened.push('close'); } }, waitUntil: (promise) => { waiting = promise; } });
  await waiting;
  assert.deepEqual(opened, ['close', '/#/', 'focus']);
  client.navigate = async () => { throw new Error('window closed'); };
  handlers.notificationclick({ notification: { close() {} }, waitUntil: (promise) => { waiting = promise; } });
  await waiting;
  assert.deepEqual(opened, ['close', '/#/', 'focus', '/#/']);
});
