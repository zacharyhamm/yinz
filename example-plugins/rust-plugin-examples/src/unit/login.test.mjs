import assert from 'node:assert/strict';
import test from 'node:test';

test('login clears credentials and verifies the bearer before reporting success', async () => {
  let submit;
  const input = {disabled: false};
  const status = {};
  const button = {disabled: false, textContent: 'Log in'};
  const form = {addEventListener(name, handler) {
    assert.equal(name, 'submit');
    submit = handler;
  }};
  globalThis.document = {querySelector: selector => ({form, button, '#password': input, '#status': status})[selector]};
  await import('../../custom-web/static/login.js');

  for (const [code, delay, expected] of [
    [401, null, 'Login failed. Try again.'],
    [429, null, 'Too many attempts. Try again later.'],
    [429, '1', 'Too many attempts. Try again in 1 second.'],
    [429, '60', 'Too many attempts. Try again in 60 seconds.'],
    [200, null, 'Logged in']
  ]) {
    const calls = [];
    globalThis.fetch = async (path, options) => {
      calls.push([path, options]);
      if (path === '/api/login') {
        return {
          status: code, ok: code === 200, json: async () => ({token: 'test-token'}),
          headers: new Headers(delay ? {'Retry-After': delay} : {})
        };
      }
      return {ok: true, text: async () => 'GET:7'};
    };
    input.value = 'test password';
    await submit({preventDefault() {}});
    assert.equal(input.value, '');
    assert.equal(calls[0][0], '/api/login');
    assert.equal(JSON.parse(calls[0][1].body).password, 'test password');
    assert.deepEqual(calls.slice(1), code !== 200 ? [] : [
      ['/api/echo/7', {headers: {Authorization: 'Bearer test-token'}}]
    ]);
    assert.equal(status.textContent, expected);
    assert.equal(input.disabled, false);
    assert.equal(button.disabled, false);
  }

  // A 200 response from login alone is insufficient. The authenticated
  // request must return the expected payload, including after a retry.
  let echoBody = 'unexpected response';
  globalThis.fetch = async path => path === '/api/login'
    ? {ok: true, json: async () => ({token: 'issued'})}
    : {ok: true, text: async () => echoBody};
  input.value = 'test password';
  await submit({preventDefault() {}});
  assert.equal(status.textContent, 'Signed in, but the site is unavailable.');
  assert.equal(input.disabled, true);
  echoBody = 'GET:7';
  await submit({preventDefault() {}});
  assert.equal(status.textContent, 'Logged in');
  assert.equal(input.disabled, false);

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

  const calls = [];
  let finishLogin;
  const login = new Promise(resolve => { finishLogin = resolve; });
  globalThis.fetch = async (path, options) => {
    calls.push([path, options.method]);
    if (path === '/api/login') return login;
    return {ok: true, text: async () => 'GET:7'};
  };
  input.value = 'test password';
  const pending = submit({preventDefault() {}});
  const duplicate = submit({preventDefault() {}});
  assert.equal(input.disabled, true);
  assert.equal(button.disabled, true);
  assert.equal(status.textContent, 'Logging in…');
  assert.deepEqual(calls, [['/api/login', 'POST']]);
  let finishCheck;
  const check = new Promise(resolve => { finishCheck = resolve; });
  let checking;
  const started = new Promise(resolve => { checking = resolve; });
  globalThis.fetch = async (path, options) => {
    calls.push([path, options.headers.Authorization]);
    checking();
    return check;
  };
  finishLogin({ok: true, json: async () => ({token: 'issued'})});
  await started;
  // A slow verification reply must never overwrite a newer attempt.
  const whileChecking = submit({preventDefault() {}});
  assert.equal(button.disabled, true);
  assert.equal(status.textContent, 'Checking site access…');
  assert.deepEqual(calls, [['/api/login', 'POST'], ['/api/echo/7', 'Bearer issued']]);
  finishCheck({ok: true, text: async () => 'GET:7'});
  await Promise.all([pending, duplicate, whileChecking]);
  assert.deepEqual(calls.map(([path]) => path), ['/api/login', '/api/echo/7']);
  assert.equal(status.textContent, 'Logged in');
});
