import assert from 'node:assert/strict';
import test from 'node:test';

test('login clears credentials and verifies the bearer before reporting success', async () => {
  let submit;
  const input = {};
  const status = {};
  const form = {addEventListener(name, handler) {
    assert.equal(name, 'submit');
    submit = handler;
  }};
  globalThis.document = {querySelector: selector => ({form, '#password': input, '#status': status})[selector]};
  await import('../../custom-web/static/login.js');

  for (const failure of ['login', 'echo', null]) {
    const calls = [];
    globalThis.fetch = async (path, options) => {
      calls.push([path, options]);
      if (path === '/api/login') {
        return {ok: failure !== 'login', json: async () => ({token: 'test-token'})};
      }
      return {ok: failure !== 'echo', text: async () => 'GET:7'};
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
});
