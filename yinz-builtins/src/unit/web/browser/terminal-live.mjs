// Native listener, plugin and session IPC. Only the pane output is scripted.
// Keep the bearer inside Firefox. Never trace the contents of the hello.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

// Fail before loading Playwright or reading the password if the launcher regresses.
for (const key of ['DEBUG', 'DEBUG_FILE', 'PWDEBUG']) {
  assert.ok(!(key in process.env), `Unset ${key} before running the live browser check`);
}
const { firefox } = await import('playwright');

const origin = process.argv[2];
const password = readFileSync(0, 'utf8').trim();
const cached = process.env.YINZ_WEB_CACHED_TERM;
const legacy = process.env.YINZ_WEB_LEGACY_SERVER === '1';
const browser = await firefox.launch();
try {
  const page = await browser.newPage({ viewport: { width: 390, height: 844 } });
  page.setDefaultTimeout(12000);
  if (cached) {
    await page.route('**/static/views/term.js', route => route.fulfill({
      path: cached, contentType: 'text/javascript',
    }));
  }
  await page.goto(origin + '/login');
  await page.evaluate(async password => {
    const { createApi, DEFAULT_CONFIG } = await import('/static/api.js');
    const { TermPanel } = await import('/static/views/term.js');
    const { h, render } = await import('/static/views/ui.js');
    const login = await fetch('/api/login', { method: 'POST', headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ password, label: 'terminal check' }) });
    if (!login.ok) throw Error('login failed');
    const { token } = await login.json();
    const tokens = { get: () => token, clear() {} };
    const { Terminal } = await import('/static/vendor/xterm.mjs');
    const open = Terminal.prototype.open;
    Terminal.prototype.open = function (...args) {
      window.term = this;
      return open.apply(this, args);
    };
    const write = Terminal.prototype.write;
    Terminal.prototype.write = function (bytes, done) {
      if (window.burst) window.burst.push(...bytes);
      return write.call(this, bytes, done);
    };
    const root = document.createElement('div');
    document.body.replaceChildren(root);
    window.contents = () => {
      const buffer = window.term.buffer.active;
      return Array.from({ length: buffer.length }, (_, i) => buffer.getLine(i).translateToString(true)).join('');
    };
    const listing = createApi({ tokens, fetch: window.fetch.bind(window) });
    window.targetFor = async session => {
      const { agents } = (await listing.get('/api/agents')).data;
      return agents.find(a => a.ref.id && a.ref.session_id === session && a.current_session === (session === 'local'))?.ref;
    };
    window.mount = (target, poll) => {
      render(null, root);
      window.burst = null;
      window.trace = { sockets: [], polls: 0 };
      const trace = window.trace;
      class Observed extends WebSocket {
        constructor(url) {
          super(url);
          const log = this.log = { query: new URL(url).search, frames: [] };
          trace.sockets.push(log);
          this.addEventListener('message', ({ data }) => {
            const binary = data instanceof ArrayBuffer;
            const header = binary ? new TextDecoder().decode(
              new Uint8Array(data, 4, new DataView(data).getUint32(0))) : data;
            const { type, terminal, input } = JSON.parse(header);
            log.frames.push({ type, binary, cursor: terminal?.cursor, input });
          });
        }
        send(data) {
          const hello = JSON.parse(data);
          this.log.after = hello.after;
          this.log.keys = Object.keys(hello).sort();
          super.send(data);
        }
      }
      const api = createApi({ tokens, WebSocket: poll ? null : Observed, fetch: async (url, options) => {
        const response = await fetch(url, options);
        if (url === '/api/agent/term' && response.ok) trace.polls++;
        return response;
      } });
      const visibility = { isHidden: () => false, subscribe: () => () => {} };
      const env = { api, config: DEFAULT_CONFIG, visibility };
      render(h(TermPanel, { env, target }), root);
    };
  }, password);

  for (const mode of ['local', 'peer', 'poll']) {
    const session = mode === 'peer' ? 'peer' : 'local';
    // Peer identities come from asynchronous session metadata publication.
    const target = await page.waitForFunction(session => window.targetFor(session), session, { polling: 500 });
    await page.evaluate(([target, poll]) => window.mount(target, poll), [target, mode === 'poll']);
    const seen = text => page.waitForFunction(text => window.contents().includes(text), text);
    await seen(session + ' ready');
    await page.waitForSelector('.screen-keys .quick-key:enabled', { state: 'attached' });
    // Only request a burst once the preceding snapshot has landed.
    await page.evaluate(() => { window.burst = []; });
    console.log(mode);
    await seen(mode + ' end');
    assert.equal(await page.evaluate(mode => window.contents().split(mode + ' end').length, mode), 2);
    const expected = Buffer.from(`\x1b[32m${'burst '.repeat(200)}\x1b[0m${mode} end\r\n`);
    // A PTY read can end between the visible marker and the trailing CRLF.
    await page.waitForFunction(length => window.burst.length >= length, expected.length);
    const checkBytes = async () => {
      const bytes = await page.evaluate(() => window.burst);
      assert.deepEqual(Buffer.from(bytes), expected);
    };
    if (mode === 'poll') {
      const { sockets, polls } = await page.evaluate(() => window.trace);
      assert.equal(sockets.length, 0);
      assert.ok(polls >= 2);
      await checkBytes();
      continue;
    }
    await page.getByRole('button', { name: 'Refresh', exact: true }).click();
    await page.waitForFunction(() => window.trace.sockets[1]?.frames.length > 0);
    const { sockets, polls } = await page.evaluate(() => window.trace);
    assert.equal(polls, 0);
    assert.equal(sockets.length, 2);
    const [first, resumed] = sockets;
    assert.deepEqual(first.keys, ['agent', 'token']);
    assert.deepEqual(resumed.keys, ['after', 'agent', 'token']);
    assert.equal(resumed.after, first.frames.at(-1).cursor);
    assert.equal(resumed.frames[0].cursor, resumed.after);
    await checkBytes();
    assert.ok(first.frames.some(f => f.cursor !== first.frames[0].cursor));
    for (const socket of sockets) {
      assert.equal(socket.query, cached ? '' : '?output=binary-v1');
      socket.frames.forEach(({ type, binary, input }, i) => {
        assert.equal(type, 'frame');
        assert.equal(binary, !cached && !legacy);
        assert.equal(input, i === 0 ? true : undefined);
      });
    }
    console.error(session, 'attach / burst / resume', [first.frames[0], first.frames.at(-1), resumed.frames[0]]
      .map(f => f.binary ? 'binary' : 'text').join(' / '));
  }
} finally {
  await browser.close();
}
