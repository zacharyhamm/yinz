// node --test: what the sign-in page says and keeps after a refused login.
import test from 'node:test';
import assert from 'node:assert/strict';
import { LogStorage, response, staticUrl } from './fakes.mjs';

test('a busy host keeps the password for another try; other refusals clear it', async () => {
  let submit;
  const element = () => ({ value: '', classList: { toggle() {} }, setAttribute() {}, focus() {} });
  const elements = {
    'login-form': { ...element(), addEventListener: (_, handler) => { submit = handler; } },
    password: element(),
    'login-status': element(),
    'login-submit': element(),
  };
  let answer;
  const sent = [];
  globalThis.document = { getElementById: (id) => elements[id] ?? null, title: '' };
  globalThis.window = {
    localStorage: new LogStorage(),
    sessionStorage: new LogStorage(),
    fetch: async (url, init) => {
      assert.equal(elements.password.value, '', 'the password stayed in the field during the request');
      sent.push(JSON.parse(init.body).password);
      return answer;
    },
  };
  await import(staticUrl('login.js'));

  for (const [status, code, text, kept] of [
    [503, 'session_store_busy', /^The host is busy\. Try again\.$/, true],
    [503, 'session_store_unavailable', /set-password --revoke-sessions/, false],
    [401, 'invalid_credentials', /^Wrong password\.$/, false],
  ]) {
    answer = response(status, { error: { code } });
    elements.password.value = 'twelve words long';
    await submit({ preventDefault() {} });
    assert.equal(sent.pop(), 'twelve words long');
    assert.match(elements['login-status'].textContent, text);
    assert.equal(elements.password.value, kept ? 'twelve words long' : '', code);
    assert.equal(elements['login-submit'].disabled, false);
  }
});
