// node --test: what the sign-in page says and keeps after a refused login.
import test from 'node:test';
import assert from 'node:assert/strict';
import { FakeFetch, LogStorage, flush, response, staticUrl } from './fakes.mjs';
const { KEYS } = await import(staticUrl('api.js'));

async function fixture(name) {
  let submit;
  const element = () => ({ value: '', classList: { toggle() {} }, setAttribute() {}, focus() { this.focused = true; } });
  const elements = {
    'login-form': { ...element(), addEventListener: (_, handler) => { submit = handler; } },
    password: element(),
    label: element(),
    'login-status': element(),
    'login-submit': element(),
  };
  const fetch = new FakeFetch();
  globalThis.document = { getElementById: (id) => elements[id] ?? null, title: '' };
  globalThis.window = {
    localStorage: new LogStorage(),
    sessionStorage: new LogStorage(),
    fetch: async (url, init) => {
      assert.equal(elements.password.value, '', 'the password stayed in the field during the request');
      return fetch.fetch(url, init);
    },
  };
  await import(staticUrl('login.js') + '?' + name);
  return { elements, fetch, signIn: () => submit({ preventDefault() {} }) };
}

test('a busy host keeps the password for another try; other refusals clear it', async () => {
  const { elements, fetch, signIn } = await fixture('busy');
  for (const [status, code, text, kept] of [
    [503, 'session_store_busy', /^The host is busy\. Try again\.$/, true],
    [503, 'session_store_unavailable', /set-password --revoke-sessions/, false],
    [401, 'invalid_credentials', /^Wrong password\.$/, false],
  ]) {
    fetch.push(response(status, { error: { code } }));
    elements.password.value = 'twelve words long';
    await signIn();
    assert.equal(fetch.calls.at(-1).body.password, 'twelve words long');
    assert.match(elements['login-status'].textContent, text);
    assert.equal(elements.password.value, kept ? 'twelve words long' : '', code);
    assert.equal(elements['login-submit'].disabled, false);
  }
});

test('an oversized Unicode device name can be corrected without losing the password', async () => {
  const { elements, fetch, signIn } = await fixture('label');
  elements.password.value = 'twelve words long';
  elements.label.value = '📱'.repeat(32) + '!';
  await signIn();
  assert.equal(fetch.calls.length, 0);
  assert.match(elements['login-status'].textContent, /128.*bytes/);
  assert.equal(elements.label.focused, true);
  assert.equal(elements.password.value, 'twelve words long');
  elements.label.value = '📱'.repeat(32);
  fetch.push(response(401, { error: { code: 'invalid_credentials' } }));
  await signIn();
  assert.equal(fetch.calls[0].body.label, elements.label.value);
});

test('a failed storage write revokes only the new sign-in and blocks resubmission until cleanup ends', async () => {
  const { elements, fetch, signIn } = await fixture('cleanup');
  window.sessionStorage.setItem(KEYS.token, 'old');
  window.sessionStorage.fail = 'quota';
  fetch.push(response(200, { token: 'new' }));
  const cleanup = fetch.hold();
  const login = signIn();
  await flush();
  const disabled = elements['login-submit'].disabled;
  cleanup.resolve(response(204));
  await login;
  assert.equal(fetch.calls[1].url, '/api/logout');
  assert.equal(fetch.calls[1].init.headers.Authorization, 'Bearer new');
  assert.equal(disabled, true);
  assert.equal(elements['login-submit'].disabled, false);
  assert.equal(window.sessionStorage.getItem(KEYS.token), 'old');
});

test('an unusable reply never revokes an earlier sign-in', async () => {
  const { elements, fetch, signIn } = await fixture('malformed');
  window.localStorage.setItem(KEYS.token, 'remembered');
  fetch.push(response(200, {}));
  await signIn();
  assert.deepEqual(fetch.calls.map(({ url }) => url), ['/api/login']);
  assert.equal(window.localStorage.getItem(KEYS.token), 'remembered');
  assert.match(elements['login-status'].textContent, /unusable/);
  assert.equal(elements['login-submit'].disabled, false);
});
