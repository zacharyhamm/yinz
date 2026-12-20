import assert from 'node:assert/strict';
import test from 'node:test';

test('login clears credentials and verifies the bearer before reporting success', async () => {
  let submit;
  const input = {};
  const status = {};
  const button = {textContent: 'Log in'};
  const form = {addEventListener(name, handler) {
    assert.equal(name, 'submit');
    submit = handler;
  }};
  globalThis.document = {querySelector: selector => ({form, button, '#password': input, '#status': status})[selector]};
  await import('../../custom-web/static/login.js');

  for (const failure of ['login', null]) {
    const calls = [];
    globalThis.fetch = async (path, options) => {
      calls.push([path, options]);
      if (path === '/api/login') {
        return {ok: failure !== 'login', json: async () => ({token: 'test-token'})};
      }
      return {ok: true, text: async () => 'GET:7'};
    };
    input.value = 'test password';
    await submit({preventDefault() {}});
    assert.equal(input.value, '');
    assert.equal(calls[0][0], '/api/login');
    assert.equal(JSON.parse(calls[0][1].body).password, 'test password');
    assert.deepEqual(calls.slice(1), failure === 'login' ? [] : [
      ['/api/echo/7', {headers: {Authorization: 'Bearer test-token'}}]
    ]);
    assert.equal(status.textContent, failure ? 'Login failed. Try again.' : 'Logged in');
  }

  for (const retryStatus of [200, 401]) {
    const calls = [];
    globalThis.fetch = async (path, options) => {
      calls.push([path, options.headers.Authorization]);
      if (path === '/api/login') return {ok: true, json: async () => ({token: 'issued'})};
      const code = calls.length === 2 ? 503 : retryStatus;
      return {ok: code === 200, status: code, text: async () => 'GET:7'};
    };
    input.value = 'test password';
    await submit({preventDefault() {}});
    assert.equal(input.value, '');
    assert.equal(input.disabled, true);
    assert.equal(status.textContent, 'Signed in, but the site is unavailable.');
    assert.equal(button.textContent, 'Retry request');
    assert.equal(button.disabled, false);
    await submit({preventDefault() {}});
    assert.deepEqual(calls, [
      ['/api/login', undefined],
      ['/api/echo/7', 'Bearer issued'],
      ['/api/echo/7', 'Bearer issued']
    ]);
    assert.equal(status.textContent, retryStatus === 200 ? 'Logged in' : 'Session expired. Log in again.');
    assert.equal(input.disabled, false);
    assert.equal(button.textContent, 'Log in');
  }

  for (const latestOk of [true, false]) {
    let finishFirst;
    const first = new Promise(resolve => { finishFirst = resolve; });
    globalThis.fetch = async (path, options) => {
      if (path === '/api/echo/7') return {ok: true, text: async () => 'GET:7'};
      if (JSON.parse(options.body).password === 'first') return first;
      return {ok: latestOk, json: async () => ({token: 'latest'})};
    };
    input.value = 'first';
    const pending = submit({preventDefault() {}});
    input.value = 'second';
    await submit({preventDefault() {}});
    const expected = latestOk ? 'Logged in' : 'Login failed. Try again.';
    assert.equal(status.textContent, expected);
    finishFirst({ok: !latestOk, json: async () => ({token: 'old'})});
    await pending;
    assert.equal(status.textContent, expected);
  }
});
